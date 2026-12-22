//! Live video (RTSP) check: OPTIONS, then DESCRIBE of one or more paths over one TCP
//! connection, signing in exactly like GStreamer's rtspsrc 1.28 so that a passing check
//! means live view will authenticate.
//!
//! One deadline covers name lookup, connecting, writing and reading. Credentials go out at
//! most once per path, and never again once the device rejected them before accepting them
//! for any path; after that, a path refused to them counts as not found. Answers are
//! bounded: headers up to 16 KiB and 64 lines, the stream description up to 64 KiB.

use crate::auth::{self, Challenge};
use crate::host_for_url;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use vms_domain::{DeviceProblem, VmsError, VmsResult, validate_rtsp_path};
use vms_security::{DeviceCredential, redact_text};

const MAX_HEAD_BYTES: usize = 16 * 1024;
const MAX_HEAD_LINES: usize = 64;
const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_CODECS: usize = 8;
const MAX_CODEC_CHARS: usize = 32;
/// The longest a check may take, whatever timeout it is given.
const MAX_CHECK_TIME: Duration = Duration::from_secs(600);
/// Shortest wait worth starting; less counts as an expired deadline.
const MIN_WAIT: Duration = Duration::from_millis(1);
/// How long to watch for the device closing the connection after a challenge, so the
/// credentialed request isn't sent into a closing socket.
const CLOSE_WATCH: Duration = Duration::from_millis(50);
const USER_AGENT: &str = concat!("Unified VMS/", env!("CARGO_PKG_VERSION"));

/// What a successful DESCRIBE showed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RtspCheck {
    /// The device asked for credentials and accepted them.
    pub credentials_accepted: bool,
    pub has_video: bool,
    /// Encoding names from the stream description, for example `H264` or `PCMA`.
    pub codecs: Vec<String>,
}

/// One RTSP connection to a device, reused for every path checked through it.
pub(crate) struct RtspSession<'a> {
    cancelled: Option<&'a AtomicBool>,
    host: &'a str,
    port: u16,
    credential: Option<&'a DeviceCredential>,
    deadline: Instant,
    addrs: Option<Vec<SocketAddr>>,
    conn: Option<BufReader<TcpStream>>,
    cseq: u32,
    options_sent: bool,
    connected: bool,
    accepted: bool,
    rejected: bool,
}

/// Why a request got no usable answer.
pub(super) enum Failure {
    /// The device closed the connection before answering.
    Closed,
    /// The deadline passed.
    Timeout,
    Error(VmsError),
}

impl<'a> RtspSession<'a> {
    /// A session whose every step together ends after `timeout`.
    pub(crate) fn new(
        host: &'a str,
        port: u16,
        credential: Option<&'a DeviceCredential>,
        timeout: Duration,
    ) -> Self {
        Self {
            cancelled: None,
            host,
            port,
            credential,
            deadline: Instant::now() + timeout.min(MAX_CHECK_TIME),
            addrs: None,
            conn: None,
            cseq: 0,
            options_sent: false,
            connected: false,
            accepted: false,
            rejected: false,
        }
    }

    pub(crate) fn with_cancellation(mut self, cancelled: Option<&'a AtomicBool>) -> Self {
        self.cancelled = cancelled;
        self
    }

    /// Whether the device accepted the credentials for any path of this session.
    pub(crate) fn credentials_accepted(&self) -> bool {
        self.accepted
    }

    /// Whether a TCP connection to the video port ever succeeded.
    pub(crate) fn connected(&self) -> bool {
        self.connected
    }

    /// DESCRIBE `path` (with query): `Ok` when the device describes a stream.
    ///
    /// Failures: `StreamNotFound` (400, 404, 451, 454, and a sign-in refused for this path
    /// after the device accepted the same credentials for another one), `AccessDenied`
    /// (403), `DeviceBusy` (453, 503), `UnsupportedAuth` (a sign-in live view can't answer;
    /// nothing sent), [`VmsError::AuthenticationFailed`] (credentials rejected before any
    /// path accepted them, also for every later path), `RtspUnavailable` (connection
    /// refused), `RtspTimeout` (no answer in time), `NameNotFound`, `ApiUnavailable` (the
    /// port doesn't speak RTSP), `Other`.
    pub(crate) fn describe(&mut self, path: &str) -> VmsResult<RtspCheck> {
        check_request_parts(self.host, path)?;
        if self.rejected {
            return Err(VmsError::AuthenticationFailed);
        }
        let uri = format!("rtsp://{}:{}{path}", host_for_url(self.host), self.port);
        if !self.options_sent {
            // Proves the port speaks RTSP without spending a sign-in attempt. The status
            // doesn't matter: some devices want credentials even for OPTIONS.
            self.exchange("OPTIONS", &uri, None)?;
            self.options_sent = true;
        }
        let first = self.exchange("DESCRIBE", &uri, None)?;
        if !wants_sign_in(&first) {
            return outcome(&first, path, false);
        }
        let Some(cred) = self.credential else {
            return Err(VmsError::AuthenticationFailed);
        };
        let authorization = auth::rtsp_digest(&first.challenges(), "DESCRIBE", &uri, cred)?;
        if self.peer_closed() {
            self.conn = None;
        }
        let second = self.exchange("DESCRIBE", &uri, Some(&authorization))?;
        if wants_sign_in(&second) {
            // Like rtspsrc, the last Digest challenge decides whether the nonce went stale.
            let stale = second
                .challenges()
                .iter()
                .rev()
                .find(|c| c.is_digest())
                .is_some_and(Challenge::is_stale);
            if !self.accepted {
                // Never send these credentials again in this check.
                self.rejected = true;
            }
            return Err(if stale {
                VmsError::device(
                    DeviceProblem::Other,
                    "the device said the sign-in nonce expired",
                )
            } else if self.accepted {
                // The device took these credentials for another path, so this one isn't
                // there for them. Later paths are still asked, each once.
                VmsError::device(
                    DeviceProblem::StreamNotFound,
                    format!(
                        "no stream at {} for this account (RTSP {})",
                        redact_text(path),
                        second.status
                    ),
                )
            } else {
                VmsError::AuthenticationFailed
            });
        }
        self.accepted = true;
        outcome(&second, path, true)
    }

    /// Send one request and read its answer. A request without credentials is resent once
    /// on a new connection when the device closed an idle one; a credentialed request is
    /// never sent twice.
    fn exchange(
        &mut self,
        method: &str,
        uri: &str,
        authorization: Option<&str>,
    ) -> VmsResult<Reply> {
        let reused = self.conn.is_some();
        let result = match self.round_trip(method, uri, authorization) {
            Err(Failure::Closed) if reused && authorization.is_none() => {
                self.conn = None;
                self.round_trip(method, uri, None)
            }
            other => other,
        };
        let reply = result.map_err(|failure| {
            self.conn = None;
            match failure {
                Failure::Closed => VmsError::device(
                    DeviceProblem::Other,
                    format!(
                        "the device closed the connection on video port {}",
                        self.port
                    ),
                ),
                Failure::Timeout => VmsError::device(
                    DeviceProblem::RtspTimeout,
                    format!("no answer on video port {} in time", self.port),
                ),
                Failure::Error(e) => e,
            }
        })?;
        if reply.closes() {
            self.conn = None;
        }
        Ok(reply)
    }

    fn round_trip(
        &mut self,
        method: &str,
        uri: &str,
        authorization: Option<&str>,
    ) -> Result<Reply, Failure> {
        let stop = self.cancelled;
        let check_active = || match stop {
            Some(flag) if flag.load(Ordering::Acquire) => Err(Failure::Error(VmsError::Cancelled)),
            _ => Ok(()),
        };
        check_active()?;
        self.cseq = self.cseq.wrapping_add(1);
        let cseq = self.cseq;
        let deadline = self.deadline;
        let request = request_text(method, uri, cseq, authorization);
        let conn = self.connection()?;
        check_active()?;
        write_all(conn.get_mut(), request.as_bytes(), deadline)?;
        read_reply(conn, cseq, deadline)
    }

    fn connection(&mut self) -> Result<&mut BufReader<TcpStream>, Failure> {
        if self.conn.is_none() {
            let stream = self.connect()?;
            self.connected = true;
            return Ok(self.conn.insert(BufReader::new(stream)));
        }
        self.conn.as_mut().ok_or(Failure::Closed)
    }

    /// Try every address of the host, sharing the time left evenly between them.
    pub(super) fn connect(&mut self) -> Result<TcpStream, Failure> {
        let addrs = self.resolve()?;
        let mut refused = false;
        for (i, addr) in addrs.iter().enumerate() {
            let left = remaining(self.deadline).ok_or(Failure::Timeout)?;
            let tries_left = u32::try_from(addrs.len() - i).unwrap_or(u32::MAX);
            match TcpStream::connect_timeout(addr, (left / tries_left).max(MIN_WAIT)) {
                Ok(stream) => {
                    // Requests are small and answered one at a time.
                    let _ = stream.set_nodelay(true);
                    return Ok(stream);
                }
                Err(e) => refused |= e.kind() == ErrorKind::ConnectionRefused,
            }
        }
        let port = self.port;
        Err(Failure::Error(if refused {
            VmsError::device(
                DeviceProblem::RtspUnavailable,
                format!("video port {port} refused the connection"),
            )
        } else {
            VmsError::device(
                DeviceProblem::RtspTimeout,
                format!("couldn't connect to video port {port}"),
            )
        }))
    }

    fn resolve(&mut self) -> Result<Vec<SocketAddr>, Failure> {
        if let Some(addrs) = &self.addrs {
            return Ok(addrs.clone());
        }
        let host = self.host.trim_start_matches('[').trim_end_matches(']');
        let addrs = match host.parse::<IpAddr>() {
            Ok(ip) => vec![SocketAddr::new(ip, self.port)],
            Err(_) => lookup(host, self.port, self.deadline)?,
        };
        self.addrs = Some(addrs.clone());
        Ok(addrs)
    }

    /// Whether the device closed the connection after answering (some close after every
    /// 401 without saying so).
    fn peer_closed(&mut self) -> bool {
        let Some(conn) = self.conn.as_mut() else {
            return true;
        };
        if !conn.buffer().is_empty() {
            return false;
        }
        let watch = remaining(self.deadline).map_or(MIN_WAIT, |left| left.min(CLOSE_WATCH));
        let stream = conn.get_ref();
        if stream.set_read_timeout(Some(watch)).is_err() {
            return true;
        }
        let mut byte = [0u8; 1];
        match stream.peek(&mut byte) {
            Ok(0) => true,
            Ok(_) => false,
            Err(e) => !matches!(
                e.kind(),
                ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
            ),
        }
    }
}

/// An RTSP answer.
struct Reply {
    status: u16,
    /// Header names in lowercase.
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn challenges(&self) -> Vec<Challenge> {
        auth::parse_challenges(
            self.headers
                .iter()
                .filter(|(k, _)| k == "www-authenticate")
                .map(|(_, v)| v.as_str()),
        )
    }

    fn closes(&self) -> bool {
        self.header("connection")
            .is_some_and(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case("close")))
    }
}

/// Whether an answer asks for (other) credentials: a 401, or like rtspsrc also a 404 that
/// carries a challenge.
fn wants_sign_in(reply: &Reply) -> bool {
    reply.status == 401 || (reply.status == 404 && !reply.challenges().is_empty())
}

/// Paths and hosts end up in the request line and, quoted, in the Digest answer.
fn check_request_parts(host: &str, path: &str) -> VmsResult<()> {
    validate_rtsp_path(path)?;
    if path.contains(['"', '\\']) {
        return Err(VmsError::Validation(
            "RTSP path must not contain quotes or backslashes".into(),
        ));
    }
    if host.is_empty()
        || host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\\' | '/' | '@'))
    {
        return Err(VmsError::Validation(
            "host contains invalid characters".into(),
        ));
    }
    Ok(())
}

fn request_text(method: &str, uri: &str, cseq: u32, authorization: Option<&str>) -> String {
    let mut text =
        format!("{method} {uri} RTSP/1.0\r\nCSeq: {cseq}\r\nUser-Agent: {USER_AGENT}\r\n");
    if method == "DESCRIBE" {
        text.push_str("Accept: application/sdp\r\n");
    }
    if let Some(a) = authorization {
        text.push_str("Authorization: ");
        text.push_str(a);
        text.push_str("\r\n");
    }
    text.push_str("\r\n");
    text
}

/// What the answer to a DESCRIBE means.
fn outcome(reply: &Reply, path: &str, accepted: bool) -> VmsResult<RtspCheck> {
    let status = reply.status;
    let path = redact_text(path);
    match status {
        200..=299 => Ok(RtspCheck {
            credentials_accepted: accepted,
            has_video: String::from_utf8_lossy(&reply.body).lines().any(|line| {
                line.strip_prefix("m=")
                    .and_then(|media| media.split_ascii_whitespace().next())
                    == Some("video")
            }),
            codecs: sdp_codecs(&reply.body),
        }),
        400 | 404 | 451 | 454 => Err(VmsError::device(
            DeviceProblem::StreamNotFound,
            format!("no stream at {path} (RTSP {status})"),
        )),
        403 => Err(VmsError::device(
            DeviceProblem::AccessDenied,
            format!("the device refused {path} (RTSP 403)"),
        )),
        453 | 503 => Err(VmsError::device(
            DeviceProblem::DeviceBusy,
            format!("the device has no video session free (RTSP {status})"),
        )),
        _ => Err(VmsError::device(
            DeviceProblem::Other,
            format!("the video port answered RTSP {status} for {path}"),
        )),
    }
}

/// Encoding names of the `a=rtpmap` lines of a stream description.
fn sdp_codecs(body: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(body);
    let mut codecs: Vec<String> = Vec::new();
    for line in text.lines() {
        let Some(map) = line.trim().strip_prefix("a=rtpmap:") else {
            continue;
        };
        let Some(encoding) = map
            .split_whitespace()
            .nth(1)
            .and_then(|e| e.split('/').next())
        else {
            continue;
        };
        let name: String = encoding
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .take(MAX_CODEC_CHARS)
            .collect::<String>()
            .to_ascii_uppercase();
        if !name.is_empty() && !codecs.contains(&name) {
            codecs.push(name);
            if codecs.len() == MAX_CODECS {
                break;
            }
        }
    }
    codecs
}

/// Time left before `deadline`, or `None` when (nearly) none is.
fn remaining(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| *left >= MIN_WAIT)
}

/// Resolve a host name on a helper thread so the lookup can't outlast the deadline.
fn lookup(host: &str, port: u16, deadline: Instant) -> Result<Vec<SocketAddr>, Failure> {
    let left = remaining(deadline).ok_or(Failure::Timeout)?;
    let (tx, rx) = mpsc::sync_channel(1);
    let name = host.to_string();
    std::thread::Builder::new()
        .name("rtsp-lookup".into())
        .spawn(move || {
            let addrs = (name.as_str(), port)
                .to_socket_addrs()
                .map(|found| found.collect::<Vec<_>>());
            let _ = tx.send(addrs);
        })
        .map_err(|_| {
            Failure::Error(VmsError::device(
                DeviceProblem::Other,
                "couldn't start the name lookup",
            ))
        })?;
    match rx.recv_timeout(left) {
        Ok(Ok(addrs)) if !addrs.is_empty() => Ok(addrs),
        Ok(_) => Err(Failure::Error(VmsError::device(
            DeviceProblem::NameNotFound,
            "the device name couldn't be found",
        ))),
        Err(_) => Err(Failure::Error(VmsError::device(
            DeviceProblem::NameNotFound,
            "looking up the device name timed out",
        ))),
    }
}

fn write_all(stream: &mut TcpStream, bytes: &[u8], deadline: Instant) -> Result<(), Failure> {
    let left = remaining(deadline).ok_or(Failure::Timeout)?;
    stream
        .set_write_timeout(Some(left))
        .map_err(|e| io_failure(&e))?;
    stream.write_all(bytes).map_err(|e| match e.kind() {
        ErrorKind::BrokenPipe
        | ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::NotConnected => Failure::Closed,
        ErrorKind::TimedOut | ErrorKind::WouldBlock => Failure::Timeout,
        _ => io_failure(&e),
    })
}

fn io_failure(e: &std::io::Error) -> Failure {
    Failure::Error(VmsError::device(
        DeviceProblem::Other,
        redact_text(&e.to_string()),
    ))
}

/// One byte, or `None` when the device closed the connection.
fn read_byte(conn: &mut BufReader<TcpStream>, deadline: Instant) -> Result<Option<u8>, Failure> {
    if conn.buffer().is_empty() {
        let left = remaining(deadline).ok_or(Failure::Timeout)?;
        conn.get_ref()
            .set_read_timeout(Some(left))
            .map_err(|e| io_failure(&e))?;
    }
    loop {
        match conn.fill_buf() {
            Ok(buf) => {
                let byte = buf.first().copied();
                if byte.is_some() {
                    conn.consume(1);
                }
                return Ok(byte);
            }
            Err(e) => match e.kind() {
                ErrorKind::Interrupted => {}
                ErrorKind::TimedOut | ErrorKind::WouldBlock => return Err(Failure::Timeout),
                ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted => return Ok(None),
                _ => return Err(io_failure(&e)),
            },
        }
    }
}

fn cut_off() -> Failure {
    Failure::Error(VmsError::device(
        DeviceProblem::Other,
        "the device closed the connection in the middle of an answer",
    ))
}

fn oversized() -> Failure {
    Failure::Error(VmsError::device(
        DeviceProblem::Other,
        "the video port sent an answer with oversized headers",
    ))
}

fn read_reply(
    conn: &mut BufReader<TcpStream>,
    cseq: u32,
    deadline: Instant,
) -> Result<Reply, Failure> {
    let mut head: Vec<u8> = Vec::with_capacity(512);
    let mut skipped = 0usize;
    loop {
        let Some(byte) = read_byte(conn, deadline)? else {
            return Err(if head.is_empty() {
                Failure::Closed
            } else {
                cut_off()
            });
        };
        // Stray line breaks before the status line.
        if head.is_empty() && matches!(byte, b'\r' | b'\n') {
            skipped += 1;
            if skipped > MAX_HEAD_BYTES {
                return Err(oversized());
            }
            continue;
        }
        head.push(byte);
        if head.len() > MAX_HEAD_BYTES {
            return Err(oversized());
        }
        if head.ends_with(b"\r\n\r\n") || head.ends_with(b"\n\n") {
            break;
        }
    }
    let mut reply = parse_head(&head, cseq)?;
    let length = match reply.header("content-length") {
        None => 0,
        Some(v) => v.trim().parse::<usize>().map_err(|_| {
            Failure::Error(VmsError::device(
                DeviceProblem::Other,
                "the video port sent an invalid Content-Length",
            ))
        })?,
    };
    if length > MAX_BODY_BYTES {
        return Err(Failure::Error(VmsError::device(
            DeviceProblem::Other,
            "the stream description is larger than 64 KiB",
        )));
    }
    let mut body = Vec::with_capacity(length);
    while body.len() < length {
        match read_byte(conn, deadline)? {
            Some(byte) => body.push(byte),
            None => return Err(cut_off()),
        }
    }
    reply.body = body;
    Ok(reply)
}

fn parse_head(head: &[u8], cseq: u32) -> Result<Reply, Failure> {
    let text = String::from_utf8_lossy(head);
    let mut lines = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .filter(|l| !l.is_empty());
    let not_rtsp = || {
        Failure::Error(VmsError::device(
            DeviceProblem::ApiUnavailable,
            "the video port doesn't answer like an RTSP server",
        ))
    };
    let status = lines
        .next()
        .and_then(|l| l.strip_prefix("RTSP/1.0 "))
        .and_then(|rest| rest.get(..3))
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|code| (100..=599).contains(code))
        .ok_or_else(not_rtsp)?;
    let mut headers: Vec<(String, String)> = Vec::new();
    for (count, line) in lines.enumerate() {
        if count + 2 > MAX_HEAD_LINES {
            return Err(oversized());
        }
        if line.starts_with([' ', '\t']) {
            // Folded continuation of the previous header.
            if let Some((_, value)) = headers.last_mut() {
                value.push(' ');
                value.push_str(line.trim());
            }
        } else if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    let reply = Reply {
        status,
        headers,
        body: Vec::new(),
    };
    match reply
        .header("cseq")
        .and_then(|c| c.trim().parse::<u32>().ok())
    {
        Some(c) if c == cseq => Ok(reply),
        _ => Err(Failure::Error(VmsError::device(
            DeviceProblem::Other,
            "the video port's answer doesn't match the request (CSeq)",
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{
        FakeDevice, NONCE, REALM, Reply as Answer, Request, SDP, closed_port, digest_challenge,
        rfc2069_matches,
    };

    const PASSWORD: &str = "Passw0rd!";

    fn cred() -> DeviceCredential {
        DeviceCredential::new("admin", PASSWORD)
    }

    fn session(port: u16, cred: Option<&DeviceCredential>) -> RtspSession<'_> {
        RtspSession::new("127.0.0.1", port, cred, Duration::from_secs(5))
    }

    /// OPTIONS always answers; DESCRIBE wants rtspsrc's digest, then `known` decides.
    fn camera(known: impl Fn(&Request) -> bool + Send + Sync + 'static) -> FakeDevice {
        FakeDevice::rtsp(move |req| {
            if req.method == "OPTIONS" {
                Answer::ok("")
            } else if !rfc2069_matches(req, PASSWORD) {
                digest_challenge("")
            } else if known(req) {
                Answer::ok(SDP)
            } else {
                Answer::status(404)
            }
        })
    }

    fn not_found_challenge() -> Answer {
        Answer::status(404).header(
            "WWW-Authenticate",
            &format!(r#"Digest realm="{REALM}", nonce="{NONCE}""#),
        )
    }

    #[test]
    fn cancelled_probe_never_answers_a_late_video_challenge() {
        use std::sync::Arc;
        let stop = Arc::new(AtomicBool::new(false));
        let signal = stop.clone();
        let cam = FakeDevice::rtsp(move |req| {
            if req.method == "OPTIONS" {
                return Answer::ok("");
            }
            signal.store(true, Ordering::Release);
            digest_challenge("")
        });
        let result = session(cam.port, Some(&cred()))
            .with_cancellation(Some(&stop))
            .describe("/live");
        assert_eq!(cam.requests(), 2);
        assert_eq!(cam.credentialed(), 0);
        assert!(matches!(result, Err(VmsError::Cancelled)));
    }

    #[test]
    fn options_then_describe_without_credentials() {
        let cam = FakeDevice::rtsp(|req| match req.method.as_str() {
            "OPTIONS" => Answer::ok("").header("Public", "OPTIONS, DESCRIBE"),
            _ => Answer::ok(SDP),
        });
        let c = cred();
        let check = session(cam.port, Some(&c)).describe("/live?ch=1").unwrap();
        assert!(!check.credentials_accepted);
        assert_eq!(check.codecs, ["H264", "PCMA"]);
        let seen = cam.seen();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].method, "OPTIONS");
        assert_eq!(seen[1].method, "DESCRIBE");
        assert_eq!(
            seen[1].target,
            format!("rtsp://127.0.0.1:{}/live?ch=1", cam.port)
        );
        assert_eq!(seen[1].header("accept"), Some("application/sdp"));
        assert!(
            seen[1]
                .header("user-agent")
                .unwrap()
                .starts_with("Unified VMS/")
        );
        assert_ne!(seen[0].header("cseq"), seen[1].header("cseq"));
        assert_eq!(cam.connections(), 1);
        assert_eq!(cam.credentialed(), 0);
    }

    #[test]
    fn answers_digest_like_rtspsrc_on_the_same_connection() {
        let cam = FakeDevice::rtsp(|req| {
            if req.method == "OPTIONS" {
                Answer::ok("")
            } else if rfc2069_matches(req, PASSWORD) {
                Answer::ok(SDP)
            } else {
                digest_challenge(r#", qop="auth", opaque="op-1""#)
            }
        });
        let c = cred();
        let mut s = session(cam.port, Some(&c));
        let check = s.describe("/Streaming/Channels/101").unwrap();
        assert!(check.credentials_accepted && s.credentials_accepted() && s.connected());
        assert_eq!(cam.connections(), 1);
        assert_eq!(cam.credentialed(), 1);
        let sent = cam.seen()[2].authorization.clone().unwrap();
        let uri = format!("rtsp://127.0.0.1:{}/Streaming/Channels/101", cam.port);
        let ha1 = auth::md5_hex(&["admin", REALM, PASSWORD]);
        let response = auth::md5_hex(&[&ha1, NONCE, &auth::md5_hex(&["DESCRIBE", &uri])]);
        assert_eq!(
            sent,
            format!(
                "Digest username=\"admin\", realm=\"{REALM}\", nonce=\"{NONCE}\", uri=\"{uri}\", \
                 response=\"{response}\", opaque=\"op-1\""
            )
        );
        assert!(!sent.contains(PASSWORD));
    }

    #[test]
    fn rejected_credentials_go_out_once() {
        let cam = camera(|_| true);
        let wrong = DeviceCredential::new("admin", "wrong");
        let mut s = session(cam.port, Some(&wrong));
        assert_eq!(
            s.describe("/ch1/main").unwrap_err(),
            VmsError::AuthenticationFailed
        );
        assert_eq!(cam.credentialed(), 1);
        // Later paths of the session don't even ask.
        let before = cam.requests();
        assert_eq!(
            s.describe("/ch1/sub").unwrap_err(),
            VmsError::AuthenticationFailed
        );
        assert_eq!(cam.requests(), before);
        assert!(!s.credentials_accepted());
    }

    #[test]
    fn no_credential_means_rejected_without_sending_any() {
        let cam = camera(|_| true);
        let err = session(cam.port, None).describe("/a").unwrap_err();
        assert_eq!(err, VmsError::AuthenticationFailed);
        assert_eq!(cam.requests(), 2);
        assert_eq!(cam.credentialed(), 0);
    }

    #[test]
    fn digest_is_picked_after_a_basic_challenge() {
        let cam = FakeDevice::rtsp(|req| {
            if req.method == "OPTIONS" {
                Answer::ok("")
            } else if rfc2069_matches(req, PASSWORD) {
                Answer::ok(SDP)
            } else {
                Answer::status(401)
                    .header("WWW-Authenticate", &format!(r#"Basic realm="{REALM}""#))
                    .header(
                        "WWW-Authenticate",
                        &format!(r#"Digest realm="{REALM}", nonce="{NONCE}""#),
                    )
            }
        });
        let c = cred();
        session(cam.port, Some(&c)).describe("/a").unwrap();
        assert!(
            cam.seen()[2]
                .authorization
                .as_deref()
                .unwrap()
                .starts_with("Digest ")
        );
    }

    #[test]
    fn unanswerable_sign_in_sends_no_credentials() {
        for header in [
            r#"Digest realm="cam", nonce="n", algorithm=MD5-sess"#,
            r#"Digest realm="cam", nonce="n", algorithm=SHA-256"#,
            r#"Basic realm="cam""#,
            "Negotiate",
        ] {
            let cam = FakeDevice::rtsp(move |req| match req.method.as_str() {
                "OPTIONS" => Answer::ok(""),
                _ => Answer::status(401).header("WWW-Authenticate", header),
            });
            let c = cred();
            let err = session(cam.port, Some(&c)).describe("/a").unwrap_err();
            assert_eq!(
                err.device_problem(),
                DeviceProblem::UnsupportedAuth,
                "{header}"
            );
            assert_eq!(cam.credentialed(), 0, "{header}");
        }
    }

    #[test]
    fn not_found_with_a_challenge_gets_one_credentialed_try() {
        let cam = FakeDevice::rtsp(|req| {
            if req.method == "OPTIONS" {
                Answer::ok("")
            } else if rfc2069_matches(req, PASSWORD) {
                Answer::ok(SDP)
            } else {
                not_found_challenge()
            }
        });
        let c = cred();
        let check = session(cam.port, Some(&c)).describe("/a").unwrap();
        assert!(check.credentials_accepted);
        assert_eq!(cam.credentialed(), 1);

        // Challenged again after the credentials: rejected, and nothing more is sent.
        let cam = FakeDevice::rtsp(|req| match req.method.as_str() {
            "OPTIONS" => Answer::ok(""),
            _ => not_found_challenge(),
        });
        let mut s = session(cam.port, Some(&c));
        assert_eq!(
            s.describe("/a").unwrap_err(),
            VmsError::AuthenticationFailed
        );
        assert_eq!(
            s.describe("/b").unwrap_err(),
            VmsError::AuthenticationFailed
        );
        assert_eq!(cam.credentialed(), 1);

        // A plain 404 is simply not found, without credentials.
        let cam = FakeDevice::rtsp(|req| match req.method.as_str() {
            "OPTIONS" => Answer::ok(""),
            _ => Answer::status(404),
        });
        let err = session(cam.port, Some(&c)).describe("/a").unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::StreamNotFound);
        assert_eq!(cam.credentialed(), 0);
    }

    #[test]
    fn stale_nonce_is_reported_without_a_retry() {
        let cam = FakeDevice::rtsp(|req| match (&req.authorization, req.method.as_str()) {
            (_, "OPTIONS") => Answer::ok(""),
            (Some(_), _) => digest_challenge(", stale=TRUE"),
            (None, _) => digest_challenge(""),
        });
        let c = cred();
        let err = session(cam.port, Some(&c)).describe("/a").unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::Other);
        assert!(err.to_string().contains("nonce expired"));
        assert_eq!(cam.credentialed(), 1);
    }

    #[test]
    fn reconnects_when_the_device_closes_after_a_challenge() {
        for close_header in [true, false] {
            let cam = FakeDevice::rtsp(move |req| {
                if req.method == "OPTIONS" {
                    Answer::ok("")
                } else if rfc2069_matches(req, PASSWORD) {
                    Answer::ok(SDP)
                } else if close_header {
                    digest_challenge("").header("Connection", "close")
                } else {
                    // Closes without saying so.
                    Answer::Raw(
                        format!(
                            "RTSP/1.0 401 Unauthorized\r\nCSeq: {}\r\nWWW-Authenticate: Digest \
                             realm=\"{REALM}\", nonce=\"{NONCE}\"\r\n\r\n",
                            req.header("cseq").unwrap_or("0")
                        )
                        .into_bytes(),
                    )
                }
            });
            let c = cred();
            let check = session(cam.port, Some(&c)).describe("/a").unwrap();
            assert!(check.credentials_accepted);
            assert_eq!(cam.connections(), 2, "close header: {close_header}");
            assert_eq!(cam.credentialed(), 1);
            assert_eq!(cam.seen().last().unwrap().connection, 2);
        }
    }

    #[test]
    fn a_device_closing_after_every_answer_still_gets_one_try_per_path() {
        let cam = FakeDevice::rtsp(|req| {
            let answer = if req.method == "OPTIONS" {
                Answer::ok("")
            } else if rfc2069_matches(req, PASSWORD) {
                Answer::ok(SDP)
            } else {
                digest_challenge("")
            };
            answer.header("Connection", "close")
        });
        let c = cred();
        let mut s = session(cam.port, Some(&c));
        s.describe("/main").unwrap();
        s.describe("/sub").unwrap();
        assert_eq!(cam.credentialed(), 2);
        // OPTIONS, then challenge and answer for each path: one connection per request.
        assert_eq!(cam.requests(), 5);
        assert_eq!(cam.connections(), 5);
    }

    #[test]
    fn main_and_sub_share_one_connection() {
        let cam = camera(|req| !req.target.ends_with("/103"));
        let c = cred();
        let mut s = session(cam.port, Some(&c));
        s.describe("/Streaming/Channels/101").unwrap();
        s.describe("/Streaming/Channels/102").unwrap();
        assert!(s.credentials_accepted());
        assert_eq!(cam.connections(), 1);
        assert_eq!(
            cam.seen().iter().filter(|r| r.method == "OPTIONS").count(),
            1
        );
        assert_eq!(cam.credentialed(), 2);
        // An unknown path after the credentials worked: not found, credentials accepted.
        let err = s.describe("/Streaming/Channels/103").unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::StreamNotFound);
        assert_eq!(cam.credentialed(), 3);
    }

    #[test]
    fn a_refusal_after_the_credentials_worked_is_not_found_and_later_paths_are_asked() {
        let cam = FakeDevice::rtsp(|req| {
            if req.method == "OPTIONS" {
                Answer::ok("")
            } else if !rfc2069_matches(req, PASSWORD) {
                digest_challenge("")
            } else if req.target.ends_with("/a") {
                Answer::status(404)
            } else if req.target.ends_with("/b") {
                // Refused even to the right password, like an unknown path on some handlers.
                digest_challenge("")
            } else if req.target.ends_with("/c") {
                not_found_challenge()
            } else {
                Answer::ok(SDP)
            }
        });
        let c = cred();
        let mut s = session(cam.port, Some(&c));
        let missing = s.describe("/a").unwrap_err();
        assert_eq!(missing.device_problem(), DeviceProblem::StreamNotFound);
        assert!(s.credentials_accepted());
        for path in ["/b", "/c"] {
            let refused = s.describe(path).unwrap_err();
            assert_eq!(refused.device_problem(), DeviceProblem::StreamNotFound);
            assert!(
                refused.to_string().contains("for this account"),
                "{refused}"
            );
        }
        s.describe("/d").unwrap();
        // Each path got the credentials exactly once.
        assert_eq!(cam.credentialed(), 4);
        let mut asked: Vec<String> = cam
            .seen()
            .into_iter()
            .filter(|r| r.authorization.is_some())
            .map(|r| r.target)
            .collect();
        asked.dedup();
        assert_eq!(asked.len(), 4);
    }

    #[test]
    fn status_table() {
        for (status, expected) in [
            (400, DeviceProblem::StreamNotFound),
            (404, DeviceProblem::StreamNotFound),
            (451, DeviceProblem::StreamNotFound),
            (454, DeviceProblem::StreamNotFound),
            (403, DeviceProblem::AccessDenied),
            (453, DeviceProblem::DeviceBusy),
            (503, DeviceProblem::DeviceBusy),
            (302, DeviceProblem::Other),
            (500, DeviceProblem::Other),
        ] {
            let cam = FakeDevice::rtsp(move |req| match req.method.as_str() {
                "OPTIONS" => Answer::ok(""),
                _ => Answer::status(status),
            });
            let err = session(cam.port, None)
                .describe("/cam/realmonitor?channel=1&subtype=0")
                .unwrap_err();
            assert_eq!(err.device_problem(), expected, "{status}");
            assert!(!err.to_string().contains("127.0.0.1"), "{err}");
        }
    }

    #[test]
    fn malformed_answers_are_rejected() {
        let many_lines = {
            let mut s = String::from("RTSP/1.0 200 OK\r\nCSeq: 1\r\n");
            for i in 0..70 {
                s.push_str(&format!("X-Pad-{i}: x\r\n"));
            }
            s + "\r\n"
        };
        let huge_header = format!(
            "RTSP/1.0 200 OK\r\nCSeq: 1\r\nX-Pad: {}\r\n\r\n",
            "x".repeat(17 * 1024)
        );
        for (raw, expected) in [
            (many_lines, DeviceProblem::Other),
            (huge_header, DeviceProblem::Other),
            (
                "RTSP/1.0 200 OK\r\nCSeq: 7\r\n\r\n".to_string(),
                DeviceProblem::Other,
            ),
            ("RTSP/1.0 200 OK\r\n\r\n".to_string(), DeviceProblem::Other),
            (
                "HTTP/1.1 400 Bad Request\r\n\r\n".to_string(),
                DeviceProblem::ApiUnavailable,
            ),
            (
                "RTSP/1.0 200 OK\r\nCSeq: 1\r\nContent-Length: 70000\r\n\r\n".to_string(),
                DeviceProblem::Other,
            ),
            (
                "RTSP/1.0 200 OK\r\nCSeq: 1\r\nContent-Length: 10\r\n\r\nv=0".to_string(),
                DeviceProblem::Other,
            ),
            (String::new(), DeviceProblem::Other),
        ] {
            let cam = FakeDevice::rtsp(move |_| Answer::Raw(raw.clone().into_bytes()));
            let err = session(cam.port, None).describe("/a").unwrap_err();
            assert_eq!(err.device_problem(), expected);
        }
    }

    #[test]
    fn a_dripping_device_hits_the_deadline() {
        let cam = FakeDevice::rtsp(|_| {
            Answer::Drip(
                b"RTSP/1.0 200 OK\r\nCSeq: 1\r\nX-Slow: ".repeat(20),
                Duration::from_millis(20),
            )
        });
        let started = Instant::now();
        let err = RtspSession::new("127.0.0.1", cam.port, None, Duration::from_millis(300))
            .describe("/a")
            .unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::RtspTimeout);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn a_silent_port_hits_the_deadline() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let started = Instant::now();
        let mut s = RtspSession::new("127.0.0.1", port, None, Duration::from_millis(300));
        let err = s.describe("/a").unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::RtspTimeout);
        assert!(s.connected());
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn unsafe_paths_are_rejected_without_connecting() {
        let cam = camera(|_| true);
        let c = cred();
        let mut s = session(cam.port, Some(&c));
        for path in [
            "/a\r\nX-Injected: 1",
            "/a b",
            "/a\"b",
            "a",
            "/a\\b",
            "/a@b",
            "",
        ] {
            assert!(
                matches!(s.describe(path), Err(VmsError::Validation(_))),
                "{path}"
            );
        }
        assert_eq!(cam.connections(), 0);
        for host in ["cam\r\nX: 1", "cam\"", "", "user@cam", "cam/x"] {
            let mut bad_host = RtspSession::new(host, cam.port, None, Duration::from_secs(1));
            assert!(
                matches!(bad_host.describe("/a"), Err(VmsError::Validation(_))),
                "{host}"
            );
        }
        assert_eq!(cam.connections(), 0);
    }

    #[test]
    fn refused_port_is_rtsp_unavailable() {
        let c = cred();
        let mut s = session(closed_port(), Some(&c));
        let err = s.describe("/a").unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::RtspUnavailable);
        assert!(!s.connected());
    }

    #[test]
    fn codecs_are_read_from_the_description() {
        let sdp = b"v=0\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H265/90000\r\na=rtpmap:97 h265/90000\r\n\
            m=audio 0 RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=rtpmap:98 mpeg4-generic/16000/2\r\na=rtpmap:x\r\n";
        assert_eq!(sdp_codecs(sdp), ["H265", "PCMU", "MPEG4-GENERIC"]);
        assert!(sdp_codecs(b"").is_empty());
    }
}
