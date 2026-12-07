//! Synthetic end-to-end recorder flow: connection test and add against the mock ISAPI
//! (Digest) → search → replay URI on the RTSP simulator (Digest) → MP4 export with hash +
//! audit. No real Hikvision hardware is involved.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use chrono::{Duration, Utc};
use vms_application::AppService;
use vms_domain::{Device, Site, TimeRange, Vendor};
use vms_security::{DeviceCredential, MemorySecretStore};
use vms_simulator::isapi::{IsapiConfig, IsapiServer};
use vms_simulator::{SimConfig, SimServer};
use vms_storage::{Database, ExportState};

const USER: &str = "viewer";
const PASS: &str = "Sim-pass-123";

#[test]
fn hikvision_mock_search_and_export() {
    vms_media::init().unwrap();
    let rtsp = SimServer::start(&SimConfig {
        port: 0,
        cameras: 2,
        width: 320,
        height: 240,
        credentials: Some((USER.into(), PASS.into())),
        replay_secs: Some(3),
        ..SimConfig::default()
    })
    .unwrap();
    let isapi = IsapiServer::start(IsapiConfig {
        port: 0,
        cameras: 2,
        username: USER.into(),
        password: PASS.into(),
    })
    .unwrap();

    let svc = AppService::new(
        Database::open_in_memory().unwrap(),
        Arc::new(MemorySecretStore::default()),
    );
    svc.bootstrap_admin("admin", "Admin", "Correct-horse-9")
        .unwrap();
    svc.login("admin", "Correct-horse-9").unwrap();
    let site = Site::new("Lab", "Asia/Jakarta").unwrap();
    let mut dev = Device::new(site.id.clone(), "Sim NVR", Vendor::Hikvision, "127.0.0.1");
    dev.http_port = isapi.port;
    dev.rtsp_port = rtsp.port;
    let credential = DeviceCredential::new(USER, PASS);
    let probe = svc.test_device(&dev, Some(&credential), None).unwrap();
    assert_eq!(probe.channels.len(), 2, "{probe:?}");
    let ch = svc
        .add_device(Some(&site), &mut dev, Some(&credential), &probe)
        .unwrap()
        .remove(0);

    let now = Utc::now();
    let range = TimeRange::new(now - Duration::minutes(10), now).unwrap();
    let spans = svc.search_recordings(&ch.id, range).unwrap();
    assert_eq!(spans.len(), 2, "{spans:?}");
    assert!(spans[0].range.end < spans[1].range.start, "expected a gap");

    let clip = TimeRange::new(now - Duration::seconds(20), now - Duration::seconds(17)).unwrap();
    let pb = svc.playback_stream(&ch.id, clip).unwrap();
    assert!(
        pb.uri.contains("/Streaming/tracks/101?starttime="),
        "{}",
        pb.uri
    );
    assert!(!pb.uri.contains(PASS));

    // The replay ends after the clip's 3 seconds, like a recorder's at its end time: the
    // export finishes then, well before its time limit (the clip plus 10 seconds).
    let dir = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let job = svc
        .export_recording(&ch.id, clip, dir.path(), &AtomicBool::new(false))
        .unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(job.state, ExportState::Completed, "{:?}", job.error);
    assert_eq!(job.sha256.as_deref().map(str::len), Some(64));
    assert!(job.bytes.unwrap_or(0) > 1000);
}
