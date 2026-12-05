//! Synthetic end-to-end recorder flow: Hikvision adapter → mock ISAPI (Digest) →
//! search → replay URI on the RTSP simulator (Digest) → MP4 export with hash + audit.
//! No real Hikvision hardware is involved.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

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
    svc.save_site(&site).unwrap();
    let mut dev = Device::new(site.id.clone(), "Sim NVR", Vendor::Hikvision, "127.0.0.1");
    dev.http_port = isapi.port;
    dev.rtsp_port = rtsp.port;
    svc.save_device(&mut dev, Some(&DeviceCredential::new(USER, PASS)))
        .unwrap();

    let probe = svc.probe_device(&dev.id).unwrap();
    assert_eq!(probe.channels.len(), 2, "{probe:?}");
    let ch = svc.channels(&dev.id).unwrap().remove(0);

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

    let dir = tempfile::tempdir().unwrap();
    let job = svc
        .export_recording(&ch.id, clip, dir.path(), &AtomicBool::new(false))
        .unwrap();
    assert_eq!(job.state, ExportState::Completed, "{:?}", job.error);
    assert_eq!(job.sha256.as_deref().map(str::len), Some(64));
    assert!(job.bytes.unwrap_or(0) > 1000);
}

#[test]
fn isapi_mock_rejects_wrong_password() {
    let isapi = IsapiServer::start(IsapiConfig {
        port: 0,
        cameras: 1,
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
    svc.save_site(&site).unwrap();
    let mut dev = Device::new(site.id.clone(), "Sim NVR", Vendor::Hikvision, "127.0.0.1");
    dev.http_port = isapi.port;
    svc.save_device(&mut dev, Some(&DeviceCredential::new(USER, "wrong-pass-1")))
        .unwrap();
    assert!(svc.probe_device(&dev.id).is_err());
}
