//! An agent serving the shop's gateway over the tunnel with `proxy_to`. The gateway is
//! a stand-in HTTP/1.1 server on loopback, and the test plays the center.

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
use vms_sitelink::{Agent, Hub, dial_site, proxy_to};

const TTL: Duration = Duration::from_secs(600);
const PATIENCE: Duration = Duration::from_secs(5);

type Respond = dyn Fn(&str, &mut TcpStream) -> io::Result<()> + Send + Sync;

/// A stand-in for the shop's gateway. It keeps each connection open and answers every
/// request on it with `respond(path, connection)`.
struct Gateway {
    addr: SocketAddr,
    accepted: Arc<AtomicUsize>,
}

impl Gateway {
    fn serve(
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

    fn connections_accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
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

/// The center's end of one tunnel connection, speaking HTTP/1.1.
struct Center {
    requests: TcpStream,
    responses: BufReader<TcpStream>,
}

impl Center {
    fn dial(hub: &Hub, site: &SiteId) -> Self {
        let stream = dial_site(hub.center_addr(), site).expect("site is online");
        stream
            .set_read_timeout(Some(PATIENCE))
            .expect("read timeout");
        let responses = BufReader::new(stream.try_clone().expect("clone center stream"));
        Self {
            requests: stream,
            responses,
        }
    }

    fn get(&mut self, path: &str) -> Head {
        write!(self.requests, "GET {path} HTTP/1.1\r\nHost: shop\r\n\r\n").expect("send request");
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

    fn body(&mut self, head: &Head) -> Vec<u8> {
        let len = head
            .header("content-length")
            .and_then(|len| len.parse().ok())
            .expect("content length");
        let mut body = vec![0; len];
        self.responses.read_exact(&mut body).expect("read body");
        body
    }

    /// Reads one chunk of a chunked body. The last chunk is empty.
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
struct Head {
    status: u16,
    headers: HashMap<String, String>,
}

impl Head {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

/// Pairs an agent that proxies every tunnel connection to `gateway`.
fn link(gateway: SocketAddr) -> (Hub, Agent, SiteId) {
    let hub = Hub::bind("127.0.0.1:0", "127.0.0.1:0").expect("bind hub on loopback");
    let site = SiteId::new();
    let code = hub.pair(site.clone(), TTL);
    let agent = Agent::connect(hub.agent_addr(), &code, proxy_to(gateway)).expect("pairs");
    (hub, agent, site)
}

/// A camera list long enough to span many socket reads, naming the path it answers.
fn camera_list(path: &str) -> String {
    let cameras: Vec<String> = (0..2000)
        .map(|n| format!(r#"{{"id":{n},"name":"Camera {n}"}}"#))
        .collect();
    format!(r#"{{"path":"{path}","cameras":[{}]}}"#, cameras.join(","))
}

fn send_json(out: &mut TcpStream, body: &str) -> io::Result<()> {
    write!(
        out,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Video frames of growing size, the largest spanning several socket reads. Each byte
/// depends on its frame and position, so a dropped, doubled or moved byte shows.
fn frames() -> Vec<Vec<u8>> {
    (1..=5)
        .map(|n| (0..4096 * n).map(|i| ((n + i) % 251) as u8).collect())
        .collect()
}

#[test]
fn a_request_reaches_the_gateway_and_its_response_returns_intact() {
    let gateway = Gateway::serve(|path, out| send_json(out, &camera_list(path)));
    let (hub, _agent, site) = link(gateway.addr);
    let mut center = Center::dial(&hub, &site);

    let head = center.get("/api/cameras");
    let body = center.body(&head);

    assert_eq!(head.status, 200);
    assert_eq!(head.header("content-type"), Some("application/json"));
    assert_eq!(
        String::from_utf8(body).expect("utf-8 body"),
        camera_list("/api/cameras")
    );
}

#[test]
fn a_chunked_stream_arrives_chunk_by_chunk_complete_and_in_order() {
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
            // The next frame waits for the center to hold this one, so the stream can
            // only finish if every frame crosses the tunnel as it is written.
            gateway_waits
                .lock()
                .recv_timeout(PATIENCE)
                .map_err(|_| io::ErrorKind::TimedOut)?;
        }
        out.write_all(b"0\r\n\r\n")
    });
    let (hub, _agent, site) = link(gateway.addr);
    let mut center = Center::dial(&hub, &site);

    let head = center.get("/api/cameras/1/live");
    let mut received = Vec::new();
    loop {
        let frame = center.chunk();
        if frame.is_empty() {
            break;
        }
        received.push(frame);
        center_has_frame
            .send(())
            .expect("gateway waits for the center");
    }

    assert_eq!(head.status, 200);
    assert_eq!(head.header("transfer-encoding"), Some("chunked"));
    assert_eq!(received, frames());
}

#[test]
fn sequential_requests_on_one_tunnel_connection_share_one_gateway_connection() {
    let gateway = Gateway::serve(|path, out| send_json(out, &camera_list(path)));
    let (hub, _agent, site) = link(gateway.addr);
    let mut center = Center::dial(&hub, &site);

    for path in ["/api/sites", "/api/cameras"] {
        let head = center.get(path);
        let body = center.body(&head);

        assert_eq!(head.status, 200, "{path}");
        assert_eq!(
            String::from_utf8(body).expect("utf-8 body"),
            camera_list(path)
        );
    }
    assert_eq!(gateway.connections_accepted(), 1);
}

#[test]
fn a_gateway_that_is_down_closes_the_center_stream() {
    let down = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a free port");
    let (hub, _agent, site) = link(down);
    let mut center = dial_site(hub.center_addr(), &site).expect("site is online");
    center
        .set_read_timeout(Some(PATIENCE))
        .expect("read timeout");

    let read = center.read(&mut [0; 64]).map_err(|e| e.kind());

    assert_eq!(read, Ok(0));
}
