//! A synthetic EZVIZ / Hik-Connect cloud relay (VTM) on loopback, fed by the simulator's
//! GStreamer encoder. It answers the stream request, redirects once or refuses when asked,
//! answers keepalives and sends the video as MPEG-PS or RTP, optionally encrypted with a
//! verification code. Stalling and disconnecting play a camera or relay going away.
//!
//! The wire format, both containers and AES are written here from the protocol facts, apart
//! from the client in `vms-vendors`, so tests compare two implementations. This is not
//! evidence for real relays.

use gstreamer as gst;
use gstreamer::prelude::*;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

const MAGIC: u8 = 0x24;
const MESSAGE: u8 = 0x00;
const STREAM: u8 = 0x01;
const KEEPALIVE_REQ: u16 = 0x132;
const KEEPALIVE_RSP: u16 = 0x133;
const STREAM_INFO_REQ: u16 = 0x13B;
const STREAM_INFO_RSP: u16 = 0x13C;
const SESSION: &str = "sim-session";
const STREAM_KEY: &str = "sim-stream-key";
/// A result the relay gives for a request it won't serve.
const REFUSED: u64 = 4;
const PS_FRAME: usize = 8000;
const PES_PAYLOAD: usize = 4000;
const RTP_PAYLOAD: usize = 1200;
const ENCRYPTED_PREFIX: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Payload {
    Ps,
    Rtp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    H265,
}

impl VideoCodec {
    /// Whether GStreamer can encode it on this computer.
    pub fn available(self) -> bool {
        if gst::init().is_err() {
            return false;
        }
        let has = |name: &str| gst::ElementFactory::find(name).is_some();
        match self {
            Self::H264 => has("h264parse") && (has("x264enc") || has("openh264enc")),
            Self::H265 => has("h265parse") && has("x265enc"),
        }
    }

    fn header_len(self) -> usize {
        match self {
            Self::H264 => 1,
            Self::H265 => 2,
        }
    }

    fn nal_type(self, nal: &[u8]) -> u8 {
        match (self, nal.first()) {
            (Self::H264, Some(b)) => b & 0x1F,
            (Self::H265, Some(b)) => b >> 1 & 0x3F,
            (_, None) => 0xFF,
        }
    }

    fn parameter_set(self, nal: &[u8]) -> bool {
        match self {
            Self::H264 => matches!(self.nal_type(nal), 7 | 8),
            Self::H265 => matches!(self.nal_type(nal), 32..=34),
        }
    }

    fn key_slice(self, nal: &[u8]) -> bool {
        match self {
            Self::H264 => self.nal_type(nal) == 5,
            Self::H265 => matches!(self.nal_type(nal), 16..=21),
        }
    }
}

#[derive(Debug, Clone)]
pub struct VtmConfig {
    pub payload: Payload,
    pub codec: VideoCodec,
    /// Encrypts the body of parameter sets and key slices with this verification code,
    /// leaving NAL headers and inter slices clear.
    pub code: Option<String>,
    /// The relay first sends the client on to a second relay.
    pub redirect: bool,
    /// Answers every request with this result instead of the stream.
    pub refuse: Option<u64>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl Default for VtmConfig {
    fn default() -> Self {
        Self {
            payload: Payload::Ps,
            codec: VideoCodec::H264,
            code: None,
            redirect: false,
            refuse: None,
            width: 640,
            height: 360,
            fps: 15,
        }
    }
}

struct State {
    cfg: VtmConfig,
    stop: AtomicBool,
    stalled: AtomicBool,
    requests: Mutex<Vec<String>>,
    keepalives: AtomicUsize,
    sockets: Mutex<Vec<TcpStream>>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct VtmServer {
    pub port: u16,
    ports: Vec<u16>,
    state: Arc<State>,
}

impl VtmServer {
    pub fn start(cfg: VtmConfig) -> Result<Self, String> {
        gst::init().map_err(|e| e.to_string())?;
        // Builds the encoder once, so its plugins load before a client starts its clock.
        gst::parse::launch(&encoder(&cfg)).map_err(|e| e.to_string())?;
        let bind = || {
            let listener =
                TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| e.to_string())?;
            let port = listener.local_addr().map_err(|e| e.to_string())?.port();
            Ok::<_, String>((listener, port))
        };
        let (front, port) = bind()?;
        let behind = if cfg.redirect { Some(bind()?) } else { None };
        let state = Arc::new(State {
            cfg,
            stop: AtomicBool::new(false),
            stalled: AtomicBool::new(false),
            requests: Mutex::new(Vec::new()),
            keepalives: AtomicUsize::new(0),
            sockets: Mutex::new(Vec::new()),
        });
        let mut ports = vec![port];
        let redirect_to = behind.as_ref().map(|(_, p)| *p);
        spawn_accept(front, state.clone(), Hop::Front { redirect_to })?;
        if let Some((listener, p)) = behind {
            ports.push(p);
            spawn_accept(listener, state.clone(), Hop::Behind)?;
        }
        Ok(Self { port, ports, state })
    }

    /// Stops sending video. Keepalives are still answered, like a relay whose camera stopped.
    pub fn stall(&self) {
        self.state.stalled.store(true, Ordering::Release);
    }

    /// Closes every connection, like a relay going away.
    pub fn disconnect(&self) {
        for socket in locked(&self.state.sockets).drain(..) {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    /// The stream URLs asked for, in order, on both relays.
    pub fn requests(&self) -> Vec<String> {
        locked(&self.state.requests).clone()
    }

    pub fn keepalives(&self) -> usize {
        self.state.keepalives.load(Ordering::Acquire)
    }
}

impl Drop for VtmServer {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Release);
        self.disconnect();
        for port in &self.ports {
            let _ = TcpStream::connect_timeout(
                &SocketAddr::from((Ipv4Addr::LOCALHOST, *port)),
                Duration::from_millis(200),
            );
        }
    }
}

#[derive(Clone, Copy)]
enum Hop {
    Front { redirect_to: Option<u16> },
    Behind,
}

fn spawn_accept(listener: TcpListener, state: Arc<State>, hop: Hop) -> Result<(), String> {
    std::thread::Builder::new()
        .name("vtm-accept".into())
        .spawn(move || {
            for socket in listener.incoming() {
                if state.stop.load(Ordering::Acquire) {
                    break;
                }
                let Ok(socket) = socket else { continue };
                let state = state.clone();
                let _ = std::thread::Builder::new()
                    .name("vtm-conn".into())
                    .spawn(move || serve(socket, &state, hop));
            }
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn frame(channel: u8, seq: u16, code: u16, body: &[u8]) -> Vec<u8> {
    let mut out = vec![MAGIC, channel];
    out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(body);
    out
}

/// The code and body of the next frame; `None` when the connection ends or desyncs.
fn read_frame(socket: &mut TcpStream) -> Option<(u8, u16, Vec<u8>)> {
    let mut header = [0u8; 8];
    socket.read_exact(&mut header).ok()?;
    if header[0] != MAGIC {
        return None;
    }
    let mut body = vec![0u8; usize::from(u16::from_be_bytes([header[2], header[3]]))];
    socket.read_exact(&mut body).ok()?;
    Some((header[1], u16::from_be_bytes([header[6], header[7]]), body))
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

/// The string fields of a protobuf message.
fn texts(body: &[u8]) -> Vec<(u64, String)> {
    fn read(body: &[u8], at: &mut usize) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = *body.get(*at)?;
            *at += 1;
            v |= u64::from(b & 0x7F) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    let mut out = Vec::new();
    let mut at = 0;
    while at < body.len() {
        let Some(key) = read(body, &mut at) else {
            break;
        };
        let value = match key & 7 {
            0 => read(body, &mut at),
            2 => read(body, &mut at).and_then(|len| {
                let end = at.checked_add(usize::try_from(len).ok()?)?;
                let bytes = body.get(at..end)?;
                out.push((key >> 3, String::from_utf8_lossy(bytes).into_owned()));
                at = end;
                Some(len)
            }),
            _ => None,
        };
        if value.is_none() {
            break;
        }
    }
    out
}

fn stream_info(result: u64, redirect: Option<&str>) -> Vec<u8> {
    let mut out = Vec::new();
    varint(&mut out, 1 << 3);
    varint(&mut out, result);
    if let Some(url) = redirect {
        text(&mut out, 5, STREAM_KEY);
        text(&mut out, 7, url);
    } else if result == 0 {
        text(&mut out, 4, SESSION);
    }
    out
}

type Writer = Arc<Mutex<TcpStream>>;

fn send(writer: &Writer, channel: u8, code: u16, body: &[u8]) -> bool {
    locked(writer)
        .write_all(&frame(channel, 0, code, body))
        .is_ok()
}

fn serve(mut socket: TcpStream, state: &State, hop: Hop) {
    let Ok(clone) = socket.try_clone() else {
        return;
    };
    locked(&state.sockets).push(clone);
    let Ok(writer) = socket.try_clone() else {
        return;
    };
    let writer: Writer = Arc::new(Mutex::new(writer));
    let Some((MESSAGE, STREAM_INFO_REQ, body)) = read_frame(&mut socket) else {
        return;
    };
    let fields = texts(&body);
    let field = |n: u64| {
        fields
            .iter()
            .find(|(f, _)| *f == n)
            .map(|(_, v)| v.as_str())
    };
    let url = field(1).unwrap_or_default().to_string();
    locked(&state.requests).push(url.clone());
    let (result, redirect) = match (state.cfg.refuse, hop) {
        (Some(result), _) => (result, None),
        (
            None,
            Hop::Front {
                redirect_to: Some(port),
            },
        ) => {
            let rest = url.split_once("/live").map_or("", |(_, rest)| rest);
            (1, Some(format!("ysproto://127.0.0.1:{port}/live{rest}")))
        }
        (None, Hop::Behind) if field(2) != Some(STREAM_KEY) => (REFUSED, None),
        (None, _) => (0, None),
    };
    let answer = stream_info(result, redirect.as_deref());
    if !send(&writer, MESSAGE, STREAM_INFO_RSP, &answer) || result != 0 {
        return;
    }
    let keepalives = writer.clone();
    std::thread::scope(|s| {
        s.spawn(|| {
            while let Some((channel, code, body)) = read_frame(&mut socket) {
                if channel == MESSAGE && code == KEEPALIVE_REQ {
                    state.keepalives.fetch_add(1, Ordering::AcqRel);
                    send(&keepalives, MESSAGE, KEEPALIVE_RSP, &body);
                }
            }
        });
        if let Err(e) = pump(state, &writer) {
            eprintln!("vtm simulator: {e}");
        }
        let _ = locked(&writer).shutdown(Shutdown::Both);
    });
}

fn encoder(cfg: &VtmConfig) -> String {
    let (w, h, fps) = (cfg.width & !1, cfg.height & !1, cfg.fps);
    let kbps = (w * h / 900).clamp(256, 4096);
    let (encoder, parser, caps) = match cfg.codec {
        VideoCodec::H264 if gst::ElementFactory::find("x264enc").is_some() => (
            format!(
                "x264enc tune=zerolatency speed-preset=ultrafast bitrate={kbps} key-int-max={fps}"
            ),
            "h264parse",
            "video/x-h264",
        ),
        VideoCodec::H264 => (
            format!("openh264enc bitrate={} gop-size={fps}", kbps * 1000),
            "h264parse",
            "video/x-h264",
        ),
        VideoCodec::H265 => (
            format!(
                "x265enc tune=zerolatency speed-preset=ultrafast bitrate={kbps} key-int-max={fps}"
            ),
            "h265parse",
            "video/x-h265",
        ),
    };
    format!(
        "videotestsrc is-live=true pattern=ball ! video/x-raw,format=I420,width={w},height={h},framerate={fps}/1 \
         ! {encoder} ! {parser} config-interval=-1 ! {caps},stream-format=byte-stream,alignment=au \
         ! appsink name=sink sync=false max-buffers=100"
    )
}

/// Encodes video for one connection and sends it until the connection or server ends.
fn pump(state: &State, writer: &Writer) -> Result<(), String> {
    let pipeline = gst::parse::launch(&encoder(&state.cfg))
        .map_err(|e| e.to_string())?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "the encoder is not a pipeline".to_string())?;
    let sink = pipeline.by_name("sink").ok_or("the encoder has no sink")?;
    pipeline
        .set_state(gst::State::Playing)
        .map_err(|e| e.to_string())?;
    let mut mux = Muxer::new(&state.cfg);
    while !state.stop.load(Ordering::Acquire) {
        let timeout = 100 * gst::ClockTime::MSECOND.nseconds();
        let Some(sample) = sink.emit_by_name::<Option<gst::Sample>>("try-pull-sample", &[&timeout])
        else {
            continue;
        };
        let Some(buffer) = sample.buffer() else {
            continue;
        };
        let Ok(map) = buffer.map_readable() else {
            continue;
        };
        if state.stalled.load(Ordering::Acquire) {
            continue;
        }
        let ts = buffer.pts().map_or(0, |t| t.nseconds()) * 9 / 100_000;
        let sent = mux
            .picture(&annex_b(&map), ts)
            .iter()
            .all(|payload| send(writer, STREAM, 0, payload));
        if !sent {
            break;
        }
    }
    let _ = pipeline.set_state(gst::State::Null);
    Ok(())
}

/// NAL units of an Annex B access unit.
fn annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i..i + 3] == [0, 0, 1] {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nals = Vec::new();
    for (n, &start) in starts.iter().enumerate() {
        let end = starts.get(n + 1).map_or(data.len(), |next| next - 3);
        let mut nal = &data[start..end];
        while let [rest @ .., 0] = nal {
            nal = rest;
        }
        if !nal.is_empty() {
            nals.push(nal);
        }
    }
    nals
}

struct Muxer {
    payload: Payload,
    codec: VideoCodec,
    cipher: Option<Aes128>,
    seq: u16,
}

impl Muxer {
    fn new(cfg: &VtmConfig) -> Self {
        let cipher = cfg.code.as_deref().map(|code| {
            let mut key = [0u8; 16];
            let n = code.len().min(16);
            key[..n].copy_from_slice(&code.as_bytes()[..n]);
            Aes128::new(key)
        });
        Self {
            payload: cfg.payload,
            codec: cfg.codec,
            cipher,
            seq: 0x4000,
        }
    }

    /// One access unit as the payloads of relay frames.
    fn picture(&mut self, nals: &[&[u8]], ts: u64) -> Vec<Vec<u8>> {
        let key = nals.iter().any(|n| self.codec.key_slice(n));
        let nals: Vec<Vec<u8>> = nals.iter().map(|n| self.seal(n)).collect();
        match self.payload {
            Payload::Ps => ps(self.codec, &nals, ts, key)
                .chunks(PS_FRAME)
                .map(<[u8]>::to_vec)
                .collect(),
            Payload::Rtp => self.rtp(&nals, ts as u32),
        }
    }

    /// Encrypts the body after the NAL header, in whole blocks within the first 4096 bytes.
    fn seal(&self, nal: &[u8]) -> Vec<u8> {
        let mut out = nal.to_vec();
        let hdr = self.codec.header_len();
        if let Some(cipher) = &self.cipher
            && (self.codec.parameter_set(nal) || self.codec.key_slice(nal))
            && out.len() > hdr
        {
            let body = &mut out[hdr..];
            let n = body.len().min(ENCRYPTED_PREFIX) / 16 * 16;
            for block in body[..n].chunks_mut(16) {
                cipher.encrypt(block);
            }
        }
        out
    }

    fn rtp(&mut self, nals: &[Vec<u8>], ts: u32) -> Vec<Vec<u8>> {
        let hdr = self.codec.header_len();
        let mut out = Vec::new();
        for (i, nal) in nals.iter().enumerate() {
            let last = i + 1 == nals.len();
            if nal.len() <= RTP_PAYLOAD {
                out.push(self.packet(&[nal], ts, last));
                continue;
            }
            let pieces: Vec<&[u8]> = nal[hdr..].chunks(RTP_PAYLOAD).collect();
            for (j, piece) in pieces.iter().enumerate() {
                let end = j + 1 == pieces.len();
                let edge = if j == 0 { 0x80 } else { 0 } | if end { 0x40 } else { 0 };
                let fu = match self.codec {
                    VideoCodec::H264 => vec![nal[0] & 0xE0 | 28, edge | nal[0] & 0x1F],
                    VideoCodec::H265 => vec![
                        nal[0] & 0x81 | 49 << 1,
                        nal[1],
                        edge | self.codec.nal_type(nal),
                    ],
                };
                out.push(self.packet(&[&fu, piece], ts, last && end));
            }
        }
        out
    }

    fn packet(&mut self, parts: &[&[u8]], ts: u32, marker: bool) -> Vec<u8> {
        let mut p = vec![0x80, 96 | if marker { 0x80 } else { 0 }];
        p.extend_from_slice(&self.seq.to_be_bytes());
        p.extend_from_slice(&ts.to_be_bytes());
        p.extend_from_slice(&0x5157_4D31u32.to_be_bytes());
        for part in parts {
            p.extend_from_slice(part);
        }
        self.seq = self.seq.wrapping_add(1);
        p
    }
}

/// An MPEG-2 program stream pack for one access unit: pack header, a stream map before key
/// pictures, then PES packets with the time stamp on the first.
fn ps(codec: VideoCodec, nals: &[Vec<u8>], ts: u64, key: bool) -> Vec<u8> {
    let scr = ts & 0x1_FFFF_FFFF;
    let mut out = vec![
        0,
        0,
        1,
        0xBA,
        0x44 | ((scr >> 27) & 0x38) as u8 | ((scr >> 28) & 0x03) as u8,
        (scr >> 20) as u8,
        0x04 | ((scr >> 12) & 0xF8) as u8 | ((scr >> 13) & 0x03) as u8,
        (scr >> 5) as u8,
        0x04 | ((scr << 3) & 0xF8) as u8,
        0x01,
        0x01,
        0x89,
        0xC3,
        0xF8,
    ];
    if key {
        let stream_type = match codec {
            VideoCodec::H264 => 0x1B,
            VideoCodec::H265 => 0x24,
        };
        // The client doesn't check the map's CRC, so it stays zero.
        out.extend_from_slice(&[0, 0, 1, 0xBC, 0, 14, 0x80, 0x01, 0, 0, 0, 4]);
        out.extend_from_slice(&[stream_type, 0xE0, 0, 0, 0, 0, 0, 0]);
    }
    let mut es = Vec::new();
    for nal in nals {
        es.extend_from_slice(&[0, 0, 0, 1]);
        es.extend_from_slice(nal);
    }
    for (i, chunk) in es.chunks(PES_PAYLOAD).enumerate() {
        let header: Vec<u8> = if i == 0 {
            vec![
                0x80,
                0x80,
                5,
                0x21 | ((ts >> 29) & 0x0E) as u8,
                (ts >> 22) as u8,
                0x01 | ((ts >> 14) & 0xFE) as u8,
                (ts >> 7) as u8,
                0x01 | ((ts << 1) & 0xFE) as u8,
            ]
        } else {
            vec![0x80, 0, 0]
        };
        out.extend_from_slice(&[0, 0, 1, 0xE0]);
        out.extend_from_slice(&((header.len() + chunk.len()) as u16).to_be_bytes());
        out.extend_from_slice(&header);
        out.extend_from_slice(chunk);
    }
    out
}

/// AES-128 block encryption (FIPS-197), enough to encrypt video like a camera does.
struct Aes128 {
    keys: [[u8; 16]; 11],
    sbox: [u8; 256],
}

fn xtime(b: u8) -> u8 {
    b << 1 ^ if b & 0x80 != 0 { 0x1B } else { 0 }
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0;
    while b != 0 {
        if b & 1 != 0 {
            p ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    p
}

impl Aes128 {
    fn new(key: [u8; 16]) -> Self {
        let mut sbox = [0u8; 256];
        for (i, out) in sbox.iter_mut().enumerate() {
            let inverse = (1..=255u8).find(|&y| gf_mul(i as u8, y) == 1).unwrap_or(0);
            let (mut r, mut x) = (inverse, inverse);
            for _ in 0..4 {
                x = x.rotate_left(1);
                r ^= x;
            }
            *out = r ^ 0x63;
        }
        let mut keys = [[0u8; 16]; 11];
        keys[0] = key;
        let mut rcon = 1u8;
        for r in 1..11 {
            let prev = keys[r - 1];
            let mut t = [prev[13], prev[14], prev[15], prev[12]];
            for b in &mut t {
                *b = sbox[usize::from(*b)];
            }
            t[0] ^= rcon;
            rcon = xtime(rcon);
            let mut next = [0u8; 16];
            for i in 0..16 {
                next[i] = prev[i] ^ if i < 4 { t[i] } else { next[i - 4] };
            }
            keys[r] = next;
        }
        Self { keys, sbox }
    }

    fn encrypt(&self, block: &mut [u8]) {
        let mut s = [0u8; 16];
        for (i, b) in s.iter_mut().enumerate() {
            *b = block[i] ^ self.keys[0][i];
        }
        for (r, key) in self.keys.iter().enumerate().skip(1) {
            for b in &mut s {
                *b = self.sbox[usize::from(*b)];
            }
            let t = s;
            for c in 0..4 {
                for row in 0..4 {
                    s[row + 4 * c] = t[row + 4 * ((c + row) % 4)];
                }
            }
            if r < 10 {
                for column in s.chunks_mut(4) {
                    let a = [column[0], column[1], column[2], column[3]];
                    let all = a[0] ^ a[1] ^ a[2] ^ a[3];
                    for row in 0..4 {
                        column[row] = a[row] ^ all ^ xtime(a[row] ^ a[(row + 1) % 4]);
                    }
                }
            }
            for (b, k) in s.iter_mut().zip(key) {
                *b ^= k;
            }
        }
        block.copy_from_slice(&s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_matches_the_fips_197_example() {
        let key: [u8; 16] = std::array::from_fn(|i| i as u8);
        let mut block: [u8; 16] = std::array::from_fn(|i| (i as u8) * 0x11);
        Aes128::new(key).encrypt(&mut block);
        assert_eq!(hex::encode(block), "69c4e0d86a7b0430d8cdb78070b4c55a");
    }

    #[test]
    fn annex_b_units_come_out_without_start_codes() {
        let au = [
            0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4, 0,
        ];
        assert_eq!(
            annex_b(&au),
            [&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 4][..]]
        );
    }

    #[test]
    fn requests_and_answers_use_protobuf_fields() {
        let mut body = Vec::new();
        text(&mut body, 1, "ysproto://h:1/live?dev=A");
        varint(&mut body, 4 << 3);
        varint(&mut body, 0);
        text(&mut body, 2, STREAM_KEY);
        assert_eq!(
            texts(&body),
            [
                (1, "ysproto://h:1/live?dev=A".to_string()),
                (2, STREAM_KEY.to_string())
            ]
        );
        let redirect = stream_info(1, Some("ysproto://x:2/live"));
        assert_eq!(
            texts(&redirect),
            [
                (5, STREAM_KEY.to_string()),
                (7, "ysproto://x:2/live".to_string())
            ]
        );
    }
}
