use std::sync::Arc;

use gpui::{RenderImage, Window};
use vms_domain::{ChannelId, SessionState, StreamQuality, TimeRange};
use vms_media::{Frame, LiveConfig, LiveSession, MediaSource};
use vms_vendors::StreamDescriptor;

/// One grid cell: which channel it shows, its media session and the last uploaded frame.
#[derive(Default)]
pub struct Tile {
    pub channel: Option<(ChannelId, String)>,
    pub session: Option<LiveSession>,
    pub image: Option<Arc<RenderImage>>,
    pub generation: u64,
    pub quality: Option<StreamQuality>,
    pub playback: Option<TimeRange>,
}

pub fn media_source(d: StreamDescriptor) -> MediaSource {
    MediaSource::Rtsp {
        uri: d.uri,
        username: d.username,
        password: d.password,
        prefer_tcp: d.prefer_tcp,
    }
}

fn to_render_image(f: &Frame) -> Option<Arc<RenderImage>> {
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
        cfg.end_on_eos = d.range.is_some();
        self.quality = Some(d.quality);
        self.playback = d.range;
        self.channel = Some(channel);
        self.session = Some(LiveSession::start(media_source(d), cfg));
    }

    pub fn stop(&mut self, window: &mut Window) {
        self.session = None;
        self.generation = 0;
        self.playback = None;
        if let Some(img) = self.image.take() {
            let _ = window.drop_image(img);
        }
    }

    pub fn clear(&mut self, window: &mut Window) {
        self.stop(window);
        self.channel = None;
        self.quality = None;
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
