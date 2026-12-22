use std::collections::HashMap;
use std::io::{self, Cursor, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tiny_http::{Response, ResponseBox};
use vms_application::AppService;
use vms_domain::{
    Action, Channel, ChannelId, FailureKind, SessionState, StreamQuality, TimeRange, VmsError,
    VmsResult,
};
use vms_media::{
    Fmp4Config, Fmp4Session, FragmentWait, Frame, LiveConfig, LiveSession, MediaSource,
};
use vms_vendors::StreamDescriptor;

use crate::api::{ApiError, content, with_header};
use crate::auth::SessionInfo;
use crate::telemetry;

const IDLE: Duration = Duration::from_secs(60);
const FRAME_WAIT: Duration = Duration::from_secs(10);
const FRAME_INTERVAL: Duration = Duration::from_millis(83);
pub(super) const MAX_STREAMS: usize = 48;
const MAX_VIEWERS: usize = 36;
const MAX_PLAYBACK_VIEWERS: usize = 16;
/// The longest stretch of recording one playback request asks the recorder for.
const MAX_PLAYBACK_SECS: i64 = 3600;

/// `range`, cut to its first hour, so the recorder is only asked for what is played.
pub(crate) fn cap_playback_range(range: TimeRange) -> TimeRange {
    let limit = range.start + chrono::Duration::seconds(MAX_PLAYBACK_SECS);
    TimeRange {
        start: range.start,
        end: range.end.min(limit),
    }
}
const MAX_PREVIEW_VIEWERS: usize = 4;
const BOUNDARY: &str = "uvmsframe";
const MULTIPART: &str = "multipart/x-mixed-replace; boundary=uvmsframe";
const MP4_MIME: &str = "video/mp4";
type Key = (ChannelId, StreamQuality);
type Result<T> = std::result::Result<T, ApiError>;

#[derive(Default)]
pub(crate) struct Pool {
    entries: Mutex<HashMap<Key, Arc<Slot>>>,
    fmp4_entries: Mutex<HashMap<Key, Arc<Fmp4Slot>>>,
    viewers: Arc<AtomicUsize>,
    playback_viewers: Arc<AtomicUsize>,
    preview_viewers: Arc<AtomicUsize>,
    disconnect_poll: Mutex<Option<Instant>>,
}

/// Why a camera's video could not be asked for at the last try, for viewers who only see an
/// empty tile.
#[derive(Default)]
struct Refusal(Mutex<Option<String>>);

impl Refusal {
    fn live_stream(
        &self,
        app: &AppService,
        id: &ChannelId,
        quality: StreamQuality,
    ) -> VmsResult<StreamDescriptor> {
        let result = app.live_stream(id, quality);
        match &result {
            Ok(_) => *self.0.lock() = None,
            Err(
                e @ (VmsError::Device { .. }
                | VmsError::AuthenticationFailed
                | VmsError::VendorAccount(_)),
            ) => *self.0.lock() = Some(vms_security::redact_text(&e.to_string())),
            // Says something about the viewer or the gateway, not about the camera.
            Err(_) => {}
        }
        result
    }
}

pub(super) struct Fmp4Slot {
    refusal: Refusal,
    stream: Mutex<Option<Arc<Fmp4Stream>>>,
    touched: Mutex<Instant>,
    evicted: AtomicBool,
}

struct Fmp4Stream {
    session: Option<Fmp4Session>,
    started: Instant,
    requested_uri: Option<String>,
    uri: String,
    using_main: bool,
    stopped: AtomicBool,
}

pub(super) struct Slot {
    refusal: Refusal,
    stream: Mutex<Option<Arc<Stream>>>,
    touched: Mutex<Instant>,
    evicted: AtomicBool,
    last_disconnect_report: Mutex<Option<Instant>>,
}

struct Stream {
    live: Option<LiveSession>,
    encoded: Mutex<Option<Jpeg>>,
    started: Instant,
    requested_uri: Option<String>,
    uri: String,
    using_main: bool,
    stopped: AtomicBool,
    reported_retries: Mutex<u64>,
}

#[derive(Clone)]
struct Jpeg {
    received_at: Instant,
    bytes: Arc<[u8]>,
}

impl Pool {
    pub(super) fn slot(&self, key: Key, now: Instant) -> Arc<Slot> {
        let mut entries = self.entries.lock();
        if let Some(slot) = entries.get(&key) {
            *slot.touched.lock() = now;
            return slot.clone();
        }
        if entries.len() >= MAX_STREAMS
            && let Some(key) = entries
                .iter()
                .min_by_key(|(_, slot)| (Arc::strong_count(slot) > 1, *slot.touched.lock()))
                .map(|(key, _)| key.clone())
            && let Some(slot) = entries.remove(&key)
        {
            slot.evict();
        }
        let slot = Arc::new(Slot {
            refusal: Refusal::default(),
            stream: Mutex::new(None),
            touched: Mutex::new(now),
            evicted: AtomicBool::new(false),
            last_disconnect_report: Mutex::new(None),
        });
        entries.insert(key, slot.clone());
        slot
    }

    fn get(&self, app: &AppService, key: &Key) -> Result<(Arc<Slot>, Arc<Stream>)> {
        let slot = self.slot(key.clone(), Instant::now());
        let stream = slot.refresh(app, key)?;
        Ok((slot, stream))
    }

    fn fmp4_slot(&self, key: Key, now: Instant) -> Arc<Fmp4Slot> {
        let mut entries = self.fmp4_entries.lock();
        if let Some(slot) = entries.get(&key) {
            *slot.touched.lock() = now;
            return slot.clone();
        }
        if entries.len() >= MAX_STREAMS
            && let Some(evict_key) = entries
                .iter()
                .min_by_key(|(_, slot)| (Arc::strong_count(slot) > 1, *slot.touched.lock()))
                .map(|(k, _)| k.clone())
            && let Some(slot) = entries.remove(&evict_key)
        {
            slot.evict();
        }
        let slot = Arc::new(Fmp4Slot {
            refusal: Refusal::default(),
            stream: Mutex::new(None),
            touched: Mutex::new(now),
            evicted: AtomicBool::new(false),
        });
        entries.insert(key, slot.clone());
        slot
    }

    fn get_fmp4(&self, app: &AppService, key: &Key) -> Result<(Arc<Fmp4Slot>, Arc<Fmp4Stream>)> {
        let slot = self.fmp4_slot(key.clone(), Instant::now());
        let stream = slot.refresh(app, key)?;
        Ok((slot, stream))
    }
}

impl Slot {
    fn evict(&self) {
        self.evicted.store(true, Ordering::Release);
        if let Some(guard) = self.stream.try_lock()
            && let Some(stream) = guard.as_ref()
        {
            stream.stop();
        }
    }

    fn refresh(&self, app: &AppService, key: &Key) -> Result<Arc<Stream>> {
        let mut guard = self.stream.lock();
        let current = guard.as_ref();
        if self.evicted.load(Ordering::Acquire) {
            if let Some(stream) = current {
                stream.stop();
            }
            return Err(no_frame());
        }
        let should_restart = |stream: &Stream| {
            stream.started.elapsed() > Duration::from_secs(15)
                && stream
                    .live
                    .as_ref()
                    .is_some_and(|live| live.state().is_terminal())
        };
        // Active cloud URLs are short-lived signed tickets, not stable camera paths.
        if let Some(stream) = current
            && stream.uri.starts_with("https://")
            && !stream.sub_missing()
            && !should_restart(stream)
        {
            return Ok(stream.clone());
        }
        let (descriptor, requested_uri, using_main) =
            match self.refusal.live_stream(app, &key.0, key.1) {
                Ok(requested) => {
                    let requested_uri = Some(requested.uri.clone());
                    if key.1 == StreamQuality::Sub
                        && current.is_some_and(|stream| {
                            (stream.requested_uri == requested_uri
                                || (stream.uri.starts_with("https://")
                                    && requested.uri.starts_with("https://")))
                                && (stream.using_main || stream.sub_missing())
                        })
                    {
                        (
                            self.refusal.live_stream(app, &key.0, StreamQuality::Main)?,
                            requested_uri,
                            true,
                        )
                    } else {
                        (requested, requested_uri, key.1 == StreamQuality::Main)
                    }
                }
                Err(VmsError::Validation(_)) if key.1 == StreamQuality::Sub => (
                    self.refusal.live_stream(app, &key.0, StreamQuality::Main)?,
                    None,
                    true,
                ),
                Err(error) => return Err(error.into()),
            };
        if let Some(stream) = current
            && stream.uri == descriptor.uri
            && stream.requested_uri == requested_uri
            && !should_restart(stream)
            && stream.using_main == using_main
        {
            return Ok(stream.clone());
        }
        if self.evicted.load(Ordering::Acquire) {
            return Err(no_frame());
        }
        if let Some(stream) = current {
            stream.stop();
        }
        let uri = descriptor.uri.clone();
        let source = if descriptor.uri.starts_with("https://") {
            MediaSource::Uri(descriptor.uri)
        } else {
            MediaSource::Rtsp {
                uri: descriptor.uri,
                username: descriptor.username,
                password: descriptor.password,
                prefer_tcp: descriptor.prefer_tcp,
            }
        };
        let (max_width, max_height) = match key.1 {
            StreamQuality::Sub => (960, 540),
            StreamQuality::Main => (1920, 1080),
        };
        let stream = Arc::new(Stream {
            live: Some(LiveSession::start(
                source,
                LiveConfig {
                    max_width,
                    max_height,
                    max_fps: Some(12),
                    ..LiveConfig::default()
                },
            )),
            encoded: Mutex::new(None),
            started: Instant::now(),
            requested_uri,
            uri,
            using_main,
            stopped: AtomicBool::new(false),
            reported_retries: Mutex::new(0),
        });
        *guard = Some(stream.clone());
        drop(guard);
        if self.evicted.load(Ordering::Acquire) {
            stream.stop();
            return Err(no_frame());
        }
        Ok(stream)
    }
}

impl Pool {
    pub(crate) fn reap(&self) {
        let now = Instant::now();
        let poll = telemetry::enabled()
            && due(
                &mut self.disconnect_poll.lock(),
                now,
                Duration::from_secs(5),
            );
        let slots = {
            let mut entries = self.entries.lock();
            entries.retain(|_, slot| {
                Arc::strong_count(slot) > 1 || slot.touched.lock().elapsed() < IDLE
            });
            self.fmp4_entries.lock().retain(|_, slot| {
                Arc::strong_count(slot) > 1 || slot.touched.lock().elapsed() < IDLE
            });
            if !poll {
                return;
            }
            entries.values().cloned().collect::<Vec<_>>()
        };
        for slot in slots {
            let stream = slot.stream.try_lock().and_then(|stream| stream.clone());
            if let Some(stream) = stream
                && let Some(live) = &stream.live
                && !stream.stopped.load(Ordering::Acquire)
                && repeated_disconnects(
                    &mut stream.reported_retries.lock(),
                    live.stats().reconnect_attempts,
                    &mut slot.last_disconnect_report.lock(),
                    now,
                )
            {
                telemetry::capture_disconnects();
            }
        }
    }

    pub(crate) fn remove(&self, channels: &[Channel]) {
        let mut entries = self.entries.lock();
        let mut fmp4_entries = self.fmp4_entries.lock();
        for channel in channels {
            for quality in [StreamQuality::Sub, StreamQuality::Main] {
                if let Some(slot) = entries.remove(&(channel.id.clone(), quality)) {
                    slot.evict();
                }
                if let Some(slot) = fmp4_entries.remove(&(channel.id.clone(), quality)) {
                    slot.evict();
                }
            }
        }
    }

    pub(crate) fn map_status(&self, id: &ChannelId) -> &'static str {
        let mut offline = false;
        for quality in [StreamQuality::Main, StreamQuality::Sub] {
            let slot = self.entries.lock().get(&(id.clone(), quality)).cloned();
            let Some(slot) = slot else { continue };
            let Some(guard) = slot.stream.try_lock() else {
                continue;
            };
            if let Some(live) = guard.as_ref().and_then(|stream| stream.live.as_ref()) {
                match live.state() {
                    SessionState::Playing | SessionState::Paused => return "online",
                    SessionState::Offline { .. } => offline = true,
                    _ => {}
                }
            }
        }
        if offline { "offline" } else { "unknown" }
    }

    /// The stream status of `id`: the H.264/fMP4 session when one is open, else MJPEG. With
    /// `mjpeg_only`, always the MJPEG session, for a viewer showing the MJPEG fallback.
    /// `problem` says why the camera has no video to open, when the last try told.
    pub(crate) fn status(&self, id: &ChannelId, quality: StreamQuality, mjpeg_only: bool) -> Value {
        let mut status = self.session_status(id, quality, mjpeg_only);
        let key = (id.clone(), quality);
        let refused = |refusal: &Refusal| refusal.0.lock().clone();
        let mjpeg = self.entries.lock().get(&key).cloned();
        let fmp4 = self.fmp4_entries.lock().get(&key).cloned();
        status["problem"] = json!(match (mjpeg_only, fmp4) {
            (false, Some(slot)) => refused(&slot.refusal),
            _ => mjpeg.and_then(|slot| refused(&slot.refusal)),
        });
        status
    }

    fn session_status(&self, id: &ChannelId, quality: StreamQuality, mjpeg_only: bool) -> Value {
        let fmp4_slot = if mjpeg_only {
            None
        } else {
            self.fmp4_entries
                .lock()
                .get(&(id.clone(), quality))
                .cloned()
        };
        if let Some(slot) = fmp4_slot {
            let Some(guard) = slot.stream.try_lock() else {
                return json!({
                    "state": SessionState::Connecting, "label": "Connecting",
                    "transport": "fmp4", "codec": null, "stats": null
                });
            };
            if let Some(session) = guard.as_ref().and_then(|stream| stream.session.as_ref()) {
                let state = session.state();
                let stats = session.stats();
                return json!({
                    "state": state, "label": state.label(),
                    "transport": "fmp4",
                    "codec": stats.codec,
                    "stats": {
                        "fragments": stats.fragments, "bytes": stats.bytes,
                        "connects": stats.connects, "reconnect_attempts": stats.reconnect_attempts,
                        "wrong_passwords": stats.wrong_passwords,
                        "last_error": stats.last_error.as_deref().map(vms_security::redact_text),
                    }
                });
            }
        }
        let slot = self.entries.lock().get(&(id.clone(), quality)).cloned();
        if let Some(slot) = slot {
            let Some(guard) = slot.stream.try_lock() else {
                return json!({
                    "state": SessionState::Connecting, "label": "Connecting",
                    "transport": "mjpeg", "codec": null, "stats": null
                });
            };
            if let Some(live) = guard.as_ref().and_then(|stream| stream.live.as_ref()) {
                let state = live.state();
                let stats = live.stats();
                return json!({
                    "state": state, "label": state.label(),
                    "transport": "mjpeg",
                    "codec": null,
                    "stats": {
                        "frames": stats.frames, "dropped": stats.dropped, "connects": stats.connects,
                        "reconnect_attempts": stats.reconnect_attempts, "fps": stats.fps,
                        "width": stats.width, "height": stats.height, "wrong_passwords": stats.wrong_passwords,
                        "last_error": stats.last_error.as_deref().map(vms_security::redact_text),
                    }
                });
            }
        }
        json!({ "state": SessionState::Idle, "label": "Idle", "transport": null, "codec": null, "stats": null })
    }

    pub(crate) fn snapshot(
        &self,
        app: &AppService,
        id: ChannelId,
        quality: StreamQuality,
    ) -> Result<ResponseBox> {
        if !app.can_on_channel(&id, Action::Snapshot) {
            return Err(ApiError::new(
                403,
                "Your account may not take snapshots of this camera.",
            ));
        }
        let key = (id.clone(), quality);
        let (slot, stream) = self.get(app, &key)?;
        let available = || !slot.evicted.load(Ordering::Acquire);
        let jpeg = match stream.wait_for_jpeg(None, available) {
            None if stream.sub_missing() => slot.refresh(app, &key)?.wait_for_jpeg(None, available),
            jpeg => jpeg,
        }
        .ok_or_else(no_frame)?;
        if !app.can_on_channel(&id, Action::ViewLive) {
            return Err(ApiError::new(
                403,
                "Live access is not available for this channel.",
            ));
        }
        app.snapshot_taken(&id, "unified-vms.jpg")?;
        *slot.touched.lock() = Instant::now();
        Ok(content(
            Response::new(
                200.into(),
                Vec::new(),
                Cursor::new(jpeg.bytes.clone()),
                Some(jpeg.bytes.len()),
                None,
            ),
            "image/jpeg",
        )
        .boxed())
    }

    pub(crate) fn fmp4(
        &self,
        session: Arc<SessionInfo>,
        id: ChannelId,
        quality: StreamQuality,
    ) -> Result<ResponseBox> {
        let viewer = Viewer::claim(&self.viewers, MAX_VIEWERS)?;
        let key = (id, quality);
        let (slot, mut stream) = self.get_fmp4(&session.app, &key)?;
        let available = || {
            !slot.evicted.load(Ordering::Acquire)
                && session.fresh()
                && session.app.can_on_channel(&key.0, Action::ViewLive)
        };
        let init = match stream.wait_for_init(available) {
            None if stream.sub_missing() => {
                stream = slot.refresh(&session.app, &key)?;
                stream.wait_for_init(available)
            }
            init => init,
        };
        let init = match init {
            Some(init) => init,
            None if stream.codec_unsupported() => return Err(unsupported_fmp4()),
            None => return Err(no_frame()),
        };
        let codec = init.codec.clone();
        let generation = init.generation;
        *slot.touched.lock() = Instant::now();
        let reader = Fmp4LiveReader {
            slot,
            stream,
            session,
            key,
            _viewer: viewer,
            generation,
            last_seq: 0,
            chunk: Cursor::new(init.bytes),
            checked: None,
        };
        let response = content(
            Response::new(200.into(), Vec::new(), reader, None, None),
            MP4_MIME,
        );
        let response = with_header(response, "X-VMS-Codec", &codec);
        Ok(with_header(response, "X-VMS-Transport", "fmp4").boxed())
    }

    pub(crate) fn playback_fmp4(
        &self,
        session: Arc<SessionInfo>,
        id: ChannelId,
        range: TimeRange,
    ) -> Result<ResponseBox> {
        let range = cap_playback_range(range);
        let viewer = self.claim_playback(false)?;
        let source = vms_application::media_source(session.app.playback_stream(&id, range)?);
        if source.rtsp().is_none() {
            return Err(unsupported_fmp4());
        }
        let duration = range
            .duration()
            .to_std()
            .map_err(|_| ApiError::invalid("Invalid playback range."))?;
        let stream = Fmp4Stream {
            session: Some(Fmp4Session::start(
                source,
                Fmp4Config {
                    playback_duration: Some(duration),
                    ..Fmp4Config::default()
                },
            )),
            started: Instant::now(),
            requested_uri: None,
            uri: String::new(),
            using_main: true,
            stopped: AtomicBool::new(false),
        };
        let init = stream.wait_for_init(|| {
            session.fresh() && session.app.can_on_channel(&id, Action::ViewRecording)
        });
        let init = match init {
            Some(init) => init,
            None if stream.codec_unsupported() => return Err(unsupported_fmp4()),
            None => return Err(no_frame()),
        };
        let codec = init.codec.clone();
        let generation = init.generation;
        let reader = Fmp4PlaybackReader {
            stream,
            session,
            id,
            generation,
            last_seq: 0,
            chunk: Cursor::new(init.bytes),
            _viewer: viewer,
        };
        let response = content(
            Response::new(200.into(), Vec::new(), reader, None, None),
            MP4_MIME,
        );
        let response = with_header(response, "X-VMS-Codec", &codec);
        Ok(with_header(response, "X-VMS-Transport", "fmp4").boxed())
    }

    pub(crate) fn mjpeg(
        &self,
        session: Arc<SessionInfo>,
        id: ChannelId,
        quality: StreamQuality,
        single: bool,
    ) -> Result<ResponseBox> {
        let viewer = Viewer::claim(&self.viewers, MAX_VIEWERS)?;
        let key = (id, quality);
        let (slot, stream) = self.get(&session.app, &key)?;
        let mut reader = Mjpeg {
            slot,
            stream,
            session,
            key,
            _viewer: viewer,
            part: Cursor::new(Vec::new()),
            previous: None,
            last_sent: Instant::now(),
            checked: None,
            single,
        };
        if !reader.next_part() {
            return Err(no_frame());
        }
        let length = single.then_some(reader.part.get_ref().len());
        Ok(content(
            Response::new(200.into(), Vec::new(), reader, length, None),
            MULTIPART,
        )
        .boxed())
    }

    pub(crate) fn playback(
        &self,
        session: Arc<SessionInfo>,
        id: ChannelId,
        range: TimeRange,
        preview: bool,
    ) -> Result<ResponseBox> {
        let range = cap_playback_range(range);
        let viewer = self.claim_playback(preview)?;
        let d = if preview {
            session.app.preview_stream(&id, range)?
        } else {
            session.app.playback_stream(&id, range)?
        };
        let source = vms_application::media_source(d);
        let stream = Stream {
            live: Some(LiveSession::start(
                source,
                LiveConfig {
                    max_width: if preview { 320 } else { 1280 },
                    max_height: if preview { 180 } else { 720 },
                    max_fps: Some(12),
                    end_on_eos: true,
                    ..LiveConfig::default()
                },
            )),
            encoded: Mutex::new(None),
            started: Instant::now(),
            requested_uri: None,
            uri: String::new(),
            using_main: true,
            stopped: AtomicBool::new(false),
            reported_retries: Mutex::new(0),
        };
        let frame = stream
            .wait_for_jpeg(None, || {
                session.fresh() && session.app.can_on_channel(&id, Action::ViewRecording)
            })
            .ok_or_else(no_frame)?;
        let duration = (range.end - range.start)
            .to_std()
            .map_err(|_| ApiError::invalid("Invalid playback range."))?;
        let part = multipart(&frame, preview);
        let size = preview.then_some(part.len());
        let reader = Playback {
            stream,
            session,
            id,
            previous: frame.received_at,
            end: Instant::now() + duration.min(Duration::from_secs(3600)),
            part: Cursor::new(part),
            preview,
            _viewer: viewer,
        };
        Ok(content(
            Response::new(200.into(), Vec::new(), reader, size, None),
            MULTIPART,
        )
        .boxed())
    }

    pub(crate) fn claim_playback(&self, preview: bool) -> Result<Viewer> {
        if preview {
            Viewer::claim(&self.preview_viewers, MAX_PREVIEW_VIEWERS)
        } else {
            Viewer::claim(&self.playback_viewers, MAX_PLAYBACK_VIEWERS)
        }
    }
}

fn no_frame() -> ApiError {
    ApiError::new(
        504,
        "No camera frame available. Check the live status and try again.",
    )
}

fn unsupported_fmp4() -> ApiError {
    ApiError::new(
        415,
        "Camera stream does not support H.264/fMP4 passthrough; use MJPEG fallback.",
    )
}

impl Fmp4Slot {
    fn evict(&self) {
        self.evicted.store(true, Ordering::Release);
        if let Some(guard) = self.stream.try_lock()
            && let Some(stream) = guard.as_ref()
        {
            stream.stop();
        }
    }

    fn refresh(&self, app: &AppService, key: &Key) -> Result<Arc<Fmp4Stream>> {
        let mut guard = self.stream.lock();
        let current = guard.as_ref();
        if self.evicted.load(Ordering::Acquire) {
            if let Some(stream) = current {
                stream.stop();
            }
            return Err(no_frame());
        }
        let should_restart = |stream: &Fmp4Stream| {
            stream.started.elapsed() > Duration::from_secs(15)
                && stream
                    .session
                    .as_ref()
                    .is_some_and(|s| s.state().is_terminal())
        };
        let (descriptor, requested_uri, using_main) =
            match self.refusal.live_stream(app, &key.0, key.1) {
                Ok(requested) => {
                    let requested_uri = Some(requested.uri.clone());
                    if key.1 == StreamQuality::Sub
                        && current.is_some_and(|stream| {
                            stream.requested_uri == requested_uri
                                && (stream.using_main || stream.sub_missing())
                        })
                    {
                        (
                            self.refusal.live_stream(app, &key.0, StreamQuality::Main)?,
                            requested_uri,
                            true,
                        )
                    } else {
                        (requested, requested_uri, key.1 == StreamQuality::Main)
                    }
                }
                Err(VmsError::Validation(_)) if key.1 == StreamQuality::Sub => (
                    self.refusal.live_stream(app, &key.0, StreamQuality::Main)?,
                    None,
                    true,
                ),
                Err(error) => return Err(error.into()),
            };
        if descriptor.uri.starts_with("https://") {
            return Err(unsupported_fmp4());
        }
        if let Some(stream) = current
            && stream.uri == descriptor.uri
            && stream.requested_uri == requested_uri
            && !should_restart(stream)
            && stream.using_main == using_main
        {
            return Ok(stream.clone());
        }
        if self.evicted.load(Ordering::Acquire) {
            return Err(no_frame());
        }
        if let Some(stream) = current {
            stream.stop();
        }
        let uri = descriptor.uri.clone();
        let source = MediaSource::Rtsp {
            uri: descriptor.uri,
            username: descriptor.username,
            password: descriptor.password,
            prefer_tcp: descriptor.prefer_tcp,
        };
        let stream = Arc::new(Fmp4Stream {
            session: Some(Fmp4Session::start(source, Fmp4Config::default())),
            started: Instant::now(),
            requested_uri,
            uri,
            using_main,
            stopped: AtomicBool::new(false),
        });
        *guard = Some(stream.clone());
        drop(guard);
        if self.evicted.load(Ordering::Acquire) {
            stream.stop();
            return Err(no_frame());
        }
        Ok(stream)
    }
}

impl Fmp4Stream {
    fn sub_missing(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| missing_sub_stream(self.using_main, session.state()))
    }

    fn codec_unsupported(&self) -> bool {
        self.session.as_ref().is_some_and(|session| {
            matches!(
                session.state(),
                SessionState::Offline {
                    failure: FailureKind::Codec,
                    ..
                }
            )
        })
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(session) = &self.session {
            session.request_stop();
        }
    }

    fn wait_for_init(&self, mut allowed: impl FnMut() -> bool) -> Option<vms_media::Fmp4Init> {
        let session = self.session.as_ref()?;
        session.wait_for_init(FRAME_WAIT, || {
            !self.stopped.load(Ordering::Acquire) && allowed()
        })
    }
}

impl Drop for Fmp4Stream {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            session.stop_in_background();
        }
    }
}

struct Fmp4LiveReader {
    slot: Arc<Fmp4Slot>,
    stream: Arc<Fmp4Stream>,
    session: Arc<SessionInfo>,
    key: Key,
    _viewer: Viewer,
    generation: u64,
    last_seq: u64,
    chunk: Cursor<Arc<[u8]>>,
    checked: Option<(Instant, bool)>,
}

impl Fmp4LiveReader {
    fn allowed(&mut self) -> bool {
        if self.slot.evicted.load(Ordering::Acquire) || self.stream.stopped.load(Ordering::Acquire)
        {
            return false;
        }
        if let Some((at, ok)) = self.checked
            && at.elapsed() < Duration::from_secs(1)
        {
            return ok;
        }
        let ok = self.session.fresh()
            && self
                .session
                .app
                .can_on_channel(&self.key.0, Action::ViewLive);
        self.checked = Some((Instant::now(), ok));
        ok
    }

    fn next_chunk(&mut self) -> bool {
        let Some(fmp4) = self.stream.session.as_ref() else {
            return false;
        };
        let generation = self.generation;
        let last_seq = self.last_seq;
        let result = {
            let slot = &self.slot;
            let stream = &self.stream;
            let session = &self.session;
            let key = &self.key;
            let checked = &mut self.checked;
            fmp4.next_fragment(generation, last_seq, FRAME_WAIT, || {
                if slot.evicted.load(Ordering::Acquire) || stream.stopped.load(Ordering::Acquire) {
                    return false;
                }
                if let Some((at, ok)) = *checked
                    && at.elapsed() < Duration::from_secs(1)
                {
                    return ok;
                }
                let ok = session.fresh() && session.app.can_on_channel(&key.0, Action::ViewLive);
                *checked = Some((Instant::now(), ok));
                ok
            })
        };
        match result {
            FragmentWait::Fragment(fragment) => {
                self.last_seq = fragment.seq;
                self.chunk = Cursor::new(fragment.bytes);
                *self.slot.touched.lock() = Instant::now();
                true
            }
            FragmentWait::Reset | FragmentWait::Eos | FragmentWait::Timeout => false,
        }
    }
}

impl Read for Fmp4LiveReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.chunk.position() as usize >= self.chunk.get_ref().len()
            && (!self.allowed() || !self.next_chunk())
        {
            return Ok(0);
        }
        self.chunk.read(buf)
    }
}

struct Fmp4PlaybackReader {
    stream: Fmp4Stream,
    session: Arc<SessionInfo>,
    id: ChannelId,
    generation: u64,
    last_seq: u64,
    chunk: Cursor<Arc<[u8]>>,
    _viewer: Viewer,
}

impl Read for Fmp4PlaybackReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.chunk.position() as usize >= self.chunk.get_ref().len() {
            let Some(fmp4) = self.stream.session.as_ref() else {
                return Ok(0);
            };
            let authorized = || {
                self.session.fresh()
                    && self
                        .session
                        .app
                        .can_on_channel(&self.id, Action::ViewRecording)
            };
            if !authorized() {
                return Ok(0);
            }
            match fmp4.next_fragment(self.generation, self.last_seq, FRAME_WAIT, authorized) {
                FragmentWait::Fragment(fragment) => {
                    self.last_seq = fragment.seq;
                    self.chunk = Cursor::new(fragment.bytes);
                }
                FragmentWait::Reset | FragmentWait::Eos | FragmentWait::Timeout => return Ok(0),
            }
        }
        self.chunk.read(buf)
    }
}

fn due(last: &mut Option<Instant>, now: Instant, interval: Duration) -> bool {
    if last.is_some_and(|last| now.saturating_duration_since(last) < interval) {
        return false;
    }
    *last = Some(now);
    true
}

fn repeated_disconnects(
    reported: &mut u64,
    retries: u64,
    last: &mut Option<Instant>,
    now: Instant,
) -> bool {
    if retries.saturating_sub(*reported) < 3 || !due(last, now, Duration::from_secs(60)) {
        return false;
    }
    *reported = retries;
    true
}

impl Stream {
    fn sub_missing(&self) -> bool {
        self.live
            .as_ref()
            .is_some_and(|live| missing_sub_stream(self.using_main, live.state()))
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(live) = &self.live {
            live.request_stop();
        }
    }

    fn jpeg(&self, previous: Option<Instant>) -> Option<Jpeg> {
        let live = self.live.as_ref()?;
        if !live.state().is_healthy() {
            return None;
        }
        let frame = live.latest_frame()?;
        if previous.is_some_and(|instant| instant >= frame.received_at)
            || frame.received_at.elapsed() > FRAME_WAIT
        {
            return None;
        }
        let mut encoded = self.encoded.lock();
        if let Some(cached) = encoded.as_ref()
            && cached.received_at >= frame.received_at
        {
            return Some(cached.clone());
        }
        let jpeg = Jpeg {
            received_at: frame.received_at,
            bytes: encode(&frame)?.into(),
        };
        *encoded = Some(jpeg.clone());
        Some(jpeg)
    }

    fn wait_for_jpeg(
        &self,
        previous: Option<Instant>,
        mut allowed: impl FnMut() -> bool,
    ) -> Option<Jpeg> {
        let deadline = Instant::now() + FRAME_WAIT;
        while Instant::now() < deadline && !self.stopped.load(Ordering::Acquire) && allowed() {
            if let Some(jpeg) = self.jpeg(previous) {
                return Some(jpeg);
            }
            if self.live.as_ref()?.state().is_terminal() {
                break;
            }
            thread::sleep(Duration::from_millis(40));
        }
        None
    }
}

fn missing_sub_stream(using_main: bool, state: SessionState) -> bool {
    !using_main
        && matches!(
            state,
            SessionState::Offline {
                failure: FailureKind::NotFound,
                ..
            }
        )
}

impl Drop for Stream {
    fn drop(&mut self) {
        if let Some(live) = self.live.take() {
            live.stop_in_background();
        }
    }
}

pub(crate) struct Viewer(Arc<AtomicUsize>);

impl Viewer {
    fn claim(viewers: &Arc<AtomicUsize>, limit: usize) -> Result<Self> {
        if viewers.fetch_add(1, Ordering::Relaxed) >= limit {
            viewers.fetch_sub(1, Ordering::Relaxed);
            return Err(ApiError::new(503, "Too many stream viewers."));
        }
        Ok(Self(viewers.clone()))
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Mjpeg {
    slot: Arc<Slot>,
    stream: Arc<Stream>,
    session: Arc<SessionInfo>,
    key: Key,
    _viewer: Viewer,
    part: Cursor<Vec<u8>>,
    previous: Option<Instant>,
    last_sent: Instant,
    checked: Option<(Instant, bool)>,
    single: bool,
}

impl Mjpeg {
    fn next_part(&mut self) -> bool {
        if self.previous.is_some() {
            thread::sleep(FRAME_INTERVAL.saturating_sub(self.last_sent.elapsed()));
        }
        let jpeg = self.next_frame().or_else(|| {
            if !self.session.fresh() || !self.stream.sub_missing() {
                return None;
            }
            self.stream = self.slot.refresh(&self.session.app, &self.key).ok()?;
            self.next_frame()
        });
        let Some(jpeg) = jpeg else { return false };
        self.part = Cursor::new(multipart(&jpeg, self.single));
        self.previous = Some(jpeg.received_at);
        self.last_sent = Instant::now();
        *self.slot.touched.lock() = self.last_sent;
        true
    }

    fn next_frame(&mut self) -> Option<Jpeg> {
        self.stream.wait_for_jpeg(self.previous, || {
            if self.slot.evicted.load(Ordering::Acquire) {
                return false;
            }
            if let Some((at, allowed)) = self.checked
                && at.elapsed() < Duration::from_secs(1)
            {
                return allowed;
            }
            let allowed = self.session.fresh()
                && self
                    .session
                    .app
                    .can_on_channel(&self.key.0, Action::ViewLive);
            self.checked = Some((Instant::now(), allowed));
            allowed
        })
    }
}

impl Read for Mjpeg {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.part.position() as usize >= self.part.get_ref().len()
            && (self.single || !self.next_part())
        {
            return Ok(0);
        }
        self.part.read(buf)
    }
}

fn multipart(frame: &Jpeg, single: bool) -> Vec<u8> {
    let mut part = format!(
        "--{BOUNDARY}\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
        frame.bytes.len()
    )
    .into_bytes();
    part.extend_from_slice(&frame.bytes);
    part.extend_from_slice(b"\r\n");
    if single {
        part.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    }
    part
}

struct Playback {
    stream: Stream,
    session: Arc<SessionInfo>,
    id: ChannelId,
    previous: Instant,
    end: Instant,
    part: Cursor<Vec<u8>>,
    preview: bool,
    _viewer: Viewer,
}

impl Read for Playback {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.part.position() as usize >= self.part.get_ref().len() {
            if self.preview {
                return Ok(0);
            }
            let Some(frame) = self.stream.wait_for_jpeg(Some(self.previous), || {
                Instant::now() < self.end
                    && self.session.fresh()
                    && self
                        .session
                        .app
                        .can_on_channel(&self.id, Action::ViewRecording)
            }) else {
                return Ok(0);
            };
            self.previous = frame.received_at;
            self.part = Cursor::new(multipart(&frame, false));
        }
        self.part.read(buf)
    }
}

pub(crate) fn encode(frame: &Frame) -> Option<Vec<u8>> {
    let pixels = (frame.width as usize).checked_mul(frame.height as usize)?;
    if pixels == 0 || frame.data.len() != pixels.checked_mul(4)? {
        return None;
    }
    let mut rgb = Vec::with_capacity(pixels.checked_mul(3)?);
    for &[blue, green, red, _] in frame.data.as_chunks::<4>().0 {
        rgb.extend_from_slice(&[red, green, blue]);
    }
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, 75)
        .encode(&rgb, frame.width, frame.height, ExtendedColorType::Rgb8)
        .ok()?;
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnect_reports_require_new_retries_and_a_cooldown() {
        let start = Instant::now();
        let mut reported = 0;
        let mut last = None;
        assert!(!repeated_disconnects(&mut reported, 2, &mut last, start));
        assert!(repeated_disconnects(&mut reported, 3, &mut last, start));
        assert!(!repeated_disconnects(&mut reported, 6, &mut last, start));
        let later = start + Duration::from_secs(60);
        assert!(!repeated_disconnects(&mut reported, 3, &mut last, later));
        assert!(repeated_disconnects(&mut reported, 6, &mut last, later));
        reported = 0; // A replaced stream still shares the slot's cooldown.
        assert!(!repeated_disconnects(&mut reported, 3, &mut last, later));
    }

    #[test]
    fn a_full_desktop_grid_can_play_even_with_active_previews() {
        let pool = Pool::default();
        let previews: Vec<_> = (0..MAX_PREVIEW_VIEWERS)
            .map(|_| pool.claim_playback(true).ok().unwrap())
            .collect();
        assert!(pool.claim_playback(true).is_err());
        let mut tiles: Vec<_> = (0..vms_domain::GridSize::Sixteen.cells())
            .map(|_| pool.claim_playback(false).ok().unwrap())
            .collect();
        assert!(pool.claim_playback(false).is_err());
        tiles.pop();
        assert!(pool.claim_playback(false).is_ok());
        drop(previews);
        assert!(pool.claim_playback(true).is_ok());
    }

    #[test]
    fn only_missing_substream_is_eligible_for_main_fallback() {
        let offline = |failure| SessionState::Offline {
            failure,
            detail: String::new(),
        };
        assert!(missing_sub_stream(false, offline(FailureKind::NotFound)));
        assert!(!missing_sub_stream(true, offline(FailureKind::NotFound)));
        assert!(!missing_sub_stream(
            false,
            offline(FailureKind::Authentication)
        ));
        assert!(!missing_sub_stream(false, SessionState::Playing));
    }

    #[test]
    fn jpeg_converts_bgra_and_ignores_alpha() {
        let frame = Frame {
            width: 4,
            height: 4,
            data: [12, 40, 230, 0].repeat(16).into(),
            received_at: Instant::now(),
        };
        let image = image::load_from_memory(&encode(&frame).unwrap())
            .unwrap()
            .to_rgb8();
        assert_eq!(image.dimensions(), (4, 4));
        let [r, g, b] = image.get_pixel(0, 0).0;
        assert!(r.abs_diff(230) < 8 && g.abs_diff(40) < 8 && b.abs_diff(12) < 8);
    }

    #[test]
    fn rejects_empty_and_malformed_frames() {
        for (width, data) in [(0, vec![]), (1, vec![1, 2, 3])] {
            assert!(
                encode(&Frame {
                    width,
                    height: 1,
                    data: data.into(),
                    received_at: Instant::now()
                })
                .is_none()
            );
        }
    }
}
