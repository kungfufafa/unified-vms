//! EZVIZ and Hik-Connect cloud video: turns a stream ticket from the owner's signed-in account
//! into a loopback RTSP address the player already handles.
//!
//! The camera's video reaches the vendor's relay (VTM). The relay client here asks it for
//! the stream, follows its redirects, keeps the session alive, takes the video out of RTP,
//! MPEG-PS or MPEG-TS, decrypts it with the camera's verification code and serves it from a
//! loopback RTSP server ([`rtsp`]). Each relay serves every player of one stream and ends
//! when the vendor side ends or nobody has watched for a while. It never reconnects.
//!
//! The vendors do not publish this protocol. It is written from protocol facts collected by
//! open-source clients, and proven against a synthetic relay only (see
//! `docs/COMPATIBILITY.md`).

mod codec;
mod demux;
#[cfg(test)]
mod fixtures;
mod rtsp;
mod video;
mod wire;

use demux::Demux;
use parking_lot::{Condvar, Mutex};
use serde::Serialize;
use std::collections::HashMap;
use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use video::{Unit, Video};
use vms_domain::{DeviceId, DeviceProblem, StreamQuality, VendorAccountId, VmsError, VmsResult};
use vms_security::SecretString;
use wire::{Channel, Frame};

const CONNECT: Duration = Duration::from_secs(8);
const FIRST_PICTURE: Duration = Duration::from_secs(15);
/// A relay link that sends nothing, or a live relay that sends no video, for this long ends.
const SILENCE: Duration = Duration::from_secs(15);
const KEEPALIVE: Duration = Duration::from_secs(5);
const IDLE: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(250);
const WRITE: Duration = Duration::from_secs(5);
const REDIRECTS: u32 = 3;
const READ_CHUNK: usize = 32 * 1024;
/// The relay's answer when the camera is offline or the channel has no stream.
const NO_STREAM: u64 = 6106;
/// The relay's answer when the camera has no free stream session.
const BUSY: u64 = 6103;

/// Where and how to ask the vendor's relay for one camera stream, as the account service
/// hands it out. No field may appear in a log or an error.
pub struct RelayTicket {
    pub host: String,
    pub port: u16,
    /// The vendor's stream parameters (`streamBizUrl`).
    pub biz_url: String,
    pub serial: String,
    pub channel: u32,
    pub token: SecretString,
    /// A synthetic relay for tests: it must be on loopback, where a real one must not be.
    pub loopback: bool,
}

impl fmt::Debug for RelayTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayTicket").finish_non_exhaustive()
    }
}

/// One stream: players asking for the same key share one relay.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RelayKey {
    pub account: VendorAccountId,
    pub device: DeviceId,
    pub channel: u32,
    pub quality: StreamQuality,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayState {
    Starting,
    Live,
    Ended,
}

/// What a relay found out about a stream, for diagnostics. Holds no serial number, address,
/// token or code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelayReport {
    pub channel: u32,
    pub quality: StreamQuality,
    pub state: RelayState,
    /// How the relay carries the video: `rtp`, `mpeg_ps` or `mpeg_ts`.
    pub container: Option<&'static str>,
    /// `h264` or `h265`.
    pub codec: Option<&'static str>,
    /// How the camera encrypts its video: `clear`, `header_clear`, `type_hint` or `whole`.
    pub encryption: Option<&'static str>,
    pub redirects: u32,
    pub readers: usize,
    pub pictures: u64,
    /// Slices that didn't decrypt or parse; each costs the pictures up to the next key.
    pub damaged: u64,
    /// Why the relay ended, as a stable snake_case name.
    pub outcome: Option<&'static str>,
}

/// Why a relay could not start or ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    NameNotFound,
    PrivateAddress,
    Unreachable,
    Malformed,
    TooManyRedirects,
    Refused(u64),
    Busy,
    Offline,
    UnknownPayload,
    CodeMissing,
    CodeRejected,
    NoPicture,
    EndedEarly,
    LocalPort,
    Silent,
    Ended,
    Idle,
    Closed,
    Cancelled,
}

impl Failure {
    fn code(self) -> &'static str {
        match self {
            Self::NameNotFound => "name_not_found",
            Self::PrivateAddress => "private_address",
            Self::Unreachable => "unreachable",
            Self::Malformed => "malformed",
            Self::TooManyRedirects => "too_many_redirects",
            Self::Refused(_) => "refused",
            Self::Busy => "busy",
            Self::Offline => "offline",
            Self::UnknownPayload => "unknown_payload",
            Self::CodeMissing => "code_missing",
            Self::CodeRejected => "code_rejected",
            Self::NoPicture => "no_picture",
            Self::EndedEarly => "ended_early",
            Self::LocalPort => "local_port",
            Self::Silent => "silent",
            Self::Ended => "ended",
            Self::Idle => "idle",
            Self::Closed => "closed",
            Self::Cancelled => "cancelled",
        }
    }

    fn error(self) -> VmsError {
        use DeviceProblem as P;
        let (problem, detail) = match self {
            Self::Cancelled => return VmsError::Cancelled,
            Self::Refused(result) => {
                let detail = format!("The video relay refused the stream (result {result}).");
                return VmsError::device(P::Other, detail);
            }
            Self::NameNotFound => (P::NameNotFound, "The video relay's name does not resolve."),
            Self::PrivateAddress => (
                P::Other,
                "The video relay points to a private network address. It was not contacted.",
            ),
            Self::Unreachable => (P::Unreachable, "The video relay did not answer."),
            Self::Malformed => (P::Other, "The video relay sent data this app cannot read."),
            Self::TooManyRedirects => (P::Other, "The video relay redirected too many times."),
            Self::Busy => (
                P::DeviceBusy,
                "The camera has no free video session. Try again later.",
            ),
            Self::Offline => (
                P::Unreachable,
                "The camera is offline or has no video on this channel.",
            ),
            Self::UnknownPayload => (
                P::Other,
                "The camera sends video in a format this app cannot read.",
            ),
            Self::CodeMissing => (
                P::PasswordMissing,
                "The camera encrypts its video. Enter its verification code.",
            ),
            Self::CodeRejected => (
                P::CredentialsRejected { tries_left: None },
                "The verification code does not decrypt this camera's video.",
            ),
            Self::NoPicture => (
                P::Other,
                "No complete picture arrived from the camera in time.",
            ),
            Self::EndedEarly => (P::Other, "The stream ended before the first picture."),
            Self::LocalPort => (P::Other, "The local video port could not be opened."),
            Self::Silent => (P::Unreachable, "The video relay went silent."),
            Self::Ended => (P::Other, "The camera stream ended."),
            Self::Idle => (P::Other, "The stream stopped because nobody watched it."),
            Self::Closed => (P::Other, "The stream was closed."),
        };
        VmsError::device(problem, detail)
    }
}

enum Phase {
    Starting,
    Live(String),
    Ended(Failure),
}

struct Status {
    phase: Phase,
    /// Callers of [`open_relay`] waiting for the first picture.
    waiting: usize,
    report: RelayReport,
}

struct Relay {
    key: RelayKey,
    status: Mutex<Status>,
    changed: Condvar,
    stop: AtomicBool,
}

impl Relay {
    fn report(&self) -> RelayReport {
        let status = self.status.lock();
        let mut report = status.report.clone();
        (report.state, report.outcome) = match status.phase {
            Phase::Starting => (RelayState::Starting, None),
            Phase::Live(_) => (RelayState::Live, None),
            Phase::Ended(failure) => (RelayState::Ended, Some(failure.code())),
        };
        report
    }

    fn note(&self, change: impl FnOnce(&mut RelayReport)) {
        change(&mut self.status.lock().report);
    }
}

#[derive(Default)]
struct Registry {
    running: HashMap<RelayKey, Arc<Relay>>,
    /// The relay each device opened last, kept after it ends for [`relay_report`].
    latest: HashMap<DeviceId, Arc<Relay>>,
}

impl Registry {
    fn forget(&mut self, relay: &Arc<Relay>) {
        if self
            .running
            .get(&relay.key)
            .is_some_and(|r| Arc::ptr_eq(r, relay))
        {
            self.running.remove(&relay.key);
        }
    }
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
}

/// Ends a relay unless it already ended. Callers of [`open_relay`] see `failure`.
fn end(relay: &Arc<Relay>, failure: Failure) {
    let mut registry = registry().lock();
    registry.forget(relay);
    let mut status = relay.status.lock();
    relay.stop.store(true, Ordering::Release);
    if !matches!(status.phase, Phase::Ended(_)) {
        status.phase = Phase::Ended(failure);
    }
    relay.changed.notify_all();
}

/// Opens the stream `ticket` names and returns its loopback RTSP address once the first
/// key picture decodes. A caller with the key of a running relay shares it instead.
///
/// `code` is the camera's verification code, needed when the camera encrypts its video.
/// Setting `cancelled` makes this caller stop waiting; the relay stops when nobody waits.
pub fn open_relay(
    key: RelayKey,
    ticket: RelayTicket,
    code: Option<&SecretString>,
    cancelled: Option<&AtomicBool>,
) -> VmsResult<String> {
    let relay = {
        let mut registry = registry().lock();
        match registry.running.get(&key) {
            Some(relay) => relay.clone(),
            None => {
                let relay = Arc::new(Relay {
                    status: Mutex::new(Status {
                        phase: Phase::Starting,
                        waiting: 0,
                        report: RelayReport {
                            channel: key.channel,
                            quality: key.quality,
                            state: RelayState::Starting,
                            container: None,
                            codec: None,
                            encryption: None,
                            redirects: 0,
                            readers: 0,
                            pictures: 0,
                            damaged: 0,
                            outcome: None,
                        },
                    }),
                    key: key.clone(),
                    changed: Condvar::new(),
                    stop: AtomicBool::new(false),
                });
                let worker = relay.clone();
                let code = code.cloned();
                std::thread::Builder::new()
                    .name("relay".into())
                    .spawn(move || run(&worker, &ticket, code.as_ref()))
                    .map_err(|e| VmsError::ResourceLimit(format!("relay thread: {e}")))?;
                registry.running.insert(key.clone(), relay.clone());
                registry.latest.insert(key.device.clone(), relay.clone());
                relay
            }
        }
    };
    wait(&relay, cancelled)
}

fn wait(relay: &Arc<Relay>, cancelled: Option<&AtomicBool>) -> VmsResult<String> {
    let mut status = relay.status.lock();
    status.waiting += 1;
    loop {
        let result = match &status.phase {
            Phase::Live(url) => Ok(url.clone()),
            Phase::Ended(failure) => Err(failure.error()),
            Phase::Starting if cancelled.is_some_and(|c| c.load(Ordering::Acquire)) => break,
            Phase::Starting => {
                relay.changed.wait_for(&mut status, POLL);
                continue;
            }
        };
        status.waiting -= 1;
        return result;
    }
    drop(status);
    let mut registry = registry().lock();
    let mut status = relay.status.lock();
    status.waiting -= 1;
    if status.waiting == 0 && matches!(status.phase, Phase::Starting) {
        registry.forget(relay);
        status.phase = Phase::Ended(Failure::Cancelled);
        relay.stop.store(true, Ordering::Release);
        relay.changed.notify_all();
    }
    Err(VmsError::Cancelled)
}

/// The loopback address of the relay for `key`, if it is playing.
pub fn running_relay(key: &RelayKey) -> Option<String> {
    let relay = registry().lock().running.get(key)?.clone();
    match &relay.status.lock().phase {
        Phase::Live(url) => Some(url.clone()),
        _ => None,
    }
}

/// Ends the relays whose key `matches`, and with them their players' connections.
pub fn close_relays(matches: impl Fn(&RelayKey) -> bool) {
    let closing: Vec<Arc<Relay>> = registry()
        .lock()
        .running
        .iter()
        .filter(|(key, _)| matches(key))
        .map(|(_, relay)| relay.clone())
        .collect();
    for relay in closing {
        end(&relay, Failure::Closed);
    }
}

/// What the relay the device opened last found out, while it runs and after it ended.
pub fn relay_report(device: &DeviceId) -> Option<RelayReport> {
    let relay = registry().lock().latest.get(device)?.clone();
    Some(relay.report())
}

fn run(relay: &Arc<Relay>, ticket: &RelayTicket, code: Option<&SecretString>) {
    let mut server = None;
    let failure = stream(relay, ticket, code, &mut server);
    let live = server.is_some();
    end(relay, failure);
    drop(server);
    tracing::info!(
        device = %relay.key.device,
        channel = relay.key.channel,
        live,
        outcome = failure.code(),
        "cloud relay ended"
    );
}

/// One TCP connection to the vendor's relay.
struct Link {
    socket: TcpStream,
    frames: wire::Reader,
    seq: u16,
    heard: Instant,
}

impl Link {
    fn open(host: &str, port: u16, loopback: bool) -> Result<Self, Failure> {
        let addr = wire::resolve(host, port, loopback)?;
        let socket =
            TcpStream::connect_timeout(&addr, CONNECT).map_err(|_| Failure::Unreachable)?;
        socket
            .set_read_timeout(Some(POLL))
            .and_then(|()| socket.set_write_timeout(Some(WRITE)))
            .map_err(|_| Failure::Unreachable)?;
        let _ = socket.set_nodelay(true);
        Ok(Self {
            socket,
            frames: wire::Reader::default(),
            seq: 0,
            heard: Instant::now(),
        })
    }

    fn send(&mut self, code: u16, body: &[u8]) -> Result<(), Failure> {
        let frame = wire::encode(Channel::Message, self.seq, code, body);
        self.seq = self.seq.wrapping_add(1);
        self.socket.write_all(&frame).map_err(|_| Failure::Ended)
    }

    /// The next frame, or `None` after a quiet poll interval.
    fn next(&mut self) -> Result<Option<Frame>, Failure> {
        if let Some(frame) = self.frames.next()? {
            return Ok(Some(frame));
        }
        let mut chunk = [0u8; READ_CHUNK];
        match self.socket.read(&mut chunk) {
            Ok(0) => Err(Failure::Ended),
            Ok(n) => {
                self.heard = Instant::now();
                self.frames.push(&chunk[..n])?;
                self.frames.next()
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if self.heard.elapsed() >= SILENCE {
                    Err(Failure::Silent)
                } else {
                    Ok(None)
                }
            }
            Err(_) => Err(Failure::Ended),
        }
    }
}

/// Asks for the stream, following at most [`REDIRECTS`] redirects, and returns the link
/// that carries it with its session.
fn connect(relay: &Relay, ticket: &RelayTicket) -> Result<(Link, String), Failure> {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let mut url = wire::LiveUrl {
        host: &ticket.host,
        port: ticket.port,
        biz_url: &ticket.biz_url,
        serial: &ticket.serial,
        channel: ticket.channel,
        quality: relay.key.quality,
        token: ticket.token.expose(),
        now_ms,
    }
    .build();
    let (mut host, mut port) = (ticket.host.clone(), ticket.port);
    let mut stream_key = None;
    for hop in 0..=REDIRECTS {
        let mut link = Link::open(&host, port, ticket.loopback)?;
        link.send(
            wire::STREAM_INFO_REQ,
            &wire::stream_info_request(&url, stream_key.as_deref()),
        )?;
        let asked = Instant::now();
        let info = loop {
            if relay.stop.load(Ordering::Acquire) {
                return Err(Failure::Closed);
            }
            if asked.elapsed() >= SILENCE {
                return Err(Failure::Unreachable);
            }
            match link.next() {
                Ok(Some(frame))
                    if frame.channel == Channel::Message && frame.code == wire::STREAM_INFO_RSP =>
                {
                    break wire::stream_info(&frame.body)?;
                }
                Ok(_) => {}
                Err(Failure::Ended | Failure::Silent) => return Err(Failure::Unreachable),
                Err(failure) => return Err(failure),
            }
        };
        if let Some((next, key)) = info.redirect() {
            if hop == REDIRECTS {
                return Err(Failure::TooManyRedirects);
            }
            (host, port) = wire::endpoint(next).ok_or(Failure::Malformed)?;
            url = next.to_string();
            stream_key = Some(key.to_string());
            relay.note(|r| r.redirects += 1);
            continue;
        }
        return match info.result {
            0 => Ok((link, info.session.unwrap_or_default())),
            NO_STREAM => Err(Failure::Offline),
            BUSY => Err(Failure::Busy),
            result => Err(Failure::Refused(result)),
        };
    }
    Err(Failure::TooManyRedirects)
}

/// Carries the stream from the vendor's relay to `server` until one side ends.
fn stream(
    relay: &Relay,
    ticket: &RelayTicket,
    code: Option<&SecretString>,
    server: &mut Option<rtsp::Server>,
) -> Failure {
    let (mut link, session) = match connect(relay, ticket) {
        Ok(link) => link,
        Err(failure) => return failure,
    };
    let accepted = Instant::now();
    let mut kept_alive = accepted;
    let mut fed = accepted;
    let mut demux = None;
    let mut video = Video::new(code);
    let mut media = 0usize;
    let failure = loop {
        if relay.stop.load(Ordering::Acquire) {
            break Failure::Closed;
        }
        if kept_alive.elapsed() >= KEEPALIVE {
            if let Err(failure) = link.send(wire::KEEPALIVE_REQ, &wire::keepalive(&session)) {
                break failure;
            }
            kept_alive = Instant::now();
        }
        match server {
            None if accepted.elapsed() >= FIRST_PICTURE => {
                break if media == 0 {
                    Failure::Offline
                } else {
                    video.verdict()
                };
            }
            Some(server) if server.unwatched() >= IDLE => break Failure::Idle,
            Some(_) if fed.elapsed() >= SILENCE => break Failure::Silent,
            _ => {}
        }
        let frame = match link.next() {
            Ok(Some(frame)) => frame,
            Ok(None) => continue,
            Err(failure) => break failure,
        };
        if frame.channel == Channel::Message && frame.code == wire::KEEPALIVE_REQ {
            if let Err(failure) = link.send(wire::KEEPALIVE_RSP, &wire::keepalive(&session)) {
                break failure;
            }
            continue;
        }
        if !frame.channel.media() {
            continue;
        }
        media += frame.body.len();
        fed = Instant::now();
        if let Err(failure) = play(relay, &frame.body, &mut demux, &mut video, server) {
            break failure;
        }
    };
    match (failure, &server) {
        (Failure::Ended, None) => Failure::EndedEarly,
        (Failure::Silent, None) if media == 0 => Failure::Offline,
        (Failure::Silent, None) => video.verdict(),
        _ => failure,
    }
}

/// Takes the pictures out of one media frame and serves them.
fn play(
    relay: &Relay,
    payload: &[u8],
    demux: &mut Option<Demux>,
    video: &mut Video,
    server: &mut Option<rtsp::Server>,
) -> Result<(), Failure> {
    let demux = match demux {
        Some(demux) => demux,
        None => {
            let found = Demux::detect(payload)?;
            relay.note(|r| r.container = Some(found.name()));
            demux.insert(found)
        }
    };
    let mut pieces = Vec::new();
    demux.feed(payload, &mut pieces)?;
    for piece in pieces {
        for unit in video.push(piece)? {
            publish(relay, video, unit, server)?;
        }
    }
    Ok(())
}

fn publish(
    relay: &Relay,
    video: &Video,
    unit: Unit,
    server: &mut Option<rtsp::Server>,
) -> Result<(), Failure> {
    let readers = match server {
        Some(server) => {
            server.publish(unit);
            server.readers()
        }
        None => {
            let Some((codec, layout)) = video.scheme() else {
                return Ok(());
            };
            let started = rtsp::Server::start(codec).map_err(|_| Failure::LocalPort)?;
            started.publish(unit);
            let mut status = relay.status.lock();
            status.report.codec = Some(codec.name());
            status.report.encryption = Some(layout.name());
            if matches!(status.phase, Phase::Starting) {
                status.phase = Phase::Live(started.url.clone());
                relay.changed.notify_all();
            }
            tracing::info!(
                device = %relay.key.device,
                channel = relay.key.channel,
                container = status.report.container.unwrap_or_default(),
                codec = codec.name(),
                encryption = layout.name(),
                "cloud relay live"
            );
            *server = Some(started);
            0
        }
    };
    relay.note(|r| {
        r.pictures += 1;
        r.damaged = video.damaged;
        r.readers = readers;
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::codec::Codec;
    use super::fixtures::*;
    use super::*;
    use std::net::{Ipv4Addr, SocketAddr, TcpListener};
    use std::sync::atomic::AtomicUsize;

    const TOKEN: &str = "tok+en/secret=";
    const SERIAL: &str = "Q98765432";

    fn key_for(channel: u32) -> RelayKey {
        RelayKey {
            account: VendorAccountId::new(),
            device: DeviceId::new(),
            channel,
            quality: StreamQuality::Main,
        }
    }

    fn ticket(addr: SocketAddr) -> RelayTicket {
        RelayTicket {
            host: addr.ip().to_string(),
            port: addr.port(),
            biz_url: "biz=4&dev=OTHER".into(),
            serial: SERIAL.into(),
            channel: 1,
            token: SecretString::new(TOKEN),
            loopback: true,
        }
    }

    fn varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push(v as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    fn text(out: &mut Vec<u8>, field: u64, value: &str) {
        varint(out, field << 3 | 2);
        varint(out, value.len() as u64);
        out.extend_from_slice(value.as_bytes());
    }

    /// A `StreamInfoRsp`.
    fn answer(result: u64, redirect: Option<&str>) -> Vec<u8> {
        let mut out = Vec::new();
        varint(&mut out, 1 << 3);
        varint(&mut out, result);
        text(&mut out, 4, "session-1");
        if let Some(url) = redirect {
            text(&mut out, 5, "vtm-key");
            text(&mut out, 7, url);
        }
        out
    }

    /// Strings in a protobuf message by field number.
    fn texts(body: &[u8]) -> Vec<(u64, String)> {
        let mut out = Vec::new();
        let mut at = 0;
        let read = |at: &mut usize| {
            let mut v = 0u64;
            for shift in (0..64).step_by(7) {
                let b = body[*at];
                *at += 1;
                v |= u64::from(b & 0x7F) << shift;
                if b & 0x80 == 0 {
                    break;
                }
            }
            v
        };
        while at < body.len() {
            let key = read(&mut at);
            let value = read(&mut at);
            if key & 7 == 2 {
                let end = at + value as usize;
                out.push((
                    key >> 3,
                    String::from_utf8_lossy(&body[at..end]).into_owned(),
                ));
                at = end;
            }
        }
        out
    }

    struct Peer {
        socket: TcpStream,
        frames: wire::Reader,
    }

    impl Peer {
        fn frame(&mut self) -> Option<Frame> {
            let mut chunk = [0u8; 4096];
            loop {
                if let Some(frame) = self.frames.next().unwrap() {
                    return Some(frame);
                }
                match self.socket.read(&mut chunk) {
                    Ok(0) | Err(_) => return None,
                    Ok(n) => self.frames.push(&chunk[..n]).unwrap(),
                }
            }
        }

        fn send(&mut self, channel: Channel, code: u16, body: &[u8]) -> bool {
            self.socket
                .write_all(&wire::encode(channel, 0, code, body))
                .is_ok()
        }

        fn stream(&mut self, payloads: &[Vec<u8>]) -> bool {
            payloads.iter().all(|p| self.send(Channel::Stream, 0, p))
        }
    }

    /// A synthetic relay on loopback; `serve` runs once per connection with its request.
    fn relay(
        serve: impl Fn(&mut Peer, Frame) + Send + Sync + 'static,
    ) -> (SocketAddr, Arc<AtomicUsize>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let counted = connections.clone();
        let serve = Arc::new(serve);
        std::thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                counted.fetch_add(1, Ordering::SeqCst);
                let serve = serve.clone();
                std::thread::spawn(move || {
                    let mut peer = Peer {
                        socket,
                        frames: wire::Reader::default(),
                    };
                    if let Some(request) = peer.frame() {
                        serve(&mut peer, request);
                    }
                });
            }
        });
        (addr, connections)
    }

    /// Pictures as MPEG-PS payloads, one per frame of up to 8000 bytes.
    fn ps(codec: Codec, gops: usize, seal: impl Fn(&[u8]) -> Vec<u8>) -> Vec<Vec<u8>> {
        let gop = Gop::new(codec, 4);
        let mut pictures = Vec::new();
        for _ in 0..gops {
            let mut key: Vec<Vec<u8>> = gop.params.iter().map(|p| seal(p)).collect();
            key.push(seal(&gop.slices[0]));
            pictures.push(key);
            pictures.extend(gop.slices[1..].iter().map(|s| vec![seal(s)]));
        }
        let (bytes, _) = ps_stream(codec, &pictures, 4000);
        bytes.chunks(8000).map(<[u8]>::to_vec).collect()
    }

    /// Streams `payloads` after accepting the request, then holds the connection open.
    fn streaming(payloads: Vec<Vec<u8>>) -> impl Fn(&mut Peer, Frame) + Send + Sync {
        move |peer, _| {
            peer.send(Channel::Message, wire::STREAM_INFO_RSP, &answer(0, None));
            if peer.stream(&payloads) {
                while peer.frame().is_some() {}
            }
        }
    }

    fn open(key: &RelayKey, addr: SocketAddr, code: Option<&str>) -> VmsResult<String> {
        let code = code.map(SecretString::new);
        open_relay(key.clone(), ticket(addr), code.as_ref(), None)
    }

    fn problem(result: VmsResult<String>) -> (DeviceProblem, String) {
        match result {
            Err(VmsError::Device { problem, detail }) => (problem, detail),
            other => panic!("expected a device error, got {other:?}"),
        }
    }

    fn rtsp_describe(url: &str) -> String {
        let addr = url.trim_start_matches("rtsp://").split('/').next().unwrap();
        let mut socket = TcpStream::connect(addr).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(socket, "DESCRIBE {url} RTSP/1.0\r\nCSeq: 1\r\n\r\n").unwrap();
        let mut reply = vec![0u8; 8192];
        let n = socket.read(&mut reply).unwrap();
        String::from_utf8_lossy(&reply[..n]).into_owned()
    }

    #[test]
    fn a_redirected_stream_is_served_on_loopback() {
        let (target, _) = relay(streaming(ps(Codec::H264, 3, <[u8]>::to_vec)));
        let redirect = format!("ysproto://{target}/live?dev=X");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let requests = seen.clone();
        let (first, _) = relay(move |peer, request| {
            requests.lock().push(texts(&request.body));
            peer.send(
                Channel::Message,
                wire::STREAM_INFO_RSP,
                &answer(5402, Some(&redirect)),
            );
        });
        let key = key_for(1);
        let url = open(&key, first, None).unwrap();
        assert!(url.starts_with("rtsp://127.0.0.1:"), "{url}");
        assert_eq!(url.rsplit('/').next().unwrap().len(), 32);
        assert_eq!(running_relay(&key).as_deref(), Some(url.as_str()));
        let sdp = rtsp_describe(&url);
        assert!(
            sdp.starts_with("RTSP/1.0 200") && sdp.contains("H264/90000"),
            "{sdp}"
        );

        let request = &seen.lock()[0];
        let live = &request.iter().find(|(f, _)| *f == 1).unwrap().1;
        assert!(live.contains("dev=Q98765432") && live.contains("ssn=tok%2Ben%2Fsecret%3D"));
        assert!(!live.contains("OTHER"), "{live}");
        let report = relay_report(&key.device).unwrap();
        assert_eq!(
            (
                report.state,
                report.container,
                report.codec,
                report.encryption
            ),
            (
                RelayState::Live,
                Some("mpeg_ps"),
                Some("h264"),
                Some("clear")
            )
        );
        assert_eq!((report.redirects, report.outcome), (1, None));
        let json = serde_json::to_string(&report).unwrap();
        assert!(
            !json.contains(SERIAL) && !json.contains("127.0.0.1"),
            "{json}"
        );

        close_relays(|k| k == &key);
        assert_eq!(running_relay(&key), None);
        assert_eq!(relay_report(&key.device).unwrap().outcome, Some("closed"));
    }

    #[test]
    fn relay_answers_become_device_errors() {
        for (result, expected) in [
            (6106, DeviceProblem::Unreachable),
            (6103, DeviceProblem::DeviceBusy),
            (4321, DeviceProblem::Other),
        ] {
            let (addr, _) = relay(move |peer, _| {
                peer.send(
                    Channel::Message,
                    wire::STREAM_INFO_RSP,
                    &answer(result, None),
                );
            });
            let (problem, detail) = problem(open(&key_for(1), addr, None));
            assert_eq!(problem, expected, "{result}: {detail}");
            if result == 4321 {
                assert!(detail.contains("(result 4321)"), "{detail}");
            }
        }
    }

    #[test]
    fn redirects_are_bounded_and_checked() {
        let hops = Arc::new(AtomicUsize::new(0));
        let counted = hops.clone();
        let (addr, _) = relay(move |peer, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            let local = peer.socket.local_addr().unwrap();
            let back = format!("ysproto://{local}/live");
            peer.send(
                Channel::Message,
                wire::STREAM_INFO_RSP,
                &answer(1, Some(&back)),
            );
        });
        let (_, detail) = problem(open(&key_for(1), addr, None));
        assert!(detail.contains("redirected too many times"), "{detail}");
        assert_eq!(hops.load(Ordering::SeqCst), 4);

        for target in [
            "ysproto://10.1.2.3:9000/live",
            "ysproto://[fd00::1]:9000/live",
        ] {
            let (addr, _) = relay(move |peer, _| {
                peer.send(
                    Channel::Message,
                    wire::STREAM_INFO_RSP,
                    &answer(1, Some(target)),
                );
            });
            let (_, detail) = problem(open(&key_for(1), addr, None));
            assert!(
                detail.contains("private network address"),
                "{target}: {detail}"
            );
        }

        let (addr, connections) = relay(streaming(Vec::new()));
        let mut real = ticket(addr);
        real.loopback = false;
        let result = open_relay(key_for(1), real, None, None);
        assert!(problem(result).1.contains("private network address"));
        assert_eq!(connections.load(Ordering::SeqCst), 0, "nothing was sent");
    }

    #[test]
    fn the_session_is_kept_alive() {
        let keepalives = Arc::new(Mutex::new(Vec::new()));
        let seen = keepalives.clone();
        let payloads = ps(Codec::H265, 2, <[u8]>::to_vec);
        let (addr, _) = relay(move |peer, _| {
            peer.send(Channel::Message, wire::STREAM_INFO_RSP, &answer(0, None));
            peer.stream(&payloads);
            peer.send(Channel::Message, wire::KEEPALIVE_REQ, &[]);
            while let Some(frame) = peer.frame() {
                seen.lock().push((frame.code, texts(&frame.body)));
            }
        });
        let key = key_for(2);
        let url = open(&key, addr, None).unwrap();
        let started = Instant::now();
        while keepalives.lock().len() < 2 && started.elapsed() < Duration::from_secs(8) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let session = vec![(1, "session-1".to_string())];
        assert_eq!(
            keepalives.lock()[..2],
            [
                (wire::KEEPALIVE_RSP, session.clone()),
                (wire::KEEPALIVE_REQ, session)
            ]
        );
        assert!(rtsp_describe(&url).contains("H265/90000"));
        close_relays(|k| k == &key);
    }

    #[test]
    fn the_code_is_told_apart_from_missing_video() {
        let codec = Codec::H264;
        let sealed = ps(codec, 3, |nal| header_clear(codec, nal, CODE, false));
        for (code, expected) in [
            (None, DeviceProblem::PasswordMissing),
            (
                Some("WRONG1"),
                DeviceProblem::CredentialsRejected { tries_left: None },
            ),
        ] {
            let (addr, _) = relay(streaming(sealed.clone()));
            let started = Instant::now();
            let (problem, detail) = problem(open(&key_for(1), addr, code));
            assert_eq!(problem, expected, "{detail}");
            assert!(
                started.elapsed() < FIRST_PICTURE,
                "decided from the stream itself"
            );
        }
        let (addr, _) = relay(streaming(sealed));
        let key = key_for(1);
        open(&key, addr, Some(CODE)).unwrap();
        let report = relay_report(&key.device).unwrap();
        assert_eq!(report.encryption, Some("header_clear"));
        close_relays(|k| k == &key);
    }

    #[test]
    fn callers_share_one_relay_and_cancel_alone() {
        let (addr, connections) = relay(streaming(ps(Codec::H264, 3, <[u8]>::to_vec)));
        let key = key_for(3);
        let joined = {
            let key = key.clone();
            std::thread::spawn(move || open(&key, addr, None))
        };
        let url = open(&key, addr, None).unwrap();
        assert_eq!(joined.join().unwrap().unwrap(), url);
        assert_eq!(connections.load(Ordering::SeqCst), 1);
        close_relays(|k| k == &key);

        let (silent, _) = relay(|peer, _| while peer.frame().is_some() {});
        let cancelled = AtomicBool::new(false);
        let key = key_for(4);
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                cancelled.store(true, Ordering::Release);
            });
            let result = open_relay(key.clone(), ticket(silent), None, Some(&cancelled));
            assert_eq!(result, Err(VmsError::Cancelled));
        });
        assert_eq!(
            relay_report(&key.device).unwrap().outcome,
            Some("cancelled")
        );
    }

    #[test]
    fn the_stream_ending_early_or_in_an_unknown_format_is_reported() {
        let (addr, _) = relay(|peer, _| {
            peer.send(Channel::Message, wire::STREAM_INFO_RSP, &answer(0, None));
            peer.stream(&[vec![0x47; 100]]);
            while peer.frame().is_some() {}
        });
        let (_, detail) = problem(open(&key_for(1), addr, None));
        assert!(detail.contains("format this app cannot read"), "{detail}");

        let half = vec![ps(Codec::H264, 1, <[u8]>::to_vec)[0][..1500].to_vec()];
        let (addr, _) = relay(move |peer, _| {
            peer.send(Channel::Message, wire::STREAM_INFO_RSP, &answer(0, None));
            peer.stream(&half);
        });
        let (_, detail) = problem(open(&key_for(1), addr, None));
        assert!(
            detail.contains("ended before the first picture"),
            "{detail}"
        );
    }

    #[test]
    fn nothing_secret_is_shown() {
        let ticket = ticket(SocketAddr::from((Ipv4Addr::LOCALHOST, 9)));
        assert_eq!(format!("{ticket:?}"), "RelayTicket { .. }");
        let failures = [
            Failure::NameNotFound,
            Failure::PrivateAddress,
            Failure::Unreachable,
            Failure::Malformed,
            Failure::TooManyRedirects,
            Failure::Refused(7),
            Failure::Busy,
            Failure::Offline,
            Failure::UnknownPayload,
            Failure::CodeMissing,
            Failure::CodeRejected,
            Failure::NoPicture,
            Failure::EndedEarly,
            Failure::LocalPort,
            Failure::Silent,
            Failure::Ended,
            Failure::Idle,
            Failure::Closed,
        ];
        for failure in failures {
            let VmsError::Device { detail, .. } = failure.error() else {
                panic!("{failure:?}");
            };
            assert!(
                detail.ends_with('.') && !detail.contains('\u{2014}'),
                "{detail}"
            );
        }
    }
}
