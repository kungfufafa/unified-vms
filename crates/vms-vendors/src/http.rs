//! Minimal HTTP client with RFC 7616 Digest authentication (MD5), as used by Dahua and
//! Hikvision. Basic authentication is refused over plain HTTP.

use md5::{Digest, Md5};
use std::time::Duration;
use vms_domain::{VmsError, VmsResult};
use vms_security::{DeviceCredential, redact_uri};

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

pub struct HttpClient {
    agent: ureq::Agent,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new(crate::DEFAULT_HTTP_TIMEOUT)
    }
}

impl HttpClient {
    pub fn new(timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        Self { agent }
    }

    pub fn get(&self, url: &str, cred: Option<&DeviceCredential>) -> VmsResult<HttpResponse> {
        self.request("GET", url, None, cred)
    }

    pub fn post_xml(
        &self,
        url: &str,
        body: &str,
        cred: Option<&DeviceCredential>,
    ) -> VmsResult<HttpResponse> {
        self.request("POST", url, Some(body), cred)
    }

    fn request(
        &self,
        method: &str,
        url: &str,
        body: Option<&str>,
        cred: Option<&DeviceCredential>,
    ) -> VmsResult<HttpResponse> {
        let first = self.send(method, url, body, None)?;
        if first.status != 401 {
            return check(first, url);
        }
        let cred = cred.ok_or(VmsError::AuthenticationFailed)?;
        let challenge = first
            .www_authenticate
            .ok_or(VmsError::AuthenticationFailed)?;
        let header = if challenge.to_ascii_lowercase().starts_with("digest") {
            digest_header(&challenge, method, uri_path(url), cred)?
        } else {
            return Err(VmsError::Protocol(
                "device offered only Basic authentication over HTTP; enable HTTPS or digest".into(),
            ));
        };
        let second = self.send(method, url, body, Some(&header))?;
        if second.status == 401 {
            return Err(VmsError::AuthenticationFailed);
        }
        check(second, url)
    }

    fn send(
        &self,
        method: &str,
        url: &str,
        body: Option<&str>,
        auth: Option<&str>,
    ) -> VmsResult<RawResponse> {
        let result = match (method, body) {
            ("POST", Some(b)) => {
                let mut req = self
                    .agent
                    .post(url)
                    .header("Content-Type", "application/xml");
                if let Some(a) = auth {
                    req = req.header("Authorization", a);
                }
                req.send(b)
            }
            _ => {
                let mut req = self.agent.get(url);
                if let Some(a) = auth {
                    req = req.header("Authorization", a);
                }
                req.call()
            }
        };
        let mut resp = result.map_err(|e| map_err(e, url))?;
        let status = resp.status().as_u16();
        let www_authenticate = resp
            .headers()
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp
            .body_mut()
            .with_config()
            .limit(4 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| map_err(e, url))?;
        Ok(RawResponse {
            status,
            body,
            www_authenticate,
        })
    }
}

struct RawResponse {
    status: u16,
    body: String,
    www_authenticate: Option<String>,
}

fn check(r: RawResponse, url: &str) -> VmsResult<HttpResponse> {
    match r.status {
        200..=299 => Ok(HttpResponse {
            status: r.status,
            body: r.body,
        }),
        403 => Err(VmsError::AuthenticationFailed),
        404 | 501 => Err(VmsError::Protocol(format!(
            "endpoint not available: {}",
            path_only(url)
        ))),
        s => Err(VmsError::Protocol(format!(
            "HTTP {s} from {}",
            path_only(url)
        ))),
    }
}

fn map_err(e: ureq::Error, url: &str) -> VmsError {
    let what = path_only(url);
    match e {
        ureq::Error::Timeout(_) => VmsError::Timeout(format!("request to {what}")),
        ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut => {
            VmsError::Timeout(format!("request to {what}"))
        }
        other => VmsError::Network(redact_uri(&other.to_string())),
    }
}

fn path_only(url: &str) -> String {
    redact_uri(uri_path(url))
}

fn uri_path(url: &str) -> &str {
    let after = url.find("://").map(|i| i + 3).unwrap_or(0);
    url[after..]
        .find('/')
        .map(|i| &url[after + i..])
        .unwrap_or("/")
}

fn challenge_params(challenge: &str) -> Vec<(String, String)> {
    let rest = challenge
        .trim_start_matches(|c: char| c.is_ascii_alphabetic())
        .trim();
    let mut out = Vec::new();
    let mut s = rest;
    while !s.is_empty() {
        let Some(eq) = s.find('=') else { break };
        let key = s[..eq]
            .trim()
            .trim_start_matches(',')
            .trim()
            .to_ascii_lowercase();
        let after = s[eq + 1..].trim_start();
        let (value, remaining) = if let Some(q) = after.strip_prefix('"') {
            let end = q.find('"').unwrap_or(q.len());
            (q[..end].to_string(), q.get(end + 1..).unwrap_or(""))
        } else {
            let end = after.find(',').unwrap_or(after.len());
            (after[..end].trim().to_string(), &after[end..])
        };
        out.push((key, value));
        s = remaining.trim_start_matches(|c: char| c == ',' || c.is_whitespace());
    }
    out
}

fn md5_hex(s: &str) -> String {
    hex::encode(Md5::digest(s.as_bytes()))
}

/// Build the Authorization header answering a Digest challenge.
pub(crate) fn digest_header(
    challenge: &str,
    method: &str,
    uri: &str,
    cred: &DeviceCredential,
) -> VmsResult<String> {
    let p = challenge_params(challenge);
    let get = |k: &str| p.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    let realm = get("realm").unwrap_or("");
    let nonce = get("nonce").ok_or_else(|| VmsError::Protocol("digest nonce missing".into()))?;
    let algorithm = get("algorithm").unwrap_or("MD5");
    let sess = match algorithm.to_ascii_uppercase().as_str() {
        "MD5" => false,
        "MD5-SESS" => true,
        other => {
            return Err(VmsError::Protocol(format!(
                "unsupported digest algorithm {other}"
            )));
        }
    };
    let qop = get("qop").map(|q| q.split(',').map(str::trim).any(|x| x == "auth"));
    let cnonce = format!("{:016x}", rand::random::<u64>());
    let nc = "00000001";
    let mut ha1 = md5_hex(&format!(
        "{}:{realm}:{}",
        cred.username,
        cred.password.expose()
    ));
    if sess {
        ha1 = md5_hex(&format!("{ha1}:{nonce}:{cnonce}"));
    }
    let ha2 = md5_hex(&format!("{method}:{uri}"));
    let mut header = format!(
        "Digest username=\"{}\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{uri}\", algorithm={algorithm}",
        cred.username
    );
    let response = match qop {
        Some(true) => {
            header.push_str(&format!(", qop=auth, nc={nc}, cnonce=\"{cnonce}\""));
            md5_hex(&format!("{ha1}:{nonce}:{nc}:{cnonce}:auth:{ha2}"))
        }
        Some(false) => {
            return Err(VmsError::Protocol(
                "digest qop auth-int not supported".into(),
            ));
        }
        None => md5_hex(&format!("{ha1}:{nonce}:{ha2}")),
    };
    header.push_str(&format!(", response=\"{response}\""));
    if let Some(opaque) = get("opaque") {
        header.push_str(&format!(", opaque=\"{opaque}\""));
    }
    Ok(header)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_challenge_params() {
        let p = challenge_params(
            r#"Digest realm="Login to 4M0", qop="auth", nonce="abc,def", opaque=xyz"#,
        );
        assert_eq!(p[0], ("realm".into(), "Login to 4M0".into()));
        assert_eq!(p[2], ("nonce".into(), "abc,def".into()));
        assert_eq!(p[3], ("opaque".into(), "xyz".into()));
    }

    #[test]
    fn rfc2617_example_without_qop() {
        let cred = DeviceCredential::new("Mufasa", "Circle Of Life");
        let h = digest_header(
            r#"Digest realm="testrealm@host.com", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093""#,
            "GET",
            "/dir/index.html",
            &cred,
        )
        .unwrap();
        // HA1/HA2 per RFC 2617 section 3.5 without qop.
        let ha1 = md5_hex("Mufasa:testrealm@host.com:Circle Of Life");
        let ha2 = md5_hex("GET:/dir/index.html");
        let expected = md5_hex(&format!("{ha1}:dcd98b7102dd2f0e8b11d0f600bfb0c093:{ha2}"));
        assert!(h.contains(&format!("response=\"{expected}\"")));
        assert!(!h.contains("Circle Of Life"));
    }

    #[test]
    fn uri_path_extraction() {
        assert_eq!(
            uri_path("http://h:80/ISAPI/System/deviceInfo"),
            "/ISAPI/System/deviceInfo"
        );
        assert_eq!(uri_path("http://h:80"), "/");
    }
}
