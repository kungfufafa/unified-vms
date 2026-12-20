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
use vms_domain::{Action, Channel, ChannelId, FailureKind, SessionState, StreamQuality, VmsError};
use vms_media::{Frame, LiveConfig, LiveSession, MediaSource};

use crate::api::{ApiError, content};
use crate::auth::SessionInfo;

const IDLE: Duration = Duration::from_secs(60);
const FRAME_WAIT: Duration = Duration::from_secs(10);
const FRAME_INTERVAL: Duration = Duration::from_millis(83);
pub(super) const MAX_STREAMS: usize = 48;
const MAX_VIEWERS: usize = 36;
const BOUNDARY: &str = "uvmsframe";
type Key = (ChannelId, StreamQuality);
type Result<T> = std::result::Result<T, ApiError>;

#[derive(Default)]
pub(crate) struct Pool {
    entries: Mutex<HashMap<Key, Arc<Slot>>>,
    viewers: Arc<AtomicUsize>,
}

pub(super) struct Slot {
    stream: Mutex<Option<Arc<Stream>>>,
    touched: Mutex<Instant>,
    evicted: AtomicBool,
}

struct Stream {
    live: Option<LiveSession>,
    encoded: Mutex<Option<Jpeg>>,
    started: Instant,
    requested_uri: Option<String>,
    uri: String,
    using_main: bool,
    stopped: AtomicBool,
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
            stream: Mutex::new(None),
            touched: Mutex::new(now),
            evicted: AtomicBool::new(false),
        });
        entries.insert(key, slot.clone());
        slot
    }

    fn get(&self, app: &AppService, key: &Key) -> Result<(Arc<Slot>, Arc<Stream>)> {
        let slot = self.slot(key.clone(), Instant::now());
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
        let (descriptor, requested_uri, using_main) = match app.live_stream(&key.0, key.1) {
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
                        app.live_stream(&key.0, StreamQuality::Main)?,
                        requested_uri,
                        true,
                    )
                } else {
                    (requested, requested_uri, key.1 == StreamQuality::Main)
                }
            }
            Err(VmsError::Validation(_)) if key.1 == StreamQuality::Sub => {
                (app.live_stream(&key.0, StreamQuality::Main)?, None, true)
            }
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
        self.entries
            .lock()
            .retain(|_, slot| Arc::strong_count(slot) > 1 || slot.touched.lock().elapsed() < IDLE);
    }

    pub(crate) fn remove(&self, channels: &[Channel]) {
        let mut entries = self.entries.lock();
        for channel in channels {
            for quality in [StreamQuality::Sub, StreamQuality::Main] {
                if let Some(slot) = entries.remove(&(channel.id.clone(), quality)) {
                    slot.evict();
                }
            }
        }
    }

    pub(crate) fn status(&self, id: &ChannelId, quality: StreamQuality) -> Value {
        let slot = self.entries.lock().get(&(id.clone(), quality)).cloned();
        if let Some(slot) = slot {
            let Some(guard) = slot.stream.try_lock() else {
                return json!({ "state": SessionState::Connecting, "label": "Connecting", "stats": null });
            };
            if let Some(live) = guard.as_ref().and_then(|stream| stream.live.as_ref()) {
                let state = live.state();
                let stats = live.stats();
                return json!({
                    "state": state, "label": state.label(),
                    "stats": {
                        "frames": stats.frames, "dropped": stats.dropped, "connects": stats.connects,
                        "reconnect_attempts": stats.reconnect_attempts, "fps": stats.fps,
                        "width": stats.width, "height": stats.height, "wrong_passwords": stats.wrong_passwords,
                        "last_error": stats.last_error.as_deref().map(vms_security::redact_text),
                    }
                });
            }
        }
        json!({ "state": SessionState::Idle, "label": "Idle", "stats": null })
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

    pub(crate) fn mjpeg(
        &self,
        session: Arc<SessionInfo>,
        id: ChannelId,
        quality: StreamQuality,
        single: bool,
    ) -> Result<ResponseBox> {
        let viewer = Viewer::claim(&self.viewers)?;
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
            &format!("multipart/x-mixed-replace; boundary={BOUNDARY}"),
        )
        .boxed())
    }
}

fn no_frame() -> ApiError {
    ApiError::new(
        504,
        "No camera frame available. Check the live status and try again.",
    )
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

struct Viewer(Arc<AtomicUsize>);

impl Viewer {
    fn claim(viewers: &Arc<AtomicUsize>) -> Result<Self> {
        if viewers.fetch_add(1, Ordering::Relaxed) >= MAX_VIEWERS {
            viewers.fetch_sub(1, Ordering::Relaxed);
            return Err(ApiError::new(503, "Too many live viewers."));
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
        let mut part = format!(
            "--{BOUNDARY}\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
            jpeg.bytes.len()
        )
        .into_bytes();
        part.extend_from_slice(&jpeg.bytes);
        part.extend_from_slice(b"\r\n");
        if self.single {
            part.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
        }
        self.part = Cursor::new(part);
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

fn encode(frame: &Frame) -> Option<Vec<u8>> {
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
