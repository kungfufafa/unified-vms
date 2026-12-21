mod pipeline;
mod stats;

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use pipeline::{Clip, Codec, Mode, Tile};
use serde::Serialize;
use stats::{Limits, Summary};

const HELP: &str = "Offline concurrent GStreamer decode benchmark

Usage: vms-bench [OPTIONS]

  --decoder MODE       auto | vaapi | d3d11 | vt | software [auto]
  --no-fallback        Require hardware decoding on every tile
  --tiles N            Concurrent tiles, 1–256 [16]
  --resolution WxH     Even dimensions, 16x16 to 3840x2160 [640x360]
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
    no_fallback: bool,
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
            no_fallback: false,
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
            if key == "--no-fallback" {
                cfg.no_fallback = true;
                continue;
            }
            if !key.starts_with("--") {
                bail!("unexpected argument: {key} (see --help)");
            }
            let value = args
                .next()
                .with_context(|| format!("missing value for {key}"))?;
            if key == "--json" {
                if value.as_encoded_bytes().starts_with(b"-") {
                    bail!("missing value for --json");
                }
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
        if cfg.no_fallback && cfg.decoder == Mode::Software {
            bail!("--no-fallback cannot be used with --decoder software");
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

fn validate_json_path(path: &Path) -> Result<()> {
    let check = || -> Result<()> {
        let mut destination = path.to_path_buf();
        loop {
            match fs::metadata(&destination) {
                Ok(metadata) => {
                    if metadata.is_dir() {
                        bail!("expected a file path, not a directory");
                    }
                    #[cfg(unix)]
                    if metadata.file_type().is_socket() {
                        bail!("cannot write a JSON report to a Unix socket");
                    }
                    if metadata.is_file() {
                        OpenOptions::new().write(true).open(&destination)?;
                    }
                    return Ok(());
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            match fs::read_link(&destination) {
                Ok(target) => destination = destination.with_file_name(target),
                Err(error) if error.kind() == ErrorKind::NotFound => break,
                Err(error) => return Err(error.into()),
            }
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&destination)?;
        drop(file);
        fs::remove_file(destination)?;
        Ok(())
    };
    check().with_context(|| format!("invalid --json path '{}'", path.display()))
}

fn run() -> Result<bool> {
    let Some(config) = Config::parse(std::env::args_os().skip(1))? else {
        println!("{HELP}");
        return Ok(true);
    };
    gstreamer::init().context("initializing GStreamer")?;
    pipeline::validate_sink(&config)?;
    validate_json_path(&config.json)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_fallback_is_a_hardware_only_switch() {
        let parse = |args: &[&str]| Config::parse(args.iter().map(OsString::from));
        assert!(!parse(&[]).expect("defaults").expect("config").no_fallback);
        let config = parse(&["--no-fallback", "--decoder", "vaapi"])
            .expect("valid hardware gate")
            .expect("config");
        assert!(config.no_fallback);
        assert_eq!(config.decoder, Mode::Vaapi);
        assert!(parse(&["--decoder", "software", "--no-fallback"]).is_err());
    }

    #[test]
    fn json_does_not_consume_a_following_option() {
        for flag in ["--help", "-h", "--tiles"] {
            let result = Config::parse(["--json", flag].into_iter().map(OsString::from));
            assert_eq!(
                result.err().expect("missing JSON path").to_string(),
                "missing value for --json"
            );
        }
        let config = Config::parse(["--json", "./-report.json"].into_iter().map(OsString::from))
            .expect("valid relative path")
            .expect("config");
        assert_eq!(config.json, PathBuf::from("./-report.json"));
    }

    #[test]
    fn json_preflight_checks_destination_without_truncating() {
        let dir = tempfile::tempdir().expect("temporary output directory");
        let report = dir.path().join("report.json");
        validate_json_path(&report).expect("new report path");
        assert!(!report.exists());
        fs::write(&report, b"previous result").expect("write existing report");
        validate_json_path(&report).expect("existing report path");
        assert_eq!(fs::read(&report).expect("read report"), b"previous result");
        assert!(validate_json_path(dir.path()).is_err());
        assert!(validate_json_path(&dir.path().join("missing/report.json")).is_err());
        assert!(validate_json_path(&dir.path().join("report.json/nested.json")).is_err());
        assert!(validate_json_path(&dir.path().join("nonexistent/")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn json_preflight_accepts_dev_null() {
        validate_json_path(Path::new("/dev/null")).expect("writable device");
    }

    #[cfg(unix)]
    #[test]
    fn json_preflight_rejects_unix_sockets() {
        let dir = tempfile::tempdir().expect("temporary output directory");
        let socket = dir.path().join("report.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind Unix socket");
        let error = validate_json_path(&socket).expect_err("socket is not a report destination");
        assert_eq!(
            error.root_cause().to_string(),
            "cannot write a JSON report to a Unix socket"
        );
    }

    #[cfg(unix)]
    #[test]
    fn json_preflight_accepts_fifo_without_waiting_for_a_reader() {
        let dir = tempfile::tempdir().expect("temporary output directory");
        let fifo = dir.path().join("report.fifo");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .expect("run mkfifo")
                .success()
        );
        let (send, receive) = std::sync::mpsc::channel();
        let _check = std::thread::spawn(move || send.send(validate_json_path(&fifo)));
        receive
            .recv_timeout(Duration::from_secs(5))
            .expect("preflight must not wait for a FIFO reader")
            .expect("valid FIFO destination");
    }

    #[cfg(unix)]
    #[test]
    fn json_preflight_follows_symlinks_without_leaving_a_new_report() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("temporary output directory");
        let link = dir.path().join("report-link.json");
        let intermediate = dir.path().join("next-link.json");
        let target = dir.path().join("report.json");
        symlink("next-link.json", &link).expect("relative symlink");
        symlink(&target, &intermediate).expect("absolute symlink");
        validate_json_path(&link).expect("dangling links to a writable target");
        assert!(!target.exists());
        assert_eq!(
            fs::read_link(&link).expect("first symlink"),
            Path::new("next-link.json")
        );
        assert_eq!(
            fs::read_link(&intermediate).expect("second symlink"),
            target
        );
        fs::write(&link, b"previous result").expect("write via symlink");
        validate_json_path(&link).expect("symlinks to an existing report");
        assert_eq!(fs::read(&target).expect("read report"), b"previous result");
    }
}
