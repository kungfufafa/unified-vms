use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::AppSink;
use gstreamer_video::VideoInfo;

pub struct LabelCamera {
    pipeline: gst::Pipeline,
    sink: AppSink,
}

impl LabelCamera {
    pub const WIDTH: usize = 800;
    pub const HEIGHT: usize = 600;

    pub fn open() -> Option<Self> {
        let factory = if cfg!(target_os = "windows") {
            "mfvideosrc"
        } else if cfg!(target_os = "macos") {
            "avfvideosrc"
        } else {
            "v4l2src"
        };
        Self::start(gst::ElementFactory::make(factory).build().ok()?)
    }

    fn start(source: gst::Element) -> Option<Self> {
        let convert = gst::ElementFactory::make("videoconvert").build().ok()?;
        let scale = gst::ElementFactory::make("videoscale")
            .property("add-borders", true)
            .build()
            .ok()?;
        let sink = AppSink::builder()
            .max_buffers(1)
            .drop(true)
            .sync(false)
            .caps(
                &gst::Caps::builder("video/x-raw")
                    .field("format", "GRAY8")
                    .field("width", Self::WIDTH as i32)
                    .field("height", Self::HEIGHT as i32)
                    .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
                    .build(),
            )
            .build();
        let chain = [&source, &convert, &scale, sink.upcast_ref()];
        let pipeline = gst::Pipeline::new();
        pipeline.add_many(chain).ok()?;
        gst::Element::link_many(chain).ok()?;
        let camera = Self { pipeline, sink };
        camera.pipeline.set_state(gst::State::Playing).ok()?;
        Some(camera)
    }

    pub fn poll(&self) -> Result<Option<Vec<u8>>, &'static str> {
        const FAILED: &str = "Camera unavailable. Check permission or choose a label photo.";
        let Some(sample) = self
            .sink
            .try_pull_sample(gst::ClockTime::from_mseconds(100))
        else {
            return if self.sink.is_eos()
                || self
                    .pipeline
                    .bus()
                    .is_some_and(|b| b.pop_filtered(&[gst::MessageType::Error]).is_some())
            {
                Err(FAILED)
            } else {
                Ok(None)
            };
        };
        let info = VideoInfo::from_caps(sample.caps().ok_or(FAILED)?).map_err(|_| FAILED)?;
        let stride = usize::try_from(info.stride()[0]).map_err(|_| FAILED)?;
        let map = sample
            .buffer()
            .ok_or(FAILED)?
            .map_readable()
            .map_err(|_| FAILED)?;
        if stride < Self::WIDTH || map.len() / stride < Self::HEIGHT {
            return Err(FAILED);
        }
        let mut pixels = Vec::with_capacity(Self::WIDTH * Self::HEIGHT);
        for row in map.as_slice().chunks_exact(stride).take(Self::HEIGHT) {
            pixels.extend_from_slice(&row[..Self::WIDTH]);
        }
        Ok(Some(pixels))
    }
}

impl Drop for LabelCamera {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widescreen_input_preserves_square_qr_pixels() {
        crate::init().unwrap();
        let source = gst::parse::bin_from_description(
            "videotestsrc pattern=white ! capsfilter caps=video/x-raw,width=1280,height=720,pixel-aspect-ratio=1/1",
            true,
        ).unwrap();
        let camera = LabelCamera::start(source.upcast()).unwrap();
        let plane = (0..30).find_map(|_| camera.poll().unwrap()).unwrap();
        let (rows, remainder) = plane.as_chunks::<{ LabelCamera::WIDTH }>();
        assert!(remainder.is_empty());
        let lit_rows = rows
            .iter()
            .filter(|row| row[LabelCamera::WIDTH / 2] > 200)
            .count();
        assert_eq!(lit_rows, LabelCamera::WIDTH * 9 / 16);
    }

    #[test]
    fn label_camera_delivers_one_grayscale_plane_and_releases_the_source() {
        crate::init().unwrap();
        let source = gst::ElementFactory::make("videotestsrc").build().unwrap();
        let camera = LabelCamera::start(source.clone()).unwrap();
        let plane = (0..30).find_map(|_| camera.poll().unwrap()).unwrap();
        assert_eq!(plane.len(), LabelCamera::WIDTH * LabelCamera::HEIGHT);
        assert!(plane.iter().any(|&p| p != plane[0]));
        drop(camera);
        assert_eq!(source.current_state(), gst::State::Null);
    }
}
