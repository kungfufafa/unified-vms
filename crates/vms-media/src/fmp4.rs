//! Zero-reencode H.264/fMP4 passthrough session for browser MSE streaming.
//!
//! Remuxes RTSP H.264 directly (`rtspsrc -> rtph264depay -> h264parse -> mp4mux -> appsink`)
//! into an ISO BMFF init segment (`ftyp` + `moov`) followed by `moof` + `mdat` fragments,
//! without decoding or re-encoding video frames. Multiple HTTP viewers fan out from one
//! shared session per `(ChannelId, StreamQuality)`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use parking_lot::{Condvar, Mutex};
use vms_domain::{FailureKind, ReconnectPolicy, SessionState};

use crate::{Denied, MediaSource, Refused, RtspAttempt, classify_error, configure_rtsp_playback};

const MAX_BUFFERED_FRAGMENTS: usize = 16;
// An abandoned HTTP response must not hold the RTSP pipeline open indefinitely.
const PLAYBACK_IDLE: Duration = Duration::from_secs(60);
const DEFAULT_AVC_CODEC: &str = "avc1.42e01e";

#[derive(Clone)]
pub struct Fmp4Config {
    /// Target fragmented MP4 duration in milliseconds (lower = lower latency).
    pub fragment_duration_ms: u32,
    pub latency_ms: u32,
    pub connect_timeout: Duration,
    pub stall_timeout: Duration,
    pub policy: ReconnectPolicy,
    /// A private recording ends at this much video or EOS, whichever comes first.
    /// Live viewers share a session with no duration limit.
    pub playback_duration: Option<Duration>,
}

impl Default for Fmp4Config {
    fn default() -> Self {
        Self {
            fragment_duration_ms: 500,
            latency_ms: 200,
            connect_timeout: Duration::from_secs(10),
            stall_timeout: Duration::from_secs(6),
            policy: ReconnectPolicy::default(),
            playback_duration: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fmp4Stats {
    pub fragments: u64,
    pub bytes: u64,
    pub connects: u64,
    pub reconnect_attempts: u64,
    pub codec: Option<String>,
    pub last_error: Option<String>,
    pub wrong_passwords: u32,
}

#[derive(Clone)]
pub struct Fmp4Init {
    pub bytes: Arc<[u8]>,
    pub codec: String,
    pub generation: u64,
}

#[derive(Clone)]
pub struct Fmp4Fragment {
    pub seq: u64,
    pub generation: u64,
    pub bytes: Arc<[u8]>,
    /// When the pipeline delivered the fragment, before any wait for the playback reader.
    pub received_at: Instant,
}

pub enum FragmentWait {
    Fragment(Fmp4Fragment),
    /// The upstream session reconnected and produced a new init segment.
    Reset,
    /// The session stopped or reached EOS.
    Eos,
    /// No fragment arrived before the timeout or caller stopped allowing reads.
    Timeout,
}

struct BufferState {
    generation: u64,
    init: Option<Fmp4Init>,
    fragments: VecDeque<Fmp4Fragment>,
    next_seq: u64,
    ended: bool,
    /// The pipeline feeding `generation` is shutting down.
    closed: bool,
}

struct Shared {
    state: Mutex<SessionState>,
    stats: Mutex<Fmp4Stats>,
    buffer: Mutex<BufferState>,
    ready: Condvar,
    stop: AtomicBool,
    playback: bool,
}

impl Shared {
    fn new(playback: bool) -> Self {
        Self {
            state: Mutex::new(SessionState::Idle),
            stats: Mutex::new(Fmp4Stats::default()),
            buffer: Mutex::new(BufferState {
                generation: 0,
                init: None,
                fragments: VecDeque::with_capacity(MAX_BUFFERED_FRAGMENTS),
                next_seq: 0,
                ended: false,
                closed: false,
            }),
            ready: Condvar::new(),
            stop: AtomicBool::new(false),
            playback,
        }
    }

    fn set_state(&self, s: SessionState) {
        let mut cur = self.state.lock();
        if *cur != s {
            tracing::debug!(state = %s.label(), "fmp4 session state");
            *cur = s;
            drop(cur);
            self.ready.notify_all();
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn begin_generation(&self) -> u64 {
        let mut buf = self.buffer.lock();
        buf.generation += 1;
        buf.init = None;
        buf.fragments.clear();
        buf.next_seq = 0;
        buf.ended = false;
        buf.closed = false;
        let generation = buf.generation;
        drop(buf);
        self.ready.notify_all();
        generation
    }

    fn mark_ended(&self) {
        self.buffer.lock().ended = true;
        self.ready.notify_all();
    }

    /// The pipeline feeding `generation` is shutting down: its producer stops waiting for room.
    fn close(&self, generation: u64) {
        let mut buf = self.buffer.lock();
        if buf.generation == generation {
            buf.closed = true;
        }
        drop(buf);
        self.ready.notify_all();
    }

    /// Whether the playback reader has let the queue fill, so the producer waits on the reader
    /// rather than on the camera.
    fn held_by_reader(&self) -> bool {
        self.playback && self.buffer.lock().fragments.len() >= MAX_BUFFERED_FRAGMENTS
    }

    fn push_init(&self, generation: u64, bytes: Vec<u8>, codec: String) {
        let mut stats = self.stats.lock();
        stats.bytes += bytes.len() as u64;
        stats.codec = Some(codec.clone());
        drop(stats);

        let mut buf = self.buffer.lock();
        if buf.generation == generation {
            buf.init = Some(Fmp4Init {
                bytes: bytes.into(),
                codec,
                generation,
            });
            drop(buf);
            self.ready.notify_all();
        }
    }

    fn push_fragment(&self, generation: u64, bytes: Vec<u8>) {
        let received_at = Instant::now();
        let byte_count = bytes.len() as u64;
        let mut buf = self.buffer.lock();
        if self.playback {
            // The playback reader must get every fragment: wait for it to make room instead of
            // evicting. Once the pipeline shuts down or the session stops nothing more joins the
            // queue, so a fragment dropped then never leaves a gap.
            while buf.generation == generation
                && !buf.closed
                && !self.stopped()
                && buf.fragments.len() >= MAX_BUFFERED_FRAGMENTS
            {
                if received_at.elapsed() >= PLAYBACK_IDLE {
                    tracing::warn!(
                        "stopping fMP4 playback after the reader stopped consuming video"
                    );
                    self.stop.store(true, Ordering::Release);
                    break;
                }
                self.ready.wait_for(&mut buf, Duration::from_millis(100));
            }
            if buf.closed || self.stopped() {
                return;
            }
        }
        if buf.generation != generation {
            return;
        }
        buf.next_seq += 1;
        let seq = buf.next_seq;
        if buf.fragments.len() >= MAX_BUFFERED_FRAGMENTS {
            buf.fragments.pop_front();
        }
        buf.fragments.push_back(Fmp4Fragment {
            seq,
            generation,
            bytes: bytes.into(),
            received_at,
        });
        drop(buf);
        let mut stats = self.stats.lock();
        stats.fragments += 1;
        stats.bytes += byte_count;
        drop(stats);
        self.ready.notify_all();
    }
}

/// A running H.264/fMP4 passthrough session. Dropping it stops the pipeline and joins the worker.
pub struct Fmp4Session {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Fmp4Session {
    pub fn start(source: MediaSource, cfg: Fmp4Config) -> Self {
        let shared = Arc::new(Shared::new(cfg.playback_duration.is_some()));
        let worker = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("vms-fmp4".into())
            .spawn(move || run(worker, source, cfg))
            .ok();
        if thread.is_none() {
            shared.set_state(SessionState::Offline {
                failure: FailureKind::ResourceLimit,
                detail: "could not spawn fMP4 media worker".into(),
            });
            shared.mark_ended();
        }
        Self { shared, thread }
    }

    pub fn state(&self) -> SessionState {
        self.shared.state.lock().clone()
    }

    pub fn stats(&self) -> Fmp4Stats {
        self.shared.stats.lock().clone()
    }

    pub fn init_segment(&self) -> Option<Fmp4Init> {
        self.shared.buffer.lock().init.clone()
    }

    /// Waits until the init segment (`ftyp` + `moov`) is available, the session goes
    /// terminal/stopped, `timeout` elapses, or `allowed()` returns false.
    pub fn wait_for_init(
        &self,
        timeout: Duration,
        mut allowed: impl FnMut() -> bool,
    ) -> Option<Fmp4Init> {
        let deadline = Instant::now() + timeout;
        let mut buf = self.shared.buffer.lock();
        loop {
            if let Some(init) = buf.init.clone() {
                return Some(init);
            }
            if buf.ended || self.shared.stopped() || self.state().is_terminal() || !allowed() {
                return None;
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let wait = (deadline - now).min(Duration::from_millis(100));
            self.shared.ready.wait_for(&mut buf, wait);
        }
    }

    /// Waits for the next fragment after `after_seq` in `generation`.
    /// For live sessions, `after_seq == 0` starts at the latest
    /// buffered fragment so viewers join at the live edge. For playback,
    /// `after_seq == 0` starts from the oldest buffered fragment so nothing is skipped. Playback
    /// has a single reader, so asking for the fragment after `after_seq` frees the room of those
    /// up to it for the producer.
    pub fn next_fragment(
        &self,
        generation: u64,
        after_seq: u64,
        timeout: Duration,
        mut allowed: impl FnMut() -> bool,
    ) -> FragmentWait {
        let deadline = Instant::now() + timeout;
        let mut buf = self.shared.buffer.lock();
        if self.shared.playback && buf.generation == generation {
            let queued = buf.fragments.len();
            buf.fragments.retain(|fragment| fragment.seq > after_seq);
            if buf.fragments.len() < queued {
                self.shared.ready.notify_all();
            }
        }
        loop {
            if buf.generation != generation {
                return FragmentWait::Reset;
            }
            let candidate = if after_seq == 0 && !self.shared.playback {
                buf.fragments.back().cloned()
            } else {
                buf.fragments
                    .iter()
                    .find(|fragment| fragment.seq > after_seq)
                    .cloned()
            };
            if let Some(fragment) = candidate {
                return FragmentWait::Fragment(fragment);
            }
            if buf.ended || self.shared.stopped() || self.state().is_terminal() {
                return FragmentWait::Eos;
            }
            if !allowed() {
                return FragmentWait::Timeout;
            }
            let now = Instant::now();
            if now >= deadline {
                return FragmentWait::Timeout;
            }
            let wait = (deadline - now).min(Duration::from_millis(100));
            self.shared.ready.wait_for(&mut buf, wait);
        }
    }

    pub fn request_stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.ready.notify_all();
    }

    pub fn stop_in_background(mut self) {
        self.request_stop();
        drop(self.thread.take());
    }

    fn shutdown(&mut self) {
        self.request_stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Fmp4Session {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum Outcome {
    Stopped,
    Failed {
        kind: FailureKind,
        detail: String,
        had_data: bool,
    },
}

struct PipelineGuard {
    pipeline: gst::Pipeline,
    shared: Arc<Shared>,
    generation: u64,
}

impl Drop for PipelineGuard {
    fn drop(&mut self) {
        // A producer waiting on the playback reader holds the streaming thread, which Null waits
        // for: release it first.
        self.shared.close(self.generation);
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

fn run(shared: Arc<Shared>, source: MediaSource, cfg: Fmp4Config) {
    if let Err(err) = crate::init() {
        shared.set_state(SessionState::Offline {
            failure: FailureKind::Codec,
            detail: format!("GStreamer init failed: {err}"),
        });
        shared.mark_ended();
        return;
    }

    let mut attempt: u32 = 0;
    loop {
        if shared.stopped() {
            break;
        }
        shared.set_state(SessionState::Connecting);
        match run_once(&shared, &source, &cfg) {
            Outcome::Stopped => break,
            Outcome::Failed {
                kind,
                detail,
                had_data,
            } => {
                if shared.playback && kind == FailureKind::EndOfStream && had_data {
                    shared.set_state(SessionState::Ended);
                    shared.mark_ended();
                    return;
                }
                let detail = vms_security::redact_text(&detail);
                tracing::warn!(failure = ?kind, %detail, "fmp4 session failed");
                shared.stats.lock().last_error = Some(detail.clone());
                if had_data {
                    attempt = 0;
                }
                attempt += 1;
                if kind.is_permanent() || cfg.policy.exhausted(attempt) {
                    shared.set_state(SessionState::Offline {
                        failure: kind,
                        detail,
                    });
                    shared.mark_ended();
                    return;
                }
                let delay = cfg.policy.delay(attempt, rand::random::<f64>());
                shared.stats.lock().reconnect_attempts += 1;
                shared.set_state(SessionState::Reconnecting {
                    attempt,
                    retry_in_ms: delay.as_millis() as u64,
                    last_failure: kind,
                });
                let until = Instant::now() + delay;
                while Instant::now() < until {
                    if shared.stopped() {
                        shared.set_state(SessionState::Ended);
                        shared.mark_ended();
                        return;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }
    shared.set_state(SessionState::Ended);
    shared.mark_ended();
}

fn make(name: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(name)
        .build()
        .map_err(|_| format!("GStreamer element '{name}' is missing"))
}

fn failed(kind: FailureKind, detail: impl Into<String>, had_data: bool) -> Outcome {
    Outcome::Failed {
        kind,
        detail: detail.into(),
        had_data,
    }
}

fn refused_outcome(refused: Refused, had_data: bool) -> Outcome {
    Outcome::Failed {
        kind: refused.failure(),
        detail: refused.detail().into(),
        had_data,
    }
}

struct PlaybackClock {
    first: Option<Duration>,
    position: Duration,
    advanced_at: Instant,
}

impl PlaybackClock {
    fn new(now: Instant) -> Self {
        Self {
            first: None,
            position: Duration::ZERO,
            advanced_at: now,
        }
    }

    fn elapsed(&mut self, timestamp: Option<Duration>, now: Instant) -> Duration {
        if let Some(ts) = timestamp {
            let first = *self.first.get_or_insert_with(|| {
                self.advanced_at = now;
                ts
            });
            let position = ts.saturating_sub(first);
            if position > self.position {
                self.position = position;
                self.advanced_at = now;
            }
        }
        // Fall back to wall time only while the recorder's timestamps are missing or frozen.
        self.position + now.saturating_duration_since(self.advanced_at)
    }
}

/// Cut on the encoded video clock before muxing. A blocked HTTP writer changes delivery
/// time, and a recorder can keep sending past the requested range. EOS flushes the final
/// partial fragment through the same queue as the rest of the recording.
fn limit_playback(pad: &gst::Pad, duration: Duration) {
    let clock = Mutex::new(PlaybackClock::new(Instant::now()));
    let end = Once::new();
    pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
        let timestamp = info
            .buffer()
            .and_then(|b| b.dts_or_pts())
            .map(|ts| Duration::from_nanos(ts.nseconds()));
        if clock.lock().elapsed(timestamp, Instant::now()) < duration {
            return gst::PadProbeReturn::Ok;
        }
        end.call_once(|| {
            pad.push_event(gst::event::Eos::new());
        });
        gst::PadProbeReturn::Drop
    });
}

fn run_once(shared: &Arc<Shared>, source: &MediaSource, cfg: &Fmp4Config) -> Outcome {
    let Some(rtsp) = source.rtsp() else {
        return failed(
            FailureKind::Codec,
            "H.264 passthrough requires an RTSP source",
            false,
        );
    };

    let stop = || shared.stopped();
    let mut attempt = match RtspAttempt::begin(source, cfg.connect_timeout, &stop) {
        Ok(attempt) => attempt,
        Err(Denied::Stopped) => return Outcome::Stopped,
        Err(Denied::Refused(refused)) => return refused_outcome(refused, false),
        Err(Denied::Unreachable { detail, .. }) => {
            return failed(FailureKind::Transport, detail, false);
        }
    };

    let generation = shared.begin_generation();
    let pipeline = gst::Pipeline::new();
    let src = match make("rtspsrc") {
        Ok(el) => el,
        Err(err) => return failed(FailureKind::Codec, err, false),
    };
    src.set_property("location", rtsp.uri);
    configure_rtsp_playback(
        &src,
        rtsp.username.map(String::as_str),
        rtsp.password.map(|p| p.expose()),
        rtsp.prefer_tcp,
        cfg.latency_ms,
        attempt.guard(),
        rtsp.onvif_range,
    );

    let mux = match make("mp4mux") {
        Ok(el) => el,
        Err(err) => return failed(FailureKind::Codec, err, false),
    };
    mux.set_property("fragment-duration", cfg.fragment_duration_ms.max(100));
    mux.set_property("streamable", true);

    let sink_el = match make("appsink") {
        Ok(el) => el,
        Err(err) => return failed(FailureKind::Codec, err, false),
    };
    let Ok(appsink) = sink_el.clone().downcast::<gst_app::AppSink>() else {
        return failed(FailureKind::Codec, "appsink downcast failed", false);
    };
    appsink.set_property("sync", false);
    appsink.set_property("max-buffers", 32u32);
    appsink.set_property("drop", false);

    if let Err(err) = pipeline.add_many([&src, &mux, &sink_el]) {
        return failed(FailureKind::Unknown, err.to_string(), false);
    }
    if let Err(err) = gst::Element::link_many([&mux, &sink_el]) {
        return failed(FailureKind::Codec, err.to_string(), false);
    }

    let linked = Arc::new(AtomicBool::new(false));
    let unsupported_codec = Arc::new(Mutex::new(None::<String>));
    let pl_w = pipeline.downgrade();
    let mux_w = mux.downgrade();
    let linked_cb = Arc::clone(&linked);
    let unsupported_cb = Arc::clone(&unsupported_codec);
    let playback_duration = cfg.playback_duration;

    src.connect_pad_added(move |_, pad| {
        if linked_cb.load(Ordering::Acquire) {
            return;
        }
        let Some(caps) = pad.current_caps() else {
            return;
        };
        let Some(structure) = caps.structure(0) else {
            return;
        };
        if structure.get::<&str>("media").ok() != Some("video") {
            return;
        }
        let encoding = structure.get::<&str>("encoding-name").unwrap_or("unknown");
        if !encoding.eq_ignore_ascii_case("H264") {
            *unsupported_cb.lock() = Some(encoding.to_owned());
            return;
        }
        let (Some(pl), Some(mux)) = (pl_w.upgrade(), mux_w.upgrade()) else {
            return;
        };
        let (Ok(depay), Ok(parse)) = (make("rtph264depay"), make("h264parse")) else {
            return;
        };
        parse.set_property("config-interval", -1i32);
        if pl.add_many([&depay, &parse]).is_err() || depay.link(&parse).is_err() {
            return;
        }
        let (Some(mux_pad), Some(parse_src), Some(depay_sink)) = (
            mux.request_pad_simple("video_%u"),
            parse.static_pad("src"),
            depay.static_pad("sink"),
        ) else {
            return;
        };
        if parse_src.link(&mux_pad).is_err() {
            return;
        }
        if let Some(duration) = playback_duration {
            limit_playback(&parse_src, duration);
        }
        let _ = depay.sync_state_with_parent();
        let _ = parse.sync_state_with_parent();
        if pad.link(&depay_sink).is_ok() {
            linked_cb.store(true, Ordering::Release);
        }
    });

    let last_activity = Arc::new(Mutex::new(Instant::now()));
    let had_data = Arc::new(AtomicBool::new(false));
    let accumulator = Arc::new(Mutex::new(BoxAccumulator::default()));
    let shared_cb = Arc::clone(shared);
    let activity_cb = Arc::clone(&last_activity);
    let had_data_cb = Arc::clone(&had_data);
    let acc_cb = Arc::clone(&accumulator);

    appsink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let Some(buffer) = sample.buffer() else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                let Ok(map) = buffer.map_readable() else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                *activity_cb.lock() = Instant::now();
                let events = acc_cb.lock().push(map.as_slice());
                for event in events {
                    match event {
                        Fmp4Event::Init { bytes, codec } => {
                            shared_cb.push_init(generation, bytes, codec);
                        }
                        Fmp4Event::Fragment(bytes) => {
                            let first = !had_data_cb.swap(true, Ordering::AcqRel);
                            if first {
                                shared_cb.stats.lock().connects += 1;
                                shared_cb.set_state(SessionState::Playing);
                            }
                            shared_cb.push_fragment(generation, bytes);
                        }
                    }
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );

    let _guard = PipelineGuard {
        pipeline: pipeline.clone(),
        shared: Arc::clone(shared),
        generation,
    };
    if let Err(err) = pipeline.set_state(gst::State::Playing) {
        return failed(FailureKind::Unknown, err.to_string(), false);
    }
    let Some(bus) = pipeline.bus() else {
        return failed(FailureKind::Unknown, "pipeline has no bus", false);
    };

    let started = Instant::now();
    loop {
        if shared.stopped() {
            return Outcome::Stopped;
        }
        if let Some(refusal) = attempt.poll() {
            shared.stats.lock().wrong_passwords += attempt.wrong_passwords();
            return refused_outcome(refusal, had_data.load(Ordering::Acquire));
        }
        if let Some(codec) = unsupported_codec.lock().take() {
            return failed(
                FailureKind::Codec,
                format!("H.264 passthrough unsupported for {codec} stream"),
                false,
            );
        }
        if let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(50)) {
            match msg.view() {
                gst::MessageView::Eos(_) => {
                    return failed(
                        FailureKind::EndOfStream,
                        "stream ended",
                        had_data.load(Ordering::Acquire),
                    );
                }
                gst::MessageView::Error(e) => {
                    let debug = e.debug().map(|d| d.to_string()).unwrap_or_default();
                    let text = format!("{} ({debug})", e.error());
                    let kind = classify_error(&text);
                    let had = had_data.load(Ordering::Acquire);
                    if let Some(refusal) = attempt.failed(kind) {
                        shared.stats.lock().wrong_passwords += attempt.wrong_passwords();
                        return refused_outcome(refusal, had);
                    }
                    return failed(kind, text, had);
                }
                _ => {}
            }
        }
        let had = had_data.load(Ordering::Acquire);
        if !had && started.elapsed() > cfg.connect_timeout {
            return failed(
                FailureKind::Transport,
                "timed out waiting for H.264 stream",
                false,
            );
        }
        if shared.held_by_reader() {
            // A slow playback reader, not the camera, is holding the stream back.
            *last_activity.lock() = Instant::now();
        }
        if had && last_activity.lock().elapsed() > cfg.stall_timeout {
            shared.set_state(SessionState::Stalled);
            return failed(FailureKind::Transport, "H.264 stream stalled", true);
        }
    }
}

enum Fmp4Event {
    Init { bytes: Vec<u8>, codec: String },
    Fragment(Vec<u8>),
}

/// Assembles raw ISO BMFF bytes from `mp4mux` into complete init (`ftyp` + `moov`) and
/// media fragment (`moof` + `mdat`) payloads so viewers always receive box-aligned units.
#[derive(Default)]
struct BoxAccumulator {
    pending: Vec<u8>,
    init_buf: Vec<u8>,
    has_ftyp: bool,
    init_emitted: bool,
    frag_buf: Vec<u8>,
    has_moof: bool,
    last_sample_dur: u32,
}

impl BoxAccumulator {
    fn push(&mut self, chunk: &[u8]) -> Vec<Fmp4Event> {
        self.pending.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some((box_type, box_bytes)) = self.take_box() {
            match &box_type {
                b"ftyp" => {
                    self.init_buf.clear();
                    self.init_buf.extend_from_slice(&box_bytes);
                    self.has_ftyp = true;
                    self.init_emitted = false;
                }
                b"moov" => {
                    if !self.has_ftyp {
                        self.init_buf.clear();
                    }
                    let codec = extract_avc_codec(&box_bytes)
                        .unwrap_or_else(|| DEFAULT_AVC_CODEC.to_owned());
                    self.last_sample_dur = extract_trex_default_duration(&box_bytes);
                    self.init_buf.extend_from_slice(&box_bytes);
                    let init_bytes = std::mem::take(&mut self.init_buf);
                    self.has_ftyp = false;
                    self.init_emitted = true;
                    events.push(Fmp4Event::Init {
                        bytes: init_bytes,
                        codec,
                    });
                }
                b"moof" => {
                    self.frag_buf.clear();
                    self.frag_buf
                        .extend_from_slice(&normalize_moof(&box_bytes, &mut self.last_sample_dur));
                    self.has_moof = true;
                }
                b"mdat" if self.has_moof && self.init_emitted => {
                    self.frag_buf.extend_from_slice(&box_bytes);
                    let frag_bytes = std::mem::take(&mut self.frag_buf);
                    self.has_moof = false;
                    events.push(Fmp4Event::Fragment(frag_bytes));
                }
                _ => {}
            }
        }
        events
    }

    fn take_box(&mut self) -> Option<([u8; 4], Vec<u8>)> {
        if self.pending.len() < 8 {
            return None;
        }
        let size32 = u32::from_be_bytes([
            self.pending[0],
            self.pending[1],
            self.pending[2],
            self.pending[3],
        ]);
        let box_type = [
            self.pending[4],
            self.pending[5],
            self.pending[6],
            self.pending[7],
        ];
        let total = if size32 == 1 {
            if self.pending.len() < 16 {
                return None;
            }
            let size64 = u64::from_be_bytes([
                self.pending[8],
                self.pending[9],
                self.pending[10],
                self.pending[11],
                self.pending[12],
                self.pending[13],
                self.pending[14],
                self.pending[15],
            ]);
            usize::try_from(size64).ok()?
        } else if size32 >= 8 {
            size32 as usize
        } else {
            // Corrupt/zero box size; discard to avoid spinning forever.
            self.pending.clear();
            return None;
        };
        if self.pending.len() < total {
            return None;
        }
        let rest = self.pending.split_off(total);
        let bytes = std::mem::replace(&mut self.pending, rest);
        Some((box_type, bytes))
    }
}

/// Normalizes a `moof` box emitted by GStreamer `mp4mux` for strict ISO-BMFF MSE parsers
/// (Chrome `ChunkDemuxer` / FFmpeg):
/// - Sets `default-base-is-moof` (`0x020000`) on `tfhd`.
/// - Merges multiple per-sample `trun` boxes in a `traf` into a single `trun` box with an
///   explicit `data_offset = moof_len + 8`, working around GStreamer `qtmux` omitting
///   `data_offset` on subsequent `trun` boxes.
/// - Fills missing sample durations (when `qtmux` omits duration on trailing `trun`s and
///   neither `tfhd` nor `trex` sets `default_sample_duration`) from the last observed
///   non-zero sample duration so Chrome does not create timeline gaps between fragments.
fn normalize_moof(moof: &[u8], last_sample_dur: &mut u32) -> Vec<u8> {
    let Some(children) = parse_child_boxes(moof, 8) else {
        return moof.to_vec();
    };
    let mut rebuilt = Vec::with_capacity(children.len());
    let mut merged_trun = false;

    for (kind, box_bytes) in children {
        if &kind != b"traf" {
            rebuilt.push(box_bytes.to_vec());
            continue;
        }
        let Some(traf_children) = parse_child_boxes(box_bytes, 8) else {
            return moof.to_vec();
        };
        let mut other_boxes: Vec<Vec<u8>> = Vec::new();
        let mut truns: Vec<&[u8]> = Vec::new();
        let mut def_dur: u32 = 0;
        let mut def_size: u32 = 0;
        let mut def_flags: u32 = 0;

        for (ckind, cbytes) in traf_children {
            match &ckind {
                b"trun" => truns.push(cbytes),
                b"tfhd" if cbytes.len() >= 16 => {
                    let mut tfhd = cbytes.to_vec();
                    let flags = u32::from_be_bytes([0, tfhd[9], tfhd[10], tfhd[11]]);
                    let mut off = 16usize;
                    if flags & 0x01 != 0 {
                        off += 8;
                    }
                    if flags & 0x02 != 0 {
                        off += 4;
                    }
                    if flags & 0x08 != 0 && off + 4 <= tfhd.len() {
                        def_dur = u32::from_be_bytes([
                            tfhd[off],
                            tfhd[off + 1],
                            tfhd[off + 2],
                            tfhd[off + 3],
                        ]);
                        if def_dur > 0 {
                            *last_sample_dur = def_dur;
                        }
                        off += 4;
                    }
                    if flags & 0x10 != 0 && off + 4 <= tfhd.len() {
                        def_size = u32::from_be_bytes([
                            tfhd[off],
                            tfhd[off + 1],
                            tfhd[off + 2],
                            tfhd[off + 3],
                        ]);
                        off += 4;
                    }
                    if flags & 0x20 != 0 && off + 4 <= tfhd.len() {
                        def_flags = u32::from_be_bytes([
                            tfhd[off],
                            tfhd[off + 1],
                            tfhd[off + 2],
                            tfhd[off + 3],
                        ]);
                    }
                    // Set default-base-is-moof (0x020000).
                    tfhd[9] |= 0x02;
                    other_boxes.push(tfhd);
                }
                _ => other_boxes.push(cbytes.to_vec()),
            }
        }

        if truns.len() <= 1 {
            let mut body = Vec::new();
            for b in other_boxes {
                body.extend_from_slice(&b);
            }
            for t in truns {
                body.extend_from_slice(t);
            }
            rebuilt.push(wrap_box(b"traf", &body));
            continue;
        }

        let mut samples: Vec<(u32, u32, u32, i32)> = Vec::new();
        let mut has_cto = false;
        let mut parse_ok = true;
        for tr in &truns {
            if tr.len() < 16 {
                parse_ok = false;
                break;
            }
            let flags = u32::from_be_bytes([0, tr[9], tr[10], tr[11]]);
            let count = u32::from_be_bytes([tr[12], tr[13], tr[14], tr[15]]);
            let mut off = 16usize;
            if flags & 0x001 != 0 {
                off += 4;
            }
            let first_flags = if flags & 0x004 != 0 && off + 4 <= tr.len() {
                let v = u32::from_be_bytes([tr[off], tr[off + 1], tr[off + 2], tr[off + 3]]);
                off += 4;
                Some(v)
            } else {
                None
            };
            for i in 0..count {
                let mut dur = def_dur;
                let mut sz = def_size;
                let mut sf = if i == 0 {
                    first_flags.unwrap_or(def_flags)
                } else {
                    def_flags
                };
                let mut cto: i32 = 0;
                if flags & 0x100 != 0 {
                    if off + 4 > tr.len() {
                        parse_ok = false;
                        break;
                    }
                    dur = u32::from_be_bytes([tr[off], tr[off + 1], tr[off + 2], tr[off + 3]]);
                    off += 4;
                }
                if flags & 0x200 != 0 {
                    if off + 4 > tr.len() {
                        parse_ok = false;
                        break;
                    }
                    sz = u32::from_be_bytes([tr[off], tr[off + 1], tr[off + 2], tr[off + 3]]);
                    off += 4;
                }
                if flags & 0x400 != 0 {
                    if off + 4 > tr.len() {
                        parse_ok = false;
                        break;
                    }
                    sf = u32::from_be_bytes([tr[off], tr[off + 1], tr[off + 2], tr[off + 3]]);
                    off += 4;
                }
                if flags & 0x800 != 0 {
                    if off + 4 > tr.len() {
                        parse_ok = false;
                        break;
                    }
                    cto = i32::from_be_bytes([tr[off], tr[off + 1], tr[off + 2], tr[off + 3]]);
                    if cto != 0 {
                        has_cto = true;
                    }
                    off += 4;
                }
                if dur > 0 {
                    *last_sample_dur = dur;
                } else {
                    dur = *last_sample_dur;
                }
                if sz > 0 {
                    samples.push((dur, sz, sf, cto));
                }
            }
            if !parse_ok {
                break;
            }
        }
        if !parse_ok || samples.is_empty() {
            return moof.to_vec();
        }

        let merged_flags: u32 = if has_cto { 0x000F01 } else { 0x000701 };
        let entry_size = if has_cto { 16 } else { 12 };
        let mut trun_body = Vec::with_capacity(12 + samples.len() * entry_size);
        trun_body.extend_from_slice(&merged_flags.to_be_bytes());
        trun_body.extend_from_slice(&(samples.len() as u32).to_be_bytes());
        trun_body.extend_from_slice(&0i32.to_be_bytes()); // data_offset patched below
        for (dur, sz, sf, cto) in samples {
            trun_body.extend_from_slice(&dur.to_be_bytes());
            trun_body.extend_from_slice(&sz.to_be_bytes());
            trun_body.extend_from_slice(&sf.to_be_bytes());
            if has_cto {
                trun_body.extend_from_slice(&cto.to_be_bytes());
            }
        }

        let mut traf_body = Vec::new();
        for b in other_boxes {
            traf_body.extend_from_slice(&b);
        }
        traf_body.extend_from_slice(&wrap_box(b"trun", &trun_body));
        rebuilt.push(wrap_box(b"traf", &traf_body));
        merged_trun = true;
    }

    let mut moof_body = Vec::new();
    for b in rebuilt {
        moof_body.extend_from_slice(&b);
    }
    let mut out = wrap_box(b"moof", &moof_body);
    if merged_trun {
        let data_offset = (out.len() as i32) + 8;
        if let Some(pos) = out.windows(4).position(|w| w == b"trun")
            && pos + 16 <= out.len()
        {
            out[pos + 12..pos + 16].copy_from_slice(&data_offset.to_be_bytes());
        }
    }
    out
}

fn parse_child_boxes(container: &[u8], start: usize) -> Option<Vec<([u8; 4], &[u8])>> {
    if container.len() < start {
        return None;
    }
    let mut pos = start;
    let mut out = Vec::new();
    while pos < container.len() {
        if pos + 8 > container.len() {
            return None;
        }
        let sz = u32::from_be_bytes([
            container[pos],
            container[pos + 1],
            container[pos + 2],
            container[pos + 3],
        ]) as usize;
        if sz < 8 || pos + sz > container.len() {
            return None;
        }
        let kind = [
            container[pos + 4],
            container[pos + 5],
            container[pos + 6],
            container[pos + 7],
        ];
        out.push((kind, &container[pos..pos + sz]));
        pos += sz;
    }
    Some(out)
}

fn wrap_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let len = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(len as usize);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

/// Reads `default_sample_duration` from the `trex` box inside `moov` if present.
fn extract_trex_default_duration(moov: &[u8]) -> u32 {
    for window in moov.windows(24) {
        if &window[0..4] == b"trex" {
            return u32::from_be_bytes([window[16], window[17], window[18], window[19]]);
        }
    }
    0
}

/// Extracts an RFC 6381 H.264 codec string (`avc1.PPCCLL`) from an `avcC` box inside `moov`.
fn extract_avc_codec(moov: &[u8]) -> Option<String> {
    // Locate the 4-byte 'avcC' box type followed by configurationVersion == 1 and 3 profile bytes.
    for window in moov.windows(8) {
        if &window[0..4] == b"avcC" && window[4] == 1 {
            return Some(format!(
                "avc1.{:02x}{:02x}{:02x}",
                window[5], window[6], window[7]
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    use super::*;

    /// A session with no pipeline: the test drives `Shared` as the media worker would.
    fn bare_session(playback: bool) -> Fmp4Session {
        Fmp4Session {
            shared: Arc::new(Shared::new(playback)),
            thread: None,
        }
    }

    /// Reads fragments in order until the session ends or none arrives in time; returns each
    /// fragment's one-byte payload.
    fn read_to_end(session: &Fmp4Session, generation: u64) -> Vec<u8> {
        let mut payloads = Vec::new();
        let mut last_seq = 0;
        while let FragmentWait::Fragment(fragment) =
            session.next_fragment(generation, last_seq, Duration::from_secs(5), || true)
        {
            last_seq = fragment.seq;
            payloads.push(fragment.bytes[0]);
        }
        payloads
    }

    #[test]
    fn late_playback_reader_receives_every_fragment_in_order() {
        let session = bare_session(true);
        let shared = Arc::clone(&session.shared);
        let generation = shared.begin_generation();
        let (pushed, pushes) = mpsc::channel();
        let producer = thread::spawn(move || {
            for payload in 1..=20u8 {
                shared.push_fragment(generation, vec![payload]);
                pushed.send(payload).unwrap();
            }
            shared.mark_ended();
        });

        // The reader arrives only once the producer has pushed all it can without one.
        let mut pushed_before_reader = 0;
        while pushes.recv_timeout(Duration::from_millis(300)).is_ok() {
            pushed_before_reader += 1;
        }
        let payloads = read_to_end(&session, generation);

        assert_eq!(payloads, (1..=20).collect::<Vec<u8>>());
        assert_eq!(pushed_before_reader, MAX_BUFFERED_FRAGMENTS);
        producer.join().unwrap();
    }

    /// Runs `work` on its own thread; the receiver hears when it finishes.
    fn spawn_done(work: impl FnOnce() + Send + 'static) -> mpsc::Receiver<()> {
        let (done, finished) = mpsc::channel();
        thread::spawn(move || {
            work();
            let _ = done.send(());
        });
        finished
    }

    #[test]
    fn live_viewers_join_at_the_edge_without_holding_the_camera() {
        let session = bare_session(false);
        let shared = Arc::clone(&session.shared);
        let generation = shared.begin_generation();
        let camera = Arc::clone(&shared);
        let finished = spawn_done(move || {
            for payload in 1..=20u8 {
                camera.push_fragment(generation, vec![payload]);
            }
        });
        assert!(
            finished.recv_timeout(Duration::from_secs(2)).is_ok(),
            "nobody watching must not hold a live camera back"
        );

        let FragmentWait::Fragment(edge) =
            session.next_fragment(generation, 0, Duration::ZERO, || true)
        else {
            panic!("a live viewer joins at the newest fragment");
        };
        assert_eq!(edge.bytes[0], 20);
        shared.push_fragment(generation, vec![21]);
        let FragmentWait::Fragment(next) =
            session.next_fragment(generation, edge.seq, Duration::ZERO, || true)
        else {
            panic!("the viewer follows the live edge");
        };
        assert_eq!(next.bytes[0], 21);
    }

    #[test]
    fn slow_playback_reader_gets_everything_while_the_producer_stays_a_queue_ahead() {
        let session = bare_session(true);
        let shared = Arc::clone(&session.shared);
        let generation = shared.begin_generation();
        let pushed = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&pushed);
        let producer = thread::spawn(move || {
            for payload in 1..=40u8 {
                shared.push_fragment(generation, vec![payload]);
                counter.fetch_add(1, Ordering::AcqRel);
            }
            shared.mark_ended();
        });

        let mut payloads = Vec::new();
        let mut last_seq = 0;
        while let FragmentWait::Fragment(fragment) =
            session.next_fragment(generation, last_seq, Duration::from_secs(5), || true)
        {
            last_seq = fragment.seq;
            payloads.push(fragment.bytes[0]);
            thread::sleep(Duration::from_millis(5));
            assert!(pushed.load(Ordering::Acquire) <= payloads.len() + MAX_BUFFERED_FRAGMENTS);
        }

        assert_eq!(payloads, (1..=40).collect::<Vec<u8>>());
        producer.join().unwrap();
    }

    /// Fills a playback queue with payloads 1 to 16, then starts pushing payload 17, which must
    /// wait for the reader.
    fn held_producer(session: &Fmp4Session) -> (u64, mpsc::Receiver<()>) {
        let shared = Arc::clone(&session.shared);
        let generation = shared.begin_generation();
        for payload in 1..=MAX_BUFFERED_FRAGMENTS as u8 {
            shared.push_fragment(generation, vec![payload]);
        }
        let finished = spawn_done(move || {
            shared.push_fragment(generation, vec![MAX_BUFFERED_FRAGMENTS as u8 + 1]);
        });
        assert!(
            finished.recv_timeout(Duration::from_millis(200)).is_err(),
            "a full playback queue holds the producer"
        );
        (generation, finished)
    }

    #[test]
    fn dropping_a_playback_session_releases_a_waiting_producer() {
        let session = bare_session(true);
        let (_, finished) = held_producer(&session);
        drop(session);
        assert!(finished.recv_timeout(Duration::from_secs(2)).is_ok());
    }

    #[test]
    fn pipeline_shutdown_releases_a_waiting_producer_without_a_gap() {
        let session = bare_session(true);
        let (generation, finished) = held_producer(&session);
        session.shared.close(generation);
        assert!(finished.recv_timeout(Duration::from_secs(2)).is_ok());

        // Reading frees room, yet a late fragment from the closing pipeline must not follow
        // the one it dropped.
        let first = session.next_fragment(generation, 1, Duration::ZERO, || true);
        assert!(matches!(first, FragmentWait::Fragment(_)));
        session.shared.push_fragment(generation, vec![0xfe]);
        session.shared.mark_ended();
        assert_eq!(
            read_to_end(&session, generation),
            (2..=MAX_BUFFERED_FRAGMENTS as u8).collect::<Vec<u8>>()
        );
    }

    #[test]
    fn a_fragment_held_back_by_the_reader_keeps_its_arrival_time() {
        let session = bare_session(true);
        let (generation, finished) = held_producer(&session);
        thread::sleep(Duration::from_millis(300));
        let stamp = |after_seq| match session.next_fragment(
            generation,
            after_seq,
            Duration::from_secs(5),
            || true,
        ) {
            FragmentWait::Fragment(fragment) => fragment.received_at,
            _ => panic!("fragment {} is missing", after_seq + 1),
        };

        // Fragment 17 waited at least 500 ms for room behind fragment 16.
        let queued = stamp(MAX_BUFFERED_FRAGMENTS as u64 - 1);
        assert!(finished.recv_timeout(Duration::from_secs(2)).is_ok());
        let held = stamp(MAX_BUFFERED_FRAGMENTS as u64);
        assert!(held.duration_since(queued) < Duration::from_millis(250));
    }

    #[test]
    fn a_new_generation_releases_a_waiting_producer() {
        let session = bare_session(true);
        let (_, finished) = held_producer(&session);
        let next = session.shared.begin_generation();
        assert!(finished.recv_timeout(Duration::from_secs(2)).is_ok());
        session.shared.mark_ended();
        assert!(read_to_end(&session, next).is_empty());
    }

    #[test]
    fn playback_clock_follows_video_even_when_delivery_takes_longer_than_the_clip() {
        let start = Instant::now();
        let seconds = Duration::from_secs;
        let mut clock = PlaybackClock::new(start - seconds(2));
        assert_eq!(clock.elapsed(Some(seconds(42)), start), Duration::ZERO);
        // Reading is still progressing, even though ten seconds of video took two minutes.
        for second in 1..=10 {
            assert_eq!(
                clock.elapsed(Some(seconds(42 + second)), start + seconds(12 * second)),
                seconds(second)
            );
        }
        // A recorder with a frozen or absent clock cannot keep the replay alive forever.
        assert_eq!(
            clock.elapsed(Some(seconds(52)), start + seconds(122)),
            seconds(12)
        );
        assert_eq!(clock.elapsed(None, start + seconds(123)), seconds(13));
    }

    fn mk_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let len = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(len as usize);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn box_accumulator_handles_split_chunks_and_extracts_codec() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&mk_box(b"ftyp", b"isom\0\0\x02\0"));
        let mut moov_payload = b"dummy".to_vec();
        moov_payload.extend_from_slice(&mk_box(b"avcC", &[1, 0x42, 0xc0, 0x15, 0xff, 0xe1]));
        stream.extend_from_slice(&mk_box(b"moov", &moov_payload));
        stream.extend_from_slice(&mk_box(b"moof", b"hdr1"));
        stream.extend_from_slice(&mk_box(b"mdat", b"video1"));
        stream.extend_from_slice(&mk_box(b"mfra", b"end"));
        stream.extend_from_slice(&mk_box(b"moof", b"hdr2"));
        stream.extend_from_slice(&mk_box(b"mdat", b"video2"));

        let mut acc = BoxAccumulator::default();
        let mut inits = Vec::new();
        let mut frags = Vec::new();
        // Feed 3 bytes at a time to stress arbitrary chunk boundaries.
        for chunk in stream.chunks(3) {
            for ev in acc.push(chunk) {
                match ev {
                    Fmp4Event::Init { bytes, codec } => inits.push((bytes, codec)),
                    Fmp4Event::Fragment(bytes) => frags.push(bytes),
                }
            }
        }
        assert_eq!(inits.len(), 1);
        assert_eq!(inits[0].1, "avc1.42c015");
        assert!(
            inits[0]
                .0
                .starts_with(&[0, 0, 0, 16, b'f', b't', b'y', b'p'])
        );
        assert_eq!(frags.len(), 2);
        assert_eq!(&frags[0][4..8], b"moof");
        assert_eq!(&frags[1][4..8], b"moof");
    }

    #[test]
    fn extract_avc_codec_falls_back_when_missing() {
        assert_eq!(extract_avc_codec(b"no avcc here"), None);
        assert_eq!(
            extract_avc_codec(&[0, 0, 0, 12, b'a', b'v', b'c', b'C', 1, 0x64, 0x00, 0x1f]),
            Some("avc1.64001f".into())
        );
    }

    #[test]
    fn normalize_moof_merges_multiple_truns_and_sets_default_base_is_moof() {
        let mfhd = mk_box(b"mfhd", &[0, 0, 0, 0, 0, 0, 0, 1]);
        // tfhd: flags=0x08 (default-sample-duration=100), track_id=1
        let mut tfhd_body = Vec::new();
        tfhd_body.extend_from_slice(&0x0000_0008u32.to_be_bytes());
        tfhd_body.extend_from_slice(&1u32.to_be_bytes());
        tfhd_body.extend_from_slice(&100u32.to_be_bytes());
        let tfhd = mk_box(b"tfhd", &tfhd_body);

        // trun 1: flags=0x201 (data_offset + sample_size), count=1, data_offset=999, size=1000
        let mut trun1_body = Vec::new();
        trun1_body.extend_from_slice(&0x0000_0201u32.to_be_bytes());
        trun1_body.extend_from_slice(&1u32.to_be_bytes());
        trun1_body.extend_from_slice(&999i32.to_be_bytes());
        trun1_body.extend_from_slice(&1000u32.to_be_bytes());
        let trun1 = mk_box(b"trun", &trun1_body);

        // trun 2: flags=0x600 (sample_size + sample_flags, no data_offset), count=1, size=500, flags=0x100c0
        let mut trun2_body = Vec::new();
        trun2_body.extend_from_slice(&0x0000_0600u32.to_be_bytes());
        trun2_body.extend_from_slice(&1u32.to_be_bytes());
        trun2_body.extend_from_slice(&500u32.to_be_bytes());
        trun2_body.extend_from_slice(&0x0001_00c0u32.to_be_bytes());
        let trun2 = mk_box(b"trun", &trun2_body);

        let mut traf_body = Vec::new();
        traf_body.extend_from_slice(&tfhd);
        traf_body.extend_from_slice(&trun1);
        traf_body.extend_from_slice(&trun2);
        let traf = mk_box(b"traf", &traf_body);

        let mut moof_body = Vec::new();
        moof_body.extend_from_slice(&mfhd);
        moof_body.extend_from_slice(&traf);
        let moof = mk_box(b"moof", &moof_body);

        let mut last_dur = 0;
        let fixed = normalize_moof(&moof, &mut last_dur);
        let children = parse_child_boxes(&fixed, 8).unwrap();
        let traf_fixed = children.iter().find(|(k, _)| k == b"traf").unwrap().1;
        let traf_children = parse_child_boxes(traf_fixed, 8).unwrap();

        let tfhd_fixed = traf_children.iter().find(|(k, _)| k == b"tfhd").unwrap().1;
        assert_ne!(tfhd_fixed[9] & 0x02, 0, "default-base-is-moof must be set");

        let truns_fixed: Vec<_> = traf_children.iter().filter(|(k, _)| k == b"trun").collect();
        assert_eq!(truns_fixed.len(), 1, "multiple truns should merge into one");
        let tr = truns_fixed[0].1;
        let count = u32::from_be_bytes([tr[12], tr[13], tr[14], tr[15]]);
        assert_eq!(count, 2);
        let data_offset = i32::from_be_bytes([tr[16], tr[17], tr[18], tr[19]]);
        assert_eq!(data_offset, (fixed.len() as i32) + 8);
        assert_eq!(last_dur, 100);
    }

    #[test]
    fn normalize_moof_fills_missing_sample_durations_from_previous_sample() {
        let mfhd = mk_box(b"mfhd", &[0, 0, 0, 0, 0, 0, 0, 2]);
        // tfhd with NO default-sample-duration (flags = 0)
        let mut tfhd_body = Vec::new();
        tfhd_body.extend_from_slice(&0u32.to_be_bytes());
        tfhd_body.extend_from_slice(&1u32.to_be_bytes());
        let tfhd = mk_box(b"tfhd", &tfhd_body);

        // trun 1: flags=0x301 (data_offset + dur + size), dur=100, size=2000
        let mut t1 = Vec::new();
        t1.extend_from_slice(&0x0000_0301u32.to_be_bytes());
        t1.extend_from_slice(&1u32.to_be_bytes());
        t1.extend_from_slice(&999i32.to_be_bytes());
        t1.extend_from_slice(&100u32.to_be_bytes());
        t1.extend_from_slice(&2000u32.to_be_bytes());
        let trun1 = mk_box(b"trun", &t1);

        // trun 2: flags=0x600 (size + flags, NO dur), size=800, flags=0x100c0
        let mut t2 = Vec::new();
        t2.extend_from_slice(&0x0000_0600u32.to_be_bytes());
        t2.extend_from_slice(&1u32.to_be_bytes());
        t2.extend_from_slice(&800u32.to_be_bytes());
        t2.extend_from_slice(&0x0001_00c0u32.to_be_bytes());
        let trun2 = mk_box(b"trun", &t2);

        let mut traf_body = Vec::new();
        traf_body.extend_from_slice(&tfhd);
        traf_body.extend_from_slice(&trun1);
        traf_body.extend_from_slice(&trun2);
        let traf = mk_box(b"traf", &traf_body);

        let mut moof_body = Vec::new();
        moof_body.extend_from_slice(&mfhd);
        moof_body.extend_from_slice(&traf);
        let moof = mk_box(b"moof", &moof_body);

        let mut last_dur = 0;
        let fixed = normalize_moof(&moof, &mut last_dur);
        let children = parse_child_boxes(&fixed, 8).unwrap();
        let traf_fixed = children.iter().find(|(k, _)| k == b"traf").unwrap().1;
        let traf_children = parse_child_boxes(traf_fixed, 8).unwrap();
        let tr = traf_children.iter().find(|(k, _)| k == b"trun").unwrap().1;
        // Sample 0 dur at offset 20..24, Sample 1 dur at offset 32..36
        let dur0 = u32::from_be_bytes([tr[20], tr[21], tr[22], tr[23]]);
        let dur1 = u32::from_be_bytes([tr[32], tr[33], tr[34], tr[35]]);
        assert_eq!(dur0, 100);
        assert_eq!(dur1, 100);
    }
}
