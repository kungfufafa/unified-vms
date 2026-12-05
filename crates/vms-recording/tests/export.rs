#![allow(clippy::unwrap_used)]
//! End-to-end: RTSP H.264 from the simulator is remuxed (not re-encoded) into a hashed MP4.

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use vms_media::MediaSource;
use vms_recording::{ExportMetadata, export_clip, sha256_file};
use vms_simulator::{SimConfig, SimServer};

fn meta() -> ExportMetadata {
    ExportMetadata {
        export_id: "test".into(),
        channel_id: "ch".into(),
        channel_name: "Sim Camera 1".into(),
        device_name: "sim".into(),
        vendor: "generic_rtsp".into(),
        range_start_utc: "2026-01-01T00:00:00Z".into(),
        range_end_utc: "2026-01-01T00:00:03Z".into(),
        exported_by: Some("admin".into()),
        exported_at_utc: "2026-01-01T00:00:10Z".into(),
        application: "unified-vms test".into(),
    }
}

#[test]
fn exports_hashed_mp4_with_sidecar() {
    vms_media::init().unwrap();
    let cfg = SimConfig {
        port: 0,
        cameras: 1,
        width: 320,
        height: 240,
        ..SimConfig::default()
    };
    let server = SimServer::start(&cfg).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("clip.mp4");
    let src = MediaSource::Rtsp {
        uri: format!("rtsp://127.0.0.1:{}/ch1/main", server.port),
        username: None,
        password: None,
        prefer_tcp: true,
    };
    let res = export_clip(
        &src,
        &out,
        Duration::from_secs(3),
        &AtomicBool::new(false),
        &meta(),
    )
    .unwrap();
    assert!(res.bytes > 1000, "tiny export: {} bytes", res.bytes);
    assert!(!out.with_extension("mp4.partial").exists());
    let head = std::fs::read(&out).unwrap();
    assert_eq!(&head[4..8], b"ftyp", "not an MP4");
    assert_eq!(sha256_file(&out).unwrap().0, res.sha256);
    let sidecar: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&res.sidecar).unwrap()).unwrap();
    assert_eq!(sidecar["sha256"], res.sha256.as_str());
    assert_eq!(sidecar["metadata"]["exported_by"], "admin");
}

#[test]
fn unreachable_source_leaves_no_files() {
    vms_media::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("clip.mp4");
    let src = MediaSource::Rtsp {
        uri: "rtsp://127.0.0.1:9/none".into(),
        username: None,
        password: None,
        prefer_tcp: true,
    };
    assert!(
        export_clip(
            &src,
            &out,
            Duration::from_secs(3),
            &AtomicBool::new(false),
            &meta()
        )
        .is_err()
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}
