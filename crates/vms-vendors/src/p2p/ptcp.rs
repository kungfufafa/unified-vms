//! PTCP, TCP carried in UDP: the session that runs once a path to the device is open, and the
//! loopback connections it carries.
use super::handshake::Link;
use super::{Health, Timing};
use crate::net::read_datagram;
use crate::*;
use parking_lot::{Condvar, Mutex};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Instant;

pub(super) const SYN: &[u8] = b"\x00\x03\x01\x00";
/// TCP bytes per PTCP packet, small enough to stay inside one unfragmented UDP datagram.
const CHUNK: usize = 1200;
/// How long the device gets to open a port inside the session.
const BIND: Duration = Duration::from_secs(8);
/// A body the peer never acknowledges ends the session after this many tries.
const RESEND_TRIES: u32 = 10;
/// Bodies kept while waiting for a missing one.
const AHEAD_MAX: usize = 512;
/// Bytes sent and not acknowledged beyond which a connection waits before it sends more.
pub(super) const WINDOW: usize = 256 << 10;
/// A connection whose reader is this far behind is closed.
const WAITING_MAX: usize = 8 << 20;
/// Pause after a connection is opened before the next one is: a recorder asked for many
/// video connections at once refuses some of them.
const OPEN_GAP: Duration = Duration::from_millis(120);

#[derive(Default)]
pub(super) struct Counters {
    pub(super) sent: u32,
    pub(super) recv: u32,
    pub(super) count: u32,
    pub(super) id: u32,
    pub(super) rmid: u32,
}

impl Counters {
    /// The packet that carries `body`, counted as sent.
    pub(super) fn packet(&mut self, body: &[u8]) -> Vec<u8> {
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

    /// The packet for `body`, the last one counted as sent, to send again.
    pub(super) fn again(&mut self, body: &[u8]) -> Vec<u8> {
        let offset = self.sent.wrapping_sub(body.len() as u32);
        let pid = 0x0000_FFFFu32.wrapping_sub(self.count.wrapping_sub(1));
        self.frame(offset, pid, body)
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
    /// A body that isn't next in the stream (one sent again, or one ahead of a lost one)
    /// comes back empty, like a bare acknowledgement: the peer sends it again.
    pub(super) fn accept<'d>(&mut self, data: &'d [u8]) -> Option<&'d [u8]> {
        if data.len() < 24 || &data[..4] != b"PTCP" {
            return None;
        }
        if out_of_band(data) {
            return Some(&[]);
        }
        self.rmid = be32(data, 16)?;
        if be32(data, 4) != Some(self.recv) {
            return Some(&[]);
        }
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
pub(super) fn trace_clock() -> f32 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f32()
}

#[cfg(test)]
pub(super) fn trace_packet(direction: &str, packet: &[u8]) {
    if std::env::var_os("VMS_P2P_TRACE").is_some() && packet.len() >= 24 {
        let f = |at| be32(packet, at).unwrap_or(0);
        eprintln!(
            "{direction} t={:.3} sent={:<6} recv={:<6} pid={:08x} lmid={:<4} rmid={:<4} len={:<5}",
            trace_clock(),
            f(4),
            f(8),
            f(12),
            f(16),
            f(20),
            packet.len() - 24,
        );
    }
}

pub(super) fn be32(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at + 4)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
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
pub(super) struct Flow {
    pub(super) counters: Counters,
    /// Bodies the peer hasn't acknowledged, oldest first, and their bytes.
    unacked: VecDeque<Unacked>,
    pub(super) in_flight: usize,
    /// Bodies that arrived ahead of a missing one, by offset.
    ahead: BTreeMap<u32, Vec<u8>>,
    /// First wait before a body is sent again; doubles up to `resend_max`.
    resend: Duration,
    resend_max: Duration,
    health: Arc<Health>,
}

impl Flow {
    pub(super) fn new(counters: Counters, timing: &Timing, health: Arc<Health>) -> Self {
        Self {
            counters,
            unacked: VecDeque::new(),
            in_flight: 0,
            ahead: BTreeMap::new(),
            resend: timing.resend,
            resend_max: timing.resend_max,
            health,
        }
    }

    /// Takes one datagram: notes what the peer acknowledged and returns the bodies that are
    /// next in the stream, in order, with whether an acknowledgement is due. `None` for
    /// anything that isn't PTCP.
    pub(super) fn receive(&mut self, data: &[u8]) -> Option<(Vec<Vec<u8>>, bool)> {
        if data.len() < 24 || &data[..4] != b"PTCP" {
            return None;
        }
        let (offset, acked) = (be32(data, 4)?, be32(data, 8)?);
        while let Some(first) = self.unacked.front() {
            let end = first.offset.wrapping_add(first.body.len() as u32);
            if (acked.wrapping_sub(end) as i32) < 0 {
                break;
            }
            self.in_flight -= first.body.len();
            self.unacked.pop_front();
        }
        let body = &data[24..];
        if body.is_empty() || out_of_band(data) {
            return Some((Vec::new(), false));
        }
        self.counters.rmid = be32(data, 16)?;
        let packets = &self.health.packets;
        let mut ready = Vec::new();
        match offset.wrapping_sub(self.counters.recv) as i32 {
            0 => {
                self.counters.recv = self.counters.recv.wrapping_add(body.len() as u32);
                ready.push(body.to_vec());
                while let Some(next) = self.ahead.remove(&self.counters.recv) {
                    self.counters.recv = self.counters.recv.wrapping_add(next.len() as u32);
                    ready.push(next);
                }
                packets
                    .received
                    .fetch_add(ready.len() as u64, Ordering::Relaxed);
            }
            // Ahead of a missing body: kept while there is room, and the acknowledgement
            // asks for the gap.
            gap if gap > 0 && !self.ahead.contains_key(&offset) => {
                packets.out_of_order.fetch_add(1, Ordering::Relaxed);
                if self.ahead.len() < AHEAD_MAX {
                    self.ahead.insert(offset, body.to_vec());
                }
            }
            // Seen before: acknowledged again.
            _ => {
                packets.duplicates.fetch_add(1, Ordering::Relaxed);
            }
        }
        Some((ready, true))
    }

    /// The packet for a new body, remembered until the peer acknowledges it.
    pub(super) fn send(&mut self, body: &[u8]) -> Vec<u8> {
        let (offset, count) = (self.counters.sent, self.counters.count);
        let packet = self.counters.packet(body);
        if !body.is_empty() {
            self.health.packets.sent.fetch_add(1, Ordering::Relaxed);
            self.in_flight += body.len();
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
    pub(super) fn resend(&mut self) -> Result<Option<Vec<u8>>, ()> {
        let Some(first) = self.unacked.front_mut() else {
            return Ok(None);
        };
        let wait = (self.resend * 2u32.saturating_pow(first.tries)).min(self.resend_max);
        if first.sent_at.elapsed() < wait {
            return Ok(None);
        }
        if first.tries >= RESEND_TRIES {
            return Err(());
        }
        first.tries += 1;
        first.sent_at = Instant::now();
        let (offset, pid, body) = (first.offset, first.pid, first.body.clone());
        self.health.packets.resent.fetch_add(1, Ordering::Relaxed);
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

/// An established PTCP session with the device (or the relay in front of it).
pub(super) struct Session {
    socket: UdpSocket,
    peer: SocketAddr,
    flow: Mutex<Flow>,
    /// Signalled when the peer acknowledged something or the session ended.
    acked: Condvar,
    realms: Mutex<HashMap<u32, Realm>>,
    /// Held while a connection is being opened, so they open one after another.
    opening: Mutex<()>,
    alive: AtomicBool,
    timing: Timing,
    health: Arc<Health>,
}

impl Session {
    pub(super) fn start(link: Link, timing: Timing, health: Arc<Health>) -> VmsResult<Arc<Self>> {
        let session = Arc::new(Self {
            socket: link.socket,
            peer: link.peer,
            flow: Mutex::new(Flow::new(link.counters, &timing, health.clone())),
            acked: Condvar::new(),
            realms: Mutex::new(HashMap::new()),
            opening: Mutex::new(()),
            alive: AtomicBool::new(true),
            timing,
            health,
        });
        // Video arrives in bursts; a small buffer loses what the reader is a moment late for.
        let _ = socket2::SockRef::from(&session.socket).set_recv_buffer_size(4 << 20);
        if let Some(body) = link.first {
            session.send(body);
        }
        let reader = session.clone();
        std::thread::Builder::new()
            .name("p2p-session".into())
            .spawn(move || reader.run())
            .map_err(|e| VmsError::Internal(format!("cannot start the P2P session: {e}")))?;
        Ok(session)
    }

    pub(super) fn alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// Sends one body. Counting and sending happen under one lock, so packets leave in order.
    fn send(&self, body: &[u8]) -> bool {
        let mut flow = self.flow.lock();
        self.send_with(&mut flow, body)
    }

    fn send_with(&self, flow: &mut Flow, body: &[u8]) -> bool {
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

    /// Sends what a connection read. A peer that stops acknowledging holds up the
    /// connection's reader instead of filling memory.
    fn payload(&self, realm: u32, data: &[u8]) -> bool {
        let mut body = (0x1000_0000u32 | data.len() as u32).to_be_bytes().to_vec();
        body.extend_from_slice(&realm.to_be_bytes());
        body.extend_from_slice(&[0; 4]);
        body.extend_from_slice(data);
        let mut flow = self.flow.lock();
        while flow.in_flight > WINDOW && self.alive() {
            self.acked.wait_for(&mut flow, Duration::from_millis(100));
        }
        self.send_with(&mut flow, &body)
    }

    pub(super) fn close(&self) {
        self.alive.store(false, Ordering::SeqCst);
        for (_, realm) in self.realms.lock().drain() {
            realm.end();
        }
        self.acked.notify_all();
    }

    fn drop_realm(&self, id: u32) {
        if let Some(realm) = self.realms.lock().remove(&id) {
            realm.end();
        }
    }

    /// Reads the session until it dies: acknowledges, hands data to its connection and
    /// sends the heartbeat. A session that ends on its own (silence, or a body the peer never
    /// acknowledges) is reported lost.
    fn run(&self) {
        let mut buf = vec![0u8; 65_536];
        let mut heard = Instant::now();
        let mut beat = Instant::now();
        // What the last ten seconds carried, for the log: says whether video is held up by
        // the path (bodies out of order or sent again) or by nothing arriving at all.
        let (mut noted, mut bytes, mut slowest) = (Instant::now(), 0usize, Duration::ZERO);
        let _ = self.socket.set_read_timeout(Some(self.timing.tick));
        while self.alive() {
            if beat.elapsed() >= self.timing.heartbeat {
                beat = Instant::now();
                self.control(0x13, 0, &[]);
            }
            if noted.elapsed() >= Duration::from_secs(10) {
                if bytes > 0 {
                    tracing::info!(
                        kbps = bytes * 8 / 1000 / noted.elapsed().as_secs().max(1) as usize,
                        packets = ?self.health.packets(),
                        connections = self.realms.lock().len(),
                        longest_gap_ms = slowest.as_millis() as u64,
                        "p2p session"
                    );
                }
                (noted, bytes, slowest) = (Instant::now(), 0, Duration::ZERO);
            }
            let resend = self.flow.lock().resend();
            match resend {
                Ok(Some(packet)) => {
                    #[cfg(test)]
                    trace_packet("=>", &packet);
                    let _ = self.socket.send_to(&packet, self.peer);
                }
                Ok(None) => {}
                Err(()) => break,
            }
            let Ok((n, _)) = read_datagram(&self.socket, &mut buf) else {
                if heard.elapsed() >= self.timing.silence {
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
            self.acked.notify_all();
            if !bodies.is_empty() {
                slowest = slowest.max(heard.elapsed());
            }
            heard = Instant::now();
            for body in &bodies {
                bytes += body.len();
                self.deliver(body);
            }
        }
        if self.alive() {
            tracing::info!(
                silent_ms = heard.elapsed().as_millis() as u64,
                "p2p session lost"
            );
            self.health.lost();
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
                    // Its reader is gone or too far behind to wait for what is still queued.
                    if let Some(r) = self.realms.lock().get(&realm) {
                        let _ = r.stream.shutdown(Shutdown::Both);
                    }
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
    pub(super) fn carry(self: &Arc<Self>, mut stream: TcpStream, port: u16) {
        let (Ok(mut writer), Ok(closer)) = (stream.try_clone(), stream.try_clone()) else {
            return;
        };
        let _ = writer.set_write_timeout(Some(Duration::from_secs(15)));
        let began = Instant::now();
        let open = Arc::new((Mutex::new(None), Condvar::new()));
        let (inbox, outbox) = mpsc::channel::<Vec<u8>>();
        let waiting = Arc::new(AtomicUsize::new(0));
        let received = Arc::new(AtomicUsize::new(0));
        let realm = {
            let mut realms = self.realms.lock();
            let mut id = rand::random::<u32>();
            while realms.contains_key(&id) {
                id = rand::random();
            }
            realms.insert(
                id,
                Realm {
                    stream: closer,
                    open: open.clone(),
                    inbox,
                    waiting: waiting.clone(),
                    received: received.clone(),
                },
            );
            id
        };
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
            // Closing the socket from another thread doesn't end a blocked read everywhere
            // (Windows): the read looks now and then whether the connection still stands.
            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
            let mut buf = [0u8; CHUNK];
            while *open.0.lock() == Some(true) {
                // The wait is a peek, for the reason `read_datagram` gives.
                match stream.peek(&mut buf).and_then(|_| stream.read(&mut buf)) {
                    Ok(n) if n > 0 => {
                        sent += n;
                        if !self.payload(realm, &buf[..n]) {
                            break;
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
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
