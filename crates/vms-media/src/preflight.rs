//! Sign-in pre-check before rtspsrc gets a password: OPTIONS and DESCRIBE without
//! credentials, the way rtspsrc starts. rtspsrc answers a challenge that offers only Basic
//! with the password in clear text, and its `before-send` signal runs before the password is
//! added, so the guard can't stop that first request. When the device offers only Basic
//! here, the session stops and no password is sent. The check costs no sign-in attempt: it
//! never sends credentials.
//!
//! rtspsrc gets the password only after the device answered DESCRIBE here. A device that
//! closes the connection before that answer is asked DESCRIBE once more on a new connection,
//! like rtspsrc does; without an answer then, the session doesn't start.
//!
//! The check also finds out whether the device closes the connection after a challenge, so
//! the guard knows rtspsrc's answer to a challenge goes out a second time (see `guard`).

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use vms_domain::DeviceProblem;

use crate::breaker::host_port;

const USER_AGENT: &str = concat!("Unified VMS/", env!("CARGO_PKG_VERSION"));
const MAX_HEAD_BYTES: u64 = 16 * 1024;
const MAX_BODY_BYTES: u64 = 64 * 1024;
/// How often the caller checks whether it should stop.
const POLL: Duration = Duration::from_millis(50);
/// Shortest wait worth starting; less counts as an expired deadline.
const MIN_WAIT: Duration = Duration::from_millis(1);
/// How long the check waits to learn whether the connection outlives a challenge.
const CLOSE_WATCH: Duration = Duration::from_secs(2);

/// What the pre-check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Preflight {
    /// Nothing keeps rtspsrc from signing in: the device answered DESCRIBE without offering
    /// only Basic sign-in (or the scheme isn't checked). `closes_after_challenge`: the device
    /// closes the connection after a challenge.
    Proceed { closes_after_challenge: bool },
    /// The device offers only Basic sign-in.
    Basic,
    /// The video port can't be reached, or didn't answer DESCRIBE.
    Unreachable {
        problem: DeviceProblem,
        detail: &'static str,
    },
    /// Asked to stop.
    Stopped,
}

/// Checks the sign-in that `uri` asks for, within `timeout`, while `stop` is false. Only
/// `rtsp://` and `rtspt://` are checked; other schemes proceed.
pub(crate) fn preflight(uri: &str, timeout: Duration, stop: &dyn Fn() -> bool) -> Preflight {
    if stop() {
        return Preflight::Stopped;
    }
    let Some(target) = Target::parse(uri) else {
        return Preflight::Proceed {
            closes_after_challenge: false,
        };
    };
    let deadline = Instant::now() + timeout;
    let (tx, rx) = mpsc::channel();
    // The network calls run on a helper thread so the caller keeps checking `stop`; a stopped
    // caller doesn't wait for it, and it ends by its own deadline.
    let spawned = std::thread::Builder::new()
        .name("vms-rtsp-precheck".into())
        .spawn(move || {
            let _ = tx.send(check(&target, deadline));
        });
    if spawned.is_err() {
        return unreachable(DeviceProblem::Other, "the sign-in check couldn't start");
    }
    loop {
        if stop() {
            return Preflight::Stopped;
        }
        match rx.recv_timeout(POLL) {
            Ok(found) => return found,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return unreachable(DeviceProblem::Other, "the sign-in check didn't finish");
            }
            // Name lookups have no timeout of their own.
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() > deadline + POLL => {
                return no_answer();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

struct Target {
    host: String,
    port: u16,
    /// The URI for the request line.
    uri: String,
}

impl Target {
    fn parse(uri: &str) -> Option<Self> {
        let (scheme, rest) = uri.trim().split_once("://")?;
        if !(scheme.eq_ignore_ascii_case("rtsp") || scheme.eq_ignore_ascii_case("rtspt")) {
            return None;
        }
        let (host, port) = host_port(uri)?;
        // Never a `user:password@` part on the wire (stream URIs carry none anyway).
        let path_at = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, path) = rest.split_at(path_at);
        let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
        let uri = format!("rtsp://{authority}{path}");
        if uri.contains(['\r', '\n', ' ']) {
            return None;
        }
        Some(Self { host, port, uri })
    }
}

fn unreachable(problem: DeviceProblem, detail: &'static str) -> Preflight {
    Preflight::Unreachable { problem, detail }
}

fn no_answer() -> Preflight {
    unreachable(DeviceProblem::RtspTimeout, "the video port didn't answer")
}

fn check(target: &Target, deadline: Instant) -> Preflight {
    let mut probe = Probe {
        target,
        deadline,
        conn: None,
        cseq: 0,
        challenged: false,
        closes_after_challenge: false,
    };
    // OPTIONS first, the way rtspsrc starts: it answers a Basic-only challenge here too.
    match probe.ask("OPTIONS") {
        Ok(reply) if reply.basic_only() => return Preflight::Basic,
        // Closed or unreadable: DESCRIBE decides, on a new connection.
        Ok(_) | Err(Failure::Closed | Failure::Garbled) => {}
        Err(Failure::Timeout) => return no_answer(),
        Err(Failure::Unreachable(found)) => return found,
    }
    let reply = match probe.ask("DESCRIBE") {
        Ok(reply) => reply,
        Err(Failure::Timeout) => return no_answer(),
        Err(Failure::Unreachable(found)) => return found,
        // Without an answer to DESCRIBE, rtspsrc might be asked for Basic sign-in.
        Err(Failure::Closed) => {
            return unreachable(
                DeviceProblem::Other,
                "the video port closed the connection without answering",
            );
        }
        Err(Failure::Garbled) => {
            return unreachable(
                DeviceProblem::Other,
                "the video port's answer couldn't be read",
            );
        }
    };
    if reply.basic_only() {
        return Preflight::Basic;
    }
    // rtspsrc answers this challenge with the password on the same connection: does it
    // outlive the challenge? Another request on it tells.
    if reply.challenges() && !probe.closes_after_challenge && probe.conn.is_some() {
        let watch = probe.deadline.min(Instant::now() + CLOSE_WATCH);
        if let Err(Failure::Closed | Failure::Garbled) = probe.round_trip("OPTIONS", watch) {
            probe.closes_after_challenge = true;
        }
    }
    Preflight::Proceed {
        closes_after_challenge: probe.closes_after_challenge,
    }
}

/// The connection of the check and what it learned about the device.
struct Probe<'a> {
    target: &'a Target,
    deadline: Instant,
    conn: Option<BufReader<TcpStream>>,
    cseq: u32,
    /// The last answer on `conn` was a challenge.
    challenged: bool,
    /// The device closed a connection after a challenge.
    closes_after_challenge: bool,
}

impl Probe<'_> {
    /// Sends `method` without credentials and reads the answer. A request on a connection
    /// that already carried one goes once more on a new connection when the device closed
    /// it (some close after every answer) or answered in a way this check can't read.
    fn ask(&mut self, method: &str) -> Result<Reply, Failure> {
        let reused = self.conn.is_some();
        let challenged = self.challenged;
        match self.round_trip(method, self.deadline) {
            Err(Failure::Closed | Failure::Garbled) if reused => {
                if challenged {
                    self.closes_after_challenge = true;
                }
                self.round_trip(method, self.deadline)
            }
            other => other,
        }
    }

    /// One request and its answer, on the open connection or a new one. The connection is
    /// dropped when the answer says it closes, or none could be read.
    fn round_trip(&mut self, method: &str, deadline: Instant) -> Result<Reply, Failure> {
        let mut conn = match self.conn.take() {
            Some(conn) => conn,
            None => {
                let stream = connect(&self.target.host, self.target.port, deadline)
                    .map_err(Failure::Unreachable)?;
                self.challenged = false;
                BufReader::new(stream)
            }
        };
        self.cseq += 1;
        let reply = exchange(&mut conn, method, &self.target.uri, self.cseq, deadline)?;
        self.challenged = reply.challenges();
        if reply.closes && reply.challenges() {
            self.closes_after_challenge = true;
        }
        if !reply.closes {
            self.conn = Some(conn);
        }
        Ok(reply)
    }
}

fn remaining(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| *left >= MIN_WAIT)
}

fn connect(host: &str, port: u16, deadline: Instant) -> Result<TcpStream, Preflight> {
    let addrs: Vec<SocketAddr> = match (host, port).to_socket_addrs() {
        Ok(addrs) => addrs.collect(),
        Err(_) => {
            return Err(unreachable(
                DeviceProblem::NameNotFound,
                "the device name didn't resolve",
            ));
        }
    };
    let (mut refused, mut no_route) = (false, false);
    for addr in addrs {
        let Some(left) = remaining(deadline) else {
            break;
        };
        match TcpStream::connect_timeout(&addr, left) {
            Ok(stream) => return Ok(stream),
            Err(e) if e.kind() == ErrorKind::ConnectionRefused => refused = true,
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable
                ) =>
            {
                no_route = true
            }
            Err(_) => {}
        }
    }
    Err(if refused {
        unreachable(
            DeviceProblem::RtspUnavailable,
            "the video port refused the connection",
        )
    } else if no_route {
        unreachable(DeviceProblem::Unreachable, "no route to the device")
    } else {
        no_answer()
    })
}

enum Failure {
    Timeout,
    /// The connection closed, or broke, before an answer.
    Closed,
    /// The answer couldn't be read.
    Garbled,
    /// No connection to the video port.
    Unreachable(Preflight),
}

fn io_failure(e: &std::io::Error) -> Failure {
    match e.kind() {
        ErrorKind::TimedOut | ErrorKind::WouldBlock => Failure::Timeout,
        _ => Failure::Closed,
    }
}

fn exchange(
    conn: &mut BufReader<TcpStream>,
    method: &str,
    uri: &str,
    cseq: u32,
    deadline: Instant,
) -> Result<Reply, Failure> {
    let mut request =
        format!("{method} {uri} RTSP/1.0\r\nCSeq: {cseq}\r\nUser-Agent: {USER_AGENT}\r\n");
    if method == "DESCRIBE" {
        request.push_str("Accept: application/sdp\r\n");
    }
    request.push_str("\r\n");
    let left = remaining(deadline).ok_or(Failure::Timeout)?;
    let stream = conn.get_mut();
    stream
        .set_write_timeout(Some(left))
        .map_err(|e| io_failure(&e))?;
    stream
        .write_all(request.as_bytes())
        .map_err(|e| io_failure(&e))?;
    let head = read_head(conn, deadline)?;
    let reply = parse_reply(&String::from_utf8_lossy(&head)).ok_or(Failure::Garbled)?;
    // Skip the body so the next answer lines up.
    let body = reply.content_length.min(MAX_BODY_BYTES);
    let mut skipped = 0;
    while skipped < body {
        let left = remaining(deadline).ok_or(Failure::Timeout)?;
        conn.get_ref()
            .set_read_timeout(Some(left))
            .map_err(|e| io_failure(&e))?;
        let mut chunk = [0u8; 4096];
        let want = usize::try_from(body - skipped).map_or(chunk.len(), |n| n.min(chunk.len()));
        match conn.read(&mut chunk[..want]) {
            Ok(0) => return Err(Failure::Closed),
            Ok(n) => skipped += n as u64,
            Err(e) => return Err(io_failure(&e)),
        }
    }
    Ok(reply)
}

/// The status line and headers of an answer, up to the empty line.
fn read_head(conn: &mut BufReader<TcpStream>, deadline: Instant) -> Result<Vec<u8>, Failure> {
    let mut head = Vec::new();
    loop {
        let left = remaining(deadline).ok_or(Failure::Timeout)?;
        conn.get_ref()
            .set_read_timeout(Some(left))
            .map_err(|e| io_failure(&e))?;
        let budget = MAX_HEAD_BYTES.saturating_sub(head.len() as u64);
        if budget == 0 {
            return Err(Failure::Garbled);
        }
        let start = head.len();
        match conn.by_ref().take(budget).read_until(b'\n', &mut head) {
            Ok(0) => return Err(Failure::Closed),
            Ok(_) => {}
            Err(e) => return Err(io_failure(&e)),
        }
        let line = &head[start..];
        if line == b"\r\n" || line == b"\n" {
            if start > 0 {
                return Ok(head);
            }
            // An empty line before the status line is skipped.
            head.clear();
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Reply {
    status: u16,
    /// Sign-in schemes of the `WWW-Authenticate` headers, in lower case.
    schemes: Vec<String>,
    content_length: u64,
    /// The answer says the device closes the connection (`Connection: close`).
    closes: bool,
}

impl Reply {
    /// rtspsrc answers it with credentials: a 401, or a 404 with a challenge.
    fn challenges(&self) -> bool {
        matches!(self.status, 401 | 404) && !self.schemes.is_empty()
    }

    /// rtspsrc would answer it with Basic credentials: a 401, or a 404 with a challenge,
    /// that offers Basic and no Digest (rtspsrc picks Digest whenever it is offered).
    fn basic_only(&self) -> bool {
        matches!(self.status, 401 | 404)
            && self.schemes.iter().any(|s| s == "basic")
            && !self.schemes.iter().any(|s| s == "digest")
    }
}

fn parse_reply(head: &str) -> Option<Reply> {
    let mut lines = head.lines();
    let mut status_line = lines.next()?.split_whitespace();
    if !status_line.next()?.starts_with("RTSP/") {
        return None;
    }
    let status = status_line.next()?.parse().ok()?;
    let mut reply = Reply {
        status,
        ..Reply::default()
    };
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.eq_ignore_ascii_case("www-authenticate") {
            reply.schemes.extend(auth_schemes(value));
        } else if name.eq_ignore_ascii_case("content-length") {
            reply.content_length = value.trim().parse().unwrap_or(0);
        } else if name.eq_ignore_ascii_case("connection") {
            reply.closes |= value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("close"));
        }
    }
    Some(reply)
}

/// The schemes of the challenges in one `WWW-Authenticate` value, in lower case. One value
/// may hold several challenges (`Basic realm="a", Digest realm="b", nonce="c"`).
fn auth_schemes(value: &str) -> Vec<String> {
    let mut schemes = Vec::new();
    let mut part = String::new();
    let (mut quoted, mut escaped) = (false, false);
    for c in value.chars() {
        if quoted {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
            part.push(c);
            continue;
        }
        match c {
            '"' => {
                quoted = true;
                part.push(c);
            }
            ',' => {
                schemes.extend(scheme_of(&part));
                part.clear();
            }
            _ => part.push(c),
        }
    }
    schemes.extend(scheme_of(&part));
    schemes
}

/// The scheme a comma-separated piece of a challenge starts with, if it starts one; a piece
/// like `nonce="c"` is a parameter of the challenge before it.
fn scheme_of(part: &str) -> Option<String> {
    let part = part.trim_start();
    let end = part
        .find(|c: char| c.is_ascii_whitespace() || c == '=')
        .unwrap_or(part.len());
    if end == 0 || part[end..].trim_start().starts_with('=') {
        return None;
    }
    Some(part[..end].to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use std::net::{Shutdown, TcpListener};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    const OK: &str = "RTSP/1.0 200 OK\r\nCSeq: 1\r\nPublic: DESCRIBE\r\n\r\n";
    const DIGEST: &str = "RTSP/1.0 401 Unauthorized\r\nCSeq: 2\r\n\
                          WWW-Authenticate: Digest realm=\"cam\", nonce=\"n\"\r\n\r\n";
    const BASIC: &str =
        "RTSP/1.0 401 Unauthorized\r\nCSeq: 2\r\nWWW-Authenticate: Basic realm=\"cam\"\r\n\r\n";

    #[test]
    fn schemes_are_read_from_challenges() {
        assert_eq!(auth_schemes(r#"Digest realm="a", nonce="b""#), ["digest"]);
        assert_eq!(
            auth_schemes(r#"Basic realm="x, y", Digest realm="z", nonce="n", stale=FALSE"#),
            ["basic", "digest"]
        );
        assert_eq!(auth_schemes(r#"BASIC realm = "a\"b,c""#), ["basic"]);
        assert_eq!(auth_schemes("Negotiate abc=="), ["negotiate"]);
        assert_eq!(auth_schemes(""), Vec::<String>::new());
    }

    #[test]
    fn only_basic_without_digest_counts() {
        let reply = |head: &str| parse_reply(head).unwrap();
        let basic = reply(
            "RTSP/1.0 401 Unauthorized\r\nCSeq: 2\r\nWWW-Authenticate: Basic realm=\"cam\"\r\n",
        );
        assert!(basic.basic_only());
        assert!(basic.challenges());
        let both = reply(
            "RTSP/1.0 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"c\"\r\n\
             www-authenticate: Digest realm=\"c\", nonce=\"n\"\r\nConnection: Keep-Alive, CLOSE\r\n",
        );
        assert_eq!(both.schemes, ["basic", "digest"]);
        assert!(!both.basic_only());
        assert!(both.challenges() && both.closes);
        let not_found = reply("RTSP/1.0 404 Not Found\r\nWWW-Authenticate: Basic realm=\"c\"\r\n");
        assert!(
            not_found.basic_only(),
            "rtspsrc signs in after a 404 with a challenge"
        );
        assert!(!reply("RTSP/1.0 404 Not Found\r\n").challenges());
        assert!(!reply("RTSP/1.0 401 Unauthorized\r\n").challenges());
        let ok = reply(
            "RTSP/1.0 200 OK\r\nWWW-Authenticate: Basic realm=\"c\"\r\nContent-Length: 12\r\n",
        );
        assert!(!ok.basic_only() && !ok.challenges() && !ok.closes);
        assert_eq!(ok.content_length, 12);
        assert_eq!(parse_reply("HTTP/1.1 401 Unauthorized\r\n"), None);
        assert_eq!(parse_reply("RTSP/1.0 abc\r\n"), None);
    }

    #[test]
    fn the_request_line_carries_no_credentials() {
        let t = Target::parse("rtsp://u:p@10.0.0.5:8554/Streaming/Channels/101?x=1").unwrap();
        assert_eq!(t.uri, "rtsp://10.0.0.5:8554/Streaming/Channels/101?x=1");
        assert_eq!((t.host.as_str(), t.port), ("10.0.0.5", 8554));
        let t = Target::parse("rtspt://[fe80::1]/x").unwrap();
        assert_eq!(t.uri, "rtsp://[fe80::1]/x");
        assert_eq!(t.host, "fe80::1");
        assert!(
            Target::parse("rtsps://10.0.0.5/x").is_none(),
            "TLS isn't checked"
        );
        assert!(Target::parse("file:///x.mp4").is_none());
        assert!(Target::parse("rtsp://10.0.0.5/a b").is_none());
    }

    /// A device on a local port that answers each request, by its method, with an answer and
    /// whether it then closes the connection (without saying so unless the answer does).
    struct Device {
        port: u16,
        connections: Arc<AtomicUsize>,
    }

    fn closing_device(answer: impl Fn(&str) -> (String, bool) + Send + Sync + 'static) -> Device {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let (answer, count) = (Arc::new(answer), connections.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                count.fetch_add(1, Ordering::SeqCst);
                let answer = answer.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut out = stream;
                    while let Some(head) = request_head(&mut reader) {
                        assert!(!head.to_ascii_lowercase().contains("authorization"));
                        let method = head.split(' ').next().unwrap_or_default().to_string();
                        let (text, close) = answer(&method);
                        if out.write_all(text.as_bytes()).is_err() || close {
                            let _ = out.shutdown(Shutdown::Both);
                            break;
                        }
                    }
                });
            }
        });
        Device { port, connections }
    }

    /// A device that keeps its connections open.
    fn device(answer: fn(&str) -> String) -> u16 {
        closing_device(move |method| (answer(method), false)).port
    }

    /// The next request's head, or None once the client closed the connection.
    fn request_head(reader: &mut impl BufRead) -> Option<String> {
        let mut head = Vec::new();
        loop {
            let mut line = Vec::new();
            if reader.read_until(b'\n', &mut line).unwrap_or(0) == 0 {
                return None;
            }
            if line == b"\r\n" {
                return Some(String::from_utf8_lossy(&head).into_owned());
            }
            head.extend(line);
        }
    }

    fn never() -> bool {
        false
    }

    fn run(port: u16) -> Preflight {
        preflight(
            &format!("rtsp://127.0.0.1:{port}/ch1/main"),
            Duration::from_secs(5),
            &never,
        )
    }

    fn proceed(closes_after_challenge: bool) -> Preflight {
        Preflight::Proceed {
            closes_after_challenge,
        }
    }

    #[test]
    fn a_basic_only_device_is_found_without_a_password() {
        let port = device(|method| match method {
            "OPTIONS" => OK.into(),
            _ => BASIC.into(),
        });
        assert_eq!(run(port), Preflight::Basic);
        // OPTIONS challenged with Basic: rtspsrc would answer that one.
        let port = device(|_| {
            "RTSP/1.0 401 Unauthorized\r\nCSeq: 1\r\nWWW-Authenticate: Basic realm=\"cam\"\r\nContent-Length: 4\r\n\r\nnope".into()
        });
        assert_eq!(run(port), Preflight::Basic);
    }

    #[test]
    fn digest_and_open_devices_proceed() {
        let port = device(|method| {
            match method {
            "OPTIONS" => "RTSP/1.0 200 OK\r\nCSeq: 1\r\n\r\n".into(),
            _ => "RTSP/1.0 401 Unauthorized\r\nCSeq: 2\r\nWWW-Authenticate: Basic realm=\"c\"\r\nWWW-Authenticate: Digest realm=\"c\", nonce=\"n\"\r\n\r\n".into(),
        }
        });
        assert_eq!(run(port), proceed(false));
        let port = device(|method| {
            match method {
            "OPTIONS" => "RTSP/1.0 200 OK\r\nCSeq: 1\r\n\r\n".into(),
            _ => "RTSP/1.0 200 OK\r\nCSeq: 2\r\nContent-Type: application/sdp\r\nContent-Length: 3\r\n\r\nv=0".into(),
        }
        });
        assert_eq!(run(port), proceed(false));
    }

    #[test]
    fn describe_goes_again_when_the_device_closed_the_connection() {
        // OPTIONS answered, then the connection closed (with or without saying so): DESCRIBE
        // on a new connection finds the Basic-only challenge.
        for says_so in [false, true] {
            let device = closing_device(move |method| match method {
                "OPTIONS" if says_so => (
                    "RTSP/1.0 200 OK\r\nCSeq: 1\r\nConnection: close\r\n\r\n".into(),
                    true,
                ),
                "OPTIONS" => (OK.into(), true),
                _ => (BASIC.into(), false),
            });
            assert_eq!(run(device.port), Preflight::Basic, "says so: {says_so}");
            assert_eq!(device.connections.load(Ordering::SeqCst), 2);
        }
        // A device that closes after every answer, Digest only, proceeds; it closes after a
        // challenge too.
        let device = closing_device(|method| match method {
            "OPTIONS" => (OK.into(), true),
            _ => (DIGEST.into(), true),
        });
        assert_eq!(run(device.port), proceed(true));
        // An OPTIONS answer that can't be read: DESCRIBE decides, on a new connection.
        let device = closing_device(|method| match method {
            "OPTIONS" => ("garbage\r\n\r\n".into(), false),
            _ => (BASIC.into(), false),
        });
        assert_eq!(run(device.port), Preflight::Basic);
    }

    #[test]
    fn without_an_answer_to_describe_the_password_stays_back() {
        // The device closes every connection without answering.
        let silent = closing_device(|_| (String::new(), true));
        assert_eq!(
            run(silent.port),
            unreachable(
                DeviceProblem::Other,
                "the video port closed the connection without answering"
            )
        );
        assert_eq!(
            silent.connections.load(Ordering::SeqCst),
            2,
            "asked once more"
        );
        // It answers with something that isn't RTSP.
        let port = device(|_| "HTTP/1.1 400 Bad Request\r\n\r\n".into());
        assert_eq!(
            run(port),
            unreachable(
                DeviceProblem::Other,
                "the video port's answer couldn't be read"
            )
        );
        // It answers OPTIONS, then closes on DESCRIBE twice.
        let device = closing_device(|method| match method {
            "OPTIONS" => (OK.into(), false),
            _ => (String::new(), true),
        });
        assert!(matches!(run(device.port), Preflight::Unreachable { .. }));
        assert_eq!(device.connections.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn closing_the_connection_after_a_challenge_is_noticed() {
        // Saying so.
        let device = closing_device(|method| match method {
            "OPTIONS" => (OK.into(), false),
            _ => (
                "RTSP/1.0 401 Unauthorized\r\nCSeq: 2\r\nConnection: close\r\n\
                 WWW-Authenticate: Digest realm=\"cam\", nonce=\"n\"\r\n\r\n"
                    .into(),
                true,
            ),
        });
        assert_eq!(run(device.port), proceed(true));
        // Without saying so.
        let device = closing_device(|method| match method {
            "OPTIONS" => (OK.into(), false),
            _ => (DIGEST.into(), true),
        });
        assert_eq!(run(device.port), proceed(true));
        assert_eq!(device.connections.load(Ordering::SeqCst), 1);
        // A challenge to OPTIONS, then the connection closed.
        let device = closing_device(|method| match method {
            "OPTIONS" => (DIGEST.into(), true),
            _ => (DIGEST.into(), false),
        });
        assert_eq!(run(device.port), proceed(true));
        // A device that keeps the connection after its challenges.
        let device = closing_device(|method| match method {
            "OPTIONS" => (DIGEST.into(), false),
            _ => (DIGEST.into(), false),
        });
        assert_eq!(run(device.port), proceed(false));
        assert_eq!(device.connections.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn unreachable_ports_and_stops_end_the_check() {
        // A port nobody listens on.
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        assert_eq!(
            run(port),
            Preflight::Unreachable {
                problem: DeviceProblem::RtspUnavailable,
                detail: "the video port refused the connection"
            }
        );
        // A device that accepts but never answers.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let started = Instant::now();
        let found = preflight(
            &format!("rtsp://127.0.0.1:{port}/x"),
            Duration::from_millis(400),
            &never,
        );
        assert_eq!(found, no_answer());
        assert!(started.elapsed() < Duration::from_secs(3));
        let stop = AtomicBool::new(false);
        let started = Instant::now();
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                stop.store(true, Ordering::SeqCst);
            });
            let found = preflight(
                &format!("rtsp://127.0.0.1:{port}/x"),
                Duration::from_secs(30),
                &|| stop.load(Ordering::SeqCst),
            );
            assert_eq!(found, Preflight::Stopped);
        });
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(silent);
        // Schemes the check doesn't cover proceed as they are.
        assert_eq!(
            preflight("rtsps://127.0.0.1:1/x", Duration::from_secs(1), &never),
            proceed(false)
        );
    }

    #[test]
    fn stopped_preflight_does_not_connect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let found = preflight(
            &format!("rtsp://127.0.0.1:{port}/x"),
            Duration::from_secs(5),
            &|| true,
        );
        assert_eq!(found, Preflight::Stopped);
        assert!(listener.accept().is_err(), "must not open a TCP connection");
    }
}
