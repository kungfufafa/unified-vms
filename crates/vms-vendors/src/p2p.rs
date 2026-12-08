//! Dahua P2P: reach a Dahua or Imou device by its serial number, username and password, the
//! way SmartPSS and DMSS do.
//!
//! The device is found through the Easy4IP P2P service, then a PTCP session (TCP carried in
//! UDP) is set up with it, directly or through the service's relay. [`Tunnel`] listens on two
//! loopback ports and carries each connection to the device's video (RTSP) and web port, so
//! the Dahua adapter and the player talk to `127.0.0.1` as if the device were on this network.
//!
//! Dahua does not publish this protocol. The exchange follows the MIT-licensed
//! reverse-engineering work in `khoanguyen-3fc/dh-p2p` and is exercised against a synthetic
//! device only (see `docs/COMPATIBILITY.md`). Like that work, PTCP here acknowledges packets
//! but does not retransmit lost ones: a lost packet ends the affected connection.
use crate::*;
use aes::Aes256;
use aes::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use md5::{Digest as _, Md5};
use parking_lot::{Condvar, Mutex};
use sha1::Sha1;
use sha2::Sha256;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

/// The P2P service a device registers with, and the client identity SmartPSS uses there.
#[derive(Clone)]
pub(crate) struct Service {
    pub server: String,
    pub username: &'static str,
    pub userkey: &'static str,
}

impl Service {
    fn easy4ip() -> Self {
        Self {
            server: "www.easy4ipcloud.com:8800".into(),
            username: "cba1b29e32cb17aa46b8ff9e73c7f40b",
            userkey: "996103384cdf19179e19243e959bbf8b",
        }
    }
}

/// Key and IV of the `<Info>` payload of `/info/device/{serial}`: fixed for every device.
const INFO_KEY: &[u8; 32] = b"kRjmsUB&ezmdGLL67H#$ojw@XflcaIaf";
const INFO_IV: &[u8; 16] = b"MydvJw*Iw1w&i^kk";
/// IV of the encrypted `LocalAddr` of an authenticated channel request.
const ADDR_IV: &[u8; 16] = b"2z52*lk9o6HRyJrf";

/// Time limit of one answer from the service.
const STEP: Duration = Duration::from_secs(4);
/// How long the device gets to answer the hole punch before the relay is used.
const PUNCH: Duration = Duration::from_secs(2);
/// How long the relay's announcement is waited for, and how often it is asked for.
const RELAY_ASK: Duration = Duration::from_millis(800);
const RELAY_ASKS: u32 = 8;
/// How long the device gets to open a port inside the session.
const BIND: Duration = Duration::from_secs(8);
const HEARTBEAT: Duration = Duration::from_secs(5);
/// A session that heard nothing for this long is dead.
const SILENCE: Duration = Duration::from_secs(25);
/// A failed handshake isn't repeated for this long: every tile retries on its own.
const BACKOFF: Duration = Duration::from_secs(5);
/// TCP bytes per PTCP packet, small enough to stay inside one unfragmented UDP datagram.
const CHUNK: usize = 1200;

const SYN: &[u8] = b"\x00\x03\x01\x00";

fn offline(detail: &str) -> VmsError {
    VmsError::device(DeviceProblem::Unreachable, detail)
}

fn protocol() -> VmsError {
    VmsError::Protocol("The P2P service returned an unexpected response".into())
}

// --- Crypto -------------------------------------------------------------------------------

/// AES-256-OFB over `data` in place (encrypting and decrypting are the same operation).
fn aes_ofb(key: &[u8; 32], iv: &[u8; 16], data: &mut [u8]) {
    let cipher = Aes256::new(GenericArray::from_slice(key));
    let mut block = GenericArray::clone_from_slice(iv);
    for chunk in data.chunks_mut(16) {
        cipher.encrypt_block(&mut block);
        for (byte, key) in chunk.iter_mut().zip(block.iter()) {
            *byte ^= key;
        }
    }
}

/// What `/info/device/{serial}` tells about the device. Old firmware reports nothing.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct DeviceInfo {
    /// Salt of the password hash; empty when the device reports none.
    salt: String,
    rtsp_port: Option<u16>,
    http_port: Option<u16>,
}

fn device_info(info: &str) -> DeviceInfo {
    let Ok(mut data) = STANDARD.decode(info.trim()) else {
        return DeviceInfo::default();
    };
    aes_ofb(INFO_KEY, INFO_IV, &mut data);
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&data) else {
        return DeviceInfo::default();
    };
    let port = |key: &str| {
        json[key]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p != 0)
    };
    DeviceInfo {
        salt: json["randsalt"]
            .as_str()
            .filter(|s| s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
            .unwrap_or_default()
            .to_string(),
        rtsp_port: port("rtspport"),
        http_port: port("httpport"),
    }
}

/// The device's password hash: `MD5("{user}:Login to {salt}:{password}")`, upper-case hex.
fn password_key(username: &str, password: &str, salt: &str) -> String {
    hex::encode_upper(Md5::digest(format!(
        "{username}:Login to {salt}:{password}"
    )))
}

/// The key that encrypts addresses of one channel request.
fn address_key(key: &str, nonce: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(key.as_bytes(), nonce.as_bytes(), 20_000, &mut out);
    out
}

fn encrypt_address(key: &str, nonce: &str, address: &str) -> String {
    let mut data = address.as_bytes().to_vec();
    aes_ofb(&address_key(key, nonce), ADDR_IV, &mut data);
    STANDARD.encode(data)
}

fn decrypt_address(key: &str, nonce: &str, address: &str) -> Option<String> {
    let mut data = STANDARD.decode(address.trim()).ok()?;
    aes_ofb(&address_key(key, nonce), ADDR_IV, &mut data);
    String::from_utf8(data).ok()
}

/// The sign-in elements of a channel request: an HMAC over nonce, time and payload.
fn device_auth(
    username: &str,
    key: &str,
    nonce: &str,
    salt: &str,
    payload: &str,
    now: i64,
) -> String {
    let mut mac =
        <Hmac<Sha256> as Mac>::new_from_slice(key.as_bytes()).expect("HMAC takes any key");
    mac.update(format!("{nonce}{now}{payload}").as_bytes());
    let auth = STANDARD.encode(mac.finalize().into_bytes());
    // A device without a salt expects no element at all, not an empty one.
    let salt = if salt.is_empty() {
        String::new()
    } else {
        format!("<RandSalt>{salt}</RandSalt>")
    };
    format!(
        "<CreateDate>{now}</CreateDate><DevAuth>{auth}</DevAuth><Nonce>{nonce}</Nonce>{salt}<UserName>{}</UserName>",
        xml_text(username)
    )
}

fn xml_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

// --- Service requests ---------------------------------------------------------------------

struct Reply {
    code: u16,
    body: String,
}

impl Reply {
    /// The text of the first `<name>` element of the body.
    fn tag(&self, name: &str) -> Option<&str> {
        let open = format!("<{name}>");
        let start = self.body.find(&open)? + open.len();
        let end = self.body[start..].find(&format!("</{name}>"))? + start;
        Some(self.body[start..end].trim())
    }

    fn address(&self, name: &str) -> VmsResult<SocketAddr> {
        self.tag(name).and_then(resolve).ok_or_else(protocol)
    }
}

fn resolve(address: &str) -> Option<SocketAddr> {
    use std::net::ToSocketAddrs;
    address.to_socket_addrs().ok()?.find(SocketAddr::is_ipv4)
}

fn parse_reply(data: &[u8]) -> Option<Reply> {
    let text = String::from_utf8_lossy(data);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut status = head.lines().next()?.splitn(3, ' ');
    if !status.next()?.starts_with("HTTP/") {
        return None;
    }
    Some(Reply {
        code: status.next()?.parse().ok()?,
        body: body.to_string(),
    })
}

/// One handshake with the service: its sockets and request counter.
struct Handshake<'a> {
    service: &'a Service,
    cseq: u32,
}

impl Handshake<'_> {
    fn send(
        &mut self,
        socket: &UdpSocket,
        to: SocketAddr,
        path: &str,
        body: &str,
    ) -> VmsResult<()> {
        self.cseq += 1;
        let nonce = rand::random::<u32>() >> 1;
        let created = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let digest = STANDARD.encode(Sha1::digest(format!(
            "{nonce}{created}DHP2P:{}:{}",
            self.service.username, self.service.userkey
        )));
        let mut request = format!(
            "{} {path} HTTP/1.1\r\nCSeq: {}\r\nAuthorization: WSSE profile=\"UsernameToken\"\r\n\
             X-WSSE: UsernameToken Username=\"{}\", PasswordDigest=\"{digest}\", Nonce=\"{nonce}\", Created=\"{created}\"\r\n",
            if body.is_empty() { "DHGET" } else { "DHPOST" },
            self.cseq,
            self.service.username,
        );
        if !body.is_empty() {
            request.push_str(&format!(
                "Content-Type: \r\nContent-Length: {}\r\n",
                body.len()
            ));
        }
        request.push_str("\r\n");
        request.push_str(body);
        tracing::debug!(%to, path = %path.split('/').take(3).collect::<Vec<_>>().join("/"), "p2p request");
        #[cfg(test)]
        if std::env::var_os("VMS_P2P_TRACE").is_some() {
            eprintln!(">>> {:.3} {to}\n{request}\n", trace_clock());
        }
        socket
            .send_to(request.as_bytes(), to)
            .map(drop)
            .map_err(|_| offline("Could not send to the P2P service"))
    }

    /// The next answer on `socket` that isn't a provisional one (`100 Trying`).
    fn read(&self, socket: &UdpSocket) -> VmsResult<Reply> {
        self.read_within(socket, STEP)
    }

    fn read_within(&self, socket: &UdpSocket, wait: Duration) -> VmsResult<Reply> {
        let deadline = Instant::now() + wait;
        let mut buf = [0u8; 4096];
        loop {
            let n = recv(socket, &mut buf, deadline)
                .ok_or_else(|| offline("The P2P service didn't answer in time"))?;
            #[cfg(test)]
            if std::env::var_os("VMS_P2P_TRACE").is_some() {
                eprintln!(
                    "<<< {:.3}\n{}\n",
                    trace_clock(),
                    String::from_utf8_lossy(&buf[..n])
                );
            }
            if let Some(reply) = parse_reply(&buf[..n])
                && reply.code >= 200
            {
                return Ok(reply);
            }
        }
    }

    fn ask(
        &mut self,
        socket: &UdpSocket,
        to: SocketAddr,
        path: &str,
        body: &str,
    ) -> VmsResult<Reply> {
        // A request or its answer that got lost is asked again rather than waited out.
        let mut answer = Err(offline("The P2P service didn't answer in time"));
        for _ in 0..3 {
            self.send(socket, to, path, body)?;
            answer = self.read_within(socket, STEP / 3);
            if answer.is_ok() {
                break;
            }
        }
        let reply = answer?;
        if reply.code >= 400 {
            return Err(protocol());
        }
        Ok(reply)
    }
}

/// Receives one datagram before `deadline`; `None` when none came.
fn recv(socket: &UdpSocket, buf: &mut [u8], deadline: Instant) -> Option<usize> {
    let left = deadline.checked_duration_since(Instant::now())?;
    socket
        .set_read_timeout(Some(left.max(Duration::from_millis(1))))
        .ok()?;
    socket.recv_from(buf).ok().map(|(n, _)| n)
}

fn udp() -> VmsResult<UdpSocket> {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .map_err(|e| VmsError::Network(format!("cannot open a UDP socket: {e}")))
}

/// `port` and `ip` as the hole punch carries them: every bit inverted.
fn inverted_address(address: SocketAddrV4) -> Vec<u8> {
    let mut bytes = address.port().to_be_bytes().to_vec();
    bytes.extend_from_slice(&address.ip().octets());
    bytes.iter().map(|b| !b).collect()
}

// --- PTCP ---------------------------------------------------------------------------------

#[derive(Default)]
struct Counters {
    sent: u32,
    recv: u32,
    count: u32,
    id: u32,
    rmid: u32,
}

impl Counters {
    /// The packet that carries `body`, counted as sent.
    fn packet(&mut self, body: &[u8]) -> Vec<u8> {
        let pid = if body == SYN {
            0x0002_FFFF
        } else {
            0x0000_FFFFu32.wrapping_sub(self.count)
        };
        let packet = self.frame(self.sent, pid, body);
        self.sent = self.sent.wrapping_add(body.len() as u32);
        if !body.is_empty() && body != SYN {
            self.count = self.count.wrapping_add(1);
        }
        packet
    }

    /// A packet for `body` at stream offset `sent`, acknowledging what was received so far.
    fn frame(&mut self, sent: u32, pid: u32, body: &[u8]) -> Vec<u8> {
        let mut packet = Vec::with_capacity(24 + body.len());
        packet.extend_from_slice(b"PTCP");
        for field in [sent, self.recv, pid, self.id, self.rmid] {
            packet.extend_from_slice(&field.to_be_bytes());
        }
        packet.extend_from_slice(body);
        self.id = self.id.wrapping_add(1);
        packet
    }

    /// Counts a received packet and returns its body; `None` for anything that isn't PTCP.
    fn accept<'d>(&mut self, data: &'d [u8]) -> Option<&'d [u8]> {
        if data.len() < 24 || &data[..4] != b"PTCP" {
            return None;
        }
        if out_of_band(data) {
            return Some(&[]);
        }
        self.rmid = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let body = &data[24..];
        self.recv = self.recv.wrapping_add(body.len() as u32);
        Some(body)
    }
}

/// A notice outside the byte stream: its packet id carries a flag in the top byte, and its
/// body takes no room in the stream (the next packet has the same offset).
fn out_of_band(packet: &[u8]) -> bool {
    packet.get(12).is_some_and(|flag| *flag != 0)
}

/// Seconds since the first traced line.
#[cfg(test)]
fn trace_clock() -> f32 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f32()
}

#[cfg(test)]
fn trace_packet(direction: &str, packet: &[u8]) {
    if std::env::var_os("VMS_P2P_TRACE").is_some() && packet.len() >= 24 {
        let f = |at| be32(packet, at).unwrap_or(0);
        let body = &packet[24..];
        eprintln!(
            "{direction} sent={:<6} recv={:<6} pid={:08x} lmid={:<4} rmid={:<4} len={:<5} {}",
            f(4),
            f(8),
            f(12),
            f(16),
            f(20),
            body.len(),
            body.iter()
                .take(20)
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
    }
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at + 4)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// A PTCP link while it is being set up: one socket, one peer, blocking.
struct Link {
    socket: UdpSocket,
    peer: SocketAddr,
    counters: Counters,
}

impl Link {
    fn send(&mut self, body: &[u8]) -> VmsResult<()> {
        let packet = self.counters.packet(body);
        self.socket
            .send_to(&packet, self.peer)
            .map(drop)
            .map_err(|_| offline("Could not send to the device"))
    }

    /// The next PTCP body before `deadline`; other datagrams are skipped.
    fn read(&mut self, deadline: Instant) -> VmsResult<Vec<u8>> {
        let mut buf = [0u8; 4096];
        loop {
            let n = recv(&self.socket, &mut buf, deadline)
                .ok_or_else(|| offline("The device didn't answer over P2P in time"))?;
            if let Some(body) = self.counters.accept(&buf[..n]) {
                return Ok(body.to_vec());
            }
        }
    }

    /// The next body that isn't a bare acknowledgement.
    fn read_body(&mut self) -> VmsResult<Vec<u8>> {
        let deadline = Instant::now() + STEP;
        loop {
            let body = self.read(deadline)?;
            if !body.is_empty() {
                return Ok(body);
            }
        }
    }

    /// Opens the link: SYN, answered by the peer's SYN.
    fn sync(&mut self) -> VmsResult<()> {
        let packet = self.counters.packet(SYN);
        let mut buf = [0u8; 4096];
        for _ in 0..4 {
            self.socket
                .send_to(&packet, self.peer)
                .map_err(|_| offline("Could not send to the device"))?;
            let deadline = Instant::now() + Duration::from_millis(1500);
            while let Some(n) = recv(&self.socket, &mut buf, deadline) {
                if self.counters.accept(&buf[..n]).is_some() {
                    return Ok(());
                }
            }
        }
        Err(offline("The device didn't answer over P2P in time"))
    }
}

/// A body sent and not acknowledged yet.
struct Unacked {
    offset: u32,
    pid: u32,
    body: Vec<u8>,
    sent_at: Instant,
    tries: u32,
}

/// Both directions of an established session: PTCP is a byte stream, so every body has an
/// offset (`sent`), the peer acknowledges the bytes it has (`recv`), and what goes missing is
/// sent again.
struct Flow {
    counters: Counters,
    /// Bodies the peer hasn't acknowledged, oldest first.
    unacked: VecDeque<Unacked>,
    /// Bodies that arrived ahead of a missing one, by offset.
    ahead: BTreeMap<u32, Vec<u8>>,
    /// How many bodies arrived ahead of a missing one, and how many arrived twice.
    early: u64,
    repeated: u64,
}

/// First wait before a body is sent again; doubles up to [`RESEND_MAX`].
const RESEND: Duration = Duration::from_millis(400);
const RESEND_MAX: Duration = Duration::from_secs(3);
/// A body the peer never acknowledges ends the session after this many tries.
const RESEND_TRIES: u32 = 10;
/// Bodies kept while waiting for a missing one.
const AHEAD_MAX: usize = 512;

impl Flow {
    /// Takes one datagram: notes what the peer acknowledged and returns the bodies that are
    /// next in the stream, in order, with whether an acknowledgement is due. `None` for
    /// anything that isn't PTCP.
    fn receive(&mut self, data: &[u8]) -> Option<(Vec<Vec<u8>>, bool)> {
        if data.len() < 24 || &data[..4] != b"PTCP" {
            return None;
        }
        let (offset, acked) = (be32(data, 4)?, be32(data, 8)?);
        while let Some(first) = self.unacked.front() {
            let end = first.offset.wrapping_add(first.body.len() as u32);
            if (acked.wrapping_sub(end) as i32) < 0 {
                break;
            }
            self.unacked.pop_front();
        }
        let body = &data[24..];
        if body.is_empty() || out_of_band(data) {
            return Some((Vec::new(), false));
        }
        self.counters.rmid = be32(data, 16)?;
        let mut ready = Vec::new();
        match offset.wrapping_sub(self.counters.recv) as i32 {
            0 => {
                self.counters.recv = self.counters.recv.wrapping_add(body.len() as u32);
                ready.push(body.to_vec());
                while let Some(next) = self.ahead.remove(&self.counters.recv) {
                    self.counters.recv = self.counters.recv.wrapping_add(next.len() as u32);
                    ready.push(next);
                }
            }
            // Ahead of a missing body: kept, and the acknowledgement asks for the gap.
            gap if gap > 0 && self.ahead.len() < AHEAD_MAX => {
                self.early += 1;
                self.ahead.entry(offset).or_insert_with(|| body.to_vec());
            }
            // Seen before, or more held back than there is room for: acknowledged again.
            _ => self.repeated += 1,
        }
        Some((ready, true))
    }

    /// The packet for a new body, remembered until the peer acknowledges it.
    fn send(&mut self, body: &[u8]) -> Vec<u8> {
        let (offset, count) = (self.counters.sent, self.counters.count);
        let packet = self.counters.packet(body);
        if !body.is_empty() {
            self.unacked.push_back(Unacked {
                offset,
                pid: 0x0000_FFFFu32.wrapping_sub(count),
                body: body.to_vec(),
                sent_at: Instant::now(),
                tries: 0,
            });
        }
        packet
    }

    /// The oldest unacknowledged body again, when it is due. `Err` once it was tried too
    /// often.
    fn resend(&mut self) -> Result<Option<Vec<u8>>, ()> {
        let Some(first) = self.unacked.front_mut() else {
            return Ok(None);
        };
        let wait = (RESEND * 2u32.saturating_pow(first.tries)).min(RESEND_MAX);
        if first.sent_at.elapsed() < wait {
            return Ok(None);
        }
        if first.tries >= RESEND_TRIES {
            return Err(());
        }
        first.tries += 1;
        first.sent_at = Instant::now();
        let (offset, pid, body) = (first.offset, first.pid, first.body.clone());
        Ok(Some(self.counters.frame(offset, pid, &body)))
    }
}

/// One TCP connection carried in the session.
struct Realm {
    stream: TcpStream,
    /// `Some(true)` once the device opened the port, `Some(false)` when it refused or closed.
    open: Arc<(Mutex<Option<bool>>, Condvar)>,
    /// What the device sent, on its way to `stream`: written by the connection's own thread,
    /// so a reader that stopped reading holds up nothing else in the session.
    inbox: mpsc::Sender<Vec<u8>>,
    /// Bytes waiting in `inbox`, and all bytes the device sent.
    waiting: Arc<AtomicUsize>,
    received: Arc<AtomicUsize>,
}

impl Realm {
    /// Closes the connection once what the device already sent has been written: an empty
    /// body tells the writing thread to finish.
    fn end(self) {
        if self.inbox.send(Vec::new()).is_err() {
            let _ = self.stream.shutdown(Shutdown::Both);
        }
        *self.open.0.lock() = Some(false);
        self.open.1.notify_all();
    }
}

/// A connection whose reader is this far behind is closed.
const WAITING_MAX: usize = 8 << 20;
/// Pause after a connection is opened before the next one is: a recorder asked for many
/// video connections at once refuses some of them.
const OPEN_GAP: Duration = Duration::from_millis(120);

/// An established PTCP session with the device (or the relay in front of it).
struct Session {
    socket: UdpSocket,
    peer: SocketAddr,
    flow: Mutex<Flow>,
    realms: Mutex<HashMap<u32, Realm>>,
    /// Held while a connection is being opened, so they open one after another.
    opening: Mutex<()>,
    alive: AtomicBool,
}

impl Session {
    fn start(link: Link) -> VmsResult<Arc<Self>> {
        let session = Arc::new(Self {
            socket: link.socket,
            peer: link.peer,
            flow: Mutex::new(Flow {
                counters: link.counters,
                unacked: VecDeque::new(),
                ahead: BTreeMap::new(),
                early: 0,
                repeated: 0,
            }),
            realms: Mutex::new(HashMap::new()),
            opening: Mutex::new(()),
            alive: AtomicBool::new(true),
        });
        // Video arrives in bursts; a small buffer loses what the reader is a moment late for.
        let _ = socket2::SockRef::from(&session.socket).set_recv_buffer_size(4 << 20);
        let reader = session.clone();
        std::thread::Builder::new()
            .name("p2p-session".into())
            .spawn(move || reader.run())
            .map_err(|e| VmsError::Internal(format!("cannot start the P2P session: {e}")))?;
        Ok(session)
    }

    fn alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// Sends one body. Counting and sending happen under one lock, so packets leave in order.
    fn send(&self, body: &[u8]) -> bool {
        let mut flow = self.flow.lock();
        let packet = flow.send(body);
        #[cfg(test)]
        trace_packet("->", &packet);
        // A datagram that doesn't leave now is sent again like one lost on the way.
        let _ = self.socket.send_to(&packet, self.peer);
        self.alive()
    }

    fn control(&self, kind: u8, realm: u32, data: &[u8]) -> bool {
        let mut body = vec![kind, 0, 0, 0];
        body.extend_from_slice(&realm.to_be_bytes());
        body.extend_from_slice(&[0; 4]);
        body.extend_from_slice(data);
        self.send(&body)
    }

    fn payload(&self, realm: u32, data: &[u8]) -> bool {
        let mut body = (0x1000_0000u32 | data.len() as u32).to_be_bytes().to_vec();
        body.extend_from_slice(&realm.to_be_bytes());
        body.extend_from_slice(&[0; 4]);
        body.extend_from_slice(data);
        self.send(&body)
    }

    fn close(&self) {
        self.alive.store(false, Ordering::SeqCst);
        for (_, realm) in self.realms.lock().drain() {
            realm.end();
        }
    }

    fn drop_realm(&self, id: u32) {
        if let Some(realm) = self.realms.lock().remove(&id) {
            realm.end();
        }
    }

    /// Reads the session until it dies: acknowledges, hands data to its connection and
    /// sends the heartbeat.
    fn run(&self) {
        let mut buf = vec![0u8; 65_536];
        let mut heard = Instant::now();
        let mut beat = Instant::now();
        // What the last ten seconds carried, for the log: says whether video is held up by
        // the path (bodies out of order or sent again) or by nothing arriving at all.
        let (mut noted, mut bytes, mut resent, mut slowest) =
            (Instant::now(), 0usize, 0u32, Duration::ZERO);
        let _ = self
            .socket
            .set_read_timeout(Some(Duration::from_millis(100)));
        while self.alive() {
            if beat.elapsed() >= HEARTBEAT {
                beat = Instant::now();
                self.control(0x13, 0, &[]);
            }
            if noted.elapsed() >= Duration::from_secs(10) {
                let (early, repeated) = {
                    let mut flow = self.flow.lock();
                    (
                        std::mem::take(&mut flow.early),
                        std::mem::take(&mut flow.repeated),
                    )
                };
                if bytes > 0 {
                    tracing::info!(
                        peer = %self.peer,
                        kbps = bytes * 8 / 1000 / noted.elapsed().as_secs().max(1) as usize,
                        early,
                        repeated,
                        resent,
                        connections = self.realms.lock().len(),
                        longest_gap_ms = slowest.as_millis() as u64,
                        "p2p session"
                    );
                }
                (noted, bytes, resent, slowest) = (Instant::now(), 0, 0, Duration::ZERO);
            }
            match self.flow.lock().resend() {
                Ok(Some(packet)) => {
                    resent += 1;
                    #[cfg(test)]
                    trace_packet("=>", &packet);
                    let _ = self.socket.send_to(&packet, self.peer);
                }
                Ok(None) => {}
                Err(()) => break,
            }
            let Ok((n, _)) = self.socket.recv_from(&mut buf) else {
                if heard.elapsed() >= SILENCE {
                    break;
                }
                continue;
            };
            #[cfg(test)]
            trace_packet("<-", &buf[..n]);
            let bodies = {
                let mut flow = self.flow.lock();
                let Some((bodies, acknowledge)) = flow.receive(&buf[..n]) else {
                    continue;
                };
                if acknowledge {
                    let ack = flow.counters.packet(&[]);
                    #[cfg(test)]
                    trace_packet("->", &ack);
                    let _ = self.socket.send_to(&ack, self.peer);
                }
                bodies
            };
            if !bodies.is_empty() {
                slowest = slowest.max(heard.elapsed());
            }
            heard = Instant::now();
            for body in &bodies {
                bytes += body.len();
                self.deliver(body);
            }
        }
        self.close();
    }

    /// Hands one received body to the connection it belongs to.
    fn deliver(&self, body: &[u8]) {
        let (Some(kind), Some(realm)) = (body.first().copied(), be32(body, 4)) else {
            return;
        };
        let data = body.get(12..).unwrap_or_default();
        match kind {
            0x10 => {
                let delivered = self.realms.lock().get(&realm).is_some_and(|r| {
                    r.received.fetch_add(data.len(), Ordering::Relaxed);
                    data.is_empty()
                        || (r.waiting.fetch_add(data.len(), Ordering::Relaxed) < WAITING_MAX
                            && r.inbox.send(data.to_vec()).is_ok())
                });
                if !delivered {
                    self.drop_realm(realm);
                    self.control(0x12, realm, b"DISC");
                }
            }
            0x12 if data.starts_with(b"CONN") => {
                if let Some(r) = self.realms.lock().get(&realm) {
                    *r.open.0.lock() = Some(true);
                    r.open.1.notify_all();
                }
            }
            0x12 => self.drop_realm(realm),
            _ => {}
        }
    }

    /// Carries `stream` to `port` of the device until either side closes.
    fn carry(self: &Arc<Self>, mut stream: TcpStream, port: u16) {
        let (Ok(mut writer), Ok(closer)) = (stream.try_clone(), stream.try_clone()) else {
            return;
        };
        let _ = writer.set_write_timeout(Some(Duration::from_secs(15)));
        let began = Instant::now();
        let realm = rand::random::<u32>();
        let open = Arc::new((Mutex::new(None), Condvar::new()));
        let (inbox, outbox) = mpsc::channel::<Vec<u8>>();
        let waiting = Arc::new(AtomicUsize::new(0));
        let received = Arc::new(AtomicUsize::new(0));
        self.realms.lock().insert(
            realm,
            Realm {
                stream: closer,
                open: open.clone(),
                inbox,
                waiting: waiting.clone(),
                received: received.clone(),
            },
        );
        // Ends when the connection is dropped from the session, or its reader is gone.
        let _ = std::thread::Builder::new()
            .name("p2p-write".into())
            .spawn(move || {
                for data in outbox {
                    if data.is_empty() || writer.write_all(&data).is_err() {
                        break;
                    }
                    waiting.fetch_sub(data.len(), Ordering::Relaxed);
                }
                let _ = writer.shutdown(Shutdown::Both);
            });
        let mut bind = u32::from(port).to_be_bytes().to_vec();
        bind.extend_from_slice(&[127, 0, 0, 1]);
        let opened = {
            let _turn = self.opening.lock();
            self.control(0x11, realm, &bind);
            let opened = {
                let mut state = open.0.lock();
                if state.is_none() {
                    open.1.wait_for(&mut state, BIND);
                }
                *state == Some(true)
            };
            std::thread::sleep(OPEN_GAP);
            opened
        };
        let mut sent = 0usize;
        if opened {
            let mut buf = [0u8; CHUNK];
            while self.alive() {
                match stream.read(&mut buf) {
                    Ok(n) if n > 0 => {
                        sent += n;
                        if !self.payload(realm, &buf[..n]) {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        }
        // Still in the session: this side ended it. Gone already: the device did.
        let ours = self.realms.lock().contains_key(&realm);
        if ours {
            self.control(0x12, realm, b"DISC");
        }
        self.drop_realm(realm);
        tracing::debug!(
            port,
            opened,
            closed_by = if ours { "app" } else { "device" },
            sent,
            received = received.load(Ordering::Relaxed),
            ms = began.elapsed().as_millis() as u64,
            "p2p connection"
        );
    }
}

// --- Handshake ----------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Route {
    /// Straight to the device through a punched hole.
    Direct,
    /// Through the service's relay, for networks where the hole punch fails.
    Relay,
}

enum Failure {
    /// The device wants the username and password for the channel.
    AuthRequired,
    Error(VmsError),
}

impl From<VmsError> for Failure {
    fn from(e: VmsError) -> Self {
        Self::Error(e)
    }
}

struct Connected {
    link: Link,
    info: DeviceInfo,
    /// The route the link ended up on.
    route: Route,
}

/// One attempt to reach `serial`. `credential` signs the channel request when given.
fn connect(
    service: &Service,
    serial: &str,
    credential: Option<&DeviceCredential>,
    route: Route,
) -> Result<Connected, Failure> {
    let main = resolve(&service.server)
        .ok_or_else(|| offline("Could not find the Dahua P2P service. Check the internet"))?;
    let mut hs = Handshake { service, cseq: 0 };
    let control = udp()?;
    hs.ask(&control, main, "/probe/p2psrv", "")
        .map_err(|_| offline("Could not reach the Dahua P2P service. Check the internet"))?;
    hs.send(&control, main, &format!("/online/p2psrv/{serial}"), "")?;
    let found = hs.read(&control)?;
    if found.code >= 400 {
        return Err(offline(
            "The device is not online on Dahua P2P. Check the serial number, that the device is powered and that P2P is on",
        )
        .into());
    }
    let p2psrv = found.address("US")?;

    let probe = udp()?;
    hs.send(&probe, p2psrv, &format!("/probe/device/{serial}"), "")?;
    if hs.read(&probe)?.code >= 400 {
        return Err(offline(
            "The device is not online on Dahua P2P. Check that it is powered and connected to the internet",
        )
        .into());
    }
    // Only the salt and the ports come from here: a service that won't answer doesn't end
    // the handshake.
    hs.send(&probe, p2psrv, &format!("/info/device/{serial}"), "")?;
    let info = match hs.read(&probe) {
        Ok(reply) if reply.code < 300 => reply.tag("Info").map(device_info).unwrap_or_default(),
        _ => DeviceInfo::default(),
    };

    let relay = hs
        .ask(&control, main, "/online/relay", "")?
        .address("Address")?;

    // The channel request and everything sent to the device later leave from one port.
    let device = udp()?;
    let local = format!(
        "127.0.0.1:{}",
        device.local_addr().map(|a| a.port()).unwrap_or(0)
    );
    let identify: [u8; 8] = rand::random();
    let identify_text = identify
        .iter()
        .map(|b| format!("{b:x}"))
        .collect::<Vec<_>>()
        .join(" ");
    let signed = credential.map(|c| {
        let key = password_key(&c.username, c.password.expose(), &info.salt);
        let nonce = (rand::random::<u32>() >> 1).to_string();
        (c.username.as_str(), key, nonce)
    });
    let (auth, address) = match &signed {
        Some((username, key, nonce)) => {
            let local = encrypt_address(key, nonce, &local);
            (
                device_auth(
                    username,
                    key,
                    nonce,
                    &info.salt,
                    &local,
                    Utc::now().timestamp(),
                ),
                format!("<IpEncrptV2>true</IpEncrptV2><LocalAddr>{local}</LocalAddr>"),
            )
        }
        None => (
            String::new(),
            format!("<IpEncrpt>true</IpEncrpt><LocalAddr>{local}</LocalAddr>"),
        ),
    };
    hs.send(
        &device,
        main,
        &format!("/device/{serial}/p2p-channel"),
        &format!(
            "<body>{auth}<Identify>{identify_text}</Identify>{address}<version>5.0.0</version></body>"
        ),
    )?;

    let agent_reply = hs.ask(&control, relay, "/relay/agent", "")?;
    let token = agent_reply.tag("Token").ok_or_else(protocol)?.to_string();
    let agent_text = agent_reply.tag("Agent").ok_or_else(protocol)?.to_string();
    let agent = resolve(&agent_text).ok_or_else(protocol)?;
    if !token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(protocol().into());
    }
    hs.ask(
        &control,
        agent,
        &format!("/relay/start/{token}"),
        "<body><Client>:0</Client></body>",
    )?;

    let channel = hs.read(&device)?;
    match channel.code {
        401 | 403 if signed.is_none() => return Err(Failure::AuthRequired),
        401 | 403 => {
            return Err(VmsError::device(
                DeviceProblem::CredentialsRejected { tries_left: None },
                "the device refused the username or password for P2P",
            )
            .into());
        }
        code if code >= 400 => {
            return Err(offline(
                "The device didn't accept the P2P connection. Check that it is online",
            )
            .into());
        }
        _ => {}
    }
    let public = channel.address("PubAddr")?;
    let device_local = match (&signed, channel.tag("LocalAddr")) {
        (Some((_, key, _)), Some(local)) => channel
            .tag("Nonce")
            .and_then(|nonce| decrypt_address(key, nonce, local)),
        (None, Some(local)) => Some(local.to_string()),
        (_, None) => None,
    };
    let relay_auth = match (&signed, channel.tag("Nonce")) {
        (Some((username, key, _)), Some(nonce)) => {
            device_auth(username, key, nonce, &info.salt, "", Utc::now().timestamp())
        }
        _ => String::new(),
    };

    let SocketAddr::V4(public_v4) = public else {
        return Err(protocol().into());
    };
    let relay_body = format!("<body>{relay_auth}<agentAddr>{agent_text}</agentAddr></body>");
    // The hole punch runs while the relay is set up, so a network that lets no direct path
    // through costs no extra wait: the relayed link is ready when the punch gives up.
    let (relayed, punched) = std::thread::scope(|scope| {
        let punching = (route == Route::Direct).then(|| {
            scope.spawn(|| {
                punch(
                    &device,
                    public,
                    public_v4,
                    device_local.as_deref(),
                    &identify,
                    signed.is_some(),
                )
            })
        });
        // The agent announces the relayed device once the device joined it, a second or
        // three later. Announcements sent before that go missing, so it is asked for again
        // soon rather than waited for.
        let relayed = (|| -> VmsResult<Link> {
            let mut announced = false;
            for _ in 0..RELAY_ASKS {
                hs.send(
                    &control,
                    main,
                    &format!("/device/{serial}/relay-channel"),
                    &relay_body,
                )?;
                if hs
                    .read_within(&control, RELAY_ASK)
                    .is_ok_and(|reply| reply.code < 400)
                {
                    announced = true;
                    break;
                }
            }
            if !announced {
                return Err(offline("The device didn't join the P2P relay in time"));
            }
            let mut relayed = Link {
                socket: control.try_clone().map_err(|_| protocol())?,
                peer: agent,
                counters: Counters::default(),
            };
            relayed.sync()?;
            Ok(relayed)
        })();
        let punched = punching.is_some_and(|p| p.join().unwrap_or(false));
        (relayed, punched)
    });
    let mut relayed = relayed?;
    if !punched {
        return Ok(Connected {
            link: relayed,
            info,
            route: Route::Relay,
        });
    }

    // The device signs the direct link through the relayed one, which carries no session
    // after that (seen on a real recorder).
    relayed.send(b"\x17\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00")?;
    let sign = relayed
        .read_body()?
        .get(12..)
        .ok_or_else(protocol)?
        .to_vec();
    relayed.send(&[])?;

    let mut link = Link {
        socket: device,
        peer: public,
        counters: Counters::default(),
    };
    link.sync()?;
    let mut hello = b"\x19\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00".to_vec();
    hello.extend_from_slice(&sign);
    link.send(&hello)?;
    if link.read_body()?.first() != Some(&0x1a) {
        return Err(protocol().into());
    }
    link.send(b"\x1b\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00")?;
    Ok(Connected {
        link,
        info,
        route: Route::Direct,
    })
}

/// Opens the path to the device's public address: a binding request and answer in the
/// service's own (bit-inverted STUN) form.
fn punch(
    socket: &UdpSocket,
    to: SocketAddr,
    public: SocketAddrV4,
    device_local: Option<&str>,
    identify: &[u8; 8],
    signed: bool,
) -> bool {
    let cookie: [u8; 4] = rand::random();
    let transaction: [u8; 12] = rand::random();
    let identify: Vec<u8> = identify.iter().map(|b| !b).collect();
    let message = |kind: &[u8], transaction: &[u8], role: &[u8], tail: &[u8]| {
        [
            kind,
            &cookie,
            transaction,
            role,
            &identify,
            b"\xff\xfb\xff\xf7\xff\xfe",
            tail,
        ]
        .concat()
    };
    let request = message(
        b"\xff\xfe\xff\xe7",
        &transaction,
        b"\x7f\xd5\xff\xf7",
        &inverted_address(public),
    );
    let mut buf = [0u8; 4096];
    let deadline = Instant::now() + PUNCH;
    let mut answer = None;
    while answer.is_none() && Instant::now() < deadline {
        let _ = socket.send_to(&request, to);
        // Often: each side's request only gets through once the other's opened its NAT.
        let wait = (Instant::now() + Duration::from_millis(150)).min(deadline);
        if let Some(n) = recv(socket, &mut buf, wait)
            && n >= 20
        {
            answer = Some(buf[8..20].to_vec());
        }
    }
    let Some(theirs) = answer else {
        return false;
    };
    let local = device_local
        .and_then(|a| a.parse::<SocketAddrV4>().ok())
        .unwrap_or(public);
    let _ = socket.send_to(
        &message(
            b"\xfe\xfe\xff\xe7",
            &theirs,
            b"\x7f\xd6\xff\xf7",
            &inverted_address(local),
        ),
        to,
    );
    if signed {
        let _ = recv(socket, &mut buf, Instant::now() + Duration::from_secs(1));
        let confirm = message(
            b"\xfe\xfe\xff\xf3",
            &theirs,
            b"\x7f\xd6\xff\xf7",
            b"\xa8\x13\x3f\x57\xfe\x37",
        );
        for _ in 0..5 {
            let _ = socket.send_to(&confirm, to);
        }
    }
    // The rest of the exchange repeats itself; let it settle before PTCP starts.
    for _ in 0..5 {
        if recv(
            socket,
            &mut buf,
            Instant::now() + Duration::from_millis(300),
        )
        .is_none()
        {
            break;
        }
    }
    true
}

// --- Tunnel -------------------------------------------------------------------------------

struct State {
    session: Option<Arc<Session>>,
    credential: Option<DeviceCredential>,
    /// The device asked for the username and password last time.
    signs: bool,
    route: Route,
    info: DeviceInfo,
    /// The last failure and when: not repeated within [`BACKOFF`], and a refused password
    /// isn't sent again at all until it changes.
    failed: Option<(Instant, VmsError)>,
}

/// The loopback ports that lead to one device, for as long as the app runs.
pub(crate) struct Tunnel {
    serial: String,
    service: Service,
    pub rtsp_port: u16,
    pub http_port: u16,
    state: Mutex<State>,
}

#[derive(Clone, Copy)]
enum Target {
    Rtsp,
    Http,
}

fn refused(e: &VmsError) -> bool {
    matches!(
        e.device_problem(),
        DeviceProblem::CredentialsRejected { .. } | DeviceProblem::Locked { .. }
    )
}

impl Tunnel {
    pub(crate) fn open(serial: &str, service: Service) -> VmsResult<Arc<Self>> {
        let listen = || {
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .and_then(|l| l.local_addr().map(|a| (l, a.port())))
                .map_err(|e| VmsError::Network(format!("cannot open a local port: {e}")))
        };
        let (rtsp, rtsp_port) = listen()?;
        let (http, http_port) = listen()?;
        let tunnel = Arc::new(Self {
            serial: serial.to_string(),
            service,
            rtsp_port,
            http_port,
            state: Mutex::new(State {
                session: None,
                credential: None,
                signs: false,
                route: Route::Direct,
                info: DeviceInfo::default(),
                failed: None,
            }),
        });
        for (listener, target) in [(rtsp, Target::Rtsp), (http, Target::Http)] {
            let tunnel = tunnel.clone();
            std::thread::Builder::new()
                .name("p2p-tunnel".into())
                .spawn(move || tunnel.serve(listener, target))
                .map_err(|e| VmsError::Internal(format!("cannot start the P2P tunnel: {e}")))?;
        }
        Ok(tunnel)
    }

    fn serve(self: Arc<Self>, listener: TcpListener, target: Target) {
        for stream in listener.incoming().flatten() {
            let tunnel = self.clone();
            let _ = std::thread::Builder::new()
                .name("p2p-conn".into())
                .spawn(move || {
                    let _ = stream.set_nodelay(true);
                    if let Ok((session, info)) = tunnel.session(None) {
                        let port = match target {
                            Target::Rtsp => info.rtsp_port.unwrap_or(554),
                            Target::Http => info.http_port.unwrap_or(80),
                        };
                        session.carry(stream, port);
                    }
                });
        }
    }

    /// A connection to `port` of the device, carried over the running session.
    #[cfg(test)]
    pub(crate) fn dial(&self, port: u16) -> VmsResult<TcpStream> {
        let (session, _) = self.session(None)?;
        let local = |e: std::io::Error| VmsError::Network(format!("cannot open a local port: {e}"));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(local)?;
        let ours = TcpStream::connect(listener.local_addr().map_err(local)?).map_err(local)?;
        let (theirs, _) = listener.accept().map_err(local)?;
        let _ = ours.set_nodelay(true);
        let _ = theirs.set_nodelay(true);
        std::thread::Builder::new()
            .name("p2p-conn".into())
            .spawn(move || session.carry(theirs, port))
            .map_err(|e| VmsError::Internal(format!("cannot start the P2P connection: {e}")))?;
        Ok(ours)
    }

    /// Whether the device reports a web port, or reports nothing about its ports.
    pub(crate) fn has_web_port(&self) -> bool {
        let state = self.state.lock();
        state.info == DeviceInfo::default() || state.info.http_port.is_some()
    }

    /// Makes sure a session with the device is up, signing in with `credential`.
    pub(crate) fn connect(&self, credential: &DeviceCredential) -> VmsResult<()> {
        self.session(Some(credential)).map(drop)
    }

    /// [`Tunnel::connect`] for a connection check a person asked for: an earlier failure,
    /// a refused password included, doesn't stand in for the device's answer.
    pub(crate) fn check(&self, credential: &DeviceCredential) -> VmsResult<()> {
        self.state.lock().failed = None;
        self.connect(credential)
    }

    /// The running session, set up first when there is none. `credential` replaces the one
    /// used so far; connections arriving on the loopback ports reuse the last one.
    fn session(
        &self,
        credential: Option<&DeviceCredential>,
    ) -> VmsResult<(Arc<Session>, DeviceInfo)> {
        // Held through the handshake: everyone else waits for its outcome.
        let mut state = self.state.lock();
        if let Some(given) = credential
            && state.credential.as_ref() != Some(given)
        {
            state.credential = Some(given.clone());
            state.failed = None;
            if let Some(old) = state.session.take() {
                old.close();
            }
        }
        if let Some(session) = state.session.as_ref().filter(|s| s.alive()) {
            return Ok((session.clone(), state.info.clone()));
        }
        state.session = None;
        if let Some((at, e)) = &state.failed
            && (refused(e) || at.elapsed() < BACKOFF)
        {
            return Err(e.clone());
        }
        let Some(cred) = state.credential.clone() else {
            return Err(VmsError::device(
                DeviceProblem::PasswordMissing,
                "no password is known for this device yet",
            ));
        };
        let began = Instant::now();
        match self.handshake(&mut state, &cred) {
            Ok(connected) => {
                tracing::info!(
                    route = ?connected.route,
                    took_ms = began.elapsed().as_millis() as u64,
                    "p2p session opened"
                );
                state.failed = None;
                state.info = connected.info;
                let session = Session::start(connected.link)?;
                state.session = Some(session.clone());
                Ok((session, state.info.clone()))
            }
            Err(e) => {
                state.failed = Some((Instant::now(), e.clone()));
                Err(e)
            }
        }
    }

    /// Tries the route and sign-in that worked last, then the alternatives: the username and
    /// password once the device asks for them, the relay once the hole punch times out.
    fn handshake(&self, state: &mut State, cred: &DeviceCredential) -> VmsResult<Connected> {
        for _ in 0..4 {
            let credential = state.signs.then_some(cred);
            match connect(&self.service, &self.serial, credential, state.route) {
                Ok(connected) => {
                    state.route = connected.route;
                    return Ok(connected);
                }
                Err(Failure::AuthRequired) if !state.signs => state.signs = true,
                // A direct attempt that got lost on the way is tried over the relay as well.
                Err(Failure::Error(e))
                    if state.route == Route::Direct
                        && e.device_problem() == DeviceProblem::Unreachable
                        && !e.to_string().contains("not online") =>
                {
                    state.route = Route::Relay;
                }
                Err(Failure::Error(e)) => return Err(e),
                Err(_) => break,
            }
        }
        Err(offline("The device didn't answer over P2P in time"))
    }
}

fn tunnels() -> &'static Mutex<HashMap<String, Arc<Tunnel>>> {
    static TUNNELS: OnceLock<Mutex<HashMap<String, Arc<Tunnel>>>> = OnceLock::new();
    TUNNELS.get_or_init(Default::default)
}

fn tunnel_key(serial: &str) -> String {
    serial.trim().to_ascii_uppercase()
}

/// The tunnel to the device with this serial number, opened on first use.
pub(crate) fn tunnel(serial: &str) -> VmsResult<Arc<Tunnel>> {
    let key = tunnel_key(serial);
    let mut all = tunnels().lock();
    if let Some(found) = all.get(&key) {
        return Ok(found.clone());
    }
    let opened = Tunnel::open(&key, Service::easy4ip())?;
    all.insert(key, opened.clone());
    Ok(opened)
}

/// The loopback video port of the tunnel to `serial`, when one was opened in this process.
pub(crate) fn local_rtsp_port(serial: &str) -> Option<u16> {
    tunnels()
        .lock()
        .get(&tunnel_key(serial))
        .map(|t| t.rtsp_port)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    const SALT: &str = "5daf91fc5cfc1be8e081cfb08f792726";
    const PASSWORD: &str = "Kantor-Pusat-2026";
    const SIGN: &[u8] = b"signature-from-the-relay";

    // Expected values come from the reference implementation's formulas, computed with
    // Python's hashlib and `openssl enc -aes-256-ofb`.
    #[test]
    fn password_hash_address_encryption_and_sign_in_match_the_reference() {
        let key = password_key("admin", PASSWORD, SALT);
        assert_eq!(key, "973C87D5F92A541CF69F390299A1F992");
        assert_eq!(
            password_key("admin", PASSWORD, ""),
            "9ACE3E2444501E248F856609D162F090"
        );
        let local = encrypt_address(&key, "123456789", "127.0.0.1:50123");
        assert_eq!(local, "gNiLFI+J4mBA6fPH9ITA");
        assert_eq!(
            decrypt_address(&key, "123456789", &local).as_deref(),
            Some("127.0.0.1:50123")
        );
        let auth = device_auth("admin", &key, "123456789", SALT, &local, 1_700_000_000);
        assert_eq!(
            auth,
            format!(
                "<CreateDate>1700000000</CreateDate>\
                 <DevAuth>w0/Jiu6cQsgZzUiXNTyy27wDYhOvp8BnoU2+WOMWFjQ=</DevAuth>\
                 <Nonce>123456789</Nonce><RandSalt>{SALT}</RandSalt><UserName>admin</UserName>"
            )
        );
        assert!(!device_auth("admin", &key, "1", "", "", 1).contains("RandSalt"));
    }

    #[test]
    fn device_info_is_decrypted_and_garbage_means_no_info() {
        let info = device_info(
            "sLwAgMEOWisMO6lxkxJEA7WGvF3oCc7q4LVNd/n0deRN+MYlMpcDc17S3OKadq4HYX2wM1Z9m/M6jAlU0R\
             gHysF8DlHZx9GWjlMG5FiX8qV3PhAAtJJEpvSb382H8doYaLk0wW6KS25Ysq1KrVykCaYnDAcHwV9u29M=",
        );
        assert_eq!(
            info,
            DeviceInfo {
                salt: SALT.into(),
                rtsp_port: Some(554),
                http_port: Some(80)
            }
        );
        assert_eq!(device_info(""), DeviceInfo::default());
        assert_eq!(device_info("not base64!"), DeviceInfo::default());
        assert_eq!(device_info("AAAAAAAA"), DeviceInfo::default());
    }

    #[test]
    fn ptcp_counts_bytes_and_packets_like_the_reference() {
        let mut c = Counters::default();
        let syn = c.packet(SYN);
        assert_eq!(&syn[..4], b"PTCP");
        assert_eq!(be32(&syn, 12), Some(0x0002_FFFF));
        let ack = c.packet(&[]);
        assert_eq!((be32(&ack, 4), be32(&ack, 16)), (Some(4), Some(1)));
        assert_eq!(be32(&ack, 12), Some(0x0000_FFFF));
        let beat = c.packet(&[0x13, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(be32(&beat, 12), Some(0x0000_FFFF));
        let next = c.packet(&[]);
        assert_eq!(
            (be32(&next, 4), be32(&next, 12)),
            (Some(16), Some(0x0000_FFFE))
        );
        assert_eq!(c.accept(b"not ptcp at all, just noise.."), None);
        // A notice with a flagged packet id takes no room in the byte stream.
        let mut notice = Counters::default().packet(b"\x0a\x00\x08\xec\0\0\0\0\0\x0f\0");
        notice[12] = 0x01;
        assert_eq!(c.accept(&notice), Some(&[][..]));
        assert_eq!(c.recv, 0);
        let mut peer = Counters {
            id: 7,
            ..Counters::default()
        };
        let body = c.accept(&peer.packet(b"\x13\0\0\0")).map(<[u8]>::to_vec);
        assert_eq!(body.as_deref(), Some(&b"\x13\0\0\0"[..]));
        assert_eq!((c.recv, c.rmid), (4, 7));
    }

    #[test]
    fn hole_punch_addresses_are_bit_inverted() {
        assert_eq!(
            inverted_address("1.2.3.4:554".parse().unwrap()),
            [!0x02, !0x2a, !1, !2, !3, !4]
        );
    }

    /// A stand-in for the Easy4IP service, its relay and one device, on loopback. The
    /// "device" answers every tunnelled byte in upper case.
    struct Fake {
        service: Service,
        stop: Arc<AtomicBool>,
        /// Channel requests that reached the service.
        channel_requests: Arc<AtomicUsize>,
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
        }
    }

    fn ptcp_answer(socket: &UdpSocket, from: SocketAddr, counters: &mut Counters, data: &[u8]) {
        if data.len() >= 28 && &data[24..28] == SYN {
            *counters = Counters::default();
        }
        let Some(body) = counters.accept(data).map(<[u8]>::to_vec) else {
            return;
        };
        let mut reply = |body: &[u8]| {
            let packet = counters.packet(body);
            socket.send_to(&packet, from).unwrap();
        };
        let head = |kind: u8| {
            let mut out = vec![kind, 0, 0, 0];
            out.extend_from_slice(body.get(4..8).unwrap_or(&[0; 4]));
            out.extend_from_slice(&[0; 4]);
            out
        };
        match body.first() {
            Some(0x00) => reply(SYN),
            Some(0x17) => reply(&[head(0x18), SIGN.to_vec()].concat()),
            Some(0x19) => {
                assert_eq!(&body[12..], SIGN);
                reply(&head(0x1a));
            }
            Some(0x11) => {
                assert_eq!(be32(&body, 12), Some(8554));
                reply(&[head(0x12), b"CONN".to_vec()].concat());
            }
            Some(0x10) => {
                let mut out = head(0x10);
                out[2..4].copy_from_slice(&((body.len() - 12) as u16).to_be_bytes());
                out.extend(body[12..].iter().map(u8::to_ascii_uppercase));
                reply(&out);
            }
            Some(_) => reply(&[]),
            None => {}
        }
    }

    fn fake(password: Option<&'static str>, answers_punch: bool) -> Fake {
        let service = UdpSocket::bind("127.0.0.1:0").unwrap();
        let device = UdpSocket::bind("127.0.0.1:0").unwrap();
        let (at, device_at) = (service.local_addr().unwrap(), device.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let channel_requests = Arc::new(AtomicUsize::new(0));
        for socket in [&service, &device] {
            socket
                .set_read_timeout(Some(Duration::from_millis(50)))
                .unwrap();
        }

        let (stopped, requests) = (stop.clone(), channel_requests.clone());
        std::thread::spawn(move || {
            let mut counters = Counters::default();
            let mut buf = [0u8; 4096];
            while !stopped.load(Ordering::SeqCst) {
                let Ok((n, from)) = service.recv_from(&mut buf) else {
                    continue;
                };
                let data = &buf[..n];
                if data.starts_with(b"PTCP") {
                    ptcp_answer(&service, from, &mut counters, data);
                    continue;
                }
                let text = String::from_utf8_lossy(data).to_string();
                assert!(text.contains("X-WSSE: UsernameToken Username=\"client\""));
                let path = text.split(' ').nth(1).unwrap().to_string();
                let request = Reply {
                    code: 0,
                    body: text.split_once("\r\n\r\n").unwrap().1.to_string(),
                };
                let send = |status: &str, body: &str| {
                    let reply = format!("HTTP/1.1 {status}\r\nCSeq: 1\r\n\r\n{body}");
                    service.send_to(reply.as_bytes(), from).unwrap();
                };
                match path.as_str() {
                    "/online/p2psrv/SN123" => {
                        send("200 OK", &format!("<body><US>{at}</US></body>"))
                    }
                    "/info/device/SN123" => {
                        let mut info =
                            format!(r#"{{"httpport":0,"randsalt":"{SALT}","rtspport":8554}}"#)
                                .into_bytes();
                        aes_ofb(INFO_KEY, INFO_IV, &mut info);
                        send(
                            "200 OK",
                            &format!("<body><Info>{}</Info></body>", STANDARD.encode(info)),
                        );
                    }
                    "/online/relay" => {
                        send("200 OK", &format!("<body><Address>{at}</Address></body>"))
                    }
                    "/relay/agent" => send(
                        "200 OK",
                        &format!("<body><Agent>{at}</Agent><Token>tok-1</Token></body>"),
                    ),
                    "/device/SN123/p2p-channel" => {
                        requests.fetch_add(1, Ordering::SeqCst);
                        send("100 Trying", "");
                        let key = password.map(|p| password_key("admin", p, SALT));
                        let accepted = match (&key, request.tag("DevAuth")) {
                            (None, None) => true,
                            (Some(key), Some(auth)) => {
                                let expected = device_auth(
                                    request.tag("UserName").unwrap(),
                                    key,
                                    request.tag("Nonce").unwrap(),
                                    request.tag("RandSalt").unwrap(),
                                    request.tag("LocalAddr").unwrap(),
                                    request.tag("CreateDate").unwrap().parse().unwrap(),
                                );
                                expected.contains(&format!("<DevAuth>{auth}</DevAuth>"))
                            }
                            _ => false,
                        };
                        if !accepted {
                            send("403 Forbidden", "");
                            continue;
                        }
                        let local = match &key {
                            Some(key) => format!(
                                "<LocalAddr>{}</LocalAddr><Nonce>777</Nonce>",
                                encrypt_address(key, "777", "192.168.1.108:40000")
                            ),
                            None => "<LocalAddr>192.168.1.108:40000</LocalAddr>".to_string(),
                        };
                        send(
                            "200 OK",
                            &format!("<body>{local}<PubAddr>{device_at}</PubAddr></body>"),
                        );
                    }
                    "/device/SN123/relay-channel" => {
                        assert_eq!(request.tag("agentAddr"), Some(at.to_string().as_str()));
                        send("200 Server Nat Info!", "");
                    }
                    "/probe/p2psrv" | "/probe/device/SN123" | "/relay/start/tok-1" => {
                        send("200 OK", "")
                    }
                    _ => send("404 Not Found", ""),
                }
            }
        });

        let stopped = stop.clone();
        std::thread::spawn(move || {
            let mut counters = Counters::default();
            let mut buf = [0u8; 4096];
            while !stopped.load(Ordering::SeqCst) {
                let Ok((n, from)) = device.recv_from(&mut buf) else {
                    continue;
                };
                let data = &buf[..n];
                if data.starts_with(b"PTCP") {
                    ptcp_answer(&device, from, &mut counters, data);
                } else if data.starts_with(b"\xff\xfe") && answers_punch {
                    device.send_to(&[0xff; 38], from).unwrap();
                }
            }
        });

        Fake {
            service: Service {
                server: at.to_string(),
                username: "client",
                userkey: "key",
            },
            stop,
            channel_requests,
        }
    }

    /// Sends text through the tunnel's video port and returns what comes back.
    fn echo(tunnel: &Tunnel, text: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", tunnel.rtsp_port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(text.as_bytes()).unwrap();
        let mut buf = vec![0u8; text.len()];
        stream.read_exact(&mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn a_device_that_asks_for_the_password_is_reached_directly() {
        let fake = fake(Some(PASSWORD), true);
        let tunnel = Tunnel::open("SN123", fake.service.clone()).unwrap();
        tunnel
            .connect(&DeviceCredential::new("admin", PASSWORD))
            .unwrap();
        // Once without the password (refused), once with it.
        assert_eq!(fake.channel_requests.load(Ordering::SeqCst), 2);
        assert!(!tunnel.has_web_port());
        assert_eq!(echo(&tunnel, "describe rtsp"), "DESCRIBE RTSP");
        // A second connection shares the session.
        assert_eq!(echo(&tunnel, "options"), "OPTIONS");
        assert_eq!(fake.channel_requests.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_device_without_channel_sign_in_needs_no_password_for_the_tunnel() {
        let fake = fake(None, true);
        let tunnel = Tunnel::open("SN123", fake.service.clone()).unwrap();
        tunnel
            .connect(&DeviceCredential::new("admin", "anything"))
            .unwrap();
        assert_eq!(fake.channel_requests.load(Ordering::SeqCst), 1);
        assert_eq!(echo(&tunnel, "play"), "PLAY");
    }

    #[test]
    fn the_relay_carries_the_session_when_the_hole_punch_gets_no_answer() {
        let fake = fake(None, false);
        let tunnel = Tunnel::open("SN123", fake.service.clone()).unwrap();
        tunnel
            .connect(&DeviceCredential::new("admin", "anything"))
            .unwrap();
        assert_eq!(echo(&tunnel, "setup"), "SETUP");
    }

    #[test]
    fn a_refused_password_is_sent_once_until_it_changes() {
        let fake = fake(Some(PASSWORD), true);
        let tunnel = Tunnel::open("SN123", fake.service.clone()).unwrap();
        let wrong = DeviceCredential::new("admin", "Wrong-Password-1");
        for _ in 0..3 {
            assert_eq!(
                tunnel.connect(&wrong).unwrap_err().device_problem(),
                DeviceProblem::CredentialsRejected { tries_left: None }
            );
        }
        // One request without the password, one with the wrong one, then nothing more.
        assert_eq!(fake.channel_requests.load(Ordering::SeqCst), 2);
        tunnel
            .connect(&DeviceCredential::new("admin", PASSWORD))
            .unwrap();
        assert_eq!(echo(&tunnel, "ok"), "OK");
    }

    /// Reaches a real device: `VMS_P2P_SERIAL=… VMS_P2P_TRACE=1 cargo test -p vms-vendors
    /// live_device -- --ignored --nocapture`. Without `VMS_P2P_PASSWORD` it stops where the
    /// device asks for the password.
    #[test]
    #[ignore = "needs the internet and a device"]
    fn live_device_is_reached() {
        let serial = std::env::var("VMS_P2P_SERIAL").unwrap();
        let user = std::env::var("VMS_P2P_USER").unwrap_or_else(|_| "admin".into());
        let credential = std::env::var("VMS_P2P_PASSWORD")
            .ok()
            .map(|p| DeviceCredential::new(user, p));
        let credential = credential.unwrap_or_else(|| DeviceCredential::new("admin", ""));
        let tunnel = Tunnel::open(&serial, Service::easy4ip()).unwrap();
        let started = Instant::now();
        tunnel.connect(&credential).unwrap();
        eprintln!(
            "route {:?} after {} ms",
            tunnel.state.lock().route,
            started.elapsed().as_millis()
        );
        let started = Instant::now();
        let ask = |port: u16, request: &str| {
            let at = Instant::now();
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(12)))
                .unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            let mut buf = [0u8; 2048];
            let answer = match stream.read(&mut buf) {
                Ok(0) => "closed".to_string(),
                Ok(n) => String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string(),
                Err(e) => format!("no answer: {e}"),
            };
            eprintln!(
                "t+{:>5.1}s {:>6}ms {answer}",
                started.elapsed().as_secs_f32(),
                at.elapsed().as_millis()
            );
        };
        // `VMS_P2P_STRESS=<rounds>`: eight video connections at a time, opened, asked once
        // and closed, to see whether the device keeps answering new ones.
        if let Some(rounds) = std::env::var("VMS_P2P_STRESS")
            .ok()
            .and_then(|r| r.parse::<u32>().ok())
        {
            let port = tunnel.rtsp_port;
            for round in 0..rounds {
                let at = Instant::now();
                let answers: Vec<_> = (0..8)
                    .map(|_| {
                        std::thread::spawn(move || {
                            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
                            stream
                                .set_read_timeout(Some(Duration::from_secs(10)))
                                .unwrap();
                            stream
                                .write_all(b"OPTIONS rtsp://127.0.0.1/ RTSP/1.0\r\nCSeq: 1\r\n\r\n")
                                .unwrap();
                            let mut buf = [0u8; 512];
                            matches!(stream.read(&mut buf), Ok(n) if n > 0)
                        })
                    })
                    .map(|t| t.join().unwrap())
                    .collect();
                eprintln!(
                    "round {round:>3} {:>5}ms answered {}/8",
                    at.elapsed().as_millis(),
                    answers.iter().filter(|a| **a).count()
                );
            }
            return;
        }
        let http =
            "GET /cgi-bin/magicBox.cgi?action=getDeviceType HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        let rtsp = "OPTIONS rtsp://127.0.0.1/ RTSP/1.0\r\nCSeq: 1\r\n\r\n";
        let rounds = if std::env::var_os("VMS_P2P_TRACE").is_some() {
            1
        } else {
            4
        };
        for round in 0..rounds {
            for _ in 0..3 {
                ask(tunnel.http_port, http);
            }
            ask(tunnel.rtsp_port, rtsp);
            if round + 1 < rounds {
                std::thread::sleep(Duration::from_secs(12));
            }
        }
    }

    /// Asks ports of a real device what they speak: `VMS_P2P_SERIAL=.. [VMS_P2P_PASSWORD=..]
    /// VMS_P2P_PORTS=37777,80 cargo test -p vms-vendors live_ports -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the internet and a device"]
    fn live_ports_are_probed() {
        let serial = std::env::var("VMS_P2P_SERIAL").unwrap();
        let user = std::env::var("VMS_P2P_USER").unwrap_or_else(|_| "admin".into());
        let credential =
            DeviceCredential::new(user, std::env::var("VMS_P2P_PASSWORD").unwrap_or_default());
        let tunnel = Tunnel::open(&serial, Service::easy4ip()).unwrap();
        tunnel.connect(&credential).unwrap();
        eprintln!("info {:?}", tunnel.state.lock().info);
        let login = br#"{"method":"global.login","params":{"userName":"admin","password":"","clientType":"NetKeyboard","loginType":"Direct"},"id":1,"session":0}"#;
        let mut dhip = vec![0x20, 0, 0, 0, b'D', b'H', b'I', b'P'];
        dhip.extend_from_slice(&[0; 4]);
        dhip.extend_from_slice(&1u32.to_le_bytes());
        dhip.extend_from_slice(&(login.len() as u64).to_le_bytes());
        dhip.extend_from_slice(&(login.len() as u64).to_le_bytes());
        dhip.extend_from_slice(login);
        let mut dvrip = vec![0xa0, 0x01, 0, 0x60, 0, 0, 0, 0];
        dvrip.extend_from_slice(&[0; 16]);
        dvrip.extend_from_slice(&[0x05, 0x02, 0x01, 0x01, 0, 0, 0xa1, 0xaa]);
        let http = b"GET /onvif/device_service HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_vec();
        let ports = std::env::var("VMS_P2P_PORTS").unwrap_or_else(|_| "37777,80,5000".into());
        for port in ports
            .split(',')
            .filter_map(|p| p.trim().parse::<u16>().ok())
        {
            for (name, request) in [("dhip", &dhip), ("dvrip", &dvrip), ("http", &http)] {
                let mut stream = match tunnel.dial(port) {
                    Ok(stream) => stream,
                    Err(e) => {
                        eprintln!("{port} {name}: {e}");
                        continue;
                    }
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(8)))
                    .unwrap();
                stream.write_all(request).unwrap();
                let mut buf = [0u8; 2048];
                match stream.read(&mut buf) {
                    Ok(0) => eprintln!("{port} {name}: closed"),
                    Ok(n) => eprintln!(
                        "{port} {name}: {} | {}",
                        hex::encode(&buf[..n.min(48)]),
                        String::from_utf8_lossy(&buf[..n]).replace(['\r', '\n'], " ")
                    ),
                    Err(e) => eprintln!("{port} {name}: no answer: {e}"),
                }
            }
        }
    }

    /// Asks a real device, signed in, which channels have a main and a sub stream:
    /// `VMS_P2P_SERIAL=.. VMS_P2P_USER=.. VMS_P2P_PASSWORD=.. cargo test -p vms-vendors
    /// live_streams -- --ignored --nocapture`. Stops at the first refused sign-in.
    #[test]
    #[ignore = "needs the internet, a device and its password"]
    fn live_streams_are_described() {
        let serial = std::env::var("VMS_P2P_SERIAL").unwrap();
        let credential = DeviceCredential::new(
            std::env::var("VMS_P2P_USER").unwrap(),
            std::env::var("VMS_P2P_PASSWORD").unwrap(),
        );
        let tunnel = Tunnel::open(&serial, Service::easy4ip()).unwrap();
        tunnel.connect(&credential).unwrap();
        eprintln!("route {:?}", tunnel.state.lock().route);
        let channels: u32 = std::env::var("VMS_P2P_CHANNELS")
            .ok()
            .and_then(|c| c.parse().ok())
            .unwrap_or(4);
        // The connection check's way: both streams of a channel over one connection.
        if std::env::var_os("VMS_P2P_SHARED").is_some() {
            let mut session = crate::rtsp::RtspSession::new(
                "127.0.0.1",
                tunnel.rtsp_port,
                Some(&credential),
                Duration::from_secs(10),
            );
            for subtype in [0, 1, 0, 1] {
                let path = format!("/cam/realmonitor?channel=1&subtype={subtype}");
                eprintln!(
                    "channel  1 subtype {subtype} shared {}",
                    match session.describe(&path) {
                        Ok(_) => "ok".to_string(),
                        Err(e) => format!("{:?}: {e}", e.device_problem()),
                    }
                );
            }
            return;
        }
        'channels: for channel in 1..=channels {
            for subtype in [0, 1] {
                let path = format!("/cam/realmonitor?channel={channel}&subtype={subtype}");
                let mut session = crate::rtsp::RtspSession::new(
                    "127.0.0.1",
                    tunnel.rtsp_port,
                    Some(&credential),
                    Duration::from_secs(10),
                );
                let at = Instant::now();
                let answer = session.describe(&path);
                let refused = matches!(answer, Err(VmsError::AuthenticationFailed));
                eprintln!(
                    "channel {channel:>2} subtype {subtype} {:>5}ms {}",
                    at.elapsed().as_millis(),
                    match answer {
                        Ok(_) => "ok".to_string(),
                        Err(e) => format!("{:?}: {e}", e.device_problem()),
                    }
                );
                if refused {
                    break 'channels;
                }
            }
        }
    }

    /// The app's own calls against a real recorder, signed in: the connection check, a
    /// recording search and the playback stream of what it found. Same variables as
    /// `live_streams_are_described`, `VMS_P2P_CHANNEL` picks the camera (default 1).
    #[test]
    #[ignore = "needs the internet, a device and its password"]
    fn live_recorder_is_checked_searched_and_played() {
        use vms_domain::{Channel, SiteId, TimeRange};
        let serial = std::env::var("VMS_P2P_SERIAL").unwrap();
        let credential = DeviceCredential::new(
            std::env::var("VMS_P2P_USER").unwrap(),
            std::env::var("VMS_P2P_PASSWORD").unwrap(),
        );
        let index: u32 = std::env::var("VMS_P2P_CHANNEL")
            .ok()
            .and_then(|c| c.parse().ok())
            .unwrap_or(1);
        let mut device = Device::new(SiteId::new(), "QA", Vendor::DahuaEasy4ip, serial);
        device.timezone = Some("Asia/Jakarta".into());
        let client = HttpClient::new(Duration::from_secs(15));
        let ctx = DeviceContext::new(&device, Some(&credential), &client);
        let adapter = crate::adapter_for(Vendor::DahuaEasy4ip);

        let at = Instant::now();
        let probe = adapter.probe(&ctx).unwrap();
        eprintln!(
            "check {}ms model {:?} channels {} warnings {:?}",
            at.elapsed().as_millis(),
            probe.model,
            probe.channels.len(),
            probe.warnings
        );
        for kind in [
            CapabilityKind::LiveView,
            CapabilityKind::SubStream,
            CapabilityKind::RecordingSearch,
            CapabilityKind::Replay,
        ] {
            let record = probe.capabilities.record(kind, None);
            eprintln!(
                "check {kind:?}: {:?}",
                record.map(|r| (r.status, r.evidence.clone()))
            );
        }
        eprintln!(
            "check sub paths standing in: {}",
            probe
                .channels
                .iter()
                .filter(|c| c.sub_path.is_some())
                .count()
        );

        let channel = Channel::new(device.id.clone(), index, "QA").unwrap();
        let now = Utc::now();
        let range = TimeRange::new(now - chrono::Duration::hours(3), now).unwrap();
        let at = Instant::now();
        let spans = adapter.search_recordings(&ctx, &channel, range);
        let spans = match spans {
            Ok(spans) => spans,
            Err(e) => {
                eprintln!("search failed after {}ms: {e}", at.elapsed().as_millis());
                return;
            }
        };
        eprintln!(
            "search {}ms found {} spans, last {:?}",
            at.elapsed().as_millis(),
            spans.len(),
            spans.last().map(|s| (s.range.start, s.range.end))
        );
        let Some(last) = spans.last() else {
            return;
        };
        let from = (last.range.end - chrono::Duration::minutes(2)).max(last.range.start);
        let play = TimeRange::new(from, last.range.end).unwrap();
        let stream = adapter.playback_stream(&ctx, &channel, play).unwrap();
        let path = stream
            .uri
            .splitn(4, '/')
            .nth(3)
            .map(|p| format!("/{p}"))
            .unwrap();
        let tunnel = super::tunnel(&device.host).unwrap();
        let mut session = crate::rtsp::RtspSession::new(
            "127.0.0.1",
            tunnel.rtsp_port,
            Some(&credential),
            Duration::from_secs(10),
        );
        let at = Instant::now();
        eprintln!(
            "play {}ms {path}: {}",
            at.elapsed().as_millis(),
            match session.describe(&path) {
                Ok(check) => format!("ok {:?}", check.codecs),
                Err(e) => format!("{:?}: {e}", e.device_problem()),
            }
        );
    }

    /// Talks to the real Easy4IP service: `cargo test -p vms-vendors live_service -- --ignored`.
    /// A serial no device has shows that the service takes this client's requests.
    #[test]
    #[ignore = "needs the internet"]
    fn live_service_answers_for_a_serial_no_device_has() {
        let tunnel = Tunnel::open("ZZ00000000000VMS", Service::easy4ip()).unwrap();
        let e = tunnel
            .connect(&DeviceCredential::new("admin", "x"))
            .unwrap_err();
        assert_eq!(e.device_problem(), DeviceProblem::Unreachable);
        assert!(e.to_string().contains("not online"), "{e}");
    }

    #[test]
    fn an_unknown_serial_is_reported_as_offline() {
        let fake = fake(None, true);
        let tunnel = Tunnel::open("OTHER", fake.service.clone()).unwrap();
        let e = tunnel
            .connect(&DeviceCredential::new("admin", "x"))
            .unwrap_err();
        assert_eq!(e.device_problem(), DeviceProblem::Unreachable);
        assert!(e.to_string().contains("not online"));
    }
}
