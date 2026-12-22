//! Adding devices the way the app does, a connection test first and then the add, against
//! the simulator: the Hikvision ISAPI mock with the RTSP simulator behind it, and an EZVIZ
//! camera found on the RTSP simulator alone. Passwords go to a memory store that lists its
//! entries. No real hardware is involved: this is not hardware evidence.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vms_application::{AppService, DeviceCredential, DeviceProblem, RtspStatus};
use vms_domain::{
    Channel, CredentialRef, Device, DeviceKind, SessionState, Site, StreamQuality, Vendor,
    VmsError, VmsResult,
};
use vms_media::{LiveConfig, LiveSession, MediaSource};
use vms_security::{MemorySecretStore, SecretStore};
use vms_simulator::isapi::{IsapiConfig, IsapiServer};
use vms_simulator::{SimConfig, SimServer};
use vms_storage::Database;

const USER: &str = "admin";
const PASS: &str = "Sim-pass-123";
const ACCOUNT_PASSWORD: &str = "Correct-horse-9";

/// A memory password store that lists the entries it holds.
#[derive(Default)]
struct ListedStore {
    inner: MemorySecretStore,
    keys: Mutex<BTreeSet<String>>,
}

impl ListedStore {
    fn keys(&self) -> Vec<String> {
        self.keys.lock().unwrap().iter().cloned().collect()
    }
}

impl SecretStore for ListedStore {
    fn put(&self, key: &CredentialRef, credential: &DeviceCredential) -> VmsResult<()> {
        self.inner.put(key, credential)?;
        self.keys.lock().unwrap().insert(key.as_str().to_string());
        Ok(())
    }

    fn get(&self, key: &CredentialRef) -> VmsResult<Option<DeviceCredential>> {
        self.inner.get(key)
    }

    fn delete(&self, key: &CredentialRef) -> VmsResult<()> {
        self.inner.delete(key)?;
        self.keys.lock().unwrap().remove(key.as_str());
        Ok(())
    }

    fn clear_app_credentials(&self) -> VmsResult<()> {
        self.inner.clear_app_credentials()?;
        self.keys
            .lock()
            .unwrap()
            .retain(|k| !CredentialRef::from_raw(k.clone()).is_app_credential());
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "listed memory"
    }
}

fn signed_in(store: Arc<ListedStore>) -> AppService {
    let svc = AppService::new(Database::open_in_memory().unwrap(), store);
    svc.bootstrap_admin("admin", "Admin", ACCOUNT_PASSWORD)
        .unwrap();
    svc.login("admin", ACCOUNT_PASSWORD).unwrap();
    svc
}

/// RTSP simulator with Digest sign-in as [`USER`] / [`PASS`].
fn video(cameras: u32) -> SimServer {
    SimServer::start(&SimConfig {
        port: 0,
        cameras,
        width: 320,
        height: 240,
        credentials: Some((USER.into(), PASS.into())),
        ..SimConfig::default()
    })
    .unwrap()
}

/// Hikvision ISAPI mock with Digest sign-in as [`USER`] / [`PASS`].
fn isapi(cameras: u32) -> IsapiServer {
    IsapiServer::start(IsapiConfig {
        port: 0,
        cameras,
        username: USER.into(),
        password: PASS.into(),
    })
    .unwrap()
}

fn credential() -> DeviceCredential {
    DeviceCredential::new(USER, PASS)
}

fn recorder(site: &Site, web: &IsapiServer, rtsp_port: u16) -> Device {
    let mut d = Device::new(site.id.clone(), "Sim NVR", Vendor::Hikvision, "127.0.0.1");
    d.http_port = web.port;
    d.rtsp_port = rtsp_port;
    d
}

fn ids(channels: &[Channel]) -> Vec<String> {
    channels.iter().map(|c| c.id.as_str().to_string()).collect()
}

fn wait_playing(session: &LiveSession) -> SessionState {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let state = session.state();
        if state == SessionState::Playing || Instant::now() > until {
            return state;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn easy_connect_checks_each_recorder_once_and_saves_all_its_channels() {
    vms_media::init().unwrap();
    let video = video(2);
    let store = Arc::new(ListedStore::default());
    let app = signed_in(store.clone());
    let site = Site::new("Test site", "Asia/Jakarta").unwrap();
    app.save_site(&site).unwrap();
    let mut pending = Vec::new();
    for (vendor, count) in [(Vendor::Dahua, 1), (Vendor::Hikvision, 2)] {
        let web = isapi(count);
        let mut device = recorder(&site, &web, video.port);
        device.vendor = vendor;
        let checked = app
            .check_connection(device, Some(credential()), None, Arc::default())
            .unwrap();
        let requests = web.credentialed_requests();
        assert!(requests > 0);
        assert_eq!(checked.probe().channels.len(), count as usize);
        assert!(checked.duplicate(&app).unwrap().is_none());
        let frame = checked
            .preview(&app, count, &AtomicBool::new(false))
            .unwrap();
        assert!(frame.width > 0 && frame.height > 0);
        assert_eq!(frame.data.len(), (frame.width * frame.height * 4) as usize);
        pending.push((web, requests, checked));
    }
    assert!(store.keys().is_empty());
    assert!(app.devices(None).unwrap().is_empty());
    for (web, requests, checked) in pending {
        let (device, channels) = checked.save(&app, None, None, None).unwrap();
        assert!(device.credential_ref.is_none());
        assert_eq!(channels.len(), checked.probe().channels.len());
        assert!(checked.duplicate(&app).unwrap().is_some());
        assert!(checked.save(&app, None, None, None).is_err());
        assert_eq!(web.credentialed_requests(), requests);
    }
    assert_eq!(app.devices(None).unwrap().len(), 2);
    assert_eq!(store.keys().len(), 2);
}

#[test]
fn a_hikvision_recorder_is_tested_then_added_with_working_live_video() {
    vms_media::init().unwrap();
    let rtsp = video(2);
    let web = isapi(2);
    let store = Arc::new(ListedStore::default());
    let svc = signed_in(store.clone());
    let site = Site::new("Lab", "Asia/Jakarta").unwrap();
    let mut nvr = recorder(&site, &web, rtsp.port);

    let probe = svc.test_device(&nvr, Some(&credential()), None).unwrap();
    assert_eq!(probe.rtsp, RtspStatus::Verified, "{probe:?}");
    assert!(probe.warnings.is_empty(), "{:?}", probe.warnings);
    assert_eq!(probe.kind, DeviceKind::Nvr);
    assert_eq!(probe.model.as_deref(), Some("SIM-NVR"));
    let names: Vec<_> = probe.channels.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Sim Camera 01", "Sim Camera 02"]);
    assert!(store.keys().is_empty(), "a test saves no password");
    assert!(svc.devices(None).unwrap().is_empty(), "nor a device");

    let channels = svc
        .add_device(Some(&site), &mut nvr, Some(&credential()), &probe)
        .unwrap();
    assert_eq!(nvr.site_id, site.id);
    assert_eq!(nvr.kind, DeviceKind::Nvr);
    assert_eq!(store.keys(), [CredentialRef::for_device(&nvr.id).as_str()]);
    let names: Vec<_> = channels.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Sim Camera 01", "Sim Camera 02"]);
    for (n, channel) in (1..).zip(&channels) {
        for (quality, track) in [(StreamQuality::Main, 1), (StreamQuality::Sub, 2)] {
            let stream = svc.live_stream(&channel.id, quality).unwrap();
            assert_eq!(
                stream.uri,
                format!(
                    "rtsp://127.0.0.1:{}/Streaming/Channels/{n}0{track}",
                    rtsp.port
                )
            );
            assert_eq!(stream.username.as_deref(), Some(USER));
        }
    }

    // The second camera's sub stream plays with the saved password.
    let stream = svc
        .live_stream(&channels[1].id, StreamQuality::Sub)
        .unwrap();
    let session = LiveSession::start(
        MediaSource::Rtsp {
            uri: stream.uri,
            username: stream.username,
            password: stream.password,
            prefer_tcp: true,
        },
        LiveConfig::default(),
    );
    assert_eq!(
        wait_playing(&session),
        SessionState::Playing,
        "{:?}",
        session.stats().last_error
    );

    // Checking it again with the saved password finds the same cameras.
    let again = svc.probe_device(&nvr.id).unwrap();
    assert_eq!(again.rtsp, RtspStatus::Verified, "{again:?}");
    assert!(again.warnings.is_empty(), "{:?}", again.warnings);
    assert_eq!(ids(&svc.channels(&nvr.id).unwrap()), ids(&channels));
}

#[test]
fn an_ezviz_camera_is_found_on_its_video_port_alone() {
    vms_media::init().unwrap();
    let rtsp = video(1);
    let store = Arc::new(ListedStore::default());
    let svc = signed_in(store.clone());
    let site = Site::new("Rumah", "Asia/Jakarta").unwrap();
    let mut cam = Device::new(site.id.clone(), "Teras", Vendor::Ezviz, "127.0.0.1");
    cam.rtsp_port = rtsp.port;
    // EZVIZ cameras sign in as admin with the verification code on their label.
    let code = DeviceCredential::new(USER, PASS);

    let probe = svc.test_device(&cam, Some(&code), None).unwrap();
    assert_eq!(probe.rtsp, RtspStatus::Verified, "{probe:?}");
    assert!(probe.warnings.is_empty(), "{:?}", probe.warnings);
    assert_eq!(probe.kind, DeviceKind::IpCamera);
    assert_eq!(probe.channels.len(), 1);
    assert_eq!(probe.channels[0].live_path.as_deref(), Some("/ch1/main"));
    assert_eq!(probe.channels[0].sub_path.as_deref(), Some("/ch1/sub"));
    let preview = svc
        .preview_device(&cam, Some(&code), &probe, 1, &AtomicBool::new(false))
        .unwrap();
    assert!(preview.width > 0 && preview.height > 0);
    assert!(store.keys().is_empty());

    let channels = svc
        .add_device(Some(&site), &mut cam, Some(&code), &probe)
        .unwrap();
    assert_eq!(cam.http_port, rtsp.port, "the video port is its web port");
    assert_eq!(channels.len(), 1);
    assert_eq!(channels[0].name, "Teras");
    let stream = svc
        .live_stream(&channels[0].id, StreamQuality::Main)
        .unwrap();
    assert_eq!(
        stream.uri,
        format!("rtsp://127.0.0.1:{}/ch1/main", rtsp.port)
    );
}

#[test]
fn a_wrong_password_is_rejected_after_one_sign_in_attempt() {
    let web = isapi(1);
    let store = Arc::new(ListedStore::default());
    let svc = signed_in(store.clone());
    let site = Site::new("Lab", "Asia/Jakarta").unwrap();
    svc.save_site(&site).unwrap();
    // The video port is never reached: the recorder refuses the sign-in first.
    let nvr = recorder(&site, &web, 554);

    let wrong = DeviceCredential::new(USER, "wrong-pass-1");
    let err = svc.test_device(&nvr, Some(&wrong), None).unwrap_err();
    assert_eq!(
        err.device_problem(),
        DeviceProblem::CredentialsRejected { tries_left: None },
        "{err}"
    );
    assert_eq!(web.credentialed_requests(), 1, "never retried");
    assert!(store.keys().is_empty());
    assert!(svc.devices(None).unwrap().is_empty());
}

#[test]
fn a_saved_password_stays_with_its_address_and_goes_with_the_device() {
    let rtsp = video(1);
    let web = isapi(1);
    let elsewhere = isapi(1);
    let store = Arc::new(ListedStore::default());
    let svc = signed_in(store.clone());
    let site = Site::new("Lab", "Asia/Jakarta").unwrap();
    let mut nvr = recorder(&site, &web, rtsp.port);
    let probe = svc.test_device(&nvr, Some(&credential()), None).unwrap();
    svc.add_device(Some(&site), &mut nvr, Some(&credential()), &probe)
        .unwrap();
    assert_eq!(store.keys().len(), 1);

    // A test of the saved address may use the saved password.
    let again = svc.test_device(&nvr, None, Some(&nvr.id)).unwrap();
    assert_eq!(again.rtsp, RtspStatus::Verified, "{again:?}");

    // Another address needs the password typed again; nothing is sent there.
    let mut moved = nvr.clone();
    moved.http_port = elsewhere.port;
    let err = svc.test_device(&moved, None, Some(&nvr.id)).unwrap_err();
    assert!(matches!(err, VmsError::Validation(_)), "{err:?}");
    assert_eq!(elsewhere.credentialed_requests(), 0);

    svc.delete_device(&nvr.id).unwrap();
    assert!(store.keys().is_empty(), "{:?}", store.keys());
    assert!(svc.devices(None).unwrap().is_empty());
}
