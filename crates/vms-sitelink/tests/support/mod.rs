//! A stand-in for the shop's gateway, an HTTP/1.1 center that speaks to it, and the
//! responses they exchange.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use vms_domain::SiteId;
use vms_sitelink::{Agent, Hub, HubIdentity, IdentityPem, OwnerToken, proxy_to};

const TTL: Duration = Duration::from_secs(600);
pub const PATIENCE: Duration = Duration::from_secs(5);

/// The owner token every hub in these tests is bound with.
pub fn owner() -> OwnerToken {
    OwnerToken::parse("site-link-test-owner-token").expect("valid owner token")
}

type Respond = dyn Fn(&str, &mut TcpStream) -> io::Result<()> + Send + Sync;

/// A stand-in for the shop's gateway. It keeps each connection open and answers every
/// request on it with `respond(path, connection)`.
pub struct Gateway {
    pub addr: SocketAddr,
    accepted: Arc<AtomicUsize>,
}

impl Gateway {
    pub fn serve(
        respond: impl Fn(&str, &mut TcpStream) -> io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind gateway");
        let gateway = Self {
            addr: listener.local_addr().expect("gateway address"),
            accepted: Arc::default(),
        };
        let accepted = Arc::clone(&gateway.accepted);
        let respond: Arc<Respond> = Arc::new(respond);
        thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                accepted.fetch_add(1, Ordering::SeqCst);
                let respond = Arc::clone(&respond);
                thread::spawn(move || answer_each_request(conn, &*respond));
            }
        });
        gateway
    }

    pub fn connections_accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

/// A gateway that answers every request with [`frames`] as a chunked video stream. It
/// writes each next frame only after the center sends on the returned channel that it
/// holds the previous one, so the stream can only finish if every frame crosses the
/// tunnel as it is written.
pub fn video_gateway() -> (Gateway, mpsc::Sender<()>) {
    let (center_has_frame, gateway_waits) = mpsc::channel();
    let gateway_waits = Mutex::new(gateway_waits);
    let gateway = Gateway::serve(move |_, out| {
        out.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nTransfer-Encoding: chunked\r\n\r\n",
        )?;
        for frame in frames() {
            write!(out, "{:x}\r\n", frame.len())?;
            out.write_all(&frame)?;
            out.write_all(b"\r\n")?;
            gateway_waits
                .lock()
                .recv_timeout(PATIENCE)
                .map_err(|_| io::ErrorKind::TimedOut)?;
        }
        out.write_all(b"0\r\n\r\n")
    });
    (gateway, center_has_frame)
}

fn answer_each_request(conn: TcpStream, respond: &Respond) -> io::Result<()> {
    let mut requests = BufReader::new(conn.try_clone()?);
    let mut out = conn;
    loop {
        let head = read_head(&mut requests)?;
        let path = head
            .first()
            .and_then(|request_line| request_line.split(' ').nth(1))
            .ok_or(io::ErrorKind::InvalidData)?;
        respond(path, &mut out)?;
    }
}

/// Reads a message head, the start line and its header lines, through the blank line
/// that ends it. Every line must end in CRLF.
fn read_head(reader: &mut impl BufRead) -> io::Result<Vec<String>> {
    let mut lines = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        match line.strip_suffix("\r\n") {
            Some("") => return Ok(lines),
            Some(line) => lines.push(line.to_owned()),
            None => return Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

/// The center's end of one connection to a site, speaking HTTP/1.1. The caller sets the
/// stream's read timeout.
pub struct Center<S> {
    responses: BufReader<S>,
}

impl<S: Read + Write> Center<S> {
    pub fn over(stream: S) -> Self {
        Self {
            responses: BufReader::new(stream),
        }
    }

    pub fn get(&mut self, path: &str) -> Head {
        write!(
            self.responses.get_mut(),
            "GET {path} HTTP/1.1\r\nHost: shop\r\n\r\n"
        )
        .expect("send request");
        let lines = read_head(&mut self.responses).expect("response head");
        let (status_line, fields) = lines.split_first().expect("status line");
        let status = status_line
            .strip_prefix("HTTP/1.1 ")
            .and_then(|rest| rest.split(' ').next())
            .and_then(|code| code.parse().ok())
            .expect("HTTP/1.1 status line");
        let headers = fields
            .iter()
            .map(|field| {
                let (name, value) = field.split_once(':').expect("header field");
                (name.to_ascii_lowercase(), value.trim().to_owned())
            })
            .collect();
        Head { status, headers }
    }

    pub fn body(&mut self, head: &Head) -> Vec<u8> {
        let len = head
            .header("content-length")
            .and_then(|len| len.parse().ok())
            .expect("content length");
        let mut body = vec![0; len];
        self.responses.read_exact(&mut body).expect("read body");
        body
    }

    /// Reads a chunked body to its empty last chunk, and sends on `has_frame` as each
    /// chunk arrives.
    pub fn stream(&mut self, has_frame: &mpsc::Sender<()>) -> Vec<Vec<u8>> {
        let mut received = Vec::new();
        loop {
            let frame = self.chunk();
            if frame.is_empty() {
                return received;
            }
            received.push(frame);
            has_frame.send(()).expect("gateway waits for the center");
        }
    }

    fn chunk(&mut self) -> Vec<u8> {
        let mut size = String::new();
        self.responses
            .read_line(&mut size)
            .expect("read chunk size");
        let size = size
            .strip_suffix("\r\n")
            .and_then(|hex| usize::from_str_radix(hex, 16).ok())
            .expect("chunk size line");
        let mut chunk = vec![0; size + 2];
        self.responses.read_exact(&mut chunk).expect("read chunk");
        assert_eq!(chunk.split_off(size), b"\r\n", "chunk ends in CRLF");
        chunk
    }
}

/// A response's status and headers, with header names in lower case.
pub struct Head {
    pub status: u16,
    headers: HashMap<String, String>,
}

impl Head {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

/// A hub with a site whose agent proxies every tunnel connection to `gateway`.
pub fn link(gateway: SocketAddr) -> (Hub, Agent, SiteId) {
    let hub = Hub::bind("127.0.0.1:0", "127.0.0.1:0", owner()).expect("bind hub on loopback");
    let site = SiteId::new();
    let agent = pair_agent(&hub, &site, gateway);
    (hub, agent, site)
}

/// Pairs `site` with an agent that proxies every tunnel connection to `gateway`.
pub fn pair_agent(hub: &Hub, site: &SiteId, gateway: SocketAddr) -> Agent {
    let code = hub.pair(site.clone(), TTL);
    Agent::connect(hub.agent_addr(), None, &code, proxy_to(gateway)).expect("pairs")
}

/// A new identity, as the hub binary makes on its first start.
pub fn identity() -> HubIdentity {
    HubIdentity::from_pem(&IdentityPem::generate().expect("generate")).expect("identity")
}

/// A hub that speaks only TLS and presents `identity`, with a site whose agent pins the
/// hub and proxies every tunnel connection to `gateway`.
pub fn tls_link(identity: &HubIdentity, gateway: SocketAddr) -> (Hub, Agent, SiteId) {
    let hub = Hub::bind_tls("127.0.0.1:0", "127.0.0.1:0", owner(), identity)
        .expect("bind hub on loopback");
    let site = SiteId::new();
    let code = hub.pair(site.clone(), TTL);
    let agent = Agent::connect(
        hub.agent_addr(),
        Some(identity.fingerprint()),
        &code,
        proxy_to(gateway),
    )
    .expect("pairs");
    (hub, agent, site)
}

/// A camera list long enough to span many socket reads, naming the path it answers.
pub fn camera_list(path: &str) -> String {
    let cameras: Vec<String> = (0..2000)
        .map(|n| format!(r#"{{"id":{n},"name":"Camera {n}"}}"#))
        .collect();
    format!(r#"{{"path":"{path}","cameras":[{}]}}"#, cameras.join(","))
}

pub fn send_json(out: &mut TcpStream, body: &str) -> io::Result<()> {
    write!(
        out,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Video frames of growing size, the largest spanning several socket reads. Each byte
/// depends on its frame and position, so a dropped, doubled or moved byte shows.
pub fn frames() -> Vec<Vec<u8>> {
    (1..=5)
        .map(|n| (0..4096 * n).map(|i| ((n + i) % 251) as u8).collect())
        .collect()
}
