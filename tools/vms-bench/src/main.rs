mod pipeline;
mod stats;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use pipeline::{Clip, Codec, Mode, Tile};
use serde::Serialize;
use stats::{Limits, Summary};

const HELP: &str = "Offline concurrent GStreamer decode benchmark

Usage: vms-bench [OPTIONS]

  --decoder MODE       auto | vaapi | d3d11 | vt | software [auto]
  --tiles N            Concurrent tiles, 1–256 [16]
  --resolution WxH     Even dimensions, up to 3840x2160 [640x360]
  --codec CODEC        h264 | h265 [h264]
  --fps N              Target frames per second, 1–60 [15]
  --warmup SECONDS     Warmup per phase, 0–300 [3]
  --duration SECONDS   Measurement per phase, 1–3600 [10]
  --sink FACTORY       Video sink element with a static sink pad [fakesink]
  --json PATH          Write structured report to PATH [decode-bench.json]
  --max-cpu-p95 PCT    Fail if decode process p95 CPU exceeds PCT
  --max-rss-mib MIB    Fail if decode process peak RSS exceeds MIB
  --min-tile-fps FPS   Fail if any tile delivers less than FPS
  --max-jitter-ms MS   Fail if any tile's maximum absolute jitter exceeds MS
  -h, --help           Print this help";

#[derive(Serialize)]
struct Config {
    decoder: Mode,
    tiles: usize,
    width: u32,
    height: u32,
    codec: Codec,
    fps: u32,
    warmup_seconds: u64,
    duration_seconds: u64,
    sink: String,
    limits: Limits,
    #[serde(skip)]
    json: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            decoder: Mode::Auto,
            tiles: 16,
            width: 640,
            height: 360,
            codec: Codec::H264,
            fps: 15,
            warmup_seconds: 3,
            duration_seconds: 10,
            sink: "fakesink".into(),
            limits: Limits::default(),
            json: "decode-bench.json".into(),
        }
    }
}

fn number<T: std::str::FromStr>(key: &str, value: &str) -> Result<T> {
    value
        .parse()
        .map_err(|_| anyhow!("invalid {key} value: {value}"))
}

fn limit(key: &str, value: &str) -> Result<Option<f64>> {
    let n: f64 = number(key, value)?;
    if !n.is_finite() || n < 0.0 {
        bail!("{key} must be a finite, non-negative number");
    }
    Ok(Some(n))
}

impl Config {
    fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Option<Self>> {
        let mut cfg = Self::default();
        while let Some(key) = args.next() {
            let key = key.to_str().context("option names must be UTF-8")?;
            if matches!(key, "-h" | "--help") {
                return Ok(None);
            }
            if !key.starts_with("--") {
                bail!("unexpected argument: {key} (see --help)");
            }
            let value = args
                .next()
                .with_context(|| format!("missing value for {key}"))?;
            if key == "--json" {
                cfg.json = value.into();
                continue;
            }
            let value = value
                .to_str()
                .context("option values other than --json must be UTF-8")?;
            match key {
                "--decoder" => {
                    cfg.decoder = match value {
                        "auto" => Mode::Auto,
                        "vaapi" => Mode::Vaapi,
                        "d3d11" => Mode::D3d11,
                        "vt" => Mode::Vt,
                        "software" => Mode::Software,
                        _ => bail!("unknown decoder: {value}"),
                    };
                }
                "--codec" => {
                    cfg.codec = match value {
                        "h264" => Codec::H264,
                        "h265" => Codec::H265,
                        _ => bail!("unknown codec: {value}"),
                    };
                }
                "--resolution" => {
                    let (width, height) =
                        value.split_once('x').context("resolution must be WxH")?;
                    cfg.width = number(key, width)?;
                    cfg.height = number(key, height)?;
                }
                "--tiles" => cfg.tiles = number(key, value)?,
                "--fps" => cfg.fps = number(key, value)?,
                "--warmup" => cfg.warmup_seconds = number(key, value)?,
                "--duration" => cfg.duration_seconds = number(key, value)?,
                "--sink" => cfg.sink = value.into(),
                "--max-cpu-p95" => cfg.limits.max_cpu_p95 = limit(key, value)?,
                "--max-rss-mib" => cfg.limits.max_rss_mib = limit(key, value)?,
                "--min-tile-fps" => cfg.limits.min_tile_fps = limit(key, value)?,
                "--max-jitter-ms" => cfg.limits.max_jitter_ms = limit(key, value)?,
                _ => bail!("unknown option: {key} (see --help)"),
            }
        }
        if !(1..=256).contains(&cfg.tiles) || !(1..=60).contains(&cfg.fps) {
            bail!("expected 1–256 tiles and 1–60 fps");
        }
        if !(16..=3840).contains(&cfg.width)
            || !(16..=2160).contains(&cfg.height)
            || !cfg.width.is_multiple_of(2)
            || !cfg.height.is_multiple_of(2)
        {
            bail!("resolution must have even dimensions between 16x16 and 3840x2160");
        }
        if cfg.warmup_seconds > 300 || !(1..=3600).contains(&cfg.duration_seconds) {
            bail!("expected 0–300 seconds of warmup and 1–3600 seconds of measurement");
        }
        Ok(Some(cfg))
    }
}

fn run() -> Result<bool> {
    let Some(config) = Config::parse(std::env::args_os().skip(1))? else {
        println!("{HELP}");
        return Ok(true);
    };
    gstreamer::init().context("initializing GStreamer")?;
    let clip = Clip::generate(&config)?;
    let warmup = Duration::from_secs(config.warmup_seconds);
    let duration = Duration::from_secs(config.duration_seconds);
    let (baseline, _) = stats::measure(
        Tile::start_all(&config, &clip, true)?,
        warmup,
        duration,
        &config,
    )?;
    let (decode, tiles) = stats::measure(
        Tile::start_all(&config, &clip, false)?,
        warmup,
        duration,
        &config,
    )?;
    let summary = Summary::new(config, baseline, decode, tiles);
    summary.write()?;
    Ok(summary.threshold_failures.is_empty())
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(2),
        Err(error) => {
            eprintln!("vms-bench: {error:#}");
            ExitCode::FAILURE
        }
    }
}
