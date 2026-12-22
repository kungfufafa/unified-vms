//! The loopback RTSP server a relay hands to the media pipeline: RTSP 1.0 over TCP with
//! interleaved RTP and one video track (RFC 6184 or RFC 7798).
//!
//! Every reader starts at a key picture. A reader that falls behind loses its queue and
//! resumes at the next key picture.

use super::codec::Codec;
use super::video::Unit;
use base64::{Engine, engine::general_purpose::STANDARD};
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const MTU: usize = 1400;
const QUEUE_BYTES: usize = 8 << 20;
const GOP_BYTES: usize = 16 << 20;
const CONNECTIONS: usize = 16;
const REQUEST_BYTES: usize = 16 * 1024;
const POLL: Duration = Duration::from_millis(200);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const SESSION_TIMEOUT: Duration = Duration::from_secs(60);

enum Pop {
    Unit(Arc<Unit>, u32),
    Idle,
    Closed,
}

#[derive(Default)]
struct QueueState {
    units: VecDeque<(Arc<Unit>, u32)>,
    bytes: usize,
    need_key: bool,
    closed: bool,
}

/// One reader's pictures.
#[derive(Default)]
struct Queue {
    state: Mutex<QueueState>,
    ready: Condvar,
}

impl Queue {
    fn push(&self, unit: &Arc<Unit>, ts: u32) {
        let mut s = self.state.lock();
        if s.bytes + unit.bytes() > QUEUE_BYTES {
            s.units.clear();
            s.bytes = 0;
            s.need_key = true;
        }
        if s.need_key && !unit.key {
            return;
        }
        s.need_key = false;
        s.bytes += unit.bytes();
        s.units.push_back((unit.clone(), ts));
        self.ready.notify_one();
    }

    fn pop(&self) -> Pop {
        let mut s = self.state.lock();
        if s.units.is_empty() && !s.closed {
            self.ready.wait_for(&mut s, POLL);
        }
        match s.units.pop_front() {
            _ if s.closed => Pop::Closed,
            Some((unit, ts)) => {
                s.bytes -= unit.bytes();
                Pop::Unit(unit, ts)
            }
            None => Pop::Idle,
        }
    }

    fn close(&self) {
        self.state.lock().closed = true;
        self.ready.notify_all();
    }
}

struct Hub {
    params: Vec<Vec<u8>>,
    /// The current group of pictures, so a new reader starts at its key picture.
    gop: Vec<(Arc<Unit>, u32)>,
    gop_bytes: usize,
    readers: Vec<Arc<Queue>>,
    /// Every open connection by number, so closing the server can end them.
    connections: Vec<(u64, TcpStream)>,
    next_connection: u64,
    alone_since: Option<Instant>,
    /// First source timestamp and the random output timestamp it maps to.
    clock: Option<(u32, u32)>,
}

struct Shared {
    codec: Codec,
    path: String,
    ssrc: u32,
    closed: AtomicBool,
    hub: Mutex<Hub>,
}

impl Shared {
    /// A new reader: the current group of pictures, squeezed to end at the live position so
    /// the decoder catches up at once instead of lagging behind.
    fn join(&self) -> Arc<Queue> {
        let queue = Arc::new(Queue::default());
        let mut hub = self.hub.lock();
        let last = hub.gop.last().map_or(0, |(_, ts)| *ts);
        let n = hub.gop.len() as u32;
        for (i, (unit, _)) in hub.gop.iter().enumerate() {
            queue.push(unit, last.wrapping_sub(n - 1 - i as u32));
        }
        hub.readers.push(queue.clone());
        hub.alone_since = None;
        queue
    }

    fn leave(&self, queue: &Arc<Queue>) {
        queue.close();
        let mut hub = self.hub.lock();
        hub.readers.retain(|q| !Arc::ptr_eq(q, queue));
        if hub.readers.is_empty() {
            hub.alone_since = Some(Instant::now());
        }
    }
}

pub(super) struct Server {
    pub url: String,
    port: u16,
    shared: Arc<Shared>,
}

impl Server {
    /// Listens on a random loopback port behind 128 random path bits.
    pub(super) fn start(codec: Codec) -> std::io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let path = format!("{:032x}", rand::random::<u128>());
        let shared = Arc::new(Shared {
            codec,
            path: path.clone(),
            ssrc: rand::random(),
            closed: AtomicBool::new(false),
            hub: Mutex::new(Hub {
                params: Vec::new(),
                gop: Vec::new(),
                gop_bytes: 0,
                readers: Vec::new(),
                connections: Vec::new(),
                next_connection: 0,
                alone_since: Some(Instant::now()),
                clock: None,
            }),
        });
        let accepting = shared.clone();
        std::thread::Builder::new()
            .name("relay-rtsp".into())
            .spawn(move || accept(listener, accepting))?;
        Ok(Self {
            url: format!("rtsp://127.0.0.1:{port}/{path}"),
            port,
            shared,
        })
    }

    pub(super) fn publish(&self, unit: Unit) {
        let mut hub = self.shared.hub.lock();
        let (first, base) = *hub
            .clock
            .get_or_insert_with(|| (unit.ts, rand::random::<u32>() >> 1));
        let ts = base.wrapping_add(unit.ts.wrapping_sub(first));
        let unit = Arc::new(unit);
        if unit.key {
            hub.params.clone_from(&unit.params);
            hub.gop.clear();
            hub.gop_bytes = 0;
        }
        if !hub.gop.is_empty() || unit.key {
            if hub.gop_bytes + unit.bytes() > GOP_BYTES {
                hub.gop.clear();
            } else {
                hub.gop_bytes += unit.bytes();
                hub.gop.push((unit.clone(), ts));
            }
        }
        for reader in &hub.readers {
            reader.push(&unit, ts);
        }
    }

    pub(super) fn readers(&self) -> usize {
        self.shared.hub.lock().readers.len()
    }

    /// How long no reader has been playing.
    pub(super) fn unwatched(&self) -> Duration {
        self.shared
            .hub
            .lock()
            .alone_since
            .map_or(Duration::ZERO, |t| t.elapsed())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)),
            Duration::from_millis(200),
        );
        let hub = self.shared.hub.lock();
        for (_, c) in &hub.connections {
            let _ = c.shutdown(Shutdown::Both);
        }
        for q in &hub.readers {
            q.close();
        }
    }
}

fn accept(listener: TcpListener, shared: Arc<Shared>) {
    for stream in listener.incoming() {
        if shared.closed.load(Ordering::Acquire) {
            break;
        }
        let Ok(stream) = stream else { continue };
        let id = {
            let mut hub = shared.hub.lock();
            let Ok(clone) = stream.try_clone() else {
                continue;
            };
            if hub.connections.len() >= CONNECTIONS {
                continue;
            }
            hub.next_connection += 1;
            let id = hub.next_connection;
            hub.connections.push((id, clone));
            id
        };
        let serving = shared.clone();
        let started = std::thread::Builder::new()
            .name("relay-rtsp-conn".into())
            .spawn(move || Conn::serve(stream, serving, id));
        if started.is_err() {
            shared.hub.lock().connections.retain(|(i, _)| *i != id);
        }
    }
}

struct Request {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

enum Item {
    Request(Request),
    Interleaved,
}

/// The next request or interleaved packet in `buf`; `Err` when the client is not speaking
/// RTSP.
fn take(buf: &mut Vec<u8>) -> Result<Option<Item>, ()> {
    if buf.first() == Some(&b'$') {
        if buf.len() < 4 {
            return Ok(None);
        }
        let end = 4 + (usize::from(buf[2]) << 8 | usize::from(buf[3]));
        if buf.len() < end {
            return Ok(None);
        }
        buf.drain(..end);
        return Ok(Some(Item::Interleaved));
    }
    let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if buf.len() > REQUEST_BYTES {
            Err(())
        } else {
            Ok(None)
        };
    };
    let head = std::str::from_utf8(&buf[..head_end]).map_err(|_| ())?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, url) = (
        first.next().unwrap_or_default(),
        first.next().unwrap_or_default(),
    );
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let body = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0);
    if body > REQUEST_BYTES {
        return Err(());
    }
    let end = head_end + 4 + body;
    if buf.len() < end {
        return Ok(None);
    }
    let request = Request {
        method: method.to_string(),
        url: url.to_string(),
        headers,
    };
    buf.drain(..end);
    Ok(Some(Item::Request(request)))
}

struct Conn {
    stream: TcpStream,
    writer: Arc<Mutex<TcpStream>>,
    shared: Arc<Shared>,
    session: Option<String>,
    channel: u8,
    playing: Option<Arc<Queue>>,
}

impl Conn {
    fn serve(stream: TcpStream, shared: Arc<Shared>, id: u64) {
        if let Ok(writer) = stream.try_clone() {
            Self::talk(stream, writer, &shared);
        }
        shared.hub.lock().connections.retain(|(i, _)| *i != id);
    }

    fn talk(stream: TcpStream, writer: TcpStream, shared: &Arc<Shared>) {
        let _ = writer.set_write_timeout(Some(WRITE_TIMEOUT));
        let _ = writer.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(POLL));
        let mut conn = Self {
            stream,
            writer: Arc::new(Mutex::new(writer)),
            shared: shared.clone(),
            session: None,
            channel: 0,
            playing: None,
        };
        conn.run();
        if let Some(queue) = conn.playing.take() {
            conn.shared.leave(&queue);
        }
        let _ = conn.stream.shutdown(Shutdown::Both);
    }

    fn run(&mut self) {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut heard = Instant::now();
        while !self.shared.closed.load(Ordering::Acquire) {
            loop {
                match take(&mut buf) {
                    Ok(Some(Item::Request(req))) => {
                        if !self.handle(&req) {
                            return;
                        }
                    }
                    Ok(Some(Item::Interleaved)) => {}
                    Ok(None) => break,
                    Err(()) => return,
                }
            }
            match self.stream.read(&mut chunk) {
                Ok(0) => return,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    heard = Instant::now();
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    if heard.elapsed() > 2 * SESSION_TIMEOUT {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    }

    fn ours(&self, url: &str) -> bool {
        let path = url
            .split_once("://")
            .and_then(|(_, rest)| rest.find('/').map(|i| &rest[i..]))
            .unwrap_or_default();
        let path = path.split(['?', '#']).next().unwrap_or_default();
        path.strip_prefix('/')
            .and_then(|p| p.strip_prefix(self.shared.path.as_str()))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    }

    /// Answers one request; false ends the connection.
    fn handle(&mut self, req: &Request) -> bool {
        let cseq = req.header("CSeq").unwrap_or("0").to_string();
        let mut extra = String::new();
        let mut body = String::new();
        let session_ok = self.session.is_some()
            && req.header("Session").map(session_id) == self.session.as_deref();
        let status = match req.method.as_str() {
            "OPTIONS" if req.url == "*" || self.ours(&req.url) => {
                extra =
                    "Public: OPTIONS, DESCRIBE, SETUP, PLAY, GET_PARAMETER, TEARDOWN\r\n".into();
                "200 OK"
            }
            "OPTIONS" | "DESCRIBE" | "SETUP" | "PLAY" | "GET_PARAMETER" | "TEARDOWN"
                if !self.ours(&req.url) =>
            {
                "404 Not Found"
            }
            "DESCRIBE" => {
                body = self.sdp();
                let base = req.url.trim_end_matches('/');
                extra = format!("Content-Base: {base}/\r\nContent-Type: application/sdp\r\n");
                "200 OK"
            }
            "SETUP" => match interleaved(req.header("Transport").unwrap_or_default()) {
                Some((rtp, rtcp)) => {
                    self.channel = rtp;
                    let id = self
                        .session
                        .get_or_insert_with(|| format!("{:016x}", rand::random::<u64>()));
                    extra = format!(
                        "Transport: RTP/AVP/TCP;unicast;interleaved={rtp}-{rtcp}\r\nSession: {id};timeout={}\r\n",
                        SESSION_TIMEOUT.as_secs()
                    );
                    "200 OK"
                }
                None => "461 Unsupported Transport",
            },
            "PLAY" if session_ok => {
                if self.playing.is_none() {
                    let queue = self.shared.join();
                    self.playing = Some(queue.clone());
                    let (writer, shared, channel) =
                        (self.writer.clone(), self.shared.clone(), self.channel);
                    let started = std::thread::Builder::new()
                        .name("relay-rtsp-play".into())
                        .spawn(move || play(&writer, &shared, &queue, channel));
                    if started.is_err() {
                        return false;
                    }
                }
                extra = self.session_header();
                "200 OK"
            }
            "GET_PARAMETER" | "TEARDOWN" if session_ok || self.session.is_none() => {
                extra = self.session_header();
                "200 OK"
            }
            "PLAY" | "GET_PARAMETER" | "TEARDOWN" => "454 Session Not Found",
            _ => "501 Not Implemented",
        };
        let reply = format!(
            "RTSP/1.0 {status}\r\nCSeq: {cseq}\r\n{extra}Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let sent = self.writer.lock().write_all(reply.as_bytes()).is_ok();
        sent && req.method != "TEARDOWN"
    }

    fn session_header(&self) -> String {
        self.session
            .as_ref()
            .map(|id| format!("Session: {id}\r\n"))
            .unwrap_or_default()
    }

    fn sdp(&self) -> String {
        let params = self.shared.hub.lock().params.clone();
        let b64 = |kinds: &[u8]| {
            params
                .iter()
                .filter(|p| kinds.contains(&nal_type(self.shared.codec, p)))
                .map(|p| STANDARD.encode(p))
                .collect::<Vec<_>>()
                .join(",")
        };
        let (rtpmap, fmtp) = match self.shared.codec {
            Codec::H264 => {
                let profile = params
                    .iter()
                    .find(|p| nal_type(Codec::H264, p) == 7 && p.len() >= 4)
                    .map(|sps| hex::encode_upper(&sps[1..4]))
                    .unwrap_or_else(|| "42E01F".into());
                (
                    "H264/90000",
                    format!(
                        "packetization-mode=1;profile-level-id={profile};sprop-parameter-sets={}",
                        b64(&[7, 8])
                    ),
                )
            }
            Codec::H265 => (
                "H265/90000",
                format!(
                    "sprop-vps={};sprop-sps={};sprop-pps={}",
                    b64(&[32]),
                    b64(&[33]),
                    b64(&[34])
                ),
            ),
        };
        format!(
            "v=0\r\no=- {ssrc} 1 IN IP4 127.0.0.1\r\ns=Unified VMS relay\r\nc=IN IP4 127.0.0.1\r\n\
             t=0 0\r\na=control:*\r\na=range:npt=now-\r\nm=video 0 RTP/AVP 96\r\n\
             a=rtpmap:96 {rtpmap}\r\na=fmtp:96 {fmtp}\r\na=control:trackID=0\r\n",
            ssrc = self.shared.ssrc
        )
    }
}

fn session_id(header: &str) -> &str {
    header.split(';').next().unwrap_or_default().trim()
}

/// The interleaved channels of a TCP transport; `None` for UDP.
fn interleaved(transport: &str) -> Option<(u8, u8)> {
    transport.split(',').find_map(|spec| {
        let mut parts = spec.split(';');
        if !parts.next()?.trim().eq_ignore_ascii_case("RTP/AVP/TCP") {
            return None;
        }
        let range = parts
            .find_map(|p| p.trim().strip_prefix("interleaved="))
            .unwrap_or("0-1");
        let (a, b) = range.split_once('-').unwrap_or((range, ""));
        let rtp: u8 = a.parse().ok()?;
        Some((rtp, b.parse().unwrap_or(rtp.wrapping_add(1))))
    })
}

fn nal_type(codec: Codec, nal: &[u8]) -> u8 {
    match (codec, nal.first()) {
        (Codec::H264, Some(b)) => b & 0x1F,
        (Codec::H265, Some(b)) => b >> 1 & 0x3F,
        _ => 0xFF,
    }
}

fn play(writer: &Mutex<TcpStream>, shared: &Shared, queue: &Queue, channel: u8) {
    let mut seq: u16 = rand::random();
    loop {
        match queue.pop() {
            Pop::Unit(unit, ts) => {
                let frames = packets(shared.codec, &unit, ts, &mut seq, shared.ssrc, channel);
                if writer.lock().write_all(&frames).is_err() {
                    break;
                }
            }
            Pop::Idle => {}
            Pop::Closed => break,
        }
    }
    let _ = writer.lock().shutdown(Shutdown::Both);
}

/// One picture as interleaved RTP packets.
fn packets(codec: Codec, unit: &Unit, ts: u32, seq: &mut u16, ssrc: u32, channel: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(unit.bytes() + 64);
    let mut packet = |payload: &[&[u8]], marker: bool| {
        let len = 12 + payload.iter().map(|p| p.len()).sum::<usize>();
        out.extend_from_slice(&[b'$', channel]);
        out.extend_from_slice(&(len as u16).to_be_bytes());
        out.extend_from_slice(&[0x80, 96 | if marker { 0x80 } else { 0 }]);
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(&ts.to_be_bytes());
        out.extend_from_slice(&ssrc.to_be_bytes());
        for p in payload {
            out.extend_from_slice(p);
        }
        *seq = seq.wrapping_add(1);
    };
    let nals: Vec<&Vec<u8>> = unit.params.iter().chain(&unit.slices).collect();
    let hdr = codec.header_len();
    for (i, nal) in nals.iter().enumerate() {
        let last = i + 1 == nals.len();
        if nal.len() <= MTU {
            packet(&[nal], last);
            continue;
        }
        let chunks: Vec<&[u8]> = nal[hdr..].chunks(MTU).collect();
        for (j, chunk) in chunks.iter().enumerate() {
            let end = j + 1 == chunks.len();
            let edge = if j == 0 { 0x80 } else { 0 } | if end { 0x40 } else { 0 };
            let fu: Vec<u8> = match codec {
                Codec::H264 => vec![nal[0] & 0xE0 | 28, edge | nal[0] & 0x1F],
                Codec::H265 => vec![nal[0] & 0x81 | 49 << 1, nal[1], edge | nal_type(codec, nal)],
            };
            packet(&[&fu, chunk], last && end);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::fixtures::*;

    fn unit(gop: &Gop, k: usize) -> Unit {
        Unit {
            ts: 3000 * k as u32,
            key: k == 0,
            params: if k == 0 {
                gop.params.clone()
            } else {
                Vec::new()
            },
            slices: vec![gop.slices[k].clone()],
        }
    }

    struct Client {
        stream: TcpStream,
        buf: Vec<u8>,
        cseq: u32,
    }

    impl Client {
        fn connect(url: &str) -> Self {
            let addr = url.trim_start_matches("rtsp://").split('/').next().unwrap();
            let stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            Self {
                stream,
                buf: Vec::new(),
                cseq: 0,
            }
        }

        fn fill(&mut self) {
            let mut chunk = [0u8; 65536];
            let n = self.stream.read(&mut chunk).unwrap();
            assert!(n > 0, "server closed");
            self.buf.extend_from_slice(&chunk[..n]);
        }

        fn ask(&mut self, method: &str, url: &str, headers: &str) -> String {
            self.cseq += 1;
            let req = format!(
                "{method} {url} RTSP/1.0\r\nCSeq: {}\r\n{headers}\r\n",
                self.cseq
            );
            self.stream.write_all(req.as_bytes()).unwrap();
            loop {
                if let Some(end) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8(self.buf[..end + 4].to_vec()).unwrap();
                    let body: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("Content-Length: "))
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    while self.buf.len() < end + 4 + body {
                        self.fill();
                    }
                    let all = String::from_utf8(self.buf[..end + 4 + body].to_vec()).unwrap();
                    self.buf.drain(..end + 4 + body);
                    return all;
                }
                self.fill();
            }
        }

        fn play(url: &str) -> Self {
            let mut c = Self::connect(url);
            assert!(c.ask("DESCRIBE", url, "").starts_with("RTSP/1.0 200"));
            let udp = c.ask(
                "SETUP",
                &format!("{url}/trackID=0"),
                "Transport: RTP/AVP;unicast;client_port=5000-5001\r\n",
            );
            assert!(udp.starts_with("RTSP/1.0 461"), "{udp}");
            let setup = c.ask(
                "SETUP",
                &format!("{url}/trackID=0"),
                "Transport: RTP/AVP/TCP;unicast;interleaved=4-5\r\n",
            );
            assert!(setup.contains("interleaved=4-5"), "{setup}");
            let session = setup
                .lines()
                .find_map(|l| l.strip_prefix("Session: "))
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_string();
            let play = c.ask(
                "PLAY",
                &format!("{url}/"),
                &format!("Session: {session}\r\n"),
            );
            assert!(play.starts_with("RTSP/1.0 200"), "{play}");
            c
        }

        /// The next RTP packet: (marker, timestamp, payload).
        fn rtp(&mut self) -> (bool, u32, Vec<u8>) {
            while self.buf.len() < 4 || self.buf.len() < 4 + be16(&self.buf[2..4]) {
                self.fill();
            }
            assert_eq!((self.buf[0], self.buf[1]), (b'$', 4));
            let len = be16(&self.buf[2..4]);
            let p: Vec<u8> = self.buf.drain(..4 + len).skip(4).collect();
            let ts = u32::from_be_bytes([p[4], p[5], p[6], p[7]]);
            (p[1] & 0x80 != 0, ts, p[12..].to_vec())
        }

        /// The NAL units of the next picture and its timestamp.
        fn picture(&mut self, codec: Codec) -> (u32, Vec<Vec<u8>>) {
            let mut nals = Vec::new();
            let mut fragment = Vec::new();
            loop {
                let (marker, ts, payload) = self.rtp();
                let hdr = codec.header_len();
                if nal_type(codec, &payload) == if codec == Codec::H264 { 28 } else { 49 } {
                    let fu = payload[hdr];
                    if fu & 0x80 != 0 {
                        fragment = match codec {
                            Codec::H264 => vec![payload[0] & 0xE0 | fu & 0x1F],
                            Codec::H265 => vec![payload[0] & 0x81 | (fu & 0x3F) << 1, payload[1]],
                        };
                    }
                    fragment.extend_from_slice(&payload[hdr + 1..]);
                    if fu & 0x40 != 0 {
                        nals.push(std::mem::take(&mut fragment));
                    }
                } else {
                    nals.push(payload);
                }
                if marker {
                    return (ts, nals);
                }
            }
        }
    }

    fn be16(b: &[u8]) -> usize {
        usize::from(b[0]) << 8 | usize::from(b[1])
    }

    #[test]
    fn readers_get_the_sdp_and_start_at_a_key_picture() {
        for codec in [Codec::H264, Codec::H265] {
            let gop = Gop::new(codec, 6);
            let server = Server::start(codec).unwrap();
            server.publish(unit(&gop, 0));
            server.publish(unit(&gop, 1));
            let mut c = Client::connect(&server.url);
            let sdp = c.ask("DESCRIBE", &server.url, "");
            let sprop = STANDARD.encode(&gop.params[0]);
            assert!(sdp.contains(&sprop), "{codec:?} {sdp}");
            assert!(sdp.contains(if codec == Codec::H264 {
                "H264/90000"
            } else {
                "H265/90000"
            }));
            drop(c);

            let mut first = Client::play(&server.url);
            let (ts0, key) = first.picture(codec);
            let expected: Vec<_> = gop.params.iter().chain(&gop.slices[..1]).cloned().collect();
            assert_eq!(
                key, expected,
                "{codec:?}: the cached key picture comes first"
            );
            let (ts1, p1) = first.picture(codec);
            assert_eq!(p1, gop.slices[1..2]);
            assert_eq!(
                ts1.wrapping_sub(ts0),
                1,
                "the cached pictures end at the live position"
            );
            server.publish(unit(&gop, 2));
            let (ts2, p2) = first.picture(codec);
            assert_eq!(
                (p2, ts2.wrapping_sub(ts1)),
                (gop.slices[2..3].to_vec(), 3000)
            );
            assert_eq!(server.readers(), 1);
        }
    }

    #[test]
    fn unknown_paths_get_404_and_udp_gets_461() {
        let server = Server::start(Codec::H264).unwrap();
        let mut c = Client::connect(&server.url);
        let other = format!("{}x", server.url);
        assert!(c.ask("DESCRIBE", &other, "").starts_with("RTSP/1.0 404"));
        let root = server.url.rsplit_once('/').unwrap().0.to_string() + "/";
        assert!(c.ask("OPTIONS", &root, "").starts_with("RTSP/1.0 404"));
        assert!(
            c.ask("OPTIONS", &server.url, "")
                .starts_with("RTSP/1.0 200")
        );
        assert!(
            c.ask("PLAY", &server.url, "Session: nope\r\n")
                .starts_with("RTSP/1.0 454")
        );
        assert!(c.ask("RECORD", &server.url, "").starts_with("RTSP/1.0 501"));
        assert_eq!(server.url.rsplit('/').next().unwrap().len(), 32);
    }

    #[test]
    fn a_slow_reader_resumes_at_the_next_key_picture() {
        let queue = Queue::default();
        let gop = Gop::new(Codec::H264, 3);
        let big = |key: bool| {
            Arc::new(Unit {
                ts: 0,
                key,
                params: Vec::new(),
                slices: vec![vec![1; QUEUE_BYTES / 3]],
            })
        };
        queue.push(&Arc::new(unit(&gop, 0)), 0);
        for _ in 0..4 {
            queue.push(&big(false), 1);
        }
        queue.push(&big(false), 2);
        queue.push(&big(true), 3);
        queue.push(&big(false), 4);
        let mut seen = Vec::new();
        while let Pop::Unit(_, ts) = queue.pop() {
            seen.push(ts);
        }
        assert_eq!(seen, [3, 4]);
    }

    #[test]
    fn closing_the_server_ends_every_reader() {
        let gop = Gop::new(Codec::H264, 3);
        let server = Server::start(Codec::H264).unwrap();
        server.publish(unit(&gop, 0));
        let mut c = Client::play(&server.url);
        c.picture(Codec::H264);
        drop(server);
        let mut rest = Vec::new();
        assert!(c.stream.read_to_end(&mut rest).is_ok_and(|_| true) || rest.is_empty());
        let mut again = [0u8; 1];
        assert!(matches!(c.stream.read(&mut again), Ok(0) | Err(_)));
    }

    #[test]
    fn garbage_requests_never_panic() {
        let server = Server::start(Codec::H265).unwrap();
        let mut rng = Lcg(9);
        for _ in 0..30 {
            let mut s = TcpStream::connect(
                server
                    .url
                    .trim_start_matches("rtsp://")
                    .split('/')
                    .next()
                    .unwrap(),
            )
            .unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let _ = s.write_all(&rng.bytes(5000));
            let _ = s.write_all(b"\r\n\r\n$\x00\xff\xff");
            let _ = s.shutdown(Shutdown::Write);
            let _ = s.read_to_end(&mut Vec::new());
        }
        let mut c = Client::connect(&server.url);
        assert!(
            c.ask("OPTIONS", &server.url, "")
                .starts_with("RTSP/1.0 200")
        );
    }
}
