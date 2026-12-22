//! A stand-in for the Easy4IP service, its relay and one device, on loopback. The device
//! answers every tunnelled byte in upper case and speaks PTCP like the session does: it
//! acknowledges, sends again what isn't acknowledged and puts bodies back in order.
use super::handshake::{INFO_IV, Reply, aes_ofb, device_auth, encrypt_address, password_key};
use super::ptcp::{Counters, Flow, SYN, be32, trace_packet};
use super::{Health, Service, Timing, Tunnel};
use crate::net::read_datagram;
use crate::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

pub(super) const SERIAL: &str = "SN123";
pub(super) const SALT: &str = "5daf91fc5cfc1be8e081cfb08f792726";
pub(super) const PASSWORD: &str = "Kantor-Pusat-2026";
pub(super) const TEST_KEY: &[u8; 32] = b"synthetic-only-for-the-unit-test";
const SIGN: &[u8] = b"signature-from-the-relay";
/// The video port the device reports, and where it says it is on its own network.
const VIDEO_PORT: u16 = 8554;
pub(super) const DEVICE_LOCAL: &str = "192.168.1.108:40000";

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// Waits short enough for the suite to run in seconds. An answer the fake owes still gets
/// seconds: on a busy machine its thread can be held up that long.
pub(super) const FAST: Timing = Timing {
    step: ms(2000),
    punch: ms(1000),
    heartbeat: ms(100),
    silence: ms(1500),
    resend: ms(20),
    resend_max: ms(250),
    tick: ms(5),
    backoff: ms(500),
    backoff_max: ms(2000),
};

#[derive(Clone, Copy)]
pub(super) struct Setup {
    /// The device's password; `None` for a device that wants none for the channel.
    pub(super) password: Option<&'static str>,
    pub(super) salt: &'static str,
    /// Whether the device answers the hole punch, and whether its punched path then carries
    /// PTCP.
    pub(super) punch: bool,
    pub(super) direct: bool,
    /// Whether the service answers at all, and whether it answers every request twice.
    pub(super) answers: bool,
    pub(super) twice: bool,
    /// A request whose first answers are lost on the way, and how many.
    pub(super) lost_answers: Option<(&'static str, usize)>,
    /// A body of the link's setup, by its first byte, whose first copies are lost, and how many.
    pub(super) lost_setup: Option<(u8, usize)>,
    /// Every how many PTCP datagrams one is lost, one is sent twice and one is held back
    /// behind the next, in each direction. 0 for never. Repeats start with the link, losses
    /// and reordering once a connection is open: setting the link up waits for each answer.
    pub(super) lose: u32,
    pub(super) repeat: u32,
    pub(super) reorder: u32,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            password: None,
            salt: SALT,
            punch: true,
            direct: true,
            answers: true,
            twice: false,
            lost_answers: None,
            lost_setup: None,
            lose: 0,
            repeat: 0,
            reorder: 0,
        }
    }
}

pub(super) struct Fake {
    pub(super) service: Service,
    /// The device is away: it answers nothing and the service reports it offline.
    pub(super) gone: Arc<AtomicBool>,
    /// The path of every request that reached the service.
    requests: Arc<Mutex<Vec<String>>>,
    pub(super) addresses: [SocketAddr; 2],
    stop: Arc<AtomicBool>,
    listeners: Vec<(UdpSocket, JoinHandle<()>)>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for (socket, worker) in self.listeners.drain(..) {
            if let Ok(addr) = socket.local_addr() {
                let _ = socket.send_to(&[0], addr);
            }
            if let Err(failure) = worker.join()
                && !std::thread::panicking()
            {
                std::panic::resume_unwind(failure);
            }
        }
    }
}

impl Fake {
    pub(super) fn new(setup: Setup) -> Self {
        let service = UdpSocket::bind("127.0.0.1:0").unwrap();
        let device = UdpSocket::bind("127.0.0.1:0").unwrap();
        let (at, device_at) = (service.local_addr().unwrap(), device.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let gone = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let wakers = [service.try_clone().unwrap(), device.try_clone().unwrap()];

        let world = World {
            setup,
            sealed: setup.password.map(|p| {
                encrypt_address(&password_key("admin", p, setup.salt), "777", DEVICE_LOCAL)
            }),
            gone: gone.clone(),
            stop: stop.clone(),
        };
        let relay_world = world.clone();
        let seen = requests.clone();
        let relay_worker = std::thread::spawn(move || {
            relay_world.serve(&service, true, |data, from| {
                let text = String::from_utf8_lossy(data).to_string();
                let path = text.split(' ').nth(1).unwrap_or_default().to_string();
                let lost = {
                    let mut seen = seen.lock();
                    seen.push(path.clone());
                    setup.lost_answers.is_some_and(|(lost, times)| {
                        lost == path && seen.iter().filter(|p| **p == path).count() <= times
                    })
                };
                if setup.answers && !lost {
                    answer(&service, from, &text, &path, &relay_world, at, device_at);
                }
            });
        });
        let punched = requests.clone();
        let device_worker = std::thread::spawn(move || {
            world.serve(&device, setup.direct, |data, from| {
                // The client's answer to the punch carries the transaction of the device's.
                if data.starts_with(b"\xfe\xfe") {
                    let answer = if data.get(8..20) == Some(&[0xff; 12]) {
                        "punch answer"
                    } else {
                        "punch answer to something else"
                    };
                    punched.lock().push(answer.to_string());
                }
                if data.starts_with(b"\xff\xfe") && setup.punch && !world.gone() {
                    device.send_to(&[0xff; 38], from).unwrap();
                }
            });
        });
        let [service_wake, device_wake] = wakers;
        Fake {
            service: Service {
                server: at.to_string(),
                identity: DeviceCredential::new("client", "key"),
                info_key: SecretString::new(std::str::from_utf8(TEST_KEY).unwrap()),
            },
            gone,
            requests,
            addresses: [at, device_at],
            stop,
            listeners: vec![(service_wake, relay_worker), (device_wake, device_worker)],
        }
    }

    pub(super) fn tunnel(&self, timing: Timing) -> Arc<Tunnel> {
        Tunnel::open(SERIAL, self.service.clone(), timing).unwrap()
    }

    /// How many requests for `path` reached the service.
    pub(super) fn requests(&self, path: &str) -> usize {
        self.requests.lock().iter().filter(|p| *p == path).count()
    }

    pub(super) fn all_requests(&self) -> usize {
        self.requests.lock().len()
    }
}

#[derive(Clone)]
struct World {
    setup: Setup,
    /// The device's own address as it encrypts it for a signed channel request.
    sealed: Option<String>,
    gone: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl World {
    fn gone(&self) -> bool {
        self.gone.load(Ordering::SeqCst)
    }

    /// Serves PTCP on `socket` until the fake is dropped, when `ptcp`; hands everything else to
    /// `other`.
    fn serve(&self, socket: &UdpSocket, ptcp: bool, mut other: impl FnMut(&[u8], SocketAddr)) {
        socket.set_read_timeout(Some(FAST.tick)).unwrap();
        let mut peers: HashMap<SocketAddr, Peer> = HashMap::new();
        let mut buf = vec![0u8; 65_536];
        while !self.stop.load(Ordering::SeqCst) {
            if !self.gone() {
                peers.retain(|to, peer| peer.resend(socket, *to, &self.setup));
            }
            let Ok((n, from)) = read_datagram(socket, &mut buf) else {
                continue;
            };
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            let data = &buf[..n];
            if !data.starts_with(b"PTCP") {
                other(data, from);
            } else if ptcp && !self.gone() {
                trace_packet("fake <-", data);
                if data.get(24..28) == Some(SYN) && be32(data, 4) == Some(0) {
                    peers.insert(from, Peer::default());
                }
                let peer = peers.entry(from).or_default();
                peer.take(socket, from, data, &self.setup);
            }
        }
    }
}

/// Loses, repeats and reorders datagrams by count, the same way every run.
#[derive(Default)]
struct Impair {
    n: u32,
    held: Option<Vec<u8>>,
}

impl Impair {
    fn pass(&mut self, setup: &Setup, opened: bool, packet: Vec<u8>) -> Vec<Vec<u8>> {
        self.n += 1;
        let every = |k: u32| k > 0 && self.n.is_multiple_of(k);
        if opened && every(setup.lose) {
            return Vec::new();
        }
        if opened && every(setup.reorder) && self.held.is_none() {
            self.held = Some(packet);
            return Vec::new();
        }
        let mut out = vec![packet.clone()];
        if every(setup.repeat) {
            out.push(packet);
        }
        out.extend(self.held.take());
        out
    }
}

/// The device's or the relay's end of one PTCP link.
struct Peer {
    flow: Flow,
    /// Set once a connection was opened in the session.
    opened: bool,
    /// Copies of `Setup::lost_setup` lost so far.
    lost: usize,
    inbound: Impair,
    outbound: Impair,
}

impl Default for Peer {
    fn default() -> Self {
        Self {
            flow: Flow::new(Counters::default(), &FAST, Arc::new(Health::default())),
            opened: false,
            lost: 0,
            inbound: Impair::default(),
            outbound: Impair::default(),
        }
    }
}

impl Peer {
    /// `false` once a body went unacknowledged too often: the link is gone.
    fn resend(&mut self, socket: &UdpSocket, to: SocketAddr, setup: &Setup) -> bool {
        match self.flow.resend() {
            Ok(Some(packet)) => self.emit(socket, to, packet, setup),
            Ok(None) => {}
            Err(()) => return false,
        }
        true
    }

    fn loses(&mut self, packet: &[u8], setup: &Setup) -> bool {
        let lost = setup
            .lost_setup
            .is_some_and(|(kind, times)| packet.get(24) == Some(&kind) && self.lost < times);
        self.lost += usize::from(lost);
        lost
    }

    fn take(&mut self, socket: &UdpSocket, from: SocketAddr, data: &[u8], setup: &Setup) {
        if self.loses(data, setup) {
            return;
        }
        let arrived = self.inbound.pass(setup, self.opened, data.to_vec());
        for data in arrived {
            self.handle(socket, from, &data, setup);
        }
    }

    fn handle(&mut self, socket: &UdpSocket, from: SocketAddr, data: &[u8], setup: &Setup) {
        let Some((bodies, acknowledge)) = self.flow.receive(data) else {
            return;
        };
        let mut answered = false;
        for body in bodies {
            let head = |kind: u8| {
                let mut out = vec![kind, 0, 0, 0];
                out.extend_from_slice(body.get(4..8).unwrap_or(&[0; 4]));
                out.extend_from_slice(&[0; 4]);
                out
            };
            let reply = match body.first() {
                _ if body == SYN => {
                    let packet = self.flow.counters.packet(SYN);
                    self.emit(socket, from, packet, setup);
                    answered = true;
                    None
                }
                Some(0x17) => Some([head(0x18), SIGN.to_vec()].concat()),
                Some(0x19) => {
                    assert_eq!(&body[12..], SIGN);
                    Some(head(0x1a))
                }
                Some(0x11) => {
                    assert_eq!(be32(&body, 12), Some(u32::from(VIDEO_PORT)));
                    self.opened = true;
                    Some([head(0x12), b"CONN".to_vec()].concat())
                }
                Some(0x10) => {
                    let mut out = head(0x10);
                    out[2..4].copy_from_slice(&((body.len() - 12) as u16).to_be_bytes());
                    out.extend(body[12..].iter().map(u8::to_ascii_uppercase));
                    Some(out)
                }
                _ => None,
            };
            if let Some(reply) = reply {
                let packet = self.flow.send(&reply);
                self.emit(socket, from, packet, setup);
                answered = true;
            }
        }
        if acknowledge && !answered {
            let packet = self.flow.counters.packet(&[]);
            self.emit(socket, from, packet, setup);
        }
    }

    fn emit(&mut self, socket: &UdpSocket, to: SocketAddr, packet: Vec<u8>, setup: &Setup) {
        trace_packet("fake ->", &packet);
        if self.loses(&packet, setup) {
            return;
        }
        let out = self.outbound.pass(setup, self.opened, packet);
        for packet in out {
            let _ = socket.send_to(&packet, to);
        }
    }
}

/// The service's answer to one request.
fn answer(
    service: &UdpSocket,
    from: SocketAddr,
    text: &str,
    path: &str,
    world: &World,
    at: SocketAddr,
    device_at: SocketAddr,
) {
    assert!(text.contains("X-WSSE: UsernameToken Username=\"client\""));
    let setup = &world.setup;
    let request = Reply {
        code: 0,
        cseq: None,
        body: text
            .split_once("\r\n\r\n")
            .map(|(_, body)| body)
            .unwrap_or_default()
            .to_string(),
    };
    let cseq = text
        .lines()
        .find_map(|line| line.strip_prefix("CSeq: "))
        .unwrap_or_default();
    let send = |status: &str, body: &str| {
        let reply = format!("HTTP/1.1 {status}\r\nCSeq: {cseq}\r\n\r\n{body}");
        for _ in 0..if setup.twice { 2 } else { 1 } {
            service.send_to(reply.as_bytes(), from).unwrap();
        }
    };
    let channel = format!("/device/{SERIAL}/p2p-channel");
    let relay_channel = format!("/device/{SERIAL}/relay-channel");
    match path {
        p if p == format!("/online/p2psrv/{SERIAL}") => {
            send("200 OK", &format!("<body><US>{at}</US></body>"))
        }
        p if p == format!("/probe/device/{SERIAL}") => {
            if world.gone() {
                send("404 Not Found", "")
            } else {
                send("200 OK", "")
            }
        }
        p if p == format!("/info/device/{SERIAL}") => {
            let mut info = format!(
                r#"{{"httpport":0,"randsalt":"{}","rtspport":{VIDEO_PORT}}}"#,
                setup.salt
            )
            .into_bytes();
            aes_ofb(TEST_KEY, INFO_IV, &mut info);
            send(
                "200 OK",
                &format!("<body><Info>{}</Info></body>", STANDARD.encode(info)),
            );
        }
        "/online/relay" => send("200 OK", &format!("<body><Address>{at}</Address></body>")),
        "/relay/agent" => send(
            "200 OK",
            &format!("<body><Agent>{at}</Agent><Token>tok-1</Token></body>"),
        ),
        p if p == channel => {
            send("100 Trying", "");
            let key = setup.password.map(|p| password_key("admin", p, setup.salt));
            let accepted = match (&key, request.tag("DevAuth")) {
                (None, None) => true,
                (Some(key), Some(auth)) => {
                    let expected = device_auth(
                        request.tag("UserName").unwrap(),
                        key,
                        request.tag("Nonce").unwrap(),
                        setup.salt,
                        request.tag("LocalAddr").unwrap(),
                        request.tag("CreateDate").unwrap().parse().unwrap(),
                    );
                    request.tag("RandSalt").unwrap_or_default() == setup.salt
                        && expected.contains(&format!("<DevAuth>{auth}</DevAuth>"))
                }
                _ => false,
            };
            if !accepted {
                send("403 Forbidden", "");
                return;
            }
            let local = match &world.sealed {
                Some(sealed) => format!("<LocalAddr>{sealed}</LocalAddr><Nonce>777</Nonce>"),
                None => format!("<LocalAddr>{DEVICE_LOCAL}</LocalAddr>"),
            };
            send(
                "200 OK",
                &format!("<body>{local}<PubAddr>{device_at}</PubAddr></body>"),
            );
        }
        p if p == relay_channel => {
            assert_eq!(request.tag("agentAddr"), Some(at.to_string().as_str()));
            send("200 Server Nat Info!", "");
        }
        "/probe/p2psrv" | "/relay/start/tok-1" => send("200 OK", ""),
        _ => send("404 Not Found", ""),
    }
}
