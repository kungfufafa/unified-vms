//! Minimal HTTP client for ISAPI and CGI with Digest authentication (MD5, MD5-sess).
//!
//! Lockout-aware: every request first goes out without credentials. The device's answer
//! decides whether and how credentials are sent (never when it reports a lockout or looks
//! like another brand), and a credentialed request is sent at most once. Failures come
//! back as [`VmsError::Device`] with a [`DeviceProblem`].

use crate::auth::{self, Challenge};
use crate::xml;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use vms_domain::{DeviceProblem, Vendor, VmsError, VmsResult};
use vms_security::{DeviceCredential, redact_text};

/// Largest successful answer read, in bytes.
const MAX_BODY_BYTES: u64 = 4 * 1024 * 1024;
/// How much of a failed answer is kept to classify the failure, in bytes.
const ERROR_BODY_BYTES: u64 = 1024;

/// How long a device gets to turn an upload down before its body is sent.
const UPLOAD_ANSWER_WAIT: Duration = Duration::from_millis(400);

/// Realm prefixes that give a device's brand away before any credential is sent.
const BRAND_REALMS: [(&str, Vendor); 1] = [("Login to ", Vendor::Dahua)];

/// A successful (2xx) answer of a device's web API.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

/// Blocking client for device web APIs; see the module documentation for how sign-in and
/// failures are handled.
#[derive(Clone)]
pub struct HttpClient {
    pub(crate) cancelled: Option<Arc<AtomicBool>>,
    pub(crate) agent: ureq::Agent,
    pinned_agent: Option<ureq::Agent>,
    pins: Option<crate::pins::PinLookup>,
    timeout: Duration,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new(crate::DEFAULT_HTTP_TIMEOUT)
    }
}

impl HttpClient {
    /// A client whose every request (connecting, sending and reading the answer) ends after
    /// `timeout`. Redirects are never followed.
    pub fn new(timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        Self {
            cancelled: None,
            agent,
            pinned_agent: None,
            pins: None,
            timeout,
        }
    }

    /// Shares the agent and certificate pins. Only this probe sees the stop signal.
    pub fn for_probe(&self, cancelled: Arc<AtomicBool>) -> Self {
        Self {
            cancelled: Some(cancelled),
            ..self.clone()
        }
    }

    pub fn check_active(&self) -> VmsResult<()> {
        if self
            .cancelled
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::Acquire))
        {
            return Err(VmsError::Cancelled);
        }
        Ok(())
    }

    pub fn with_certificate_pins(
        mut self,
        lookup: impl Fn(&str, u16) -> VmsResult<Option<String>> + Send + Sync + 'static,
    ) -> Self {
        let lookup: crate::pins::PinLookup = std::sync::Arc::new(lookup);
        let config = device_config(self.timeout, None, true);
        self.pinned_agent = Some(crate::pins::agent(config, lookup.clone(), None));
        self.pins = Some(lookup);
        self
    }

    fn device_agent(&self, target: &Target) -> &ureq::Agent {
        if target.https
            && let Some(agent) = &self.pinned_agent
        {
            return agent;
        }
        &self.agent
    }

    /// Time limit of one request; probes use it for their live video check too.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn inspect_certificate(&self, url: &str) -> VmsResult<(String, Option<String>)> {
        let target = Target::parse(url);
        let observation = crate::pins::CertificateObservation::default();
        let agent = crate::pins::agent(
            device_config(self.timeout, None, true),
            std::sync::Arc::new(|_, _| Ok(None)),
            Some(observation.clone()),
        );
        if !target.https {
            return Err(VmsError::Validation(
                "Certificate inspection requires HTTPS".into(),
            ));
        }
        let result = agent.get(url).call();
        if let Some(certificate) = observation.lock().ok().and_then(|mut value| value.take()) {
            return Ok(certificate);
        }
        Err(match result {
            Err(error) => transport_error(error, &target),
            Ok(_) => VmsError::Protocol("No HTTPS certificate was observed".into()),
        })
    }

    pub(crate) fn soap(&self, url: &str, action: &str, body: &str) -> VmsResult<HttpResponse> {
        self.check_active()?;
        let target = Target::parse(url);
        let mut response = self
            .device_agent(&target)
            .post(url)
            .header(
                "Content-Type",
                format!("application/soap+xml; charset=utf-8; action=\"{action}\""),
            )
            .send(body)
            .map_err(|e| transport_error(e, &target))?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_BODY_BYTES)
            .read_to_string()
            .map_err(|e| body_error(e, &target))?;
        Ok(HttpResponse { status, body })
    }

    /// `GET url`, answering a sign-in challenge with `cred` at most once.
    pub fn get(&self, url: &str, cred: Option<&DeviceCredential>) -> VmsResult<HttpResponse> {
        self.request(url, None, cred, None)
    }

    /// `POST url` with an XML body, answering a sign-in challenge with `cred` at most once.
    pub fn post_xml(
        &self,
        url: &str,
        body: &str,
        cred: Option<&DeviceCredential>,
    ) -> VmsResult<HttpResponse> {
        self.request(url, Some(body), cred, None)
    }

    /// `PUT url` with an XML body, answering a sign-in challenge with `cred` at most once.
    /// `expect` is the brand the device should be, as in [`HttpClient::request`].
    pub(crate) fn put_xml(
        &self,
        url: &str,
        body: &str,
        cred: Option<&DeviceCredential>,
        expect: Option<Vendor>,
    ) -> VmsResult<HttpResponse> {
        self.request_as("PUT", url, Some(body), cred, expect)
    }

    /// GET (or POST `body` as XML). `expect` is the brand the device should be: a sign-in
    /// realm of another brand fails with [`DeviceProblem::WrongBrand`] before credentials
    /// are sent.
    pub(crate) fn request(
        &self,
        url: &str,
        body: Option<&str>,
        cred: Option<&DeviceCredential>,
        expect: Option<Vendor>,
    ) -> VmsResult<HttpResponse> {
        let method = if body.is_some() { "POST" } else { "GET" };
        self.request_as(method, url, body, cred, expect)
    }

    fn request_as(
        &self,
        method: &'static str,
        url: &str,
        body: Option<&str>,
        cred: Option<&DeviceCredential>,
        expect: Option<Vendor>,
    ) -> VmsResult<HttpResponse> {
        let target = Target::parse(url);
        let first = self.send(method, url, body, None, &target)?;
        if first.status != 401 {
            return check(first, &target);
        }
        let authorization = sign_in(&first, method, url, cred, expect, &target)?;
        let second = self.send(method, url, body, Some(&authorization), &target)?;
        if second.status == 401 {
            return Err(rejection(&second.body));
        }
        check(second, &target)
    }

    /// `GET url` for an answer the device keeps writing to, such as its alarm stream.
    /// Signs in like [`HttpClient::request`]: first without credentials, then with `cred`
    /// at most once. The answer is read for at most `read_for`, then the reader fails.
    pub(crate) fn open_stream(
        &self,
        url: &str,
        cred: Option<&DeviceCredential>,
        expect: Option<Vendor>,
        read_for: Duration,
    ) -> VmsResult<Box<dyn Read + Send>> {
        let target = Target::parse(url);
        let first = self.send("GET", url, None, None, &target)?;
        if first.status != 401 {
            // Every device with such a stream asks for sign-in first.
            check(first, &target)?;
            return Err(VmsError::device(
                DeviceProblem::ApiUnavailable,
                format!("{} answered without asking for sign-in", target.path),
            ));
        }
        let authorization = sign_in(&first, "GET", url, cred, expect, &target)?;
        let config = device_config(
            self.timeout,
            Some(read_for),
            target.https && self.pins.is_some(),
        );
        let agent = if let Some(pins) = self.pins.as_ref().filter(|_| target.https) {
            crate::pins::agent(config, pins.clone(), None)
        } else {
            config.into()
        };
        let mut resp = agent
            .get(url)
            .header("Authorization", &authorization)
            .call()
            .map_err(|e| transport_error(e, &target))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let mut snippet = Vec::new();
            let _ = resp
                .body_mut()
                .as_reader()
                .take(ERROR_BODY_BYTES)
                .read_to_end(&mut snippet);
            let body = redact_text(&String::from_utf8_lossy(&snippet));
            if status == 401 {
                return Err(rejection(&body));
            }
            check(
                RawResponse {
                    status,
                    body,
                    www_authenticate: Vec::new(),
                },
                &target,
            )?;
        }
        Ok(Box::new(resp.into_body().into_reader()))
    }
}

impl HttpClient {
    /// Starts `method url` with a body that is written bit by bit, such as talk sound:
    /// the request line and `headers` are sent and the connection is handed over for the
    /// body. Signs in like [`HttpClient::request`]: first without credentials, then with
    /// `cred` at most once. A device that turns the request down right away is an error.
    /// Plain HTTP only.
    pub(crate) fn open_upload(
        &self,
        method: &'static str,
        url: &str,
        headers: &[(&str, &str)],
        cred: Option<&DeviceCredential>,
        expect: Option<Vendor>,
    ) -> VmsResult<TcpStream> {
        let target = Target::parse(url);
        if target.https {
            return Err(VmsError::device(
                DeviceProblem::ApiUnavailable,
                "this works over the device's plain HTTP port only",
            ));
        }
        let first = self.send(method, url, Some(""), None, &target)?;
        if first.status != 401 {
            check(first, &target)?;
            return Err(VmsError::device(
                DeviceProblem::ApiUnavailable,
                format!("{} answered without asking for sign-in", target.path),
            ));
        }
        let authorization = sign_in(&first, method, url, cred, expect, &target)?;
        let authority = authority(url);
        let address = authority
            .to_socket_addrs()
            .ok()
            .and_then(|mut found| found.next())
            .ok_or_else(|| name_not_found("the device name couldn't be found"))?;
        let mut stream = TcpStream::connect_timeout(&address, self.timeout)
            .map_err(|e| io_error(&e, &target))?;
        let mut head = format!(
            "{method} {} HTTP/1.1\r\nHost: {authority}\r\nAuthorization: {authorization}\r\n",
            uri_path(url)
        );
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("Connection: keep-alive\r\n\r\n");
        let _ = stream.set_write_timeout(Some(self.timeout));
        stream
            .write_all(head.as_bytes())
            .map_err(|e| io_error(&e, &target))?;
        // A device that takes the body says nothing yet; one that doesn't answers at once.
        let _ = stream.set_read_timeout(Some(UPLOAD_ANSWER_WAIT));
        let mut answer = [0u8; 1024];
        match stream.read(&mut answer) {
            Ok(0) => Err(VmsError::device(
                DeviceProblem::Other,
                format!("the device closed the connection on port {}", target.port),
            )),
            Ok(n) => {
                let text = String::from_utf8_lossy(&answer[..n]);
                let status = text
                    .strip_prefix("HTTP/1.")
                    .and_then(|rest| rest.split_whitespace().nth(1))
                    .and_then(|code| code.parse::<u16>().ok());
                match status {
                    Some(100..=299) => Ok(stream),
                    Some(401) => Err(rejection(&redact_text(&text))),
                    Some(status) => check(
                        RawResponse {
                            status,
                            body: redact_text(&text),
                            www_authenticate: Vec::new(),
                        },
                        &target,
                    )
                    .and(Err(VmsError::device(
                        DeviceProblem::Other,
                        format!("HTTP {status} from {}", target.path),
                    ))),
                    None => Err(VmsError::device(
                        DeviceProblem::ApiUnavailable,
                        format!("the answer on port {} isn't valid HTTP", target.port),
                    )),
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => Ok(stream),
            Err(e) => Err(io_error(&e, &target)),
        }
    }
}

/// `host:port` of `url`, without sign-in.
fn authority(url: &str) -> &str {
    let after = url.find("://").map(|i| i + 3).unwrap_or(0);
    let rest = &url[after..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    rest[..end].rsplit('@').next().unwrap_or(&rest[..end])
}

/// The `Authorization` value answering the 401 `first`, after everything that must be
/// decided before a credential leaves this computer.
fn sign_in(
    first: &RawResponse,
    method: &str,
    url: &str,
    cred: Option<&DeviceCredential>,
    expect: Option<Vendor>,
    target: &Target,
) -> VmsResult<String> {
    {
        if let Some(locked) = lockout(&first.body) {
            return Err(locked);
        }
        let challenges = auth::parse_challenges(first.www_authenticate.iter().map(String::as_str));
        if let Some(expected) = expect
            && let Some(detected) = brand_from_realm(&challenges)
            && detected != expected
        {
            return Err(VmsError::device(
                DeviceProblem::WrongBrand {
                    detected: Some(detected),
                },
                format!(
                    "the sign-in on port {} belongs to a {} device",
                    target.port,
                    detected.label()
                ),
            ));
        }
        let cred = cred.ok_or(VmsError::AuthenticationFailed)?;
        authorization(&challenges, method, uri_path(url), cred, target.https)
    }
}

impl HttpClient {
    fn send(
        &self,
        method: &str,
        url: &str,
        body: Option<&str>,
        authorization: Option<&str>,
        target: &Target,
    ) -> VmsResult<RawResponse> {
        self.check_active()?;
        let agent = self.device_agent(target);
        let result = match body {
            Some(b) => {
                let req = if method == "PUT" {
                    agent.put(url)
                } else {
                    agent.post(url)
                };
                let mut req = req.header("Content-Type", "application/xml");
                if let Some(a) = authorization {
                    req = req.header("Authorization", a);
                }
                req.send(b)
            }
            None => {
                let mut req = agent.get(url);
                if let Some(a) = authorization {
                    req = req.header("Authorization", a);
                }
                req.call()
            }
        };
        let mut resp = result.map_err(|e| transport_error(e, target))?;
        let status = resp.status().as_u16();
        let www_authenticate = resp
            .headers()
            .get_all("www-authenticate")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .map(str::to_string)
            .collect();
        let body = if (200..300).contains(&status) {
            resp.body_mut()
                .with_config()
                .limit(MAX_BODY_BYTES)
                .lossy_utf8(true)
                .read_to_string()
                .map_err(|e| body_error(e, target))?
        } else {
            // Only used to classify the failure, so a broken body changes nothing.
            let mut snippet = Vec::new();
            let _ = resp
                .body_mut()
                .as_reader()
                .take(ERROR_BODY_BYTES)
                .read_to_end(&mut snippet);
            redact_text(&String::from_utf8_lossy(&snippet))
        };
        Ok(RawResponse {
            status,
            body,
            www_authenticate,
        })
    }
}

fn device_config(
    timeout: Duration,
    stream_for: Option<Duration>,
    pinned: bool,
) -> ureq::config::Config {
    let mut builder = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0);
    if pinned {
        builder = builder.proxy(None).max_idle_connections(0);
    }
    match stream_for {
        Some(read_for) => builder
            .timeout_connect(Some(timeout))
            .timeout_recv_response(Some(timeout))
            .timeout_recv_body(Some(read_for)),
        None => builder.timeout_global(Some(timeout)),
    }
    .build()
}

struct RawResponse {
    status: u16,
    body: String,
    www_authenticate: Vec<String>,
}

/// What error details may say about a request: scheme, port and path, never the host or
/// the query.
struct Target {
    https: bool,
    port: u16,
    path: String,
}

impl Target {
    fn parse(url: &str) -> Self {
        let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
        let https = scheme.eq_ignore_ascii_case("https");
        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        let host_port = authority.rsplit('@').next().unwrap_or(authority);
        let port = match host_port.rfind(']') {
            Some(i) => host_port[i + 1..].strip_prefix(':'),
            None => host_port.rsplit_once(':').map(|(_, p)| p),
        }
        .and_then(|p| p.parse().ok())
        .unwrap_or(if https { 443 } else { 80 });
        let path = rest[authority_end..]
            .split(['?', '#'])
            .next()
            .filter(|p| !p.is_empty())
            .unwrap_or("/");
        Self {
            https,
            port,
            path: redact_text(path),
        }
    }
}

/// The `Authorization` value for the device's challenges: the first usable Digest, else
/// Basic over HTTPS only.
fn authorization(
    challenges: &[Challenge],
    method: &str,
    uri: &str,
    cred: &DeviceCredential,
    https: bool,
) -> VmsResult<String> {
    if let Some(digest) = challenges.iter().find(|c| auth::http_digest_usable(c)) {
        return auth::http_digest(digest, method, uri, cred, &auth::new_cnonce());
    }
    if let Some(digest) = challenges.iter().find(|c| c.is_digest()) {
        let algorithm = digest.algorithm();
        if !matches!(algorithm.as_str(), "MD5" | "MD5-SESS") {
            return Err(VmsError::device(
                DeviceProblem::UnsupportedAuth,
                format!(
                    "the device asks for {} digest sign-in, which this app doesn't support",
                    auth::token_for_detail(&algorithm)
                ),
            ));
        }
        if digest.param("nonce").is_none() {
            return Err(VmsError::device(
                DeviceProblem::Other,
                "the device sent an incomplete sign-in challenge",
            ));
        }
        return Err(VmsError::device(
            DeviceProblem::UnsupportedAuth,
            "the device asks for digest sign-in with integrity protection (auth-int), which this app doesn't support",
        ));
    }
    if challenges.iter().any(Challenge::is_basic) {
        if https {
            return auth::basic(cred);
        }
        return Err(VmsError::device(
            DeviceProblem::UnsupportedAuth,
            "the device only offers Basic sign-in, which would send the password readable over HTTP",
        ));
    }
    Err(VmsError::device(
        DeviceProblem::UnsupportedAuth,
        "the device asks for a sign-in method this app doesn't support",
    ))
}

/// The brand a sign-in realm gives away, if any.
fn brand_from_realm(challenges: &[Challenge]) -> Option<Vendor> {
    let realm = challenges.iter().find_map(|c| c.param("realm"))?;
    BRAND_REALMS
        .iter()
        .find(|(prefix, _)| realm.starts_with(prefix))
        .map(|(_, vendor)| *vendor)
}

/// A Hikvision answer saying this computer is locked out (`lockStatus` = lock), with the
/// seconds until it unlocks when the device tells.
fn lockout(body: &str) -> Option<VmsError> {
    let status = xml::text(body, "lockStatus")?;
    if !status.eq_ignore_ascii_case("lock") {
        return None;
    }
    let unlock_in_s = xml::text(body, "unlockTime")
        .and_then(|t| t.parse::<u32>().ok())
        .filter(|s| *s > 0);
    Some(VmsError::device(
        DeviceProblem::Locked { unlock_in_s },
        "the device is blocking this computer after too many wrong passwords",
    ))
}

/// Why the device rejected the credentials: locked out, tries left (Hikvision
/// `retryLoginTime`), or simply rejected.
fn rejection(body: &str) -> VmsError {
    if let Some(locked) = lockout(body) {
        return locked;
    }
    match xml::text(body, "retryLoginTime")
        .and_then(|t| t.parse::<u32>().ok())
        .filter(|n| *n > 0)
    {
        Some(n) => VmsError::device(
            DeviceProblem::CredentialsRejected {
                tries_left: Some(n),
            },
            format!("the device rejected the username or password; {n} tries left"),
        ),
        None => VmsError::AuthenticationFailed,
    }
}

/// Classifies an answer other than 401 (sign-in is handled by the caller).
fn check(r: RawResponse, target: &Target) -> VmsResult<HttpResponse> {
    let path = &target.path;
    match r.status {
        200..=299 => Ok(HttpResponse {
            status: r.status,
            body: r.body,
        }),
        300..=399 => Err(VmsError::device(
            DeviceProblem::HttpsRequired,
            format!("the device redirected {path} (HTTP {})", r.status),
        )),
        400 if path == "/ISAPI/ContentMgmt/search" => {
            let sub = xml::text(&r.body, "subStatusCode")
                .map(|s| auth::token_for_detail(&s))
                .filter(|s| !s.is_empty());
            let mut detail = format!("HTTP 400 from {path}");
            if let Some(code) = sub {
                detail.push_str(&format!(" ({code})"));
            }
            Err(VmsError::device(DeviceProblem::Other, detail))
        }
        403 => {
            // Hikvision says why in `subStatusCode`.
            let sub = xml::text(&r.body, "subStatusCode").map(|s| auth::token_for_detail(&s));
            match sub.as_deref() {
                Some(s @ ("notSupport" | "invalidOperation")) => Err(VmsError::device(
                    DeviceProblem::ApiUnavailable,
                    format!("{path} isn't supported by the device ({s})"),
                )),
                Some(s) if !s.is_empty() => Err(VmsError::device(
                    DeviceProblem::AccessDenied,
                    format!("the account may not use {path} ({s})"),
                )),
                _ => Err(VmsError::device(
                    DeviceProblem::AccessDenied,
                    format!("the account may not use {path} (HTTP 403)"),
                )),
            }
        }
        404 | 501 => Err(VmsError::device(
            DeviceProblem::ApiUnavailable,
            format!("{path} isn't available (HTTP {})", r.status),
        )),
        s => Err(VmsError::device(
            DeviceProblem::Other,
            format!("HTTP {s} from {path}"),
        )),
    }
}

fn transport_error(e: ureq::Error, target: &Target) -> VmsError {
    let port = target.port;
    match e {
        ureq::Error::Other(ref error) if error.is::<VmsError>() => error
            .downcast_ref::<VmsError>()
            .cloned()
            .unwrap_or_else(|| tls_error("device pin lookup failed", port)),
        ureq::Error::Timeout(ureq::Timeout::Resolve) => {
            name_not_found("looking up the device name timed out")
        }
        ureq::Error::Timeout(_) => VmsError::device(
            DeviceProblem::Unreachable,
            format!("no answer on port {port} in time"),
        ),
        ureq::Error::HostNotFound => name_not_found("the device name couldn't be found"),
        ureq::Error::Io(io) => io_error(&io, target),
        ureq::Error::ConnectionFailed => VmsError::device(
            DeviceProblem::Unreachable,
            format!("couldn't connect on port {port}"),
        ),
        ureq::Error::Protocol(_) | ureq::Error::LargeResponseHeader(..) => VmsError::device(
            DeviceProblem::ApiUnavailable,
            format!("the answer on port {port} isn't valid HTTP"),
        ),
        other if target.https => tls_error(&other.to_string(), port),
        other => VmsError::device(DeviceProblem::Other, short_detail(&other.to_string())),
    }
}

fn io_error(io: &std::io::Error, target: &Target) -> VmsError {
    let port = target.port;
    match io.kind() {
        ErrorKind::TimedOut | ErrorKind::WouldBlock => VmsError::device(
            DeviceProblem::Unreachable,
            format!("no answer on port {port} in time"),
        ),
        ErrorKind::ConnectionRefused => VmsError::device(
            DeviceProblem::Refused,
            format!("connection refused on port {port}"),
        ),
        ErrorKind::HostUnreachable
        | ErrorKind::NetworkUnreachable
        | ErrorKind::NetworkDown
        | ErrorKind::AddrNotAvailable => VmsError::device(
            DeviceProblem::Unreachable,
            format!("no route to the device on port {port}"),
        ),
        _ if is_name_lookup_failure(io) => name_not_found("the device name couldn't be found"),
        _ if target.https => tls_error(&io.to_string(), port),
        ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::UnexpectedEof
        | ErrorKind::BrokenPipe => VmsError::device(
            DeviceProblem::Other,
            format!("the device closed the connection on port {port}"),
        ),
        _ => VmsError::device(DeviceProblem::Other, short_detail(&io.to_string())),
    }
}

/// Name resolution failures surface as plain I/O errors: std words them "failed to lookup
/// address information" on Unix; Windows reports the WSAHOST_NOT_FOUND family of codes.
fn is_name_lookup_failure(io: &std::io::Error) -> bool {
    lookup_failure(io, cfg!(windows))
}

/// [`is_name_lookup_failure`] as it reads `io` on Windows when `windows`, else on Unix.
fn lookup_failure(io: &std::io::Error, windows: bool) -> bool {
    (windows && matches!(io.raw_os_error(), Some(11001..=11004)))
        || io
            .to_string()
            .contains("failed to lookup address information")
}

fn body_error(e: ureq::Error, target: &Target) -> VmsError {
    let path = &target.path;
    match e {
        ureq::Error::Timeout(_) => VmsError::device(
            DeviceProblem::Unreachable,
            format!("the device stopped answering while sending {path}"),
        ),
        ureq::Error::Io(io) if matches!(io.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
            VmsError::device(
                DeviceProblem::Unreachable,
                format!("the device stopped answering while sending {path}"),
            )
        }
        ureq::Error::BodyExceedsLimit(_) => VmsError::device(
            DeviceProblem::Other,
            format!("the answer to {path} is larger than 4 MiB"),
        ),
        _ => VmsError::device(
            DeviceProblem::Other,
            format!("the connection broke while reading {path}"),
        ),
    }
}

fn name_not_found(detail: &str) -> VmsError {
    VmsError::device(DeviceProblem::NameNotFound, detail)
}

fn tls_error(text: &str, port: u16) -> VmsError {
    VmsError::device(
        DeviceProblem::Tls,
        format!("HTTPS failed on port {port}: {}", short_detail(text)),
    )
}

/// Redacted error text, at most 200 characters.
fn short_detail(text: &str) -> String {
    redact_text(text).chars().take(200).collect()
}

/// Path and query of `url`, as sent in the request line and signed by Digest.
fn uri_path(url: &str) -> &str {
    let after = url.find("://").map(|i| i + 3).unwrap_or(0);
    url[after..]
        .find('/')
        .map(|i| &url[after + i..])
        .unwrap_or("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{FakeDevice, Reply, digest_matches};
    use std::net::TcpListener;

    const PASSWORD: &str = "Passw0rd!";
    const DIGEST: &str =
        r#"Digest realm="DS-2CD2143G0-I", nonce="4e6f6e63653031", qop="auth", algorithm=MD5"#;
    const LOCKED: &str = "<userCheck><statusValue>401</statusValue><statusString>Unauthorized</statusString>\
        <lockStatus>lock</lockStatus><unlockTime>1785</unlockTime><retryLoginTime>0</retryLoginTime></userCheck>";
    const TRIES_LEFT: &str = "<userCheck><statusValue>401</statusValue><lockStatus>unlock</lockStatus>\
        <unlockTime>0</unlockTime><retryLoginTime>4</retryLoginTime></userCheck>";

    fn cred() -> DeviceCredential {
        DeviceCredential::new("admin", PASSWORD)
    }

    fn client() -> HttpClient {
        HttpClient::new(Duration::from_secs(5))
    }

    /// A 401 carrying each of `challenges` as its own header.
    fn challenge(challenges: &[&str]) -> Reply {
        challenges
            .iter()
            .fold(Reply::status(401), |r, c| r.header("WWW-Authenticate", c))
    }

    /// A device that wants Digest and serves `body` to the right password.
    fn digest_device(challenges: &'static [&'static str], body: &'static str) -> FakeDevice {
        FakeDevice::http(move |req| {
            if digest_matches(req, PASSWORD) {
                Reply::ok(body)
            } else {
                challenge(challenges)
            }
        })
    }

    #[test]
    fn uri_path_and_target() {
        assert_eq!(
            uri_path("http://h:80/ISAPI/System/deviceInfo?x=1"),
            "/ISAPI/System/deviceInfo?x=1"
        );
        assert_eq!(uri_path("http://h:80"), "/");
        let t = Target::parse("https://[fe80::1]:8443/cgi-bin/x.cgi?password=secret");
        assert!(t.https);
        assert_eq!(t.port, 8443);
        assert_eq!(t.path, "/cgi-bin/x.cgi");
        assert_eq!(Target::parse("http://10.0.0.5/a").port, 80);
        assert_eq!(Target::parse("https://cam.local").port, 443);
    }

    #[test]
    fn cancelled_probe_never_answers_a_late_http_challenge() {
        let stop = Arc::new(AtomicBool::new(false));
        let signal = stop.clone();
        let dev = FakeDevice::http(move |_| {
            signal.store(true, Ordering::Release);
            challenge(&[DIGEST])
        });
        let http = client();
        let result = http.for_probe(stop).get(&dev.base(), Some(&cred()));
        assert_eq!(dev.requests(), 1);
        assert_eq!(dev.credentialed(), 0);
        assert!(matches!(result, Err(VmsError::Cancelled)));

        let retry = digest_device(&[DIGEST], "<DeviceInfo/>");
        assert!(http.get(&retry.base(), Some(&cred())).is_ok());
        assert_eq!(retry.credentialed(), 1);
    }

    #[test]
    fn answers_digest_once() {
        let dev = digest_device(&[DIGEST], "<DeviceInfo/>");
        let r = client()
            .get(
                &format!("{}/ISAPI/System/deviceInfo?format=xml", dev.base()),
                Some(&cred()),
            )
            .unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body, "<DeviceInfo/>");
        assert_eq!(dev.requests(), 2);
        assert_eq!(dev.credentialed(), 1);
        let sent = dev.seen()[1].authorization.clone().unwrap();
        assert!(sent.contains("qop=auth, nc=00000001"), "{sent}");
        assert!(!sent.contains(PASSWORD));
    }

    #[test]
    fn a_stream_signs_in_once_and_reads_what_the_device_wrote() {
        let dev = digest_device(&[DIGEST], "Code=VideoMotion;action=Start;index=0\r\n");
        let url = format!("{}{}", dev.base(), crate::alarms::DAHUA_PATH);
        let mut reader = client()
            .open_stream(&url, Some(&cred()), None, Duration::from_secs(5))
            .unwrap();
        let mut body = String::new();
        reader.read_to_string(&mut body).unwrap();
        assert!(body.starts_with("Code=VideoMotion"), "{body}");
        assert_eq!(dev.requests(), 2);
        assert_eq!(dev.credentialed(), 1);
        // The device gets the path as written, so the digest covers what it sees.
        assert!(dev.seen()[1].target.contains("codes=%5BVideoMotion"));
    }

    #[test]
    fn a_stream_sends_a_refused_password_once() {
        let dev = FakeDevice::http(|_| challenge(&[DIGEST]));
        let result = client().open_stream(
            &format!("{}/ISAPI/Event/notification/alertStream", dev.base()),
            Some(&cred()),
            None,
            Duration::from_secs(5),
        );
        assert!(matches!(result, Err(VmsError::AuthenticationFailed)));
        assert_eq!(dev.credentialed(), 1);
    }

    #[test]
    fn an_upload_signs_in_once_and_hands_the_connection_over() {
        let dev = digest_device(&[DIGEST], "");
        let headers = [
            ("Content-Type", "application/octet-stream"),
            ("Content-Length", "0"),
        ];
        let url = format!(
            "{}/ISAPI/System/TwoWayAudio/channels/1/audioData",
            dev.base()
        );
        let mut line = client()
            .open_upload("PUT", &url, &headers, Some(&cred()), None)
            .unwrap();
        line.write_all(&[0xD5; 160]).unwrap();
        let seen = dev.seen();
        assert_eq!(seen[1].method, "PUT");
        assert_eq!(
            seen[1].header("content-type"),
            Some("application/octet-stream")
        );
        assert_eq!(dev.credentialed(), 1);
        assert!(!seen[1].authorization.clone().unwrap().contains(PASSWORD));
    }

    #[test]
    fn an_upload_sends_a_refused_password_once_and_never_over_https() {
        let dev = FakeDevice::http(|_| challenge(&[DIGEST]));
        let url = format!("{}/cgi-bin/audio.cgi?action=postAudio", dev.base());
        let result = client().open_upload(
            "POST",
            &url,
            &[("Content-Length", "0")],
            Some(&cred()),
            None,
        );
        assert!(
            matches!(result, Err(VmsError::AuthenticationFailed)),
            "{result:?}"
        );
        assert_eq!(dev.credentialed(), 1);
        let secure =
            client().open_upload("POST", "https://127.0.0.1:1/x", &[], Some(&cred()), None);
        assert!(secure.is_err());
        assert_eq!(
            authority("http://user@[fe80::1]:8080/a?b"),
            "[fe80::1]:8080"
        );
    }

    #[test]
    fn post_signs_the_post() {
        let dev = digest_device(&[DIGEST], "<CMSearchResult/>");
        client()
            .post_xml(
                &format!("{}/ISAPI/ContentMgmt/search", dev.base()),
                "<x/>",
                Some(&cred()),
            )
            .unwrap();
        let seen = dev.seen();
        assert_eq!(seen[1].method, "POST");
        assert_eq!(seen[1].header("content-type"), Some("application/xml"));
        assert_eq!(dev.credentialed(), 1);
    }

    #[test]
    fn picks_digest_after_a_basic_challenge() {
        let dev = digest_device(&[r#"Basic realm="cam""#, DIGEST], "ok");
        client()
            .get(&format!("{}/a", dev.base()), Some(&cred()))
            .unwrap();
        let sent = dev.seen();
        assert!(
            sent[1]
                .authorization
                .as_deref()
                .unwrap()
                .starts_with("Digest ")
        );
        // One header holding both challenges works the same.
        let dev = digest_device(
            &[r#"Basic realm="cam", Digest realm="cam", nonce="abc""#],
            "ok",
        );
        client()
            .get(&format!("{}/a", dev.base()), Some(&cred()))
            .unwrap();
        assert_eq!(dev.credentialed(), 1);
        // MD5 offered after SHA-256: MD5 is used.
        let dev = digest_device(
            &[
                r#"Digest realm="cam", nonce="n1", algorithm=SHA-256, qop="auth""#,
                r#"Digest realm="cam", nonce="n2", algorithm=MD5, qop="auth""#,
            ],
            "ok",
        );
        client()
            .get(&format!("{}/a", dev.base()), Some(&cred()))
            .unwrap();
        assert!(
            dev.seen()[1]
                .authorization
                .as_deref()
                .unwrap()
                .contains("nonce=\"n2\"")
        );
    }

    #[test]
    fn unsupported_sign_in_sends_no_credentials() {
        for challenges in [
            &[r#"Digest realm="cam", nonce="n", algorithm=SHA-256, qop="auth""#][..],
            &[r#"Digest realm="cam", nonce="n", qop="auth-int""#][..],
            &[r#"Basic realm="cam""#][..],
            &["Negotiate"][..],
            &[][..],
        ] {
            let dev = digest_device(challenges, "ok");
            let err = client()
                .get(&format!("{}/a", dev.base()), Some(&cred()))
                .unwrap_err();
            assert_eq!(
                err.device_problem(),
                DeviceProblem::UnsupportedAuth,
                "{challenges:?}"
            );
            assert_eq!(dev.credentialed(), 0, "{challenges:?}");
        }
        let dev = digest_device(&[r#"Digest realm="cam""#], "ok");
        let err = client()
            .get(&format!("{}/a", dev.base()), Some(&cred()))
            .unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::Other);
        assert_eq!(dev.credentialed(), 0);
    }

    #[test]
    fn no_credential_is_a_rejection_without_a_second_request() {
        let dev = digest_device(&[DIGEST], "ok");
        let err = client()
            .get(&format!("{}/a", dev.base()), None)
            .unwrap_err();
        assert_eq!(err, VmsError::AuthenticationFailed);
        assert_eq!(dev.requests(), 1);
    }

    #[test]
    fn dahua_realm_is_wrong_brand_for_hikvision() {
        let dev = digest_device(
            &[r#"Digest realm="Login to 6J0A1B2PAZ1234", nonce="1", qop="auth""#],
            "ok",
        );
        let url = format!("{}/ISAPI/System/deviceInfo", dev.base());
        let err = client()
            .request(&url, None, Some(&cred()), Some(Vendor::Hikvision))
            .unwrap_err();
        assert_eq!(
            err.device_problem(),
            DeviceProblem::WrongBrand {
                detected: Some(Vendor::Dahua)
            }
        );
        assert_eq!(dev.credentialed(), 0);
        // The same realm is fine when Dahua is expected.
        client()
            .request(&url, None, Some(&cred()), Some(Vendor::Dahua))
            .unwrap();
        assert_eq!(dev.credentialed(), 1);
    }

    #[test]
    fn lockout_is_reported_before_credentials() {
        let dev = FakeDevice::http(|_| challenge(&[DIGEST]).body(LOCKED));
        let err = client()
            .get(
                &format!("{}/ISAPI/System/deviceInfo", dev.base()),
                Some(&cred()),
            )
            .unwrap_err();
        assert_eq!(
            err.device_problem(),
            DeviceProblem::Locked {
                unlock_in_s: Some(1785)
            }
        );
        assert_eq!(dev.credentialed(), 0);
    }

    #[test]
    fn rejection_reports_tries_left_or_lock_and_is_not_retried() {
        for (body, expected) in [
            (
                TRIES_LEFT,
                DeviceProblem::CredentialsRejected {
                    tries_left: Some(4),
                },
            ),
            (
                LOCKED,
                DeviceProblem::Locked {
                    unlock_in_s: Some(1785),
                },
            ),
            ("", DeviceProblem::CredentialsRejected { tries_left: None }),
        ] {
            let dev = FakeDevice::http(move |req| {
                let reply = challenge(&[DIGEST]);
                if req.authorization.is_some() {
                    reply.body(body)
                } else {
                    reply
                }
            });
            let err = client()
                .get(
                    &format!("{}/ISAPI/System/deviceInfo", dev.base()),
                    Some(&cred()),
                )
                .unwrap_err();
            assert_eq!(err.device_problem(), expected);
            assert_eq!(dev.credentialed(), 1);
            assert_eq!(dev.requests(), 2);
            assert!(!err.to_string().contains(PASSWORD));
        }
        assert_eq!(rejection(""), VmsError::AuthenticationFailed);
    }

    #[test]
    fn status_codes_are_classified() {
        let low_privilege = "<ResponseStatus><statusCode>4</statusCode><subStatusCode>lowPrivilege</subStatusCode></ResponseStatus>";
        let not_supported = "<ResponseStatus><statusCode>4</statusCode><subStatusCode>notSupport</subStatusCode></ResponseStatus>";
        let invalid =
            "<ResponseStatus><subStatusCode>invalidOperation</subStatusCode></ResponseStatus>";
        for (status, body, expected) in [
            (403, low_privilege, DeviceProblem::AccessDenied),
            (403, "", DeviceProblem::AccessDenied),
            (403, not_supported, DeviceProblem::ApiUnavailable),
            (403, invalid, DeviceProblem::ApiUnavailable),
            (404, "", DeviceProblem::ApiUnavailable),
            (501, "", DeviceProblem::ApiUnavailable),
            (302, "", DeviceProblem::HttpsRequired),
            (500, "", DeviceProblem::Other),
        ] {
            let dev = FakeDevice::http(move |_| {
                Reply::status(status)
                    .body(body)
                    .header("Location", "https://x/")
            });
            let err = client()
                .get(
                    &format!("{}/ISAPI/x?password=hunter2", dev.base()),
                    Some(&cred()),
                )
                .unwrap_err();
            assert_eq!(err.device_problem(), expected, "{status} {body}");
            assert_eq!(dev.credentialed(), 0);
            let detail = err.to_string();
            assert!(detail.contains("/ISAPI/x"), "{detail}");
            assert!(
                !detail.contains("hunter2") && !detail.contains("127.0.0.1"),
                "{detail}"
            );
        }
    }

    #[test]
    fn isapi_search_bad_request_keeps_the_error_code() {
        let dev = FakeDevice::http(|_| {
            Reply::status(400).body(
                "<ResponseStatus><subStatusCode>badXmlContent</subStatusCode>\
                 <statusString>device-specific text</statusString></ResponseStatus>",
            )
        });
        let err = client()
            .post_xml(
                &format!("{}/ISAPI/ContentMgmt/search", dev.base()),
                "<CMSearchDescription/>",
                None,
            )
            .unwrap_err();
        let detail = err.to_string();
        assert!(detail.contains("HTTP 400 from /ISAPI/ContentMgmt/search (badXmlContent)"));
        assert!(!detail.contains("device-specific text"));
    }

    #[test]
    fn status_after_credentials_is_classified_too() {
        let dev = FakeDevice::http(|req| {
            if digest_matches(req, PASSWORD) {
                Reply::status(403)
            } else {
                challenge(&[DIGEST])
            }
        });
        let err = client()
            .get(
                &format!("{}/ISAPI/Security/users", dev.base()),
                Some(&cred()),
            )
            .unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::AccessDenied);
        assert_eq!(dev.credentialed(), 1);
    }

    #[test]
    fn refused_and_silent_ports() {
        let port = crate::test_support::closed_port();
        let err = client()
            .get(&format!("http://127.0.0.1:{port}/a"), None)
            .unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::Refused);
        assert!(err.to_string().contains(&port.to_string()));

        // Accepts the connection but never answers.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let err = HttpClient::new(Duration::from_millis(300))
            .get(&format!("http://127.0.0.1:{port}/a"), None)
            .unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::Unreachable);
        drop(silent);
    }

    #[test]
    fn non_http_answer_is_api_unavailable() {
        let dev = FakeDevice::http(|_| Reply::Raw(b"RTSP/1.0 200 OK\r\nCSeq: 1\r\n\r\n".to_vec()));
        let err = client()
            .get(&format!("{}/a", dev.base()), None)
            .unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::ApiUnavailable, "{err}");
    }

    #[test]
    fn transport_errors_are_classified() {
        let t = Target::parse("http://cam.invalid:80/a");
        let unix = std::io::Error::other(
            "failed to lookup address information: nodename nor servname provided, or not known",
        );
        assert_eq!(
            io_error(&unix, &t).device_problem(),
            DeviceProblem::NameNotFound
        );
        assert_eq!(
            transport_error(ureq::Error::HostNotFound, &t).device_problem(),
            DeviceProblem::NameNotFound
        );
        #[cfg(windows)]
        assert_eq!(
            io_error(&std::io::Error::from_raw_os_error(11001), &t).device_problem(),
            DeviceProblem::NameNotFound
        );
        // Windows' codes count on Windows only; std's Unix wording counts everywhere.
        for code in 11001..=11004 {
            let windows = std::io::Error::from_raw_os_error(code);
            assert!(lookup_failure(&windows, true), "{code}");
            assert!(!lookup_failure(&windows, false), "{code}");
        }
        assert!(!lookup_failure(
            &std::io::Error::from_raw_os_error(11005),
            true
        ));
        assert!(lookup_failure(&unix, true) && lookup_failure(&unix, false));
        let https = Target::parse("https://cam:443/a");
        let tls = std::io::Error::new(
            ErrorKind::InvalidData,
            "invalid peer certificate: UnknownIssuer",
        );
        let err = io_error(&tls, &https);
        assert_eq!(err.device_problem(), DeviceProblem::Tls);
        assert!(err.to_string().contains("UnknownIssuer"));
        let reset = std::io::Error::from(ErrorKind::ConnectionReset);
        assert_eq!(io_error(&reset, &t).device_problem(), DeviceProblem::Other);
        assert_eq!(
            io_error(&std::io::Error::from(ErrorKind::HostUnreachable), &t).device_problem(),
            DeviceProblem::Unreachable
        );
        assert_eq!(
            transport_error(ureq::Error::Timeout(ureq::Timeout::Connect), &t).device_problem(),
            DeviceProblem::Unreachable
        );
    }

    #[test]
    fn basic_only_over_https_is_answered() {
        let challenges = auth::parse_challenges([r#"Basic realm="cam""#]);
        let h = authorization(&challenges, "GET", "/a", &cred(), true).unwrap();
        assert!(h.starts_with("Basic "));
        assert!(authorization(&challenges, "GET", "/a", &cred(), false).is_err());
    }
}
