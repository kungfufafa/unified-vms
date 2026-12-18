use std::sync::Arc;

use gpui::{RenderImage, Window};
use vms_application::AppService;
use vms_domain::{
    Action, ChannelId, DeviceProblem, FailureKind, SessionState, StreamQuality, TimeRange, Vendor,
    VmsError,
};
use vms_media::{AuthRefusal, Frame, LiveConfig, LiveSession, MediaSource};
use vms_vendors::StreamDescriptor;

use crate::device_rules::Reopen;
use crate::problem_text::stream_problem;

/// Note on a tile stopped because its device's live video check failed after an edit.
pub const LIVE_CHECK_FAILED: &str = "Live video didn't pass the check";

/// One grid cell: which channel it shows, its media session and the last uploaded frame.
pub struct Tile {
    pub channel: Option<(ChannelId, String)>,
    pub session: Option<LiveSession>,
    pub image: Option<Arc<RenderImage>>,
    pub generation: u64,
    pub quality: Option<StreamQuality>,
    pub playback: Option<TimeRange>,
    /// Why the tile shows no video although it has a camera, like a missing password.
    pub note: Option<String>,
    /// The sub stream wasn't found and the tile already reopened on the main stream.
    pub main_retry: bool,
    /// The generation and kind of the stream lookup the tile waits for. Stopping or
    /// clearing the tile drops it, so a late result is ignored.
    pub pending: Option<(u64, Want)>,
    /// The device row already shows that this session's password was refused.
    pub refusal_noted: bool,
    /// The username the session signs in with, to count a refused password under it.
    pub user: Option<String>,
    /// The viewer asked for the main stream on this tile, whatever the grid prefers.
    pub force_main: bool,
    /// Digital zoom: 0 or 1 shows the whole picture, 2 and 4 magnify it.
    pub zoom: u8,
    /// Center of the magnified view, as fractions of the picture.
    pub pan: (f32, f32),
}

impl Default for Tile {
    fn default() -> Self {
        Self {
            channel: None,
            session: None,
            image: None,
            generation: 0,
            quality: None,
            playback: None,
            note: None,
            main_retry: false,
            pending: None,
            refusal_noted: false,
            user: None,
            force_main: false,
            zoom: 0,
            pan: (0.5, 0.5),
        }
    }
}

/// What a tile asks for when it looks up a camera's stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    /// Live video. The sub stream falls back to the main stream when the device has no sub
    /// stream path.
    Live(StreamQuality),
    /// Recordings of the range, chosen in the recordings panel.
    Play(TimeRange),
    /// Recordings of the range again, after the device's connection changed; live video
    /// when they can't play.
    Resume(TimeRange),
}

/// The answer to a stream lookup.
pub enum Lookup {
    Stream(StreamDescriptor),
    /// The user may play the camera's recordings but not watch it live.
    RecordingsOnly,
    Failed(VmsError),
}

/// Looks up the stream for `want` on `channel`. It reads the device's password from the
/// password store, which can be slow or show an OS prompt: call it off the UI thread.
pub fn lookup(app: &AppService, channel: &ChannelId, want: Want) -> Lookup {
    let result = match want {
        Want::Live(quality) => app.live_stream(channel, quality).or_else(|e| {
            if sub_falls_back(quality, &e) {
                app.live_stream(channel, StreamQuality::Main)
            } else {
                Err(e)
            }
        }),
        Want::Play(range) | Want::Resume(range) => app.playback_stream(channel, range),
    };
    match result {
        Ok(d) => Lookup::Stream(d),
        // Recording-only grants: the camera stays on the tile so playback works.
        Err(VmsError::PermissionDenied { .. })
            if matches!(want, Want::Live(_))
                && app.can_on_channel(channel, Action::ViewRecording) =>
        {
            Lookup::RecordingsOnly
        }
        Err(e) => Lookup::Failed(e),
    }
}

/// Whether live video asked on the sub stream is asked again on the main stream: only when
/// the sub stream has no path (a validation error). Any other failure, like a missing
/// password, fails the main stream the same way and would read the password store twice.
pub fn sub_falls_back(quality: StreamQuality, error: &VmsError) -> bool {
    quality == StreamQuality::Sub && matches!(error, VmsError::Validation(_))
}

/// Whether a tile whose sub stream went offline with `failure` and `detail` reopens once on
/// the main stream of a `vendor` device: only when the device has no video there (see
/// [`stream_problem`]). A camera the device refused to the saved account is refused on the
/// main stream too, and that try would send the password once more.
pub fn retries_on_main(failure: FailureKind, detail: &str, vendor: Vendor) -> bool {
    stream_problem(failure, Some(detail), vendor) == Some(DeviceProblem::StreamNotFound)
}

/// Whether a lookup failed because the password store can't be used. The lookups queued
/// after it then fail the same way without asking the store again (each ask may prompt).
pub fn store_failed(lookup: &Lookup) -> bool {
    matches!(lookup, Lookup::Failed(e) if e.device_problem() == DeviceProblem::SecretStoreUnavailable)
}

pub fn media_source(d: StreamDescriptor) -> MediaSource {
    if d.uri.starts_with("https://") {
        return MediaSource::Uri(d.uri);
    }
    MediaSource::Rtsp {
        uri: d.uri,
        username: d.username,
        password: d.password,
        prefer_tcp: d.prefer_tcp,
    }
}

pub(crate) fn to_render_image(f: &Frame) -> Option<Arc<RenderImage>> {
    // GPUI's atlas expects BGRA, which is exactly what the media pipeline produces.
    let buf = image::RgbaImage::from_raw(f.width, f.height, f.data.to_vec())?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

impl Tile {
    pub fn start(
        &mut self,
        channel: (ChannelId, String),
        d: StreamDescriptor,
        mut cfg: LiveConfig,
        window: &mut Window,
    ) {
        self.stop(window);
        self.note = None;
        cfg.end_on_eos = d.range.is_some();
        self.quality = Some(d.quality);
        self.playback = d.range;
        self.channel = Some(channel);
        self.user = d.username.clone();
        self.session = Some(LiveSession::start(media_source(d), cfg));
    }

    /// Stops what the tile shows and waits for the lookup `generation` of `channel`'s stream;
    /// meanwhile the tile shows it connecting.
    pub fn wait(
        &mut self,
        channel: (ChannelId, String),
        generation: u64,
        want: Want,
        window: &mut Window,
    ) {
        self.stop(window);
        self.channel = Some(channel);
        self.note = None;
        self.pending = Some((generation, want));
    }

    pub fn stop(&mut self, window: &mut Window) {
        if let Some(session) = self.session.take() {
            session.stop_in_background();
        }
        self.generation = 0;
        self.pending = None;
        self.playback = None;
        self.refusal_noted = false;
        self.user = None;
        if let Some(img) = self.image.take() {
            let _ = window.drop_image(img);
        }
    }

    pub fn clear(&mut self, window: &mut Window) {
        self.stop(window);
        self.channel = None;
        self.quality = None;
        self.note = None;
        self.main_retry = false;
        self.force_main = false;
        self.zoom = 0;
        self.pan = (0.5, 0.5);
    }

    /// Whether the tile's playback is held by the viewer.
    pub fn paused(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.paused())
    }

    /// Holds or resumes the recording the tile plays. Live video isn't paused.
    pub fn set_paused(&mut self, paused: bool) {
        if self.playback.is_some()
            && let Some(session) = &self.session
        {
            session.set_paused(paused);
        }
    }

    /// Speed of the recording the tile plays (1.0 when it plays none).
    pub fn rate(&self) -> f64 {
        match (&self.session, self.playback) {
            (Some(session), Some(_)) => session.rate(),
            _ => 1.,
        }
    }

    /// Asks for the recording to play `rate` times as fast.
    pub fn set_rate(&mut self, rate: f64) {
        if self.playback.is_some()
            && let Some(session) = &self.session
        {
            session.set_rate(rate);
        }
    }

    /// Whether the device didn't take the last speed asked for.
    pub fn rate_refused(&self) -> bool {
        self.playback.is_some() && self.session.as_ref().is_some_and(|s| s.rate_refused())
    }

    pub fn has_new_frame(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.frame_generation() != self.generation)
    }

    pub fn state(&self) -> SessionState {
        self.session
            .as_ref()
            .map(|s| s.state())
            .unwrap_or(SessionState::Idle)
    }

    /// Why the tile's video went offline without signing in, when the device refused the
    /// saved password (for this tile or another one) or asks for Basic sign-in.
    pub fn refusal(&self) -> Option<AuthRefusal> {
        let session = self.session.as_ref()?;
        match session.state() {
            SessionState::Offline { .. } => session.refusal(),
            _ => None,
        }
    }

    /// Whether the tile's session showed video signed in as `user` (as anyone when None).
    pub fn showed_video_as(&self, user: Option<&str>) -> bool {
        self.session.as_ref().is_some_and(|s| s.stats().frames > 0)
            && user.is_none_or(|user| self.user.as_deref() == Some(user))
    }

    /// Whether an edit stopped the tile because the device's live video check failed (it
    /// shows [`LIVE_CHECK_FAILED`] and nothing else opened since).
    pub fn stopped_by_live_check(&self) -> bool {
        self.session.is_none()
            && self.pending.is_none()
            && self.note.as_deref() == Some(LIVE_CHECK_FAILED)
    }

    /// Whether a connection check of the tile's device that allows `reopen` opens it again.
    pub fn reopens(&self, reopen: Reopen) -> bool {
        (reopen.refused && self.refusal().is_some())
            || (reopen.stopped && self.stopped_by_live_check())
    }

    /// The state to show: connecting while the tile waits for its stream lookup without a
    /// session of its own.
    pub fn display_state(&self) -> SessionState {
        if self.session.is_none() && self.pending.is_some() {
            SessionState::Connecting
        } else {
            self.state()
        }
    }

    /// Upload the newest frame (if any) and release the previous texture.
    pub fn refresh(&mut self, window: &mut Window) {
        let Some(s) = &self.session else { return };
        let generation = s.frame_generation();
        if generation == self.generation {
            return;
        }
        self.generation = generation;
        if let Some(img) = s.latest_frame().as_ref().and_then(to_render_image)
            && let Some(old) = self.image.replace(img)
        {
            let _ = window.drop_image(old);
        }
    }
}

impl Drop for Tile {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            session.stop_in_background();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_waiting_tile_shows_connecting() {
        let mut t = Tile::default();
        assert_eq!(t.display_state(), SessionState::Idle);
        t.pending = Some((7, Want::Live(StreamQuality::Main)));
        assert_eq!(t.display_state(), SessionState::Connecting);
    }

    #[test]
    fn only_a_missing_sub_stream_path_falls_back_to_main() {
        let path = VmsError::Validation("channel 3 has no RTSP path configured".into());
        assert!(sub_falls_back(StreamQuality::Sub, &path));
        assert!(!sub_falls_back(StreamQuality::Main, &path));
        let missing = VmsError::device(DeviceProblem::PasswordMissing, "no credential");
        assert!(!sub_falls_back(StreamQuality::Sub, &missing));
        let denied = VmsError::Unauthenticated;
        assert!(!sub_falls_back(StreamQuality::Sub, &denied));
    }

    #[test]
    fn a_passing_check_reopens_tiles_a_failed_live_check_stopped() {
        let mut stopped = Tile::default();
        stopped.note = Some(LIVE_CHECK_FAILED.into());
        assert!(stopped.stopped_by_live_check());
        let both = Reopen {
            refused: true,
            stopped: true,
        };
        assert!(stopped.reopens(both));
        assert!(stopped.reopens(Reopen {
            refused: false,
            stopped: true
        }));
        // Only refused tiles, or nothing: it stays stopped.
        assert!(!stopped.reopens(Reopen {
            refused: true,
            stopped: false
        }));
        assert!(!stopped.reopens(Reopen::default()));
        // A tile that opened something else since, or shows another note, isn't one.
        let mut waiting = Tile::default();
        waiting.note = Some(LIVE_CHECK_FAILED.into());
        waiting.pending = Some((4, Want::Live(StreamQuality::Main)));
        assert!(!waiting.stopped_by_live_check());
        assert!(!waiting.reopens(both));
        let mut recordings = Tile::default();
        recordings.note = Some("Recordings only".into());
        assert!(!recordings.reopens(both));
        assert!(!Tile::default().reopens(both));
    }

    #[test]
    fn a_camera_refused_to_the_account_isnt_tried_on_the_main_stream() {
        let refused = vms_media::Refused::Stream.detail();
        assert!(retries_on_main(
            FailureKind::NotFound,
            "Not Found (404)",
            Vendor::Hikvision
        ));
        assert!(retries_on_main(FailureKind::NotFound, "", Vendor::Dahua));
        assert!(!retries_on_main(
            FailureKind::NotFound,
            refused,
            Vendor::Hikvision
        ));
        assert!(!retries_on_main(
            FailureKind::NotFound,
            refused,
            Vendor::Dahua
        ));
        // EZVIZ answers a path it doesn't have that way once the code worked.
        assert!(retries_on_main(
            FailureKind::NotFound,
            refused,
            Vendor::Ezviz
        ));
        assert!(!retries_on_main(
            FailureKind::Authentication,
            "",
            Vendor::Hikvision
        ));
        assert!(!retries_on_main(
            FailureKind::AccessDenied,
            "",
            Vendor::Hikvision
        ));
    }

    #[test]
    fn a_failing_password_store_stops_the_queue() {
        let store = VmsError::device(DeviceProblem::SecretStoreUnavailable, "locked");
        assert!(store_failed(&Lookup::Failed(store)));
        let missing = VmsError::device(DeviceProblem::PasswordMissing, "no credential");
        assert!(!store_failed(&Lookup::Failed(missing)));
        assert!(!store_failed(&Lookup::RecordingsOnly));
    }

    #[test]
    fn dropping_a_tile_with_a_silent_session_does_not_block() {
        vms_media::init().unwrap();
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let session = LiveSession::start(
            MediaSource::Rtsp {
                uri: format!("rtsp://127.0.0.1:{port}/ch1/main"),
                username: Some("admin".into()),
                password: Some(vms_security::SecretString::new("pass")),
                prefer_tcp: true,
            },
            LiveConfig::default(),
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut tile = Tile::default();
        tile.session = Some(session);
        let started = std::time::Instant::now();
        drop(tile);
        assert!(
            started.elapsed() < std::time::Duration::from_millis(50),
            "drop took {:?}",
            started.elapsed()
        );
        drop(silent);
    }
}
