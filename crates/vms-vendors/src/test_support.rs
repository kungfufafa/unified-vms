//! In-process stand-ins for a device's web API (HTTP) and video port (RTSP) on 127.0.0.1.
//!
//! Every request is recorded before it is answered, so tests can count how many requests
//! carried credentials, per path and in total.

use crate::auth::{self, md5_hex};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Nonce of every challenge [`digest_challenge`] sends.
pub(crate) const NONCE: &str = "a7f3c0e1d2b4";
/// Realm of every challenge [`digest_challenge`] sends.
pub(crate) const REALM: &str = "IP Camera(C6269)";
/// A stream description with H.264 video and G.711 A-law audio.
pub(crate) const SDP: &str = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=Media Presentation\r\nt=0 0\r\n\
    m=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\nm=audio 0 RTP/AVP 8\r\na=rtpmap:8 PCMA/8000\r\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Protocol {
    Http,
    Rtsp,
}

/// A request the mock received.
#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub method: String,
    /// The target as sent: path and query for HTTP, the absolute URI for RTSP.
    pub target: String,
    pub authorization: Option<String>,
    /// The TCP connection it came on, counting from 1.
    pub connection: usize,
    headers: Vec<(String, String)>,
}

impl Request {
    /// The first header called `name` (lowercase).
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// What the mock sends back.
pub(crate) enum Reply {
    /// Status line, headers, `Content-Length` and body. RTSP answers echo the CSeq. The
    /// connection closes afterwards when a `Connection: close` header is among `headers`.
    Message {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    },
    /// These bytes as they are; then the connection closes.
    Raw(Vec<u8>),
    /// These bytes one at a time, pausing before each; then the connection closes.
    Drip(Vec<u8>, Duration),
}

impl Reply {
    /// An answer with this status and no body.
    pub(crate) fn status(status: u16) -> Self {
        Self::Message {
            status,
            headers: Vec::new(),
            body: String::new(),
        }
    }

    /// A 200 answer with `body`.
    pub(crate) fn ok(body: &str) -> Self {
        Self::status(200).body(body)
    }

    /// The same answer with `body`.
    pub(crate) fn body(self, text: &str) -> Self {
        match self {
            Self::Message {
                status, headers, ..
            } => Self::Message {
                status,
                headers,
                body: text.to_string(),
            },
            other => other,
        }
    }

    /// The same answer with one more header.
    pub(crate) fn header(self, name: &str, value: &str) -> Self {
        match self {
            Self::Message {
                status,
                mut headers,
                body,
            } => {
                headers.push((name.to_string(), value.to_string()));
                Self::Message {
                    status,
                    headers,
                    body,
                }
            }
            other => other,
        }
    }
}

/// A 401 with one Digest challenge (realm [`REALM`], nonce [`NONCE`]) plus `extra`
/// parameters, for example `, qop="auth"`.
pub(crate) fn digest_challenge(extra: &str) -> Reply {
    Reply::status(401).header(
        "WWW-Authenticate",
        &format!(r#"Digest realm="{REALM}", nonce="{NONCE}"{extra}"#),
    )
}

/// A port on 127.0.0.1 nothing listens on.
pub(crate) fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a free port");
    listener.local_addr().expect("local address").port()
}

/// Whether `req` carries an RFC 2617 Digest answer (MD5 or MD5-sess, with or without
/// `qop=auth`) for `password` that signs exactly the request target.
pub(crate) fn digest_matches(req: &Request, password: &str) -> bool {
    let Some(params) = digest_params(req) else {
        return false;
    };
    let get = |name: &str| params.param(name).unwrap_or_default();
    if get("uri") != req.target {
        return false;
    }
    let mut ha1 = md5_hex(&[get("username"), get("realm"), password]);
    if get("algorithm").eq_ignore_ascii_case("MD5-sess") {
        ha1 = md5_hex(&[&ha1, get("nonce"), get("cnonce")]);
    }
    let ha2 = md5_hex(&[&req.method, &req.target]);
    let expected = match params.param("qop") {
        Some(qop) => md5_hex(&[&ha1, get("nonce"), get("nc"), get("cnonce"), qop, &ha2]),
        None => md5_hex(&[&ha1, get("nonce"), &ha2]),
    };
    get("response") == expected
}

/// Whether `req` carries the RFC 2069 Digest answer rtspsrc 1.28 sends for `password`:
/// realm [`REALM`] and nonce [`NONCE`] echoed, the request URI signed exactly as sent, and
/// no qop, nc, cnonce or algorithm.
pub(crate) fn rfc2069_matches(req: &Request, password: &str) -> bool {
    let Some(params) = digest_params(req) else {
        return false;
    };
    let get = |name: &str| params.param(name).unwrap_or_default();
    if ["qop", "nc", "cnonce", "algorithm"]
        .iter()
        .any(|p| params.param(p).is_some())
        || get("realm") != REALM
        || get("nonce") != NONCE
        || get("uri") != req.target
    {
        return false;
    }
    let ha1 = md5_hex(&[get("username"), REALM, password]);
    let ha2 = md5_hex(&[&req.method, &req.target]);
    get("response") == md5_hex(&[&ha1, NONCE, &ha2])
}

/// The parameters of a Digest `Authorization` header (parsed like a challenge).
fn digest_params(req: &Request) -> Option<auth::Challenge> {
    let header = req.authorization.as_deref()?;
    auth::parse_challenges([header])
        .into_iter()
        .next()
        .filter(auth::Challenge::is_digest)
}

type Handler = dyn Fn(&Request) -> Reply + Send + Sync;

/// A mock device port. Dropping it stops accepting connections.
pub(crate) struct FakeDevice {
    pub port: u16,
    seen: Arc<Mutex<Vec<Request>>>,
    connections: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
}

impl FakeDevice {
    /// A web API answering every request with `handler`.
    pub(crate) fn http(handler: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> Self {
        Self::start(Protocol::Http, Arc::new(handler))
    }

    /// A video port answering every request with `handler`.
    pub(crate) fn rtsp(handler: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> Self {
        Self::start(Protocol::Rtsp, Arc::new(handler))
    }

    fn start(protocol: Protocol, handler: Arc<Handler>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the mock device");
        let port = listener.local_addr().expect("local address").port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let accept = {
            let (seen, connections, stop) = (seen.clone(), connections.clone(), stop.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let connection = connections.fetch_add(1, Ordering::AcqRel) + 1;
                    let (seen, handler) = (seen.clone(), handler.clone());
                    std::thread::spawn(move || {
                        serve(stream, connection, protocol, handler.as_ref(), &seen);
                    });
                }
            })
        };
        Self {
            port,
            seen,
            connections,
            stop,
            accept: Some(accept),
        }
    }

    /// `http://127.0.0.1:{port}`.
    pub(crate) fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Every request so far, in arrival order.
    pub(crate) fn seen(&self) -> Vec<Request> {
        self.seen.lock().expect("requests").clone()
    }

    /// How many requests arrived.
    pub(crate) fn requests(&self) -> usize {
        self.seen.lock().expect("requests").len()
    }

    /// How many requests carried an `Authorization` header.
    pub(crate) fn credentialed(&self) -> usize {
        self.seen
            .lock()
            .expect("requests")
            .iter()
            .filter(|r| r.authorization.is_some())
            .count()
    }

    /// How many TCP connections were accepted.
    pub(crate) fn connections(&self) -> usize {
        self.connections.load(Ordering::Acquire)
    }
}

impl Drop for FakeDevice {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wake the accept loop so it sees the flag.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

fn serve(
    stream: TcpStream,
    connection: usize,
    protocol: Protocol,
    handler: &Handler,
    seen: &Mutex<Vec<Request>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    while let Some(request) = read_request(&mut reader, connection) {
        seen.lock().expect("requests").push(request.clone());
        let close = match handler(&request) {
            Reply::Message {
                status,
                headers,
                body,
            } => {
                let version = match protocol {
                    Protocol::Http => "HTTP/1.1",
                    Protocol::Rtsp => "RTSP/1.0",
                };
                let mut head = format!("{version} {status} {}\r\n", reason(status));
                if protocol == Protocol::Rtsp
                    && let Some(cseq) = request.header("cseq")
                {
                    head.push_str(&format!("CSeq: {cseq}\r\n"));
                }
                for (name, value) in &headers {
                    head.push_str(&format!("{name}: {value}\r\n"));
                }
                head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
                if writer.write_all(head.as_bytes()).is_err()
                    || writer.write_all(body.as_bytes()).is_err()
                {
                    return;
                }
                headers.iter().any(|(name, value)| {
                    name.eq_ignore_ascii_case("connection") && value.eq_ignore_ascii_case("close")
                })
            }
            Reply::Raw(bytes) => {
                let _ = writer.write_all(&bytes);
                true
            }
            Reply::Drip(bytes, pause) => {
                for byte in bytes {
                    std::thread::sleep(pause);
                    if writer.write_all(&[byte]).is_err() {
                        break;
                    }
                }
                true
            }
        };
        if close {
            let _ = writer.shutdown(Shutdown::Both);
            return;
        }
    }
}

fn read_request(reader: &mut BufReader<TcpStream>, connection: usize) -> Option<Request> {
    let mut line = String::new();
    while line.trim().is_empty() {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
    }
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let mut headers = Vec::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 {
            return None;
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    let mut request = Request {
        method,
        target,
        authorization: None,
        connection,
        headers,
    };
    let length = request
        .header("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    request.authorization = request.header("authorization").map(str::to_string);
    Some(request)
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        302 => "Moved Temporarily",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        451 => "Parameter Not Understood",
        453 => "Not Enough Bandwidth",
        454 => "Session Not Found",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "Status",
    }
}
