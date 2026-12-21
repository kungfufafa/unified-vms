use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Serialize;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

use crate::{Config, pipeline::Tile};

const MIB: f64 = 1024.0 * 1024.0;

#[derive(Clone, Copy, Default, Serialize)]
pub struct Limits {
    pub max_cpu_p95: Option<f64>,
    pub max_rss_mib: Option<f64>,
    pub min_tile_fps: Option<f64>,
    pub max_jitter_ms: Option<f64>,
}

#[derive(Default)]
pub struct Frames {
    window: Option<(Instant, Instant)>,
    last: Option<Instant>,
    frames: u64,
    late: u64,
    intervals_ms: Vec<f64>,
}

impl Frames {
    pub fn push(
        &mut self,
        now: Instant,
        pts_ns: Option<u64>,
        running_ns: Option<u64>,
        period_ns: u64,
    ) {
        if !self
            .window
            .is_some_and(|(start, end)| (start..end).contains(&now))
        {
            return;
        }
        self.frames += 1;
        if let (Some(pts), Some(running)) = (pts_ns, running_ns)
            && running.saturating_sub(pts) > period_ns
        {
            self.late += 1;
        }
        if let Some(last) = self.last.replace(now) {
            self.intervals_ms
                .push(now.duration_since(last).as_secs_f64() * 1000.0);
        }
    }

    fn cadence(&self, duration: Duration, fps: u32) -> Cadence {
        let expected = (duration.as_secs_f64() * f64::from(fps)).round() as u64;
        let period_ms = 1000.0 / f64::from(fps);
        let jitter_ms = self
            .intervals_ms
            .iter()
            .map(|value| (value - period_ms).abs())
            .collect();
        Cadence {
            frames: self.frames,
            expected_frames: expected,
            dropped_frames_estimate: expected.saturating_sub(self.frames),
            late_frames: self.late,
            fps: self.frames as f64 / duration.as_secs_f64(),
            interval_ms: Distribution::new(self.intervals_ms.clone()),
            absolute_jitter_ms: Distribution::new(jitter_ms),
        }
    }
}

#[derive(Serialize)]
struct Distribution {
    mean: f64,
    p95: f64,
    p99: f64,
    max: f64,
}

impl Distribution {
    fn new(mut values: Vec<f64>) -> Option<Self> {
        if values.is_empty() {
            return None;
        }
        values.sort_unstable_by(f64::total_cmp);
        let rank = |fraction: f64| (values.len() as f64 * fraction).ceil() as usize - 1;
        Some(Self {
            mean: values.iter().sum::<f64>() / values.len() as f64,
            p95: values[rank(0.95)],
            p99: values[rank(0.99)],
            max: values[values.len() - 1],
        })
    }
}

#[derive(Serialize)]
struct Cadence {
    frames: u64,
    expected_frames: u64,
    dropped_frames_estimate: u64,
    late_frames: u64,
    fps: f64,
    interval_ms: Option<Distribution>,
    absolute_jitter_ms: Option<Distribution>,
}

#[derive(Serialize)]
pub struct TileSummary {
    tile: usize,
    decoder: Option<&'static str>,
    software_fallback: bool,
    fallback_reasons: Vec<String>,
    cadence: Cadence,
}

#[derive(Serialize)]
pub struct ProcessSummary {
    samples: usize,
    cpu_avg_percent: f64,
    cpu_p95_percent: f64,
    rss_avg_bytes: f64,
    rss_peak_bytes: u64,
}

#[derive(Serialize)]
struct Host {
    os: String,
    arch: &'static str,
    cpu_model: String,
    logical_cores: usize,
    physical_cores: Option<usize>,
    ram_bytes: u64,
    gstreamer_version: String,
}

impl Host {
    fn collect() -> Self {
        let system = System::new_with_specifics(
            sysinfo::RefreshKind::nothing()
                .with_cpu(sysinfo::CpuRefreshKind::nothing())
                .with_memory(sysinfo::MemoryRefreshKind::nothing().with_ram()),
        );
        Self {
            os: System::long_os_version().unwrap_or_else(|| std::env::consts::OS.into()),
            arch: std::env::consts::ARCH,
            cpu_model: system
                .cpus()
                .first()
                .map(|cpu| cpu.brand().to_owned())
                .unwrap_or_default(),
            logical_cores: system.cpus().len(),
            physical_cores: System::physical_core_count(),
            ram_bytes: system.total_memory(),
            gstreamer_version: gstreamer::version_string().to_string(),
        }
    }
}

#[derive(Serialize)]
struct Overhead {
    cpu_percent_points: f64,
    cpu_percent_points_per_tile: f64,
}

#[derive(Serialize)]
pub struct Summary {
    schema_version: u32,
    config: Config,
    host: Host,
    baseline: ProcessSummary,
    decode: ProcessSummary,
    overhead: Overhead,
    tiles: Vec<TileSummary>,
    pub threshold_failures: Vec<String>,
}

impl Summary {
    pub fn new(
        config: Config,
        baseline: ProcessSummary,
        decode: ProcessSummary,
        tiles: Vec<TileSummary>,
    ) -> Self {
        let cpu_percent_points = decode.cpu_avg_percent - baseline.cpu_avg_percent;
        let overhead = Overhead {
            cpu_percent_points,
            cpu_percent_points_per_tile: cpu_percent_points / config.tiles as f64,
        };
        let limits = config.limits;
        let mut threshold_failures = Vec::new();
        if let Some(max) = limits.max_cpu_p95
            && decode.cpu_p95_percent > max
        {
            threshold_failures.push(format!(
                "process p95 CPU {:.2}% exceeds {max}%",
                decode.cpu_p95_percent
            ));
        }
        let peak_mib = decode.rss_peak_bytes as f64 / MIB;
        if let Some(max) = limits.max_rss_mib
            && peak_mib > max
        {
            threshold_failures.push(format!(
                "process peak RSS {peak_mib:.2} MiB exceeds {max} MiB"
            ));
        }
        for tile in &tiles {
            let i = tile.tile;
            let fps = tile.cadence.fps;
            if let Some(min) = limits.min_tile_fps
                && fps < min
            {
                threshold_failures
                    .push(format!("tile {i} delivered {fps:.2} fps, below {min} fps"));
            }
            if let Some(max) = limits.max_jitter_ms {
                match &tile.cadence.absolute_jitter_ms {
                    Some(stats) if stats.max > max => threshold_failures.push(format!(
                        "tile {i} maximum jitter {:.2} ms exceeds {max} ms",
                        stats.max
                    )),
                    None => threshold_failures
                        .push(format!("tile {i} had too few frames to check jitter")),
                    _ => (),
                }
            }
        }
        Self {
            schema_version: 1,
            config,
            host: Host::collect(),
            baseline,
            decode,
            overhead,
            tiles,
            threshold_failures,
        }
    }

    pub fn write(&self) -> Result<()> {
        let file = std::fs::File::create(&self.config.json)
            .with_context(|| format!("creating {}", self.config.json.display()))?;
        serde_json::to_writer_pretty(file, self).context("writing the JSON summary")?;
        println!(
            "{} | {}x{} {:?} @ {} fps | {:?} | {}",
            self.host.gstreamer_version,
            self.config.width,
            self.config.height,
            self.config.codec,
            self.config.fps,
            self.config.decoder,
            self.config.sink
        );
        println!(
            "{:<10} {:>10} {:>10} {:>12} {:>12}",
            "Phase", "CPU avg %", "CPU p95 %", "RSS avg MiB", "RSS peak MiB"
        );
        for (label, process) in [("baseline", &self.baseline), ("decode", &self.decode)] {
            println!(
                "{label:<10} {:>10.2} {:>10.2} {:>12.2} {:>12.2}",
                process.cpu_avg_percent,
                process.cpu_p95_percent,
                process.rss_avg_bytes / MIB,
                process.rss_peak_bytes as f64 / MIB
            );
        }
        println!(
            "Decode overhead vs baseline: {:+.2} CPU percentage points/tile",
            self.overhead.cpu_percent_points_per_tile
        );
        println!();
        println!(
            "{:>4}  {:<16} {:<8} {:>7} {:>7} {:>7} {:>10} {:>10} {:>10}",
            "Tile",
            "Decoder",
            "Fallback",
            "FPS",
            "Drop~",
            "Late",
            "Interval95",
            "Jitter95",
            "Jitter max"
        );
        for tile in &self.tiles {
            let cadence = &tile.cadence;
            let interval = cadence
                .interval_ms
                .as_ref()
                .map_or_else(|| "n/a".into(), |s| format!("{:.2}", s.p95));
            let (jitter, max) = cadence.absolute_jitter_ms.as_ref().map_or_else(
                || ("n/a".into(), "n/a".into()),
                |s| (format!("{:.2}", s.p95), format!("{:.2}", s.max)),
            );
            println!(
                "{:>4}  {:<16} {:<8} {:>7.2} {:>7} {:>7} {:>10} {:>10} {:>10}",
                tile.tile,
                tile.decoder.unwrap_or("-"),
                if tile.software_fallback { "yes" } else { "no" },
                cadence.fps,
                cadence.dropped_frames_estimate,
                cadence.late_frames,
                interval,
                jitter,
                max
            );
        }
        println!("Interval and jitter in ms; Drop~ is an estimated frame deficit.");
        for failure in &self.threshold_failures {
            eprintln!("Threshold failed: {failure}");
        }
        println!("JSON: {}", self.config.json.display());
        Ok(())
    }
}

pub fn measure(
    tiles: Vec<Tile>,
    warmup: Duration,
    duration: Duration,
    cfg: &Config,
) -> Result<(ProcessSummary, Vec<TileSummary>)> {
    let warmup_end = Instant::now() + warmup;
    while Instant::now() < warmup_end {
        Tile::check_all(&tiles)?;
        std::thread::sleep(
            warmup_end
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(250)),
        );
    }
    let pid = sysinfo::get_current_pid().map_err(anyhow::Error::msg)?;
    let mut system = System::new();
    let kind = ProcessRefreshKind::nothing().with_cpu().with_memory();
    let refresh = |system: &mut System| -> Result<(f64, u64)> {
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, kind);
        let process = system
            .process(pid)
            .context("current process unavailable in resource sampler")?;
        Ok((f64::from(process.cpu_usage()), process.memory()))
    };
    let _ = refresh(&mut system)?;
    // On Windows the first eligible refresh computes usage against zeroed counters.
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
    let _ = refresh(&mut system)?;

    let sampling = Duration::from_millis(250).max(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
    let start = Instant::now() + Duration::from_millis(10);
    let end = start + duration;
    for tile in &tiles {
        tile.frames
            .lock()
            .map_err(|_| anyhow::anyhow!("frame statistics lock poisoned"))?
            .window = Some((start, end));
    }
    std::thread::sleep(start.saturating_duration_since(Instant::now()));
    let mut sample_at = (start + sampling).min(end);
    let mut cpu = Vec::new();
    let mut rss = Vec::new();
    loop {
        std::thread::sleep(sample_at.saturating_duration_since(Instant::now()));
        let (usage, memory) = refresh(&mut system)?;
        cpu.push(usage);
        rss.push(memory);
        Tile::check_all(&tiles)?;
        if sample_at == end || Instant::now() >= end {
            break;
        }
        sample_at = (sample_at + sampling).min(end);
    }
    let usage = Distribution::new(cpu).context("no CPU samples")?;
    let process = ProcessSummary {
        samples: rss.len(),
        cpu_avg_percent: usage.mean,
        cpu_p95_percent: usage.p95,
        rss_avg_bytes: rss.iter().map(|&n| n as f64).sum::<f64>() / rss.len() as f64,
        rss_peak_bytes: rss.into_iter().max().context("no memory samples")?,
    };
    let tiles = tiles
        .into_iter()
        .enumerate()
        .map(|(i, tile)| {
            let cadence = tile
                .frames
                .lock()
                .map_err(|_| anyhow::anyhow!("frame statistics lock poisoned"))?
                .cadence(duration, cfg.fps);
            Ok(TileSummary {
                tile: i + 1,
                decoder: tile.decoder,
                software_fallback: tile.software_fallback(cfg.codec),
                fallback_reasons: tile.fallback_reasons.clone(),
                cadence,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((process, tiles))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_and_empty_distributions() {
        assert!(Distribution::new(vec![]).is_none());
        let stats =
            Distribution::new((1..=100).rev().map(f64::from).collect()).expect("distribution");
        assert_eq!(
            (stats.mean, stats.p95, stats.p99, stats.max),
            (50.5, 95.0, 99.0, 100.0)
        );
    }

    #[test]
    fn cadence_excludes_warmup_and_counts_deficit_and_lateness() {
        let start = Instant::now() + Duration::from_millis(50);
        let duration = Duration::from_secs(1);
        let mut frames = Frames {
            window: Some((start, start + duration)),
            ..Frames::default()
        };
        let period = 250_000_000;
        frames.push(start - Duration::from_millis(5), Some(0), Some(0), period);
        frames.push(start, Some(0), Some(0), period);
        frames.push(
            start + Duration::from_millis(250),
            Some(period),
            Some(2 * period),
            period,
        );
        frames.push(
            start + Duration::from_millis(750),
            Some(2 * period),
            Some(3 * period + 1),
            period,
        );
        frames.push(start + duration, Some(4 * period), Some(4 * period), period);
        let cadence = frames.cadence(duration, 4);
        assert_eq!(
            (
                cadence.frames,
                cadence.expected_frames,
                cadence.late_frames,
                cadence.dropped_frames_estimate
            ),
            (3, 4, 1, 1)
        );
        assert_eq!(cadence.fps, 3.0);
        assert_eq!(cadence.interval_ms.expect("intervals").mean, 375.0);
        assert_eq!(cadence.absolute_jitter_ms.expect("jitter").max, 250.0);
    }

    #[test]
    fn summary_schema_and_thresholds() {
        let mut config = Config::default();
        config.limits.max_cpu_p95 = Some(8.0);
        let process = |cpu_avg_percent| ProcessSummary {
            samples: 4,
            cpu_avg_percent,
            cpu_p95_percent: cpu_avg_percent + 1.0,
            rss_avg_bytes: 80.0,
            rss_peak_bytes: 100,
        };
        let summary = Summary::new(
            config,
            process(3.0),
            process(8.0),
            vec![TileSummary {
                tile: 1,
                decoder: Some("avdec_h264"),
                software_fallback: true,
                fallback_reasons: vec!["no hardware".into()],
                cadence: Frames::default().cadence(Duration::from_secs(1), 15),
            }],
        );
        let json = serde_json::to_value(summary).expect("serialize");
        assert_eq!(json["schema_version"], 1);
        let mut keys = json
            .as_object()
            .expect("summary object")
            .keys()
            .collect::<Vec<_>>();
        keys.sort_unstable();
        assert_eq!(
            keys,
            &[
                "baseline",
                "config",
                "decode",
                "host",
                "overhead",
                "schema_version",
                "threshold_failures",
                "tiles"
            ]
        );
        assert_eq!(json["config"]["tiles"], 16);
        assert!(json["config"].get("json").is_none());
        assert!(json["host"]["gstreamer_version"].is_string());
        assert_eq!(json["decode"]["cpu_p95_percent"], 9.0);
        assert_eq!(json["overhead"]["cpu_percent_points_per_tile"], 0.3125);
        assert_eq!(json["tiles"][0]["decoder"], "avdec_h264");
        assert_eq!(json["tiles"][0]["software_fallback"], true);
        assert!(json["tiles"][0]["cadence"]["interval_ms"].is_null());
        assert_eq!(
            json["threshold_failures"][0],
            "process p95 CPU 9.00% exceeds 8%"
        );
    }
}
