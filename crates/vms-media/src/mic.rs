//! This computer's microphone as G.711 sound, for talking to a device.
use std::time::Duration;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use vms_domain::TalkCodec;

/// The default microphone, open and encoding. Dropping it closes the microphone.
pub struct MicCapture {
    pipeline: gst::Pipeline,
    sink: gst_app::AppSink,
}

impl MicCapture {
    /// Opens the default microphone. Fails when there is none, the system doesn't let
    /// this app use it, or the GStreamer G.711 encoder is missing.
    pub fn start(codec: TalkCodec) -> Result<Self, String> {
        let make = |name: &str| {
            gst::ElementFactory::make(name)
                .build()
                .map_err(|_| format!("missing GStreamer element '{name}'"))
        };
        let pipeline = gst::Pipeline::new();
        let src = make("autoaudiosrc")?;
        let convert = make("audioconvert")?;
        let resample = make("audioresample")?;
        let raw = gst::ElementFactory::make("capsfilter")
            .property(
                "caps",
                gst::Caps::builder("audio/x-raw")
                    .field("rate", 8000i32)
                    .field("channels", 1i32)
                    .build(),
            )
            .build()
            .map_err(|_| "missing GStreamer element 'capsfilter'".to_string())?;
        let encoder = make(match codec {
            TalkCodec::G711U => "mulawenc",
            TalkCodec::G711A => "alawenc",
        })?;
        // A second of sound at most waits here; older sound is dropped, never played late.
        let sink = gst_app::AppSink::builder()
            .max_buffers(50)
            .drop(true)
            .sync(false)
            .build();
        let chain = [&src, &convert, &resample, &raw, &encoder, sink.upcast_ref()];
        pipeline.add_many(chain).map_err(|e| e.to_string())?;
        gst::Element::link_many(chain).map_err(|e| e.to_string())?;
        let mic = Self { pipeline, sink };
        if mic.pipeline.set_state(gst::State::Playing).is_err() {
            return Err(mic
                .error()
                .unwrap_or_else(|| "the microphone couldn't be opened".into()));
        }
        Ok(mic)
    }

    /// The next piece of sound, waiting up to `wait` for it. `Ok(None)` when none came in
    /// time; an error when the microphone stopped.
    pub fn pull(&self, wait: Duration) -> Result<Option<Vec<u8>>, String> {
        let wait = gst::ClockTime::from_mseconds(wait.as_millis() as u64);
        match self.sink.try_pull_sample(wait) {
            Some(sample) => {
                let Some(buffer) = sample.buffer() else {
                    return Ok(None);
                };
                let map = buffer.map_readable().map_err(|e| e.to_string())?;
                Ok(Some(map.as_slice().to_vec()))
            }
            None => match self.error() {
                Some(e) => Err(e),
                None if self.sink.is_eos() => Err("the microphone stopped".into()),
                None => Ok(None),
            },
        }
    }

    fn error(&self) -> Option<String> {
        let msg = self
            .pipeline
            .bus()?
            .pop_filtered(&[gst::MessageType::Error])?;
        match msg.view() {
            gst::MessageView::Error(e) => Some(format!("the microphone failed: {}", e.error())),
            _ => None,
        }
    }
}

impl Drop for MicCapture {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}
