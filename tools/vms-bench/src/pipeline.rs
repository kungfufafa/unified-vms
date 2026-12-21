use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use serde::Serialize;

use crate::{Config, stats::Frames};

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Auto,
    Vaapi,
    D3d11,
    Vt,
    Software,
}

impl Mode {
    fn backend(self, os: &str) -> Self {
        match (self, os) {
            (Self::Auto, "linux") => Self::Vaapi,
            (Self::Auto, "windows") => Self::D3d11,
            (Self::Auto, "macos") => Self::Vt,
            (Self::Auto, _) => Self::Software,
            (mode, _) => mode,
        }
    }

    fn candidates(self, codec: Codec) -> &'static [&'static str] {
        match (self, codec) {
            (Self::Vaapi, Codec::H264) => &["vah264dec", "vaapih264dec"],
            (Self::Vaapi, Codec::H265) => &["vah265dec", "vaapih265dec"],
            (Self::D3d11, Codec::H264) => &["d3d11h264dec"],
            (Self::D3d11, Codec::H265) => &["d3d11h265dec"],
            (Self::Vt, _) => &["vtdec_hw"],
            _ => &[],
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    H264,
    H265,
}

impl Codec {
    fn name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::H265 => "h265",
        }
    }

    fn encoder(self, fps: u32) -> String {
        match self {
            Self::H264 => {
                format!("x264enc tune=zerolatency speed-preset=ultrafast key-int-max={fps}")
            }
            Self::H265 => format!(
                "x265enc tune=zerolatency speed-preset=ultrafast key-int-max={fps} \
                 option-string=pools=none:frame-threads=1:bframes=0"
            ),
        }
    }

    fn software(self) -> &'static str {
        match self {
            Self::H264 => "avdec_h264",
            Self::H265 => "avdec_h265",
        }
    }
}

struct Running(gst::Pipeline);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

fn check_bus(pipeline: &gst::Pipeline, allow_eos: bool) -> Result<()> {
    let bus = pipeline.bus().context("pipeline has no bus")?;
    for msg in bus.iter() {
        match msg.view() {
            gst::MessageView::Error(error) => bail!(
                "{}: {} ({})",
                msg.src()
                    .map_or_else(|| "pipeline".into(), |src| src.name()),
                error.error(),
                error.debug().as_deref().unwrap_or("no debug details")
            ),
            gst::MessageView::Eos(_) if !allow_eos => bail!("unexpected end of stream"),
            _ => (),
        }
    }
    Ok(())
}

#[derive(Clone)]
pub struct Clip {
    caps: gst::Caps,
    frames: Arc<[gst::Buffer]>,
}

impl Clip {
    pub fn generate(cfg: &Config) -> Result<Self> {
        let Config {
            width,
            height,
            fps,
            codec,
            ..
        } = *cfg;
        let frames = fps * 2;
        let kind = codec.name();
        let encoder = codec.encoder(fps);
        let description = format!(
            "videotestsrc num-buffers={frames} pattern=ball ! \
             video/x-raw,format=I420,width={width},height={height},framerate={fps}/1 ! \
             {encoder} ! {kind}parse config-interval=-1 ! \
             video/x-{kind},stream-format=byte-stream,alignment=au ! appsink name=fixture sync=false"
        );
        let pipeline = gst::parse::launch(&description)
            .context("building the offline fixture (check the encoder/parser plugins)")?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("fixture did not create a pipeline"))?;
        let sink = pipeline
            .by_name("fixture")
            .and_then(|sink| sink.downcast::<gst_app::AppSink>().ok())
            .context("fixture has no appsink")?;
        let pipeline = Running(pipeline);
        pipeline
            .0
            .set_state(gst::State::Playing)
            .context("starting fixture encoder")?;
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut buffers = Vec::new();
        let mut caps = None;
        while !sink.is_eos() && Instant::now() < deadline {
            check_bus(&pipeline.0, true)?;
            if let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(100)) {
                caps = sample.caps_owned();
                buffers.push(
                    sample
                        .buffer_owned()
                        .context("fixture sample has no buffer")?,
                );
            }
        }
        check_bus(&pipeline.0, true)?;
        if !sink.is_eos() || buffers.len() != frames as usize {
            bail!(
                "expected {frames} encoded fixture frames, got {}",
                buffers.len()
            );
        }
        Ok(Self {
            caps: caps.context("fixture sample has no caps")?,
            frames: buffers.into(),
        })
    }

    fn source(&self, fps: u32) -> gst_app::AppSrc {
        let frames = self.frames.clone();
        let mut index = 0u64;
        gst_app::AppSrc::builder()
            .caps(&self.caps)
            .is_live(true)
            .format(gst::Format::Time)
            .callbacks(
                gst_app::AppSrcCallbacks::builder()
                    .need_data(move |source, _| {
                        let mut buffer = frames[(index % frames.len() as u64) as usize].clone();
                        let pts = index * 1_000_000_000 / u64::from(fps);
                        index += 1;
                        let next = index * 1_000_000_000 / u64::from(fps);
                        let buffer_mut = buffer.make_mut();
                        buffer_mut.set_pts(gst::ClockTime::from_nseconds(pts));
                        buffer_mut.set_dts(gst::ClockTime::from_nseconds(pts));
                        buffer_mut.set_duration(gst::ClockTime::from_nseconds(next - pts));
                        buffer_mut.unset_flags(gst::BufferFlags::DISCONT);
                        let _ = source.push_buffer(buffer);
                    })
                    .build(),
            )
            .build()
    }
}

fn element(factory: &str) -> Result<gst::Element> {
    gst::ElementFactory::make(factory)
        .build()
        .with_context(|| format!("cannot create GStreamer element '{factory}'"))
}

fn decoded_caps(cfg: &Config) -> gst::Caps {
    gst::Caps::builder("video/x-raw")
        .field("format", "BGRA")
        .field("width", cfg.width as i32)
        .field("height", cfg.height as i32)
        .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
        .build()
}

fn sink_pad(sink: &gst::Element) -> Result<gst::Pad> {
    sink.static_pad("sink")
        .context("benchmark sink must have a static 'sink' pad")
}

fn configure_sink(sink: &gst::Element) {
    if sink.find_property("sync").is_some() {
        sink.set_property("sync", false);
    }
    if sink.find_property("enable-last-sample").is_some() {
        sink.set_property("enable-last-sample", false);
    }
    if let Some(appsink) = sink.downcast_ref::<gst_app::AppSink>() {
        appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(|sink| {
                    sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
    }
}

pub fn validate_sink(cfg: &Config) -> Result<()> {
    let check = || -> Result<()> {
        let sink = element(&cfg.sink)?;
        if !sink
            .factory()
            .is_some_and(|factory| factory.has_type(gst::ElementFactoryType::SINK))
        {
            bail!("GStreamer element is not a sink");
        }
        if !sink_pad(&sink)?
            .pad_template_caps()
            .can_intersect(&decoded_caps(cfg))
        {
            bail!("benchmark sink must accept the decoded BGRA video");
        }
        configure_sink(&sink);
        let pipeline = Running(gst::Pipeline::new());
        pipeline.0.add(&sink)?;
        let ready = pipeline.0.set_state(gst::State::Ready).is_ok()
            && matches!(
                pipeline.0.state(gst::ClockTime::from_seconds(5)),
                (Ok(_), gst::State::Ready, _)
            );
        check_bus(&pipeline.0, false).context("checking sink READY with benchmark defaults")?;
        if !ready {
            bail!("sink did not reach READY with benchmark defaults");
        }
        Ok(())
    };
    check().with_context(|| format!("invalid --sink factory '{}'", cfg.sink))
}

struct Attempt {
    pipeline: Running,
    seen: Arc<AtomicBool>,
    deadline: Instant,
}

impl Attempt {
    fn start(
        cfg: &Config,
        clip: &Clip,
        decoder: Option<&str>,
        frames: &Arc<Mutex<Frames>>,
    ) -> Result<Self> {
        let pipeline = Running(gst::Pipeline::new());
        let source = clip.source(cfg.fps);
        let pace = element("identity")?;
        pace.set_property("sync", true);
        pipeline.0.add_many([source.upcast_ref(), &pace])?;
        source.link(&pace)?;

        let sink = element(if decoder.is_some() {
            &cfg.sink
        } else {
            "fakesink"
        })?;
        configure_sink(&sink);
        pipeline.0.add(&sink)?;

        if let Some(factory) = decoder {
            let parser = element(&format!("{}parse", cfg.codec.name()))?;
            let decode = element(factory)?;
            let convert = element("videoconvert")?;
            let scale = element("videoscale")?;
            let filter = element("capsfilter")?;
            filter.set_property("caps", decoded_caps(cfg));
            pipeline
                .0
                .add_many([&parser, &decode, &convert, &scale, &filter])?;
            gst::Element::link_many([&pace, &parser, &decode, &convert, &scale, &filter, &sink])?;
        } else {
            pace.link(&sink)?;
        }

        let seen = Arc::new(AtomicBool::new(false));
        let seen_probe = seen.clone();
        let frames = frames.clone();
        let weak = pipeline.0.downgrade();
        let period_ns = 1_000_000_000 / u64::from(cfg.fps);
        sink_pad(&sink)?
            .add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                seen_probe.store(true, Ordering::Relaxed);
                if let Some(buffer) = info.buffer()
                    && let Ok(mut frames) = frames.lock()
                {
                    let pts = buffer.pts().map(|pts| pts.nseconds());
                    let running = weak
                        .upgrade()
                        .and_then(|p| p.current_running_time())
                        .map(|t| t.nseconds());
                    frames.push(Instant::now(), pts, running, period_ns);
                }
                gst::PadProbeReturn::Ok
            })
            .context("could not install sink buffer probe")?;
        if let Err(error) = pipeline.0.set_state(gst::State::Playing) {
            check_bus(&pipeline.0, false)?;
            return Err(error).context("starting the tile pipeline");
        }
        Ok(Self {
            pipeline,
            seen,
            deadline: Instant::now() + Duration::from_secs(5),
        })
    }

    fn ready(&self) -> Result<bool> {
        check_bus(&self.pipeline.0, false)?;
        if self.seen.load(Ordering::Relaxed) {
            Ok(true)
        } else if Instant::now() >= self.deadline {
            bail!("no first frame within five seconds")
        } else {
            Ok(false)
        }
    }
}

#[derive(Clone)]
struct DecoderPlan {
    candidates: Vec<Option<&'static str>>,
    fallback_reasons: Vec<String>,
}

impl DecoderPlan {
    fn new(mode: Mode, os: &str, codec: Codec, has_factory: impl Fn(&str) -> bool) -> Self {
        let backend = mode.backend(os);
        let mut fallback_reasons = Vec::new();
        let mut candidates = backend
            .candidates(codec)
            .iter()
            .filter_map(|&name| has_factory(name).then_some(Some(name)))
            .collect::<Vec<_>>();
        if candidates.is_empty() && backend != Mode::Software {
            fallback_reasons.push(format!(
                "no {backend:?} decoder factory for {}",
                codec.name()
            ));
        }
        candidates.push(Some(codec.software()));
        candidates.reverse();
        Self {
            candidates,
            fallback_reasons,
        }
    }

    fn require_hardware(mut self, codec: Codec) -> Result<Self> {
        self.candidates
            .retain(|&decoder| decoder != Some(codec.software()));
        if self.candidates.is_empty() {
            let reason = self
                .fallback_reasons
                .first()
                .map_or("no hardware backend selected", String::as_str);
            bail!("--no-fallback requires a hardware decoder: {reason}");
        }
        Ok(self)
    }
}

pub struct Tile {
    pub frames: Arc<Mutex<Frames>>,
    pub decoder: Option<&'static str>,
    pub fallback_reasons: Vec<String>,
    attempt: Option<Attempt>,
    candidates: Vec<Option<&'static str>>,
}

impl Tile {
    pub fn start_all(cfg: &Config, clip: &Clip, baseline: bool) -> Result<Vec<Self>> {
        let plan = if baseline {
            DecoderPlan {
                candidates: vec![None],
                fallback_reasons: Vec::new(),
            }
        } else {
            let plan = DecoderPlan::new(cfg.decoder, std::env::consts::OS, cfg.codec, |name| {
                gst::ElementFactory::find(name).is_some()
            });
            if cfg.no_fallback {
                plan.require_hardware(cfg.codec)?
            } else {
                plan
            }
        };
        let mut tiles = Vec::with_capacity(cfg.tiles);
        for i in 0..cfg.tiles {
            let plan = plan.clone();
            let mut tile = Self {
                frames: Arc::new(Mutex::new(Frames::default())),
                decoder: None,
                fallback_reasons: plan.fallback_reasons,
                attempt: None,
                candidates: plan.candidates,
            };
            tile.next(cfg, clip)
                .with_context(|| format!("starting tile {}", i + 1))?;
            tiles.push(tile);
        }
        loop {
            let mut ready = true;
            for (i, tile) in tiles.iter_mut().enumerate() {
                let attempt = tile.attempt.as_ref().context("tile has no pipeline")?;
                match attempt.ready() {
                    Ok(tile_ready) => ready &= tile_ready,
                    Err(error) if !tile.candidates.is_empty() => {
                        if let Some(decoder) = tile.decoder {
                            tile.fallback_reasons.push(format!("{decoder}: {error:#}"));
                        }
                        drop(tile.attempt.take());
                        tile.next(cfg, clip)
                            .with_context(|| format!("restarting tile {}", i + 1))?;
                        ready = false;
                    }
                    Err(error) => {
                        return Err(error).with_context(|| format!("starting tile {}", i + 1));
                    }
                }
            }
            if ready {
                return Ok(tiles);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn next(&mut self, cfg: &Config, clip: &Clip) -> Result<()> {
        while let Some(decoder) = self.candidates.pop() {
            match Attempt::start(cfg, clip, decoder, &self.frames) {
                Ok(attempt) => {
                    self.decoder = decoder;
                    self.attempt = Some(attempt);
                    return Ok(());
                }
                Err(error) if !self.candidates.is_empty() => {
                    self.fallback_reasons
                        .push(format!("{}: {error:#}", decoder.unwrap_or("baseline")));
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("using {}", decoder.unwrap_or("baseline")));
                }
            }
        }
        bail!("no decoder candidates")
    }

    pub fn check_all(tiles: &[Self]) -> Result<()> {
        for (i, tile) in tiles.iter().enumerate() {
            let attempt = tile.attempt.as_ref().context("tile has no pipeline")?;
            check_bus(&attempt.pipeline.0, false).with_context(|| format!("tile {}", i + 1))?;
        }
        Ok(())
    }

    pub fn software_fallback(&self, codec: Codec) -> bool {
        self.decoder == Some(codec.software()) && !self.fallback_reasons.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_checks_sink_factory_and_pad_caps() {
        gst::init().expect("GStreamer");
        let mut cfg = Config::default();
        for sink in ["fakesink", "appsink"] {
            cfg.sink = sink.into();
            validate_sink(&cfg).expect("compatible sink");
        }
        for sink in [
            "no-such-vms-bench-factory",
            "videotestsrc",
            "videoconvert",
            "pulsesink",
        ] {
            cfg.sink = sink.into();
            assert!(validate_sink(&cfg).is_err(), "{sink}");
        }
    }

    #[test]
    fn preflight_rejects_filesink_without_a_location() {
        gst::init().expect("GStreamer");
        let cfg = Config {
            sink: "filesink".into(),
            ..Config::default()
        };
        let error = validate_sink(&cfg).expect_err("filesink needs a location");
        assert!(format!("{error:#}").contains("READY with benchmark defaults"));
    }

    #[test]
    fn auto_selects_platform_specific_hardware() {
        for (os, factory) in [
            ("linux", "vah264dec"),
            ("windows", "d3d11h264dec"),
            ("macos", "vtdec_hw"),
        ] {
            let mut plan = DecoderPlan::new(Mode::Auto, os, Codec::H264, |_| true);
            assert_eq!(plan.candidates.pop(), Some(Some(factory)));
            assert_eq!(plan.candidates[0], Some("avdec_h264"));
            assert!(plan.fallback_reasons.is_empty());
        }
    }

    #[test]
    fn unavailable_hardware_falls_back_but_explicit_software_is_not_a_fallback() {
        let plan = DecoderPlan::new(Mode::Vaapi, "linux", Codec::H265, |_| false);
        assert_eq!(plan.candidates, [Some("avdec_h265")]);
        assert_eq!(plan.fallback_reasons.len(), 1);

        let plan = DecoderPlan::new(Mode::Software, "linux", Codec::H265, |_| true);
        assert_eq!(plan.candidates, [Some("avdec_h265")]);
        assert!(plan.fallback_reasons.is_empty());
    }

    #[test]
    fn alternate_vaapi_factory_remains_a_hardware_attempt() {
        let mut plan = DecoderPlan::new(Mode::Vaapi, "linux", Codec::H265, |_| true);
        assert_eq!(plan.candidates.pop(), Some(Some("vah265dec")));
        assert_eq!(plan.candidates.pop(), Some(Some("vaapih265dec")));
        assert_eq!(plan.candidates.pop(), Some(Some("avdec_h265")));
    }

    #[test]
    fn require_hardware_keeps_alternate_factories_but_never_software() {
        let mut plan = DecoderPlan::new(Mode::Vaapi, "linux", Codec::H265, |_| true)
            .require_hardware(Codec::H265)
            .expect("available hardware factories");
        assert_eq!(plan.candidates.pop(), Some(Some("vah265dec")));
        assert_eq!(plan.candidates.pop(), Some(Some("vaapih265dec")));
        assert!(plan.candidates.is_empty());
        assert!(
            DecoderPlan::new(Mode::Vaapi, "linux", Codec::H265, |_| false)
                .require_hardware(Codec::H265)
                .is_err()
        );
        assert!(
            DecoderPlan::new(Mode::Auto, "unsupported", Codec::H265, |_| true)
                .require_hardware(Codec::H265)
                .is_err()
        );
    }

    #[test]
    fn two_tiles_can_decode_the_same_offline_clip_concurrently() {
        gst::init().expect("GStreamer");
        let cfg = Config {
            decoder: Mode::Software,
            width: 160,
            height: 90,
            tiles: 2,
            ..Config::default()
        };
        let clip = Clip::generate(&cfg).expect("encode H.264 test pattern");
        let tiles = Tile::start_all(&cfg, &clip, false).expect("start and see first frames");
        assert_eq!(tiles.len(), 2);
        assert!(
            tiles.iter().all(
                |tile| tile.decoder == Some("avdec_h264") && !tile.software_fallback(cfg.codec)
            )
        );
    }
}
