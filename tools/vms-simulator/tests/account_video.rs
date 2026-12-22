//! An existing vendor account from sign-in to a decoded picture: the application, the real
//! connector and relay client, against a synthetic account service and a synthetic relay.
//! No vendor and no real camera is involved: this is not evidence about a real account.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use vms_application::{
    AccountImportOutcome, AccountImportRequest, AccountLogin, AppService, CredentialChange,
    EzvizFamilyConnector, LinkProgress, LinkRequest, media_source,
};
use vms_domain::{
    AccountProblem, AccountProvider, AccountStatus, Action, ChannelId, DeviceId, DeviceProblem,
    Grant, Role, Scope, SessionState, Site, StreamQuality, User, Vendor, VendorAccountId, VmsError,
};
use vms_media::{LiveConfig, LiveSession};
use vms_security::{DeviceCredential, MemorySecretStore, SecretString};
use vms_simulator::account_service::{AccountService, Faults, sample_account};
use vms_simulator::vtm::{VtmConfig, VtmServer};
use vms_storage::Database;

const PASSWORD: &str = "Correct-horse-9";
const VENDOR_USER: &str = "owner@example.com";
const VENDOR_PASSWORD: &str = "Synthetic+pw 1";
/// The verification code on the camera's label.
const LABEL: &str = "ABCDEF";

struct Lab {
    vendor: AccountService,
    relay: VtmServer,
    app: AppService,
    account: VendorAccountId,
    device: DeviceId,
    /// The recorder's second camera.
    camera: ChannelId,
}

/// A signed-in administrator whose linked account's recorder is imported. Its video is
/// encrypted when `code` is given.
fn lab(code: Option<&str>) -> Lab {
    vms_media::init().unwrap();
    let relay = VtmServer::start(VtmConfig {
        code: code.map(Into::into),
        ..VtmConfig::default()
    })
    .unwrap();
    let account = sample_account(VENDOR_USER, VENDOR_PASSWORD, "apiisgp.ezvizlife.com");
    let vendor = AccountService::start(vec![account], relay.port).unwrap();
    let connector = EzvizFamilyConnector::on_loopback(AccountProvider::Ezviz, vendor.port);
    let app = AppService::new(
        Database::open_in_memory().unwrap(),
        Arc::new(MemorySecretStore::default()),
    )
    .with_account_connector(Arc::new(connector));
    app.bootstrap_admin("admin", "Admin", PASSWORD).unwrap();
    app.login("admin", PASSWORD).unwrap();
    let site = Site::new("Shop", "UTC").unwrap();
    app.save_site(&site).unwrap();
    app.set_account_trial(AccountProvider::Ezviz, true).unwrap();

    let linked = app
        .begin_account_link(LinkRequest {
            provider: AccountProvider::Ezviz,
            site: site.id.clone(),
            region: None,
            login: AccountLogin {
                username: SecretString::new(VENDOR_USER),
                password: SecretString::new(VENDOR_PASSWORD),
            },
        })
        .unwrap();
    let LinkProgress::Linked { account } = linked else {
        panic!("{linked:?}");
    };
    app.sync_vendor_account(&account.id).unwrap();
    let cameras = app.account_cameras(&account.id).unwrap();
    let report = app
        .import_account_cameras(&AccountImportRequest {
            account: account.id.clone(),
            site: site.id.clone(),
            cameras: cameras.into_iter().map(|c| c.key).collect(),
            save_without_video_check: true,
        })
        .unwrap();
    assert_eq!(
        report.count(|o| matches!(o, AccountImportOutcome::Saved { .. })),
        5
    );
    let device = app
        .devices(Some(&site.id))
        .unwrap()
        .into_iter()
        .find(|d| d.host == "SIMQ10000001")
        .unwrap();
    assert_eq!(device.vendor, Vendor::EzvizAccount);
    let camera = app
        .channels(&device.id)
        .unwrap()
        .into_iter()
        .find(|c| c.index == 2)
        .unwrap();
    Lab {
        vendor,
        relay,
        app,
        account: account.id,
        device: device.id,
        camera: camera.id,
    }
}

impl Lab {
    fn save_code(&self, code: &str) {
        let devices = self.app.devices(None).unwrap();
        let device = devices.iter().find(|d| d.id == self.device).unwrap();
        let code = DeviceCredential::new("admin", code);
        self.app
            .update_device_preserving_capabilities(device, CredentialChange::Replace(code))
            .unwrap();
    }

    fn status(&self) -> AccountStatus {
        let accounts = self.app.vendor_accounts().unwrap();
        accounts
            .iter()
            .find(|a| a.id == self.account)
            .unwrap()
            .status
    }
}

fn problem(app: &AppService, camera: &ChannelId) -> VmsError {
    app.live_stream(camera, StreamQuality::Main).unwrap_err()
}

fn play(app: &AppService, camera: &ChannelId) -> LiveSession {
    let stream = app.live_stream(camera, StreamQuality::Main).unwrap();
    assert!(stream.uri.starts_with("rtsp://127.0.0.1:"));
    let session = LiveSession::start(media_source(stream), LiveConfig::default());
    assert!(
        until(20, || session.latest_frame().is_some()),
        "{:?} {:?}",
        session.state(),
        session.stats().last_error
    );
    session
}

fn until(secs: u64, done: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    done()
}

#[test]
fn a_linked_camera_plays_for_an_operator_until_the_account_is_unlinked() {
    let lab = lab(Some(LABEL));

    // Encrypted video names the code it needs, and a wrong one apart from missing video.
    assert_eq!(
        problem(&lab.app, &lab.camera).device_problem(),
        DeviceProblem::PasswordMissing
    );
    // Players retry on their own. The vendor isn't asked again until something can differ.
    let asked = (lab.vendor.requests(), lab.relay.requests().len());
    for _ in 0..3 {
        assert_eq!(
            problem(&lab.app, &lab.camera).device_problem(),
            DeviceProblem::PasswordMissing
        );
    }
    assert_eq!(
        (lab.vendor.requests(), lab.relay.requests().len()),
        asked,
        "retries reach nobody"
    );
    lab.save_code("ABCDEG");
    assert_eq!(
        problem(&lab.app, &lab.camera).device_problem(),
        DeviceProblem::CredentialsRejected { tries_left: None }
    );
    lab.save_code(LABEL);
    let session = play(&lab.app, &lab.camera);
    assert_eq!(session.latest_frame().unwrap().width, 640);
    let asked = lab.relay.requests();
    assert!(asked.last().unwrap().contains("chn=2"), "{asked:?}");
    assert!(!lab.vendor.saw(LABEL), "the label's code stays here");
    assert!(asked.iter().all(|url| !url.contains(LABEL)));

    // An operator with live view watches the same relay and sees nothing of the account.
    let operator = User::new("op", "Operator", Role::Operator).unwrap();
    let watch = Grant {
        user_id: operator.id.clone(),
        scope: Scope::Channel(lab.camera.clone()),
        action: Action::ViewLive,
    };
    lab.app.create_user(&operator, PASSWORD, &[watch]).unwrap();
    let theirs = lab.app.isolated_session();
    theirs.login("op", PASSWORD).unwrap();
    let watching = play(&theirs, &lab.camera);
    assert_eq!(lab.relay.requests().len(), asked.len(), "one vendor stream");
    assert!(theirs.vendor_accounts().unwrap_or_default().is_empty());
    assert!(theirs.sync_vendor_account(&lab.account).is_err());
    let other = lab.app.channels(&lab.device).unwrap()[0].id.clone();
    assert!(theirs.live_stream(&other, StreamQuality::Main).is_err());

    // Unlinking ends the video of everybody at once. The camera stays in the catalog.
    lab.app.unlink_vendor_account(&lab.account).unwrap();
    assert_eq!(lab.vendor.open_sessions(), 0);
    for session in [&session, &watching] {
        assert!(until(15, || session.state() != SessionState::Playing));
    }
    assert_eq!(
        problem(&theirs, &lab.camera).device_problem(),
        DeviceProblem::AccessDenied
    );
    assert_eq!(lab.app.channels(&lab.device).unwrap().len(), 4);
}

#[test]
fn an_expired_session_is_renewed_for_video_and_a_refused_one_asks_for_a_sign_in() {
    let lab = lab(None);
    lab.vendor.expire_sessions();
    let session = play(&lab.app, &lab.camera);
    session.stop();
    assert_eq!(lab.status(), AccountStatus::Active);

    vms_vendors::close_relays(|key| key.account == lab.account);
    lab.vendor.set_faults(Faults {
        refuse_refresh: true,
        ..Faults::default()
    });
    lab.vendor.expire_sessions();
    let ended = VmsError::VendorAccount(AccountProblem::SignInRequired);
    assert_eq!(problem(&lab.app, &lab.camera), ended);
    assert_eq!(lab.status(), AccountStatus::NeedsSignIn);

    // Nothing asks the vendor again until somebody signs in.
    let before = lab.vendor.requests();
    assert_eq!(problem(&lab.app, &lab.camera), ended);
    assert_eq!(lab.vendor.requests(), before);
}

#[test]
fn a_camera_the_account_loses_while_its_video_starts_does_not_play() {
    let lab = lab(None);
    let slow_stream_tokens = |on| {
        lab.vendor.set_faults(Faults {
            slow_stream_tokens: on,
            ..Faults::default()
        });
    };
    slow_stream_tokens(true);
    std::thread::scope(|scope| {
        let start = scope.spawn(|| problem(&lab.app, &lab.camera));
        assert!(until(10, || lab.vendor.held_stream_tokens() > 0));
        // The sync finds no relay to end yet.
        lab.vendor.set_devices(VENDOR_USER, Vec::new());
        lab.app.sync_vendor_account(&lab.account).unwrap();
        slow_stream_tokens(false);
        let expected = VmsError::VendorAccount(AccountProblem::SignInRequired);
        assert_eq!(start.join().unwrap(), expected);
    });
}

#[test]
fn turning_the_trial_off_ends_the_video_and_every_request() {
    let lab = lab(None);
    let session = play(&lab.app, &lab.camera);
    lab.app
        .set_account_trial(AccountProvider::Ezviz, false)
        .unwrap();
    assert!(until(15, || session.state() != SessionState::Playing));
    let before = lab.vendor.requests();
    assert!(
        lab.app
            .live_stream(&lab.camera, StreamQuality::Main)
            .is_err()
    );
    assert_eq!(lab.vendor.requests(), before);

    let trial = |on| {
        lab.app
            .set_account_trial(AccountProvider::Ezviz, on)
            .unwrap()
    };
    trial(true);
    play(&lab.app, &lab.camera).stop();

    // Unlinking signs out at the vendor even while the trial is off.
    trial(false);
    assert_eq!(lab.vendor.open_sessions(), 1);
    lab.app.unlink_vendor_account(&lab.account).unwrap();
    assert_eq!(lab.vendor.open_sessions(), 0);
}
