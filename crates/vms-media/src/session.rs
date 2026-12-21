//! Per-tile live session worker: `Connecting -> Playing -> Stalled -> Reconnecting -> Offline`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Once};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use parking_lot::Mutex;
use vms_domain::{FailureKind, ReconnectPolicy, SessionState};

use crate::{
    AuthRefusal, Denied, Frame, MediaSource, Refused, RtspAttempt, RtspGuard, classify_error,
};

pub type Notifier = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct LiveConfig {
    /// Frames are scaled down (aspect preserved) to fit this box; tiles never need more.
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: Option<u32>,
    pub latency_ms: u32,
    pub connect_timeout: Duration,
    pub stall_timeout: Duration,
    pub policy: ReconnectPolicy,
    /// Finite sources (recording playback) end on EOS instead of reconnecting.
    pub end_on_eos: bool,
    /// Play the stream's sound on this computer's speakers, when it carries any.
    pub audio: bool,
    /// Called from the worker thread after each new frame or state change.
    pub notify: Option<Notifier>,
}

impl Default for LiveConfig {
    fn default() -> Self {
        Self {
            max_width: 960,
            max_height: 540,
            max_fps: Some(15),
            latency_ms: 200,
            connect_timeout: Duration::from_secs(10),
            stall_timeout: Duration::from_secs(6),
            policy: ReconnectPolicy::default(),
            end_on_eos: false,
            audio: false,
            notify: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionStats {
    pub frames: u64,
    /// Frames replaced in the slot before the UI read them (bounded-queue drops).
    pub dropped: u64,
    pub connects: u64,
    pub reconnect_attempts: u64,
    pub fps: f64,
    pub width: u32,
    pub height: u32,
    pub last_error: Option<String>,
    /// Sign-ins with the saved password that the device refused as a wrong password, the
    /// re-proofs of the password included (see [`RtspAttempt::wrong_passwords`]): what the
    /// session cost the device's lockout counter. Set before the session goes offline.
    pub wrong_passwords: u32,
}

struct Shared {
    state: Mutex<SessionState>,
    frame: Mutex<Option<Frame>>,
    stats: Mutex<SessionStats>,
    generation: AtomicU64,
    consumed: AtomicU64,
    stop: AtomicBool,
    /// The viewer asked to hold the picture (recordings only).
    paused: AtomicBool,
    /// Playback speed the viewer asked for, in hundredths (100 is normal speed).
    rate: AtomicU64,
    /// The device didn't take the last speed asked for.
    rate_refused: AtomicBool,
    notify: Option<Notifier>,
    /// Why the device wouldn't let the session sign in, once it went offline for that.
    refusal: Mutex<Option<AuthRefusal>>,
}

impl Shared {
    fn set_state(&self, s: SessionState) {
        let mut cur = self.state.lock();
        if *cur != s {
            tracing::debug!(state = %s.label(), "live session state");
            *cur = s;
            drop(cur);
            self.ping();
        }
    }

    fn ping(&self) {
        if let Some(n) = &self.notify {
            n();
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

/// A running live view. Dropping it stops the pipeline and joins the worker.
pub struct LiveSession {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl LiveSession {
    pub fn start(source: MediaSource, cfg: LiveConfig) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(SessionState::Idle),
            frame: Mutex::new(None),
            stats: Mutex::new(SessionStats::default()),
            generation: AtomicU64::new(0),
            consumed: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            rate: AtomicU64::new(100),
            rate_refused: AtomicBool::new(false),
            notify: cfg.notify.clone(),
            refusal: Mutex::new(None),
        });
        let worker = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("vms-live".into())
            .spawn(move || run(worker, source, cfg))
            .ok();
        if thread.is_none() {
            shared.set_state(SessionState::Offline {
                failure: FailureKind::ResourceLimit,
                detail: "could not spawn media worker".into(),
            });
        }
        Self { shared, thread }
    }

    /// Holds the picture (`true`) or lets it run again. Meant for recordings: the device is
    /// asked to pause the stream, so playback goes on from the same moment. The worker
    /// applies it within a few tens of milliseconds.
    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Release);
    }

    /// Asks for recordings to play `rate` times as fast (0.5 to 8). The device is asked to
    /// send the stream at that speed; one that can't keeps normal speed, and
    /// [`LiveSession::rate_refused`] says so.
    pub fn set_rate(&self, rate: f64) {
        let hundredths = (rate.clamp(0.25, 16.) * 100.).round() as u64;
        self.shared.rate_refused.store(false, Ordering::Release);
        self.shared.rate.store(hundredths, Ordering::Release);
    }

    /// The playback speed in effect or asked for (1.0 is normal).
    pub fn rate(&self) -> f64 {
        self.shared.rate.load(Ordering::Acquire) as f64 / 100.
    }

    /// Whether the device didn't take the last speed asked for.
    pub fn rate_refused(&self) -> bool {
        self.shared.rate_refused.load(Ordering::Acquire)
    }

    /// Whether the viewer asked to hold the picture.
    pub fn paused(&self) -> bool {
        self.shared.paused.load(Ordering::Acquire)
    }

    pub fn state(&self) -> SessionState {
        self.shared.state.lock().clone()
    }

    pub fn stats(&self) -> SessionStats {
        self.shared.stats.lock().clone()
    }

    /// Monotonic counter bumped on every new frame; lets the UI skip redundant uploads.
    pub fn frame_generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Acquire)
    }

    pub fn latest_frame(&self) -> Option<Frame> {
        let f = self.shared.frame.lock().clone();
        self.shared
            .consumed
            .store(self.frame_generation(), Ordering::Release);
        f
    }

    /// Why the session went offline without signing in: the device refused the saved
    /// password (now or in an earlier session, see [`crate::clear_rejections`]) or asks for
    /// Basic sign-in. Set before the state turns [`SessionState::Offline`]. A stream the device
    /// refused for the saved account alone ([`Refused::Stream`]) goes offline with
    /// [`FailureKind::NotFound`] instead, and this stays None.
    pub fn refusal(&self) -> Option<AuthRefusal> {
        *self.shared.refusal.lock()
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    /// Signals the worker thread to stop without blocking.
    pub fn request_stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
    }

    /// Signals the worker thread to stop and detaches its teardown so the caller
    /// (such as a UI thread) returns immediately. The worker finishes shutting down
    /// its pipeline, reports any guard refusal to the lockout breaker, and exits on
    /// its own thread.
    pub fn stop_in_background(mut self) {
        self.request_stop();
        drop(self.thread.take());
    }

    fn shutdown(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum Outcome {
    Stopped,
    Failed {
        kind: FailureKind,
        detail: String,
        had_frames: bool,
        /// The failure is the device refusing the saved password (or asking for Basic).
        refusal: Option<AuthRefusal>,
    },
}

fn run(shared: Arc<Shared>, source: MediaSource, cfg: LiveConfig) {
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
                had_frames,
                refusal,
            } => {
                if cfg.end_on_eos && kind == FailureKind::EndOfStream && had_frames {
                    shared.set_state(SessionState::Ended);
                    return;
                }
                let detail = vms_security::redact_text(&detail);
                tracing::warn!(name: "media.session_failed", failure = ?kind, %detail, "live session failed");
                shared.stats.lock().last_error = Some(detail.clone());
                if had_frames {
                    attempt = 0;
                }
                attempt += 1;
                if refusal.is_some() {
                    *shared.refusal.lock() = refusal;
                }
                if kind.is_permanent() || cfg.policy.exhausted(attempt) {
                    shared.set_state(SessionState::Offline {
                        failure: kind,
                        detail,
                    });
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
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }
    shared.set_state(SessionState::Ended);
}

/// Sets the pipeline to NULL however `run_once` exits.
struct PipelineGuard(gst::Pipeline);

impl Drop for PipelineGuard {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

fn failed(kind: FailureKind, detail: impl Into<String>, had_frames: bool) -> Outcome {
    Outcome::Failed {
        kind,
        detail: detail.into(),
        had_frames,
        refusal: None,
    }
}

/// The device refused the saved password, asks for Basic sign-in, or refused this stream for
/// the account: a permanent failure, whatever rtspsrc reported.
fn refused(refused: Refused, had_frames: bool) -> Outcome {
    Outcome::Failed {
        kind: refused.failure(),
        detail: refused.detail().into(),
        had_frames,
        refusal: refused.device(),
    }
}

/// Reports a failure of the attempt to the lockout breaker; an authentication failure of a
/// saved password becomes a refusal.
fn attempt_failed(
    attempt: &mut RtspAttempt,
    kind: FailureKind,
    detail: impl Into<String>,
    had_frames: bool,
) -> Outcome {
    match attempt.failed(kind) {
        Some(Refused::Device(refusal)) if attempt.guard().refusal().is_none() => Outcome::Failed {
            kind: FailureKind::Authentication,
            detail: detail.into(),
            had_frames,
            refusal: Some(refusal),
        },
        Some(refusal) => refused(refusal, had_frames),
        None => failed(kind, detail, had_frames),
    }
}

fn run_once(shared: &Shared, source: &MediaSource, cfg: &LiveConfig) -> Outcome {
    let stop = || shared.stopped();
    let mut attempt = match RtspAttempt::begin(source, cfg.connect_timeout, &stop) {
        Ok(attempt) => attempt,
        Err(Denied::Stopped) => return Outcome::Stopped,
        Err(Denied::Refused(refusal)) => return refused(refusal, false),
        Err(Denied::Unreachable { detail, .. }) => {
            return failed(FailureKind::Transport, detail, false);
        }
    };
    let outcome = play(shared, source, cfg, &mut attempt);
    // What this connect cost the device's lockout counter, a refusal the guard saw right
    // before a stop included, before the session says how it ended.
    attempt.poll();
    shared.stats.lock().wrong_passwords += attempt.wrong_passwords();
    outcome
}

/// Plays `source` through the connect `attempt` until the session stops or the connect fails.
fn play(
    shared: &Shared,
    source: &MediaSource,
    cfg: &LiveConfig,
    attempt: &mut RtspAttempt,
) -> Outcome {
    let (pipeline, sink) = match build_pipeline(source, cfg, attempt.guard()) {
        Ok(p) => p,
        Err(e) => {
            return failed(
                FailureKind::Codec,
                format!("pipeline build failed: {e}"),
                false,
            );
        }
    };
    let guard = PipelineGuard(pipeline);
    if guard.0.set_state(gst::State::Playing).is_err() {
        return failed(FailureKind::Transport, "pipeline refused to start", false);
    }
    let Some(bus) = guard.0.bus() else {
        return failed(FailureKind::Unknown, "pipeline has no bus", false);
    };
    let started = Instant::now();
    let mut last_frame: Option<Instant> = None;
    let frame_interval = match source {
        MediaSource::Rtsp { .. } | MediaSource::OnvifReplay { .. } => {
            cfg.max_fps.map(|fps| Duration::from_secs(1) / fps.max(1))
        }
        _ => None,
    };
    let mut next_due = started;
    let mut window = (Instant::now(), 0u32);
    let mut held = false;
    let mut rate = 100u64;
    loop {
        if shared.stopped() {
            return Outcome::Stopped;
        }
        // Pause and resume as the viewer asks. While held no frames come, which is no stall.
        let want_held = shared.paused.load(Ordering::Acquire);
        if want_held != held {
            let target = if want_held {
                gst::State::Paused
            } else {
                gst::State::Playing
            };
            if guard.0.set_state(target).is_err() {
                return failed(
                    FailureKind::Transport,
                    "pipeline refused to pause or resume",
                    last_frame.is_some(),
                );
            }
            held = want_held;
            if held {
                shared.set_state(SessionState::Paused);
            } else if last_frame.is_some() {
                last_frame = Some(Instant::now());
            }
        }
        if held && last_frame.is_some() {
            last_frame = Some(Instant::now());
        }
        // A new playback speed, once pictures arrive: the source asks the device for it.
        let want_rate = shared.rate.load(Ordering::Acquire);
        if want_rate != rate && last_frame.is_some() && !held {
            let asked = guard.0.seek(
                want_rate as f64 / 100.,
                gst::SeekFlags::FLUSH,
                gst::SeekType::None,
                gst::ClockTime::NONE,
                gst::SeekType::None,
                gst::ClockTime::NONE,
            );
            if asked.is_ok() {
                rate = want_rate;
                last_frame = Some(Instant::now());
            } else {
                shared.rate.store(rate, Ordering::Release);
                shared.rate_refused.store(true, Ordering::Release);
                shared.ping();
            }
        }
        let had = last_frame.is_some();
        // A cancelled request ends the attempt at once, whatever rtspsrc does next.
        if let Some(refusal) = attempt.poll() {
            return refused(refusal, had);
        }
        while let Some(msg) = bus.pop() {
            match msg.view() {
                gst::MessageView::Error(err) => {
                    let debug = err.debug().unwrap_or_default();
                    // rtspsrc can post this while processing a 404 without an auth challenge.
                    // Its next error carries the actual RTSP status, including a genuine 401.
                    if debug.contains("gst_rtspsrc_setup_auth")
                        && debug.contains("No supported authentication protocol was found")
                    {
                        continue;
                    }
                    let text = format!("{} ({})", err.error(), debug);
                    let kind = classify_error(&text);
                    let detail = if matches!(source, MediaSource::Uri(uri) if uri.starts_with("https://"))
                    {
                        "Cloud live stream failed. Reopen the camera to request a fresh stream address.".to_string()
                    } else {
                        text
                    };
                    return attempt_failed(attempt, kind, detail, had);
                }
                gst::MessageView::Eos(_) if cfg.end_on_eos && had => {
                    // A recording played to its end: nothing to report to the breaker.
                    return failed(FailureKind::EndOfStream, "end of stream", had);
                }
                gst::MessageView::Eos(_) => {
                    return attempt_failed(attempt, FailureKind::EndOfStream, "end of stream", had);
                }
                _ => {}
            }
        }
        match sink.try_pull_sample(gst::ClockTime::from_mseconds(50)) {
            Some(sample) => {
                let now = Instant::now();
                let next_deadline = if let Some(interval) = frame_interval {
                    let Some(deadline) = frame_deadline(next_due, now, interval) else {
                        continue;
                    };
                    deadline
                } else {
                    next_due
                };
                let Some(frame) = to_frame(&sample) else {
                    continue;
                };
                next_due = next_deadline;
                {
                    let mut st = shared.stats.lock();
                    st.frames += 1;
                    st.width = frame.width;
                    st.height = frame.height;
                    let gen_now = shared.generation.load(Ordering::Acquire);
                    if gen_now > 0 && shared.consumed.load(Ordering::Acquire) < gen_now {
                        st.dropped += 1;
                    }
                    window.1 += 1;
                    let secs = now.duration_since(window.0).as_secs_f64();
                    if secs >= 1.0 {
                        st.fps = f64::from(window.1) / secs;
                        window = (now, 0);
                    }
                    if !had {
                        st.connects += 1;
                    }
                }
                *shared.frame.lock() = Some(frame);
                shared.generation.fetch_add(1, Ordering::AcqRel);
                last_frame = Some(now);
                if !held {
                    shared.set_state(SessionState::Playing);
                }
                shared.ping();
            }
            None => {
                let since = now_since(last_frame.unwrap_or(started));
                if had {
                    if since > cfg.stall_timeout {
                        return attempt_failed(
                            attempt,
                            FailureKind::Stalled,
                            "no frames within stall timeout",
                            true,
                        );
                    }
                    if since > cfg.stall_timeout / 2 {
                        shared.set_state(SessionState::Stalled);
                    }
                } else if since > cfg.connect_timeout {
                    return attempt_failed(
                        attempt,
                        FailureKind::Transport,
                        "no frames within connect timeout",
                        false,
                    );
                }
            }
        }
    }
}

fn now_since(t: Instant) -> Duration {
    Instant::now().saturating_duration_since(t)
}

fn make(name: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(name)
        .build()
        .map_err(|_| format!("missing GStreamer element '{name}'"))
}

fn frame_deadline(next_due: Instant, now: Instant, interval: Duration) -> Option<Instant> {
    let late = now.checked_duration_since(next_due)?;
    let anchor = if late >= interval { now } else { next_due };
    Some(anchor + interval)
}

fn build_pipeline(
    source: &MediaSource,
    cfg: &LiveConfig,
    guard: &RtspGuard,
) -> Result<(gst::Pipeline, gst_app::AppSink), String> {
    let pipeline = gst::Pipeline::new();
    let convert = make("videoconvert")?;
    let scale = make("videoscale")?;
    let caps = gst::Caps::builder("video/x-raw")
        .field("format", "BGRA")
        .field("width", gst::IntRange::new(1, cfg.max_width.max(1) as i32))
        .field(
            "height",
            gst::IntRange::new(1, cfg.max_height.max(1) as i32),
        )
        .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
        .build();
    let sink = gst_app::AppSink::builder()
        .caps(&caps)
        .max_buffers(1)
        .drop(true)
        .sync(false)
        .build();
    pipeline
        .add_many([&convert, &scale, sink.upcast_ref()])
        .map_err(|e| e.to_string())?;
    // RTSP decoders can omit buffer durations; on older GStreamer videorate aborts on them.
    if matches!(
        source,
        MediaSource::GatewayMjpeg { .. }
            | MediaSource::Rtsp { .. }
            | MediaSource::OnvifReplay { .. }
    ) {
        convert.link(&scale).map_err(|e| e.to_string())?;
    } else {
        let rate = make("videorate")?;
        if let Some(fps) = cfg.max_fps {
            rate.set_property("max-rate", fps as i32);
            rate.set_property("drop-only", true);
        }
        pipeline.add(&rate).map_err(|e| e.to_string())?;
        gst::Element::link_many([&convert, &rate, &scale]).map_err(|e| e.to_string())?;
    }
    scale.link(&sink).map_err(|e| e.to_string())?;

    match source {
        MediaSource::TestPattern { pattern } => {
            let src = make("videotestsrc")?;
            src.set_property("is-live", true);
            src.set_property_from_str("pattern", pattern);
            pipeline.add(&src).map_err(|e| e.to_string())?;
            src.link(&convert).map_err(|e| e.to_string())?;
        }
        MediaSource::GatewayMjpeg { open, .. } => {
            let src = mjpeg_source(open.clone());
            let demux = make("multipartdemux")?;
            demux.set_property("single-stream", true);
            let jpeg = make("jpegdec")?;
            pipeline
                .add_many([src.upcast_ref(), &demux, &jpeg])
                .map_err(|e| e.to_string())?;
            src.link(&demux).map_err(|e| e.to_string())?;
            jpeg.link(&convert).map_err(|e| e.to_string())?;
            let jpeg = jpeg.downgrade();
            demux.connect_pad_added(move |_, pad| {
                if let Some(jpeg) = jpeg.upgrade()
                    && let Some(sink) = jpeg.static_pad("sink")
                    && !sink.is_linked()
                {
                    let _ = pad.link(&sink);
                }
            });
        }
        MediaSource::Rtsp { uri, .. }
        | MediaSource::OnvifReplay { uri, .. }
        | MediaSource::Uri(uri) => {
            let decode = make("uridecodebin")?;
            decode.set_property("uri", uri);
            if let Some(rtsp) = source.rtsp() {
                let (user, pass, tcp, range, latency, guard) = (
                    rtsp.username.cloned(),
                    rtsp.password.cloned(),
                    rtsp.prefer_tcp,
                    rtsp.onvif_range,
                    cfg.latency_ms,
                    guard.clone(),
                );
                decode.connect("source-setup", false, move |args| {
                    if let Some(Ok(src)) = args.get(1).map(|v| v.get::<gst::Element>()) {
                        configure_rtsp_playback(
                            &src,
                            user.as_deref(),
                            pass.as_ref().map(|p| p.expose()),
                            tcp,
                            latency,
                            &guard,
                            range,
                        );
                    }
                    None
                });
            }
            let convert_weak = convert.downgrade();
            let pipeline_weak = pipeline.downgrade();
            let audio = cfg.audio;
            decode.connect_pad_added(move |_, pad| {
                let Some(convert) = convert_weak.upgrade() else {
                    return;
                };
                let kind = pad
                    .current_caps()
                    .and_then(|c| c.structure(0).map(|s| s.name().to_string()))
                    .unwrap_or_default();
                if audio
                    && kind.starts_with("audio/")
                    && let Some(pipeline) = pipeline_weak.upgrade()
                    && let Err(e) = link_audio(&pipeline, pad)
                {
                    // Sound is extra: the picture plays on without it.
                    tracing::warn!(error = %e, "failed to play the stream's sound");
                }
                let is_video = kind.starts_with("video/");
                if let Some(sinkpad) = convert.static_pad("sink")
                    && is_video
                    && !sinkpad.is_linked()
                    && let Err(e) = pad.link(&sinkpad)
                {
                    tracing::warn!(error = ?e, "failed to link decoded video pad");
                }
            });
            pipeline.add(&decode).map_err(|e| e.to_string())?;
        }
    }
    Ok((pipeline, sink))
}

fn mjpeg_source(open: crate::OpenMjpeg) -> gst_app::AppSrc {
    let src = gst_app::AppSrc::builder()
        .caps(&gst::Caps::builder("multipart/x-mixed-replace").build())
        .format(gst::Format::Time)
        .is_live(true)
        .do_timestamp(true)
        .block(true)
        .max_bytes(64 * 1024)
        .build();
    let start = Once::new();
    src.set_callbacks(
        gst_app::AppSrcCallbacks::builder()
            .need_data(move |src, _| {
                start.call_once(|| {
                    let open = open.clone();
                    let weak = src.downgrade();
                    if thread::Builder::new()
                        .name("gateway-mjpeg".into())
                        .spawn(move || {
                            let report = |detail: &str| {
                                if let Some(src) = weak.upgrade() {
                                    gst::element_error!(
                                        src,
                                        gst::ResourceError::Read,
                                        ("{detail}")
                                    );
                                }
                            };
                            let mut reader = match open() {
                                Ok(reader) => reader,
                                Err(error) => return report(&error),
                            };
                            let mut buf = [0u8; 8192];
                            while weak.upgrade().is_some() {
                                let n = match reader.read(&mut buf) {
                                    Ok(n) => n,
                                    Err(_) => return report("Gateway video read failed."),
                                };
                                let Some(src) = weak.upgrade() else { break };
                                if n == 0 {
                                    let _ = src.end_of_stream();
                                    break;
                                }
                                if src
                                    .push_buffer(gst::Buffer::from_slice(buf[..n].to_vec()))
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        })
                        .is_err()
                    {
                        gst::element_error!(
                            src,
                            gst::ResourceError::OpenRead,
                            ("Could not start gateway video reader.")
                        );
                    }
                });
            })
            .build(),
    );
    src
}

/// Plays a decoded audio pad on the default output. Only the first audio pad is played.
fn link_audio(pipeline: &gst::Pipeline, pad: &gst::Pad) -> Result<(), String> {
    if pipeline.by_name("vms-audio-queue").is_some() {
        return Ok(());
    }
    let queue = gst::ElementFactory::make("queue")
        .name("vms-audio-queue")
        .build()
        .map_err(|e| e.to_string())?;
    let convert = make("audioconvert")?;
    let resample = make("audioresample")?;
    let sink = make("autoaudiosink")?;
    let chain = [&queue, &convert, &resample, &sink];
    pipeline.add_many(chain).map_err(|e| e.to_string())?;
    gst::Element::link_many(chain).map_err(|e| e.to_string())?;
    for element in chain {
        element
            .sync_state_with_parent()
            .map_err(|e| e.to_string())?;
    }
    let sinkpad = queue
        .static_pad("sink")
        .ok_or("audio queue has no sink pad")?;
    pad.link(&sinkpad).map_err(|e| format!("{e:?}"))?;
    Ok(())
}

/// Sets up an rtspsrc: latency, TCP, the credentials (as properties, never in the URI) and
/// the sign-in `guard` of the connect (see [`RtspAttempt`]). Elements other than rtspsrc are
/// left alone.
pub fn configure_rtspsrc(
    src: &gst::Element,
    user: Option<&str>,
    pass: Option<&str>,
    tcp: bool,
    latency: u32,
    guard: &RtspGuard,
) {
    configure_rtsp_playback(src, user, pass, tcp, latency, guard, None);
}

pub fn configure_rtsp_playback(
    src: &gst::Element,
    user: Option<&str>,
    pass: Option<&str>,
    tcp: bool,
    latency: u32,
    guard: &RtspGuard,
    onvif_range: Option<vms_domain::TimeRange>,
) {
    if src.find_property("latency").is_none() {
        return;
    }
    guard.install_with_range(src, onvif_range);
    src.set_property("latency", latency);
    if tcp {
        src.set_property_from_str("protocols", "tcp");
    }
    if let Some(u) = user {
        src.set_property("user-id", u);
    }
    if let Some(p) = pass {
        src.set_property("user-pw", p);
    }
}

fn to_frame(sample: &gst::Sample) -> Option<Frame> {
    let caps = sample.caps()?;
    let info = gstreamer_video::VideoInfo::from_caps(caps).ok()?;
    let buffer = sample.buffer()?;
    let map = buffer.map_readable().ok()?;
    let (w, h) = (info.width() as usize, info.height() as usize);
    let stride = usize::try_from(*info.stride().first()?).ok()?;
    let row = w * 4;
    let src = map.as_slice();
    if stride < row || src.len() < stride * (h.saturating_sub(1)) + row {
        return None;
    }
    let mut data = Vec::with_capacity(row * h);
    for y in 0..h {
        data.extend_from_slice(&src[y * stride..y * stride + row]);
    }
    Some(Frame {
        width: w as u32,
        height: h as u32,
        data: data.into(),
        received_at: Instant::now(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for(s: &LiveSession, secs: u64, pred: impl Fn(&SessionState) -> bool) -> SessionState {
        let until = Instant::now() + Duration::from_secs(secs);
        loop {
            let st = s.state();
            if pred(&st) || Instant::now() > until {
                return st;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn test_pattern_plays_scaled_frames() {
        crate::init().unwrap();
        let cfg = LiveConfig {
            max_width: 320,
            max_height: 180,
            ..LiveConfig::default()
        };
        let s = LiveSession::start(
            MediaSource::TestPattern {
                pattern: "smpte".into(),
            },
            cfg,
        );
        let st = wait_for(&s, 10, |st| *st == SessionState::Playing);
        assert_eq!(st, SessionState::Playing);
        std::thread::sleep(Duration::from_millis(300));
        let f = s.latest_frame().expect("frame");
        assert!(f.width <= 320 && f.height <= 180);
        assert_eq!(f.data.len(), (f.width * f.height * 4) as usize);
        assert!(s.stats().frames > 0);
        s.stop();
    }

    #[test]
    fn rtsp_does_not_send_frames_with_unknown_duration_through_videorate() {
        crate::init().unwrap();
        let (pipeline, _) = build_pipeline(
            &MediaSource::Rtsp {
                uri: "rtsp://127.0.0.1:1/live".into(),
                username: None,
                password: None,
                prefer_tcp: true,
            },
            &LiveConfig::default(),
            &RtspGuard::new(),
        )
        .unwrap();
        assert!(!pipeline.children().iter().any(|element| {
            element
                .factory()
                .is_some_and(|factory| factory.name() == "videorate")
        }));

        let start = Instant::now();
        let mut next_due = start;
        let interval = Duration::from_secs(1) / 12;
        let frames = (0..250)
            .filter(|frame| {
                let now = start + Duration::from_millis(frame * 40);
                if let Some(deadline) = frame_deadline(next_due, now, interval) {
                    next_due = deadline;
                    true
                } else {
                    false
                }
            })
            .count();
        assert!(
            (119..=121).contains(&frames),
            "emitted {frames} frames in 10 seconds"
        );

        let resumed = start + Duration::from_secs(60);
        assert_eq!(
            frame_deadline(next_due, resumed, interval),
            Some(resumed + interval)
        );
    }

    #[test]
    fn unreachable_rtsp_reconnects_then_stops_cleanly() {
        crate::init().unwrap();
        let cfg = LiveConfig {
            connect_timeout: Duration::from_secs(3),
            policy: ReconnectPolicy {
                initial_ms: 200,
                max_ms: 400,
                max_attempts: 3,
                ..ReconnectPolicy::default()
            },
            ..LiveConfig::default()
        };
        let src = MediaSource::Rtsp {
            uri: "rtsp://127.0.0.1:9/none".into(),
            username: Some("u".into()),
            password: Some(vms_security::SecretString::new("p")),
            prefer_tcp: true,
        };
        let s = LiveSession::start(src, cfg);
        let st = wait_for(&s, 15, |st| {
            matches!(
                st,
                SessionState::Reconnecting { .. } | SessionState::Offline { .. }
            )
        });
        assert!(
            matches!(
                st,
                SessionState::Reconnecting { .. } | SessionState::Offline { .. }
            ),
            "{st:?}"
        );
        let started = Instant::now();
        s.stop();
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn many_sessions_are_isolated() {
        crate::init().unwrap();
        let good: Vec<_> = (0..4)
            .map(|_| {
                LiveSession::start(
                    MediaSource::TestPattern {
                        pattern: "ball".into(),
                    },
                    LiveConfig::default(),
                )
            })
            .collect();
        let bad = LiveSession::start(
            MediaSource::Uri("file:///C:/does/not/exist.mp4".into()),
            LiveConfig::default(),
        );
        for s in &good {
            assert_eq!(
                wait_for(s, 10, |st| *st == SessionState::Playing),
                SessionState::Playing
            );
        }
        let st = wait_for(&bad, 10, |st| {
            !matches!(st, SessionState::Idle | SessionState::Connecting)
        });
        assert!(!st.is_healthy(), "{st:?}");
        assert!(good.iter().all(|s| s.state() == SessionState::Playing));
    }
}
