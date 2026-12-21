//! Recording export (PRD §4.8): remux a playback stream into MP4 without re-encoding, hash it
//! and write a metadata sidecar. Output is written to `*.partial` and renamed only on success,
//! so an interrupted export can never be mistaken for a complete one.
//!
//! An export signs in like live view: through the per-device lockout breaker and the
//! per-connection guard of `vms_media`, so a refused password goes out at most once and a device
//! that offers only Basic sign-in gets no password.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gst::prelude::*;
use gstreamer as gst;
use serde::Serialize;
use sha2::{Digest, Sha256};
use vms_domain::{DeviceProblem, FailureKind, VmsError, VmsResult};
use vms_media::{
    Denied, MediaSource, Refused, RtspAttempt, classify_error, configure_rtsp_playback,
};

/// How long the sign-in pre-check of an export may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Serialize)]
pub struct ExportMetadata {
    pub export_id: String,
    pub channel_id: String,
    pub channel_name: String,
    pub device_name: String,
    pub vendor: String,
    pub range_start_utc: String,
    pub range_end_utc: String,
    pub exported_by: Option<String>,
    pub exported_at_utc: String,
    pub application: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOutput {
    pub path: PathBuf,
    pub sidecar: PathBuf,
    pub bytes: u64,
    pub sha256: String,
}

fn media_err(msg: impl Into<String>) -> VmsError {
    VmsError::Media(msg.into())
}

fn io_err(what: &str, e: impl std::fmt::Display) -> VmsError {
    VmsError::Storage(format!("{what}: {e}"))
}

/// The device refused the saved password (now or before), asks for Basic sign-in, or refused
/// this recording for the account.
fn refusal_err(refused: Refused) -> VmsError {
    VmsError::device(refused.problem(), refused.detail())
}

pub fn sha256_file(path: &Path) -> VmsResult<(String, u64)> {
    let mut r = BufReader::new(File::open(path).map_err(|e| io_err("open export", e))?);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut total = 0u64;
    loop {
        let n = r.read(&mut buf).map_err(|e| io_err("read export", e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex::encode(hasher.finalize()), total))
}

/// How long past `max_duration` of wall time an export waits for a slow source.
const STALL_SLACK: Duration = Duration::from_secs(10);

/// Remux `source` into `output` (MP4) for at most `max_duration` of video, then hash it and write
/// `output.json` with the metadata, size and SHA-256.
pub fn export_clip(
    source: &MediaSource,
    output: &Path,
    max_duration: Duration,
    cancel: &AtomicBool,
    meta: &ExportMetadata,
) -> VmsResult<ExportOutput> {
    let Some(source_rtsp) = source.rtsp() else {
        return Err(VmsError::Validation(
            "export requires an RTSP playback source".into(),
        ));
    };
    let rtsp = Rtsp {
        uri: source_rtsp.uri,
        user: source_rtsp.username.map(String::as_str),
        pass: source_rtsp.password.map(|p| p.expose()),
        tcp: source_rtsp.prefer_tcp,
        onvif_range: source_rtsp.onvif_range,
    };
    if let Some(dir) = output.parent() {
        std::fs::create_dir_all(dir).map_err(|e| io_err("create export directory", e))?;
    }
    let stop = || cancel.load(Ordering::SeqCst);
    let mut attempt = match RtspAttempt::begin(source, CONNECT_TIMEOUT, &stop) {
        Ok(attempt) => attempt,
        Err(Denied::Stopped) => return Err(VmsError::Cancelled),
        Err(Denied::Refused(refused)) => return Err(refusal_err(refused)),
        Err(Denied::Unreachable { problem, detail }) => {
            return Err(VmsError::device(problem, detail));
        }
    };
    let partial = output.with_extension("mp4.partial");
    if let Err(e) = remux(&rtsp, &partial, max_duration, cancel, &mut attempt) {
        let _ = std::fs::remove_file(&partial);
        return Err(e);
    }
    std::fs::rename(&partial, output).map_err(|e| io_err("finalize export", e))?;
    let (sha256, bytes) = sha256_file(output)?;
    let sidecar = output.with_extension("json");
    let doc = serde_json::json!({
        "metadata": meta,
        "file": output.file_name().map(|f| f.to_string_lossy().into_owned()),
        "bytes": bytes,
        "sha256": sha256,
    });
    let json = serde_json::to_vec_pretty(&doc).map_err(|e| io_err("encode sidecar", e))?;
    std::fs::write(&sidecar, json).map_err(|e| io_err("write sidecar", e))?;
    Ok(ExportOutput {
        path: output.to_path_buf(),
        sidecar,
        bytes,
        sha256,
    })
}

fn make(name: &str) -> VmsResult<gst::Element> {
    gst::ElementFactory::make(name)
        .build()
        .map_err(|_| media_err(format!("GStreamer element '{name}' is missing")))
}

/// The RTSP source of an export, as rtspsrc takes it.
struct Rtsp<'a> {
    uri: &'a str,
    user: Option<&'a str>,
    pass: Option<&'a str>,
    tcp: bool,
    onvif_range: Option<vms_domain::TimeRange>,
}

fn remux(
    rtsp: &Rtsp<'_>,
    out: &Path,
    max: Duration,
    cancel: &AtomicBool,
    attempt: &mut RtspAttempt,
) -> VmsResult<()> {
    let limit = gst::ClockTime::from_nseconds(u64::try_from(max.as_nanos()).unwrap_or(u64::MAX));
    let pipeline = gst::Pipeline::new();
    let src = make("rtspsrc")?;
    src.set_property("location", rtsp.uri);
    configure_rtsp_playback(
        &src,
        rtsp.user,
        rtsp.pass,
        rtsp.tcp,
        500,
        attempt.guard(),
        rtsp.onvif_range,
    );
    let mux = make("mp4mux")?;
    let sink = make("filesink")?;
    sink.set_property("location", out.to_string_lossy().as_ref());
    pipeline
        .add_many([&src, &mux, &sink])
        .map_err(|e| media_err(e.to_string()))?;
    gst::Element::link_many([&mux, &sink]).map_err(|e| media_err(e.to_string()))?;

    let linked = Arc::new(AtomicBool::new(false));
    let full = Arc::new(AtomicBool::new(false));
    let filled = full.clone();
    let (pl, mux_w, flag) = (pipeline.downgrade(), mux.downgrade(), linked.clone());
    src.connect_pad_added(move |_, pad| {
        if flag.load(Ordering::SeqCst) {
            return;
        }
        let Some(caps) = pad.current_caps() else {
            return;
        };
        let Some(s) = caps.structure(0) else { return };
        if s.get::<&str>("media").ok() != Some("video") {
            return;
        }
        let (depay, parse) = match s.get::<&str>("encoding-name").unwrap_or("") {
            "H264" => ("rtph264depay", "h264parse"),
            "H265" => ("rtph265depay", "h265parse"),
            other => {
                tracing::warn!(codec = other, "export: unsupported video codec");
                return;
            }
        };
        let (Some(pl), Some(mux)) = (pl.upgrade(), mux_w.upgrade()) else {
            return;
        };
        let (Ok(d), Ok(p)) = (make(depay), make(parse)) else {
            return;
        };
        if pl.add_many([&d, &p]).is_err() || d.link(&p).is_err() {
            return;
        }
        let (Some(mux_pad), Some(p_src), Some(d_sink)) = (
            mux.request_pad_simple("video_%u"),
            p.static_pad("src"),
            d.static_pad("sink"),
        ) else {
            return;
        };
        if p_src.link(&mux_pad).is_err() {
            return;
        }
        // The clip ends after `max` of video, however fast or long the source sends it.
        let first = AtomicU64::new(u64::MAX);
        let filled = filled.clone();
        p_src.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            let Some(ts) = info.buffer().and_then(|b| b.dts_or_pts()) else {
                return gst::PadProbeReturn::Ok;
            };
            let ts = ts.nseconds();
            let _ = first.compare_exchange(u64::MAX, ts, Ordering::SeqCst, Ordering::SeqCst);
            if ts.saturating_sub(first.load(Ordering::SeqCst)) >= limit.nseconds() {
                filled.store(true, Ordering::SeqCst);
                return gst::PadProbeReturn::Drop;
            }
            gst::PadProbeReturn::Ok
        });
        let _ = d.sync_state_with_parent();
        let _ = p.sync_state_with_parent();
        if pad.link(&d_sink).is_ok() {
            flag.store(true, Ordering::SeqCst);
        }
    });

    pipeline
        .set_state(gst::State::Playing)
        .map_err(|e| media_err(e.to_string()))?;
    let bus = pipeline
        .bus()
        .ok_or_else(|| media_err("pipeline has no bus"))?;
    let start = Instant::now();
    let mut eos_deadline: Option<Instant> = None;
    let result = loop {
        // A cancelled request ends the export at once, whatever rtspsrc does next.
        if let Some(refusal) = attempt.poll() {
            break Err(refusal_err(refusal));
        }
        if let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(200)) {
            match msg.view() {
                gst::MessageView::Eos(_) => break Ok(()),
                gst::MessageView::Error(e) => {
                    let debug = e.debug().map(|d| d.to_string()).unwrap_or_default();
                    let text = format!("{} ({debug})", e.error());
                    let kind = classify_error(&text);
                    break Err(match attempt.failed(kind) {
                        Some(refused) => refusal_err(refused),
                        None if kind == FailureKind::AccessDenied => VmsError::device(
                            DeviceProblem::AccessDenied,
                            "the device doesn't let this account open the recording",
                        ),
                        None => media_err(text),
                    });
                }
                _ => {}
            }
        }
        match eos_deadline {
            None if full.load(Ordering::SeqCst)
                || start.elapsed() >= max + STALL_SLACK
                || cancel.load(Ordering::SeqCst) =>
            {
                // mp4mux only writes a playable file after EOS.
                pipeline.send_event(gst::event::Eos::new());
                eos_deadline = Some(Instant::now() + Duration::from_secs(10));
            }
            Some(d) if Instant::now() > d => break Err(VmsError::Timeout("finalizing MP4".into())),
            _ => {}
        }
    };
    let _ = pipeline.set_state(gst::State::Null);
    result?;
    if cancel.load(Ordering::SeqCst) {
        return Err(VmsError::Cancelled);
    }
    if !linked.load(Ordering::SeqCst) {
        return Err(media_err("stream has no H.264/H.265 video track"));
    }
    Ok(())
}
