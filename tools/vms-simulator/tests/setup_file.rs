//! Moving a setup to another computer the way the app does, against the simulator: a
//! Hikvision recorder (the ISAPI mock with the RTSP simulator behind it) is added on one
//! computer and saved to a setup file with its password and the accounts; a computer without
//! accounts imports the file and reaches the recorder with the password the file brought.
//! Passwords go to memory stores that list their entries. No real hardware is involved: this
//! is not hardware evidence.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use vms_application::{
    AppService, DeviceCredential, ExportOptions, ImportOptions, RtspStatus, SecretString,
    generate_passphrase, looks_like_setup_file,
};
use vms_domain::{CredentialRef, Device, Site, StreamQuality, Vendor, VmsResult};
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

#[test]
fn a_setup_file_brings_a_recorder_and_its_password_to_a_new_computer() {
    let rtsp = SimServer::start(&SimConfig {
        port: 0,
        cameras: 2,
        width: 320,
        height: 240,
        credentials: Some((USER.into(), PASS.into())),
        ..SimConfig::default()
    })
    .unwrap();
    let web = IsapiServer::start(IsapiConfig {
        port: 0,
        cameras: 2,
        username: USER.into(),
        password: PASS.into(),
    })
    .unwrap();
    let credential = DeviceCredential::new(USER, PASS);

    let here = AppService::new(
        Database::open_in_memory().unwrap(),
        Arc::new(ListedStore::default()),
    );
    here.bootstrap_admin("admin", "Admin", ACCOUNT_PASSWORD)
        .unwrap();
    here.login("admin", ACCOUNT_PASSWORD).unwrap();
    let site = Site::new("Lab", "Asia/Jakarta").unwrap();
    let mut nvr = Device::new(site.id.clone(), "Sim NVR", Vendor::Hikvision, "127.0.0.1");
    nvr.http_port = web.port;
    nvr.rtsp_port = rtsp.port;
    let probe = here.test_device(&nvr, Some(&credential), None).unwrap();
    let channels = here
        .add_device(Some(&site), &mut nvr, Some(&credential), &probe)
        .unwrap();

    let passphrase = generate_passphrase().unwrap();
    let everything = ExportOptions {
        include_passwords: true,
        include_users: true,
    };
    let export = here
        .export_setup(everything, ACCOUNT_PASSWORD, &passphrase)
        .unwrap();
    assert!(looks_like_setup_file(&export.bytes));
    assert!(export.missing_passwords.is_empty());
    assert_eq!((export.counts.devices, export.counts.passwords), (1, 1));

    let store = Arc::new(ListedStore::default());
    let there = AppService::new(Database::open_in_memory().unwrap(), store.clone());
    let opened = there.open_setup(&export.bytes, &passphrase).unwrap();
    assert_eq!(opened.summary().counts, export.counts);
    assert!(!opened.preview().overwrites());
    let import = ImportOptions {
        import_users: true,
        admin_proof: Some(("admin".into(), SecretString::new(ACCOUNT_PASSWORD))),
        ..ImportOptions::default()
    };
    let report = there.import_setup(&opened, &import).unwrap();
    assert_eq!(
        report.signed_in.map(|u| u.username).as_deref(),
        Some("admin")
    );
    assert_eq!(report.devices_with_file_password, [nvr.id.clone()]);
    assert_eq!(store.keys(), [CredentialRef::for_device(&nvr.id).as_str()]);

    // The new computer signs in to the recorder with the password from the file.
    let before = web.credentialed_requests();
    let again = there.probe_device(&nvr.id).unwrap();
    assert_eq!(again.rtsp, RtspStatus::Verified, "{again:?}");
    assert!(again.warnings.is_empty(), "{:?}", again.warnings);
    assert!(web.credentialed_requests() > before);
    let names: Vec<_> = there
        .channels(&nvr.id)
        .unwrap()
        .into_iter()
        .map(|c| (c.id, c.name))
        .collect();
    let added: Vec<_> = channels.into_iter().map(|c| (c.id, c.name)).collect();
    assert_eq!(names, added);
    let stream = there.live_stream(&names[1].0, StreamQuality::Sub).unwrap();
    assert_eq!(
        stream.uri,
        format!("rtsp://127.0.0.1:{}/Streaming/Channels/202", rtsp.port)
    );
    assert_eq!(stream.username.as_deref(), Some(USER));
}
