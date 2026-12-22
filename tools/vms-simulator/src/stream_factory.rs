//! A media factory whose shared stream survives quick reconnects.
//!
//! GStreamer's factory hands a new client the cached stream even while the last client's
//! teardown still runs, and then answers 503. A real camera answers with video, so this one
//! starts a new stream in that case.

use std::sync::Mutex;

use gstreamer::glib;
use gstreamer::glib::subclass::prelude::*;
use gstreamer_rtsp::RTSPUrl;
use gstreamer_rtsp_server as rtsp;
use gstreamer_rtsp_server::prelude::*;
use gstreamer_rtsp_server::subclass::prelude::*;

#[derive(Default)]
struct Latest {
    media: glib::WeakRef<rtsp::RTSPMedia>,
    /// Counts the streams given up during their teardown. Part of the cache key.
    given_up: u64,
}

#[derive(Default)]
pub struct StreamFactoryImp {
    latest: Mutex<Latest>,
}

#[glib::object_subclass]
impl ObjectSubclass for StreamFactoryImp {
    const NAME: &'static str = "VmsSimStreamFactory";
    type Type = StreamFactory;
    type ParentType = rtsp::RTSPMediaFactory;
}

impl ObjectImpl for StreamFactoryImp {}

impl RTSPMediaFactoryImpl for StreamFactoryImp {
    fn gen_key(&self, url: &RTSPUrl) -> Option<glib::GString> {
        let key = self.parent_gen_key(url)?;
        let mut latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        let leaving = latest.media.upgrade().is_some_and(|media| {
            matches!(
                media.status(),
                rtsp::RTSPMediaStatus::Unpreparing | rtsp::RTSPMediaStatus::Error
            )
        });
        if leaving {
            latest.media = glib::WeakRef::new();
            latest.given_up += 1;
        }
        Some(format!("{key}#{}", latest.given_up).into())
    }

    fn media_constructed(&self, media: &rtsp::RTSPMedia) {
        self.parent_media_constructed(media);
        let latest = self.latest.lock();
        latest
            .unwrap_or_else(|e| e.into_inner())
            .media
            .set(Some(media));
    }
}

glib::wrapper! {
    pub struct StreamFactory(ObjectSubclass<StreamFactoryImp>) @extends rtsp::RTSPMediaFactory;
}

impl Default for StreamFactory {
    fn default() -> Self {
        glib::Object::new()
    }
}
