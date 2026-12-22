//! Account lifecycle against the simulated vendors, by the account scenarios A1-A10 of the
//! Easy Connect test plan (A9 is client-side: camera, gallery and typed serial numbers).
use std::sync::Arc;

use vms_security::{MemorySecretStore, SecretStore};
use vms_storage::Database;

use super::sim::{self, CODE, Sim};
use super::*;
use crate::test_support::{PW, TestStore, service_with};

struct Fixture {
    svc: AppService,
    store: Arc<TestStore>,
    hik: Arc<Sim>,
    dmss: Arc<Sim>,
    ezviz: Arc<Sim>,
    imou: Arc<Sim>,
    site: Site,
}

fn bind(svc: AppService) -> (AppService, [Arc<Sim>; 4]) {
    let sims = [
        Arc::new(sim::hik_connect()),
        Arc::new(sim::dmss()),
        Arc::new(sim::ezviz()),
        Arc::new(sim::imou()),
    ];
    let svc = sims
        .iter()
        .fold(svc, |svc, s| svc.with_account_connector(s.clone()));
    (svc, sims)
}

fn fixture_with(svc: AppService, store: Arc<TestStore>) -> Fixture {
    let (svc, [hik, dmss, ezviz, imou]) = bind(svc);
    let site = Site::new("Kantor Pusat", "Asia/Jakarta").unwrap();
    svc.save_site(&site).unwrap();
    Fixture {
        svc,
        store,
        hik,
        dmss,
        ezviz,
        imou,
        site,
    }
}

fn fixture() -> Fixture {
    let store = Arc::new(TestStore::default());
    fixture_with(service_with(store.clone()), store)
}

fn login(username: &str, password: &str) -> AccountLogin {
    AccountLogin {
        username: SecretString::new(username),
        password: SecretString::new(password),
    }
}

fn request(
    provider: AccountProvider,
    site: &Site,
    region: Option<&str>,
    who: (&str, &str),
) -> LinkRequest {
    LinkRequest {
        provider,
        site: site.id.clone(),
        region: region.map(|r| AccountRegion::new(r).unwrap()),
        login: login(who.0, who.1),
    }
}

const HIK_OWNER: (&str, &str) = ("andi.wijaya@example.com", "hik-Owner-pw1");
const HIK_FRIEND: (&str, &str) = ("budi@example.net", "hik-Friend-pw2");
const DMSS: (&str, &str) = ("dmss-user", "dmss-pw-3");
const EZVIZ: (&str, &str) = ("+62 812-3456-7890", "ezviz-pw-4");
const IMOU: (&str, &str) = ("sari@example.org", "imou-pw-5");

/// Links an account, entering the code when the vendor asks for one.
fn link(svc: &AppService, request: LinkRequest) -> AccountSummary {
    match svc.begin_account_link(request).unwrap() {
        LinkProgress::Linked { account } => account,
        LinkProgress::NeedsCode { link, .. } => {
            match svc
                .resume_account_link(&link, SecretString::new(CODE))
                .unwrap()
            {
                LinkProgress::Linked { account } => account,
                other => panic!("expected a linked account, got {other:?}"),
            }
        }
    }
}

fn pending(progress: VmsResult<LinkProgress>) -> AccountLinkId {
    match progress.unwrap() {
        LinkProgress::NeedsCode { link, .. } => link,
        other => panic!("expected a code request, got {other:?}"),
    }
}

fn problem(result: VmsResult<impl std::fmt::Debug>) -> AccountProblem {
    match result {
        Err(VmsError::VendorAccount(problem)) => problem,
        other => panic!("expected a vendor account problem, got {other:?}"),
    }
}

fn key(device_key: &str, channel: u32) -> AccountCameraKey {
    AccountCameraKey {
        device_key: device_key.into(),
        channel,
    }
}

fn import(
    svc: &AppService,
    account: &VendorAccountId,
    site: &Site,
    cameras: &[AccountCameraKey],
) -> AccountImportReport {
    svc.import_account_cameras(&AccountImportRequest {
        account: account.clone(),
        site: site.id.clone(),
        cameras: cameras.to_vec(),
        save_without_video_check: true,
    })
    .unwrap()
}

fn account_refs(store: &TestStore) -> Vec<String> {
    store
        .refs()
        .into_iter()
        .filter(|r| r.starts_with(CredentialRef::VENDOR_ACCOUNT_PREFIX))
        .collect()
}

fn second_admin(svc: &AppService, name: &str) -> AppService {
    let user = User::new(name, name, Role::Administrator).unwrap();
    svc.create_user(&user, PW, &[]).unwrap();
    let other = svc.isolated_session();
    other.login(name, PW).unwrap();
    other
}

fn operator(svc: &AppService, site: &Site) -> (User, AppService) {
    let user = User::new("op1", "Operator Satu", Role::Operator).unwrap();
    let grants = [Grant {
        user_id: user.id.clone(),
        scope: Scope::Site(site.id.clone()),
        action: Action::ViewLive,
    }];
    svc.create_user(&user, PW, &grants).unwrap();
    let session = svc.isolated_session();
    session.login("op1", PW).unwrap();
    (user, session)
}

#[test]
fn production_offers_no_account_login_and_points_to_a_working_alternative() {
    let store = Arc::new(TestStore::default());
    let svc = service_with(store.clone()).with_vendor_accounts();
    let site = Site::new("Kantor Pusat", "Asia/Jakarta").unwrap();
    svc.save_site(&site).unwrap();

    let caps = svc.account_capabilities().unwrap();
    assert_eq!(caps.len(), 4);
    for cap in &caps {
        let reason = match cap.provider {
            AccountProvider::Ezviz | AccountProvider::HikConnect => UnavailableReason::TrialOff,
            AccountProvider::Dmss | AccountProvider::ImouLife => {
                UnavailableReason::NoVerifiedMethod
            }
        };
        assert_eq!(
            cap.availability,
            AccountAvailability::Unavailable {
                reason,
                alternative: cap.provider.alternative(),
            }
        );
        assert_eq!(cap.evidence, ConnectorEvidence::NONE);
        assert_eq!(cap.regions, None);
    }
    let alternatives: Vec<_> = caps
        .iter()
        .map(|c| (c.provider, c.provider.alternative()))
        .collect();
    assert_eq!(
        alternatives,
        [
            (
                AccountProvider::HikConnect,
                AccountAlternative::SearchNetwork
            ),
            (AccountProvider::Dmss, AccountAlternative::SerialNumber),
            (AccountProvider::Ezviz, AccountAlternative::SearchNetwork),
            (AccountProvider::ImouLife, AccountAlternative::SerialNumber),
        ]
    );
    for provider in AccountProvider::ALL {
        let begun = svc.begin_account_link(request(provider, &site, Some("ID"), HIK_OWNER));
        assert_eq!(problem(begun), AccountProblem::NotAvailable);
    }
    for provider in [AccountProvider::Dmss, AccountProvider::ImouLife] {
        assert_eq!(
            problem(svc.set_account_trial(provider, true)),
            AccountProblem::NotAvailable
        );
    }
    assert!(store.refs().is_empty());
    assert!(svc.vendor_accounts().unwrap().is_empty());
}

#[test]
fn this_installation_keeps_one_vendor_id() {
    let svc = service_with(Arc::new(TestStore::default()));
    let id = |svc: &AppService| svc.installation_id().unwrap().expose().to_string();
    let made = id(&svc);
    assert_eq!(made.len(), 32);
    assert_eq!(id(&svc.isolated_session()), made);
    let other = service_with(Arc::new(TestStore::default()));
    assert_ne!(id(&other), made);
}

#[test]
fn an_administrator_can_try_an_unproven_connector_and_stop_again() {
    let store = Arc::new(TestStore::default());
    let ezviz = Arc::new(sim::ezviz().with_evidence(ConnectorEvidence::NONE));
    let svc = service_with(store).with_account_connector(ezviz.clone());
    let site = Site::new("Kantor Pusat", "Asia/Jakarta").unwrap();
    svc.save_site(&site).unwrap();
    let (_, op) = operator(&svc, &site);
    assert!(matches!(
        op.set_account_trial(AccountProvider::Ezviz, true),
        Err(VmsError::PermissionDenied { .. })
    ));
    let offered = || {
        let caps = svc.account_capabilities().unwrap();
        caps.into_iter()
            .find(|c| c.provider == AccountProvider::Ezviz)
            .unwrap()
    };
    let asked = || request(AccountProvider::Ezviz, &site, None, EZVIZ);
    assert!(!offered().availability.offers_sign_in());

    svc.set_account_trial(AccountProvider::Ezviz, true).unwrap();
    assert_eq!(offered().availability, AccountAvailability::Trial);
    assert_eq!(offered().regions, Some(RegionRule::Detected));
    let account = link(&svc, asked());
    assert_eq!(svc.sync_vendor_account(&account.id).unwrap().listed, 2);

    svc.set_account_trial(AccountProvider::Ezviz, false)
        .unwrap();
    let calls = ezviz.calls();
    assert_eq!(
        problem(svc.sync_vendor_account(&account.id)),
        AccountProblem::NotAvailable
    );
    assert_eq!(
        problem(svc.begin_account_link(asked())),
        AccountProblem::NotAvailable
    );
    assert_eq!(ezviz.calls(), calls);
    assert_eq!(
        svc.vendor_accounts().unwrap().len(),
        1,
        "the account is kept"
    );
    // Turning the vendor off wins over a trial.
    svc.set_account_trial(AccountProvider::Ezviz, true).unwrap();
    svc.set_account_provider_enabled(AccountProvider::Ezviz, false)
        .unwrap();
    assert!(matches!(
        offered().availability,
        AccountAvailability::Unavailable {
            reason: UnavailableReason::TurnedOff,
            ..
        }
    ));
}

#[test]
fn sessions_that_expire_together_are_renewed_once() {
    let f = fixture();
    let account = link(
        &f.svc,
        request(AccountProvider::ImouLife, &f.site, None, IMOU),
    );
    let row = f.svc.db.lock().vendor_account(&account.id).unwrap();
    let used = f.svc.account_session(None, &row).unwrap();
    let calls = f.imou.calls();
    let renewed: Vec<_> = std::thread::scope(|scope| {
        let callers: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| f.svc.renew_session(&row, f.imou.as_ref(), &used).unwrap()))
            .collect();
        callers.into_iter().map(|c| c.join().unwrap()).collect()
    });
    assert_eq!(f.imou.calls(), calls + 1);
    assert!(renewed.iter().all(|s| *s == renewed[0] && *s != used));
}

#[test]
fn an_unproven_connector_stays_off_and_is_never_called() {
    let store = Arc::new(TestStore::default());
    let login_only = ConnectorEvidence {
        login: Evidence::Proven,
        ..ConnectorEvidence::NONE
    };
    let ezviz = Arc::new(sim::ezviz().with_evidence(login_only));
    let svc = service_with(store.clone()).with_account_connector(ezviz.clone());
    let site = Site::new("Kantor Pusat", "Asia/Jakarta").unwrap();
    svc.save_site(&site).unwrap();

    let cap = svc
        .account_capabilities()
        .unwrap()
        .into_iter()
        .find(|c| c.provider == AccountProvider::Ezviz)
        .unwrap();
    assert_eq!(
        cap.availability,
        AccountAvailability::Unavailable {
            reason: UnavailableReason::TrialOff,
            alternative: AccountAlternative::SearchNetwork,
        }
    );
    assert_eq!(cap.regions, None);
    let begun = svc.begin_account_link(request(AccountProvider::Ezviz, &site, None, EZVIZ));
    assert_eq!(problem(begun), AccountProblem::NotAvailable);
    assert_eq!(ezviz.calls(), 0);
    assert!(store.refs().is_empty());
}

#[test]
fn regions_are_checked_before_the_vendor_is_called() {
    let f = fixture();
    for region in [None, Some("JP")] {
        let begun = f.svc.begin_account_link(request(
            AccountProvider::HikConnect,
            &f.site,
            region,
            HIK_OWNER,
        ));
        assert!(matches!(begun, Err(VmsError::Validation(_))), "{region:?}");
    }
    assert_eq!(f.hik.calls(), 0);
    let begun = f.svc.begin_account_link(request(
        AccountProvider::HikConnect,
        &f.site,
        Some("SG"),
        HIK_OWNER,
    ));
    assert_eq!(problem(begun), AccountProblem::WrongRegion);
    // EZVIZ tells the region itself.
    let account = link(
        &f.svc,
        request(AccountProvider::Ezviz, &f.site, None, EZVIZ),
    );
    assert_eq!(account.region.as_str(), "SG");
}

#[test]
fn a_late_vendor_sign_in_after_logout_does_not_create_an_account() {
    let f = fixture();
    let admin = f.svc.current_login().unwrap();
    let response = f
        .imou
        .sign_in(&InstallationId::random(), None, &login(IMOU.0, IMOU.1));
    assert!(matches!(response, Ok(SignInStep::Linked(_))));
    f.svc.logout();
    assert_eq!(
        f.svc.after_sign_in(
            &admin,
            AccountProvider::ImouLife,
            &f.site.id,
            None,
            response
        ),
        Err(VmsError::Unauthenticated),
    );
    assert!(f.svc.db.lock().vendor_accounts().unwrap().is_empty());
    assert_eq!(f.imou.open_sessions(), 0, "the vendor session was ended");
}

#[test]
fn a_provider_turned_off_during_a_sign_in_keeps_no_session_open() {
    let f = fixture();
    let admin = f.svc.current_login().unwrap();
    let response = f
        .imou
        .sign_in(&InstallationId::random(), None, &login(IMOU.0, IMOU.1));
    f.svc
        .set_account_provider_enabled(AccountProvider::ImouLife, false)
        .unwrap();
    let kept = f.svc.after_sign_in(
        &admin,
        AccountProvider::ImouLife,
        &f.site.id,
        None,
        response,
    );
    assert_eq!(problem(kept), AccountProblem::NotAvailable);
    assert_eq!(f.imou.open_sessions(), 0, "the vendor session was ended");
}

#[test]
fn a_renewal_that_finds_its_account_unlinked_is_signed_out() {
    let f = fixture();
    let account = link(
        &f.svc,
        request(AccountProvider::Ezviz, &f.site, None, EZVIZ),
    );
    let renewed = std::thread::scope(|scope| {
        let hold = f.ezviz.state.lock();
        let before = f.ezviz.calls();
        let renewal = scope.spawn(|| f.svc.refresh_vendor_account(&account.id));
        while f.ezviz.calls() == before {
            std::thread::sleep(Duration::from_millis(1));
        }
        // What unlinking leaves, without its own sign-out: the held vendor can't answer it.
        let entry = CredentialRef::for_vendor_account(&account.id);
        f.store.delete(&entry).unwrap();
        f.svc.db.lock().delete_vendor_account(&account.id).unwrap();
        drop(hold);
        renewal.join().unwrap()
    });
    assert!(renewed.is_err());
    assert_eq!(f.ezviz.open_sessions(), 0, "the renewed session was ended");
}

fn after_relogin<T: Send>(
    f: &Fixture,
    vendor: &Sim,
    call: impl FnOnce() -> VmsResult<T> + Send,
) -> VmsResult<T> {
    std::thread::scope(|scope| {
        let hold = vendor.state.lock();
        let before = vendor.calls();
        let operation = scope.spawn(call);
        let deadline = Instant::now() + Duration::from_secs(5);
        while vendor.calls() == before {
            assert!(
                Instant::now() < deadline,
                "The vendor never received the request"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        f.svc.logout();
        f.svc.login("admin", PW).unwrap();
        drop(hold);
        operation.join().unwrap()
    })
}

fn relogin_during_vendor_call(
    f: &Fixture,
    vendor: &Sim,
    call: impl FnOnce() -> VmsResult<LinkProgress> + Send,
) {
    let result = after_relogin(f, vendor, call);
    assert_eq!(result, Err(VmsError::Cancelled));
    assert!(f.svc.vendor_accounts().unwrap().is_empty());
    assert!(account_refs(&f.store).is_empty());
    assert_eq!(
        vendor.open_sessions(),
        0,
        "the late vendor session was ended"
    );
    assert_eq!(vendor.open_sign_ins(), 0, "the late code request was ended");
}

#[test]
fn a10_relogin_while_saving_a_secret_rolls_back_the_link() {
    let f = fixture();
    let (entered, ready) = std::sync::mpsc::channel();
    let (resume, wait) = std::sync::mpsc::channel();
    f.store.on_put(move |_| {
        entered.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        Ok(())
    });
    let result = std::thread::scope(|scope| {
        let op = scope.spawn(|| {
            f.svc
                .begin_account_link(request(AccountProvider::ImouLife, &f.site, None, IMOU))
        });
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        f.svc.logout();
        f.svc.login("admin", PW).unwrap();
        resume.send(()).unwrap();
        op.join().unwrap()
    });
    assert_eq!(result, Err(VmsError::Cancelled));
    assert!(f.svc.vendor_accounts().unwrap().is_empty());
    assert!(account_refs(&f.store).is_empty());
    assert_eq!(f.imou.open_sessions(), 0);
}

#[test]
fn a10_relogin_cancels_the_old_import_and_its_inventory_sync() {
    let f = fixture();
    let account = link(
        &f.svc,
        request(AccountProvider::HikConnect, &f.site, Some("ID"), HIK_OWNER),
    );
    let import = || {
        f.svc.import_account_cameras(&AccountImportRequest {
            account: account.id.clone(),
            site: f.site.id.clone(),
            cameras: vec![key("Q12345678", 2)],
            save_without_video_check: true,
        })
    };
    let old = after_relogin(&f, &f.hik, import);
    assert!(matches!(old, Err(VmsError::Cancelled)));
    assert!(f.svc.account_cameras(&account.id).unwrap().is_empty());
    assert!(f.svc.devices(None).unwrap().is_empty());
    assert_eq!(import().unwrap().items.len(), 1);
    assert_eq!(f.svc.devices(None).unwrap().len(), 1);
}

#[test]
fn a10_relogin_stops_an_expired_list_before_another_vendor_request() {
    let f = fixture();
    let account = link(
        &f.svc,
        request(AccountProvider::ImouLife, &f.site, None, IMOU),
    );
    f.imou.expire_sessions();
    let before = f.imou.calls();
    let result = after_relogin(&f, &f.imou, || f.svc.sync_vendor_account(&account.id));
    assert!(matches!(result, Err(VmsError::Cancelled)));
    assert_eq!(f.imou.calls() - before, 1);
    f.svc.sync_vendor_account(&account.id).unwrap();
}

#[test]
fn a10_relogin_keeps_a_rotated_vendor_session_but_cancels_the_old_request() {
    let f = fixture();
    let account = link(
        &f.svc,
        request(AccountProvider::ImouLife, &f.site, None, IMOU),
    );
    let entry = CredentialRef::for_vendor_account(&account.id);
    let old = f.store.password(&entry).unwrap();
    let result = after_relogin(&f, &f.imou, || f.svc.refresh_vendor_account(&account.id));
    assert_eq!(result, Err(VmsError::Cancelled));
    assert!(f.store.password(&entry).unwrap() != old);
    assert_eq!(f.imou.open_sessions(), 1);
    let calls = f.imou.calls();
    f.svc.sync_vendor_account(&account.id).unwrap();
    assert_eq!(f.imou.calls() - calls, 1);
}

#[test]
fn a10_grant_refresh_preserves_a_pending_code_for_the_current_login() {
    let f = fixture();
    let id = pending(f.svc.begin_account_link(request(
        AccountProvider::HikConnect,
        &f.site,
        Some("ID"),
        HIK_OWNER,
    )));
    *f.svc.session_checked.lock() = None;
    let result = f.svc.resume_account_link(&id, SecretString::new(CODE));
    assert!(matches!(result, Ok(LinkProgress::Linked { .. })));
    assert_eq!(f.hik.open_sign_ins(), 0);
}

#[test]
fn a10_relogin_discards_a_late_direct_account_link() {
    let f = fixture();
    let direct = || request(AccountProvider::ImouLife, &f.site, None, IMOU);
    relogin_during_vendor_call(&f, &f.imou, || f.svc.begin_account_link(direct()));
    link(&f.svc, direct());
    assert_eq!(f.svc.vendor_accounts().unwrap().len(), 1);
}

#[test]
fn a10_relogin_discards_a_late_code_challenge() {
    let f = fixture();
    relogin_during_vendor_call(&f, &f.hik, || {
        f.svc.begin_account_link(request(
            AccountProvider::HikConnect,
            &f.site,
            Some("ID"),
            HIK_OWNER,
        ))
    });
    assert_eq!(f.hik.cancels(), 1);
}

#[test]
fn a10_relogin_discards_a_late_code_verification() {
    let f = fixture();
    let id = pending(f.svc.begin_account_link(request(
        AccountProvider::HikConnect,
        &f.site,
        Some("ID"),
        HIK_OWNER,
    )));
    relogin_during_vendor_call(&f, &f.hik, || {
        f.svc.resume_account_link(&id, SecretString::new(CODE))
    });
}

#[test]
fn a10_relogin_discards_late_answers_without_touching_the_new_login() {
    let f = fixture();
    let first = f.svc.current_login().unwrap();
    f.imou.state.lock().reuse_sessions = true;
    let late_link = f
        .imou
        .sign_in(&InstallationId::random(), None, &login(IMOU.0, IMOU.1));
    let id = AccountRegion::new("ID").unwrap();
    let late_code = f.hik.sign_in(
        &InstallationId::random(),
        Some(&id),
        &login(HIK_OWNER.0, HIK_OWNER.1),
    );
    f.svc.logout();
    f.svc.login("admin", PW).unwrap();
    // The new login links the same Imou account, whose vendor hands back the same session,
    // and waits for a Hik-Connect code.
    let account = link(
        &f.svc,
        request(AccountProvider::ImouLife, &f.site, None, IMOU),
    );
    let waiting = pending(f.svc.begin_account_link(request(
        AccountProvider::HikConnect,
        &f.site,
        Some("ID"),
        HIK_OWNER,
    )));

    let late = f.svc.after_sign_in(
        &first,
        AccountProvider::ImouLife,
        &f.site.id,
        None,
        late_link,
    );
    assert_eq!(late, Err(VmsError::Cancelled));
    let late = f.svc.after_sign_in(
        &first,
        AccountProvider::HikConnect,
        &f.site.id,
        Some(id),
        late_code,
    );
    assert_eq!(late, Err(VmsError::Cancelled));

    assert_eq!(f.imou.open_sessions(), 1, "the saved session stays open");
    f.svc.sync_vendor_account(&account.id).unwrap();
    assert_eq!(f.hik.cancels(), 1);
    assert_eq!(f.hik.open_sign_ins(), 1, "the new login's sign-in waits");
    let resumed = f.svc.resume_account_link(&waiting, SecretString::new(CODE));
    assert!(matches!(resumed, Ok(LinkProgress::Linked { .. })));
    assert_eq!(f.svc.vendor_accounts().unwrap().len(), 2);
}

#[test]
fn a1_linking_lists_permitted_cameras_without_tokens_or_api_domains() {
    let f = fixture();
    let caps = f.svc.account_capabilities().unwrap();
    assert!(
        caps.iter()
            .all(|c| c.availability == AccountAvailability::ImportCameraList)
    );
    let hik = caps
        .iter()
        .find(|c| c.provider == AccountProvider::HikConnect)
        .unwrap();
    assert_eq!(hik.evidence.live_local, Evidence::Untested);
    assert!(matches!(&hik.regions, Some(RegionRule::Choose(r)) if r.len() == 2));

    let begun = f.svc.begin_account_link(request(
        AccountProvider::HikConnect,
        &f.site,
        Some("id"),
        HIK_OWNER,
    ));
    let LinkProgress::NeedsCode { link, prompt, .. } = begun.unwrap() else {
        panic!("Hik-Connect asks for a code");
    };
    assert_eq!(
        prompt,
        LinkPrompt::Sent {
            to: Some("an***@example.com".into())
        }
    );
    let LinkProgress::Linked { account } = f
        .svc
        .resume_account_link(&link, SecretString::new(format!(" {CODE} ")))
        .unwrap()
    else {
        panic!("the code links the account");
    };
    assert_eq!(account.provider, AccountProvider::HikConnect);
    assert_eq!(account.region.as_str(), "ID");
    assert_eq!(account.label, "an***@example.com");
    assert_eq!(account.status, AccountStatus::Active);
    assert_eq!(account.site_id, f.site.id);
    assert_eq!(
        account_refs(&f.store),
        [CredentialRef::for_vendor_account(&account.id)
            .as_str()
            .to_string()]
    );

    let counts = f.svc.sync_vendor_account(&account.id).unwrap();
    assert_eq!(
        counts,
        SyncCounts {
            listed: 5,
            new: 5,
            missing: 0,
            needs_permission: 1
        }
    );
    let cameras = f.svc.account_cameras(&account.id).unwrap();
    let recorder: Vec<_> = cameras
        .iter()
        .filter(|c| c.key.device_key == "Q12345678")
        .collect();
    assert_eq!(recorder.len(), 4);
    assert!(recorder.iter().all(|c| c.kind == DeviceKind::Nvr));
    assert_eq!(recorder[2].online, Some(false));
    assert_eq!(recorder[3].access, CameraAccess::NeedsPermission);
    let shared = cameras
        .iter()
        .find(|c| c.key.device_key == "Q87654321")
        .unwrap();
    assert_eq!(shared.ownership, Ownership::Shared);
    assert_eq!(shared.route, None);
    assert!(cameras.iter().all(|c| c.channel_id.is_none()));
    let summary = &f.svc.vendor_accounts().unwrap()[0];
    assert_eq!((summary.cameras, summary.imported), (5, 0));
    assert!(summary.last_sync_at.is_some());
}

#[test]
fn a2_expired_cancelled_reused_and_wrong_code_sign_ins_never_link_twice() {
    let f = fixture();
    let begin = || {
        pending(f.svc.begin_account_link(request(
            AccountProvider::HikConnect,
            &f.site,
            Some("ID"),
            HIK_OWNER,
        )))
    };
    let code = || SecretString::new(CODE);

    // Cancelled, then the code arrives.
    let cancelled = begin();
    f.svc.cancel_account_link(&cancelled);
    assert_eq!(f.hik.cancels(), 1);
    let late = f.svc.resume_account_link(&cancelled, code());
    assert_eq!(problem(late), AccountProblem::LinkExpired);

    // A wrong code ends the sign-in; it can't be retried with the same link.
    let wrong = begin();
    let refused = f
        .svc
        .resume_account_link(&wrong, SecretString::new("000000"));
    assert_eq!(problem(refused), AccountProblem::CodeRejected);
    assert_eq!(
        problem(f.svc.resume_account_link(&wrong, code())),
        AccountProblem::LinkExpired
    );

    // An empty code is refused before the link is used up.
    let typo = begin();
    assert!(matches!(
        f.svc.resume_account_link(&typo, SecretString::new("  ")),
        Err(VmsError::Validation(_))
    ));
    f.svc.resume_account_link(&typo, code()).unwrap();

    // Used once.
    let used = begin();
    f.svc.resume_account_link(&used, code()).unwrap();
    let again = f.svc.resume_account_link(&used, code());
    assert_eq!(problem(again), AccountProblem::LinkExpired);

    // Expired.
    f.hik.state.lock().code_wait = Duration::ZERO;
    let expired = begin();
    let calls = f.hik.calls();
    let late = f.svc.resume_account_link(&expired, code());
    assert_eq!(problem(late), AccountProblem::LinkExpired);
    assert_eq!(
        f.hik.calls(),
        calls,
        "an expired code never reaches the vendor"
    );

    // Every successful sign-in landed on the same account.
    let accounts = f.svc.vendor_accounts().unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(account_refs(&f.store).len(), 1);
    let failed = f
        .svc
        .audit_events(200)
        .unwrap()
        .into_iter()
        .filter(|e| e.action == "vendor_account.link" && e.outcome == AuditOutcome::Failed.as_str())
        .count();
    assert_eq!(failed, 1, "the wrong code is audited");
}

#[test]
fn a3_a_second_account_keeps_the_first_session_and_both_are_sources_of_a_shared_camera() {
    let f = fixture();
    let owner = link(
        &f.svc,
        request(AccountProvider::HikConnect, &f.site, Some("ID"), HIK_OWNER),
    );
    let owner_ref = CredentialRef::for_vendor_account(&owner.id);
    let owner_session = f.store.password(&owner_ref).unwrap();
    let friend = link(
        &f.svc,
        request(AccountProvider::HikConnect, &f.site, Some("ID"), HIK_FRIEND),
    );
    assert_ne!(owner.id, friend.id);
    assert_eq!(f.store.password(&owner_ref).unwrap(), owner_session);
    assert_eq!(account_refs(&f.store).len(), 2);
    assert!(
        f.svc
            .vendor_accounts()
            .unwrap()
            .iter()
            .all(|a| a.status == AccountStatus::Active)
    );

    let all = [
        key("Q12345678", 1),
        key("Q12345678", 2),
        key("Q12345678", 3),
    ];
    let first = import(&f.svc, &owner.id, &f.site, &all);
    assert_eq!(
        first.count(|o| matches!(o, AccountImportOutcome::Saved { .. })),
        3
    );
    let second = import(&f.svc, &friend.id, &f.site, &all);
    for ((_, a), (_, b)) in first.items.iter().zip(&second.items) {
        let (
            AccountImportOutcome::Saved { channel: a },
            AccountImportOutcome::AlreadyAdded { channel: b },
        ) = (a, b)
        else {
            panic!("expected saved then already added, got {a:?} {b:?}");
        };
        assert_eq!(a, b);
        let sources = f.svc.db.lock().accounts_listing_channel(a).unwrap();
        assert_eq!(sources.len(), 2, "both accounts are kept as sources");
    }
    let devices = f.svc.devices(None).unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(f.svc.channels(&devices[0].id).unwrap().len(), 3);
}

#[test]
fn a4_bulk_import_reports_each_camera_and_retries_only_what_failed() {
    let f = fixture();
    let account = link(
        &f.svc,
        request(AccountProvider::HikConnect, &f.site, Some("ID"), HIK_OWNER),
    );
    let refused = f.svc.import_account_cameras(&AccountImportRequest {
        account: account.id.clone(),
        site: f.site.id.clone(),
        cameras: vec![key("Q12345678", 1)],
        save_without_video_check: false,
    });
    assert!(matches!(refused, Err(VmsError::Validation(_))));
    assert!(f.svc.devices(None).unwrap().is_empty());

    // Another device holds the recorder's address: those cameras need a manual check.
    let mut old = Device::new(
        f.site.id.clone(),
        "NVR lama",
        Vendor::GenericRtsp,
        "192.168.1.64",
    );
    f.svc.save_device(&mut old, None).unwrap();
    let selected = [
        key("Q12345678", 1),
        key("Q12345678", 2),
        key("Q12345678", 3),
        key("Q12345678", 4),
        key("Q87654321", 1),
        key("Q99999999", 1),
        key("Q12345678", 1),
    ];
    let report = import(&f.svc, &account.id, &f.site, &selected);
    let outcomes: Vec<_> = report.items.iter().map(|(_, o)| o.clone()).collect();
    assert_eq!(
        outcomes,
        [
            AccountImportOutcome::NeedsReview,
            AccountImportOutcome::NeedsReview,
            AccountImportOutcome::NeedsReview,
            AccountImportOutcome::NeedsPermission,
            AccountImportOutcome::NeedsCameraAccess,
            AccountImportOutcome::NotListed,
        ],
        "one outcome per camera asked, duplicates folded"
    );
    assert!(report.failed().is_empty());

    f.svc.delete_device(&old.id).unwrap();
    let retry = [
        key("Q12345678", 1),
        key("Q12345678", 2),
        key("Q12345678", 3),
    ];
    let report = import(&f.svc, &account.id, &f.site, &retry);
    assert_eq!(
        report.count(|o| matches!(o, AccountImportOutcome::Saved { .. })),
        3
    );
    let again = import(&f.svc, &account.id, &f.site, &selected);
    assert_eq!(
        again.count(|o| matches!(o, AccountImportOutcome::AlreadyAdded { .. })),
        3
    );
    let devices = f.svc.devices(None).unwrap();
    assert_eq!(devices.len(), 1);
    let recorder = &devices[0];
    assert_eq!(recorder.name, "Gudang NVR");
    assert_eq!(recorder.kind, DeviceKind::Nvr);
    assert_eq!(recorder.serial.as_deref(), Some("Q12345678"));
    let names: Vec<_> = f
        .svc
        .channels(&recorder.id)
        .unwrap()
        .into_iter()
        .map(|c| (c.index, c.name))
        .collect();
    assert_eq!(
        names,
        [
            (1, "Pintu Depan".to_string()),
            (2, "Parkiran".to_string()),
            (3, "Gudang".to_string())
        ]
    );
    assert_eq!(f.svc.vendor_accounts().unwrap()[0].imported, 3);
}

#[test]
fn a4_the_same_import_from_two_sessions_at_once_saves_each_camera_once() {
    let f = fixture();
    let account = link(
        &f.svc,
        request(AccountProvider::Dmss, &f.site, Some("ID"), DMSS),
    );
    let other = second_admin(&f.svc, "admin2");
    let cameras = [key("6J0ABC1234567", 1), key("6J0ABC1234567", 2)];
    let reports = std::thread::scope(|s| {
        let a = s.spawn(|| import(&f.svc, &account.id, &f.site, &cameras));
        let b = s.spawn(|| import(&other, &account.id, &f.site, &cameras));
        [a.join().unwrap(), b.join().unwrap()]
    });
    let saved: usize = reports
        .iter()
        .map(|r| r.count(|o| matches!(o, AccountImportOutcome::Saved { .. })))
        .sum();
    let already: usize = reports
        .iter()
        .map(|r| r.count(|o| matches!(o, AccountImportOutcome::AlreadyAdded { .. })))
        .sum();
    assert_eq!((saved, already), (2, 2));
    let devices = f.svc.devices(None).unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].vendor, Vendor::DahuaEasy4ip);
    assert_eq!(devices[0].host, "6J0ABC1234567");
    assert_eq!(f.svc.channels(&devices[0].id).unwrap().len(), 2);
}

#[test]
fn a5_listed_cameras_are_saved_without_a_password_or_a_live_view_claim() {
    let f = fixture();
    let account = link(
        &f.svc,
        request(AccountProvider::Ezviz, &f.site, None, EZVIZ),
    );
    let report = import(
        &f.svc,
        &account.id,
        &f.site,
        &[key("BD1234567", 1), key("BD7654321", 1)],
    );
    let [(_, saved), (_, listing_only)] = &report.items[..] else {
        panic!("two outcomes");
    };
    assert!(matches!(saved, AccountImportOutcome::Saved { .. }));
    assert_eq!(*listing_only, AccountImportOutcome::NeedsCameraAccess);
    let device = &f.svc.devices(None).unwrap()[0];
    assert_eq!(device.vendor, Vendor::Ezviz);
    assert_eq!(device.host, "192.168.1.30");
    assert_eq!(device.credential_ref, None);
    assert_eq!(device.last_probed_at, None);
    let caps = f.svc.capabilities(&device.id).unwrap();
    let live = caps.record(CapabilityKind::LiveView, Some(1)).unwrap();
    assert_eq!(live.status, CapabilityStatus::Unknown);
    assert!(
        live.evidence.contains("video not checked"),
        "{}",
        live.evidence
    );
    assert!(
        CapabilityKind::ALL
            .into_iter()
            .all(|k| !caps.status(k, Some(1)).is_usable())
    );
}

#[test]
fn a6_withdrawn_imou_access_stops_vendor_calls_until_linked_again() {
    let f = fixture();
    let account = link(
        &f.svc,
        request(AccountProvider::ImouLife, &f.site, None, IMOU),
    );
    f.svc.sync_vendor_account(&account.id).unwrap();
    f.imou.state.lock().revoked.insert("imou-001");

    let synced = f.svc.sync_vendor_account(&account.id);
    assert_eq!(problem(synced), AccountProblem::AccessRevoked);
    assert_eq!(
        f.svc.vendor_accounts().unwrap()[0].status,
        AccountStatus::AccessRevoked
    );
    let calls = f.imou.calls();
    assert_eq!(
        problem(f.svc.sync_vendor_account(&account.id)),
        AccountProblem::AccessRevoked
    );
    assert_eq!(
        problem(f.svc.refresh_vendor_account(&account.id)),
        AccountProblem::AccessRevoked
    );
    assert_eq!(
        problem(f.svc.import_account_cameras(&AccountImportRequest {
            account: account.id.clone(),
            site: f.site.id.clone(),
            cameras: vec![key("7F0A1B2C3D", 1)],
            save_without_video_check: true,
        })),
        AccountProblem::AccessRevoked
    );
    assert_eq!(f.imou.calls(), calls, "nothing retries on its own");

    // The owner turns access back on; only an explicit new sign-in uses it.
    f.imou.state.lock().revoked.clear();
    assert_eq!(
        problem(f.svc.sync_vendor_account(&account.id)),
        AccountProblem::AccessRevoked
    );
    assert_eq!(f.imou.sign_ins(), 1);
    let relinked = link(
        &f.svc,
        request(AccountProvider::ImouLife, &f.site, None, IMOU),
    );
    assert_eq!(relinked.id, account.id);
    assert_eq!(relinked.status, AccountStatus::Active);
    assert_eq!(f.imou.sign_ins(), 2);
    f.svc.sync_vendor_account(&account.id).unwrap();
    let report = import(&f.svc, &account.id, &f.site, &[key("7F0A1B2C3D", 1)]);
    assert!(matches!(
        report.items[0].1,
        AccountImportOutcome::Saved { .. }
    ));
}

#[test]
fn a7_ended_sessions_lost_access_and_unlinking_stop_account_use_but_keep_other_devices() {
    let f = fixture();
    let account = link(
        &f.svc,
        request(AccountProvider::HikConnect, &f.site, Some("ID"), HIK_OWNER),
    );
    let entry = CredentialRef::for_vendor_account(&account.id);
    let first_session = f.store.password(&entry).unwrap();

    // An expired session is renewed once and the renewal saved.
    f.hik.expire_sessions();
    let calls = f.hik.calls();
    f.svc.sync_vendor_account(&account.id).unwrap();
    assert_eq!(f.hik.calls() - calls, 3, "list, refresh, list");
    assert_ne!(f.store.password(&entry).unwrap(), first_session);

    // A refused renewal ends the session; nothing calls the vendor until a new sign-in.
    f.hik.expire_sessions();
    f.hik.state.lock().refresh_refused = true;
    assert_eq!(
        problem(f.svc.sync_vendor_account(&account.id)),
        AccountProblem::SignInRequired
    );
    assert_eq!(
        f.svc.vendor_accounts().unwrap()[0].status,
        AccountStatus::NeedsSignIn
    );
    let calls = f.hik.calls();
    assert_eq!(
        problem(f.svc.refresh_vendor_account(&account.id)),
        AccountProblem::SignInRequired
    );
    assert_eq!(f.hik.calls(), calls);
    f.hik.state.lock().refresh_refused = false;
    link(
        &f.svc,
        request(AccountProvider::HikConnect, &f.site, Some("ID"), HIK_OWNER),
    );

    // Losing ManageDevice on the site mid sign-in stops it.
    let other = second_admin(&f.svc, "admin2");
    let waiting = pending(other.begin_account_link(request(
        AccountProvider::HikConnect,
        &f.site,
        Some("ID"),
        HIK_FRIEND,
    )));
    let mut demoted = f
        .svc
        .users()
        .unwrap()
        .into_iter()
        .find(|u| u.username == "admin2")
        .unwrap();
    demoted.role = Role::Operator;
    f.svc.update_user_access(&demoted, &[]).unwrap();
    let cancels = f.hik.cancels();
    assert!(matches!(
        other.resume_account_link(&waiting, SecretString::new(CODE)),
        Err(VmsError::PermissionDenied { .. })
    ));
    assert_eq!(f.hik.cancels(), cancels + 1);
    assert_eq!(f.svc.vendor_accounts().unwrap().len(), 1);

    // Unlinking deletes the session and the camera list; catalog devices stay.
    let imported = import(&f.svc, &account.id, &f.site, &[key("Q12345678", 1)]);
    assert!(matches!(
        imported.items[0].1,
        AccountImportOutcome::Saved { .. }
    ));
    let mut direct = Device::new(f.site.id.clone(), "Lobby", Vendor::Hikvision, "10.0.0.9");
    f.svc
        .save_device(
            &mut direct,
            Some(&DeviceCredential::new("admin", "dev-pw-9")),
        )
        .unwrap();
    f.svc.unlink_vendor_account(&account.id).unwrap();
    assert!(account_refs(&f.store).is_empty());
    assert!(f.svc.vendor_accounts().unwrap().is_empty());
    assert!(matches!(
        f.svc.account_cameras(&account.id),
        Err(VmsError::NotFound { .. })
    ));
    assert_eq!(f.svc.devices(None).unwrap().len(), 2);
    assert_eq!(
        f.store
            .password(&CredentialRef::for_device(&direct.id))
            .as_deref(),
        Some("dev-pw-9")
    );
}

#[test]
fn unlink_failure_disables_vendor_access_and_keeps_cleanup_retryable() {
    use std::sync::atomic::Ordering;
    let f = fixture();
    let account = link(
        &f.svc,
        request(AccountProvider::Dmss, &f.site, Some("ID"), DMSS),
    );
    let key = CredentialRef::for_vendor_account(&account.id);
    f.store.fail_delete.store(true, Ordering::SeqCst);
    let error = f.svc.unlink_vendor_account(&account.id).unwrap_err();
    assert_eq!(
        error.device_problem(),
        DeviceProblem::SecretStoreUnavailable
    );
    assert!(f.store.has(&key));
    let calls = f.dmss.calls();
    assert_eq!(
        problem(f.svc.sync_vendor_account(&account.id)),
        AccountProblem::SignInRequired
    );
    assert_eq!(
        problem(f.svc.refresh_vendor_account(&account.id)),
        AccountProblem::SignInRequired
    );
    assert_eq!(f.dmss.calls(), calls);
    f.store.fail_delete.store(false, Ordering::SeqCst);
    f.svc.unlink_vendor_account(&account.id).unwrap();
    assert!(!f.store.has(&key));
    assert!(f.svc.vendor_accounts().unwrap().is_empty());
}

#[test]
fn a8_a_linked_account_serves_other_sessions_by_their_role() {
    let f = fixture();
    let account = link(
        &f.svc,
        request(AccountProvider::Dmss, &f.site, Some("ID"), DMSS),
    );
    let remote = second_admin(&f.svc, "admin2");
    assert_eq!(remote.vendor_accounts().unwrap()[0].id, account.id);
    remote.sync_vendor_account(&account.id).unwrap();
    let report = import(&remote, &account.id, &f.site, &[key("6J0ABC1234567", 1)]);
    assert!(matches!(
        report.items[0].1,
        AccountImportOutcome::Saved { .. }
    ));
    assert_eq!(f.dmss.sign_ins(), 1, "no new vendor sign-in");

    let (op, viewer) = operator(&f.svc, &f.site);
    let grants = f.svc.user_grants(&op.id).unwrap();
    assert!(viewer.vendor_accounts().unwrap().is_empty());
    assert!(viewer.account_capabilities().is_ok());
    let denied = [
        viewer.account_cameras(&account.id).map(|_| ()),
        viewer.sync_vendor_account(&account.id).map(|_| ()),
        viewer.refresh_vendor_account(&account.id),
        viewer.unlink_vendor_account(&account.id),
        viewer
            .begin_account_link(request(AccountProvider::Dmss, &f.site, Some("ID"), DMSS))
            .map(|_| ()),
        viewer
            .import_account_cameras(&AccountImportRequest {
                account: account.id.clone(),
                site: f.site.id.clone(),
                cameras: vec![key("6J0ABC1234567", 2)],
                save_without_video_check: true,
            })
            .map(|_| ()),
        viewer.set_account_provider_enabled(AccountProvider::Dmss, false),
    ];
    for result in denied {
        assert!(
            matches!(result, Err(VmsError::PermissionDenied { .. })),
            "{result:?}"
        );
    }
    assert_eq!(f.dmss.sign_ins(), 1);
    // The import granted nobody anything: the operator sees what their site grant covers.
    assert_eq!(f.svc.user_grants(&op.id).unwrap(), grants);
    let elsewhere = Site::new("Cabang", "Asia/Jakarta").unwrap();
    f.svc.save_site(&elsewhere).unwrap();
    let report = import(&f.svc, &account.id, &elsewhere, &[key("6J0ABC1234567", 2)]);
    assert_eq!(report.items[0].1, AccountImportOutcome::NeedsReview);
    assert_eq!(viewer.devices(None).unwrap().len(), 1);
}

#[test]
fn a10_sign_ins_are_bound_to_their_session_and_secrets_stay_out_of_sqlite_and_audit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vms.db");
    let store = Arc::new(TestStore::default());
    let root = AppService::new(Database::open(&path).unwrap(), store.clone());
    root.bootstrap_admin("admin", "Admin", PW).unwrap();
    root.login("admin", PW).unwrap();
    let f = fixture_with(root, store);
    let a = second_admin(&f.svc, "admin_a");
    let b = second_admin(&f.svc, "admin_b");
    let begin = |svc: &AppService, who| {
        pending(svc.begin_account_link(request(
            AccountProvider::HikConnect,
            &f.site,
            Some("ID"),
            who,
        )))
    };
    let (link_a, link_b) = std::thread::scope(|s| {
        let la = s.spawn(|| begin(&a, HIK_OWNER));
        let lb = s.spawn(|| begin(&b, HIK_FRIEND));
        (la.join().unwrap(), lb.join().unwrap())
    });
    let code = || SecretString::new(CODE);
    assert_eq!(
        problem(b.resume_account_link(&link_a, code())),
        AccountProblem::LinkExpired
    );
    assert_eq!(
        problem(f.svc.resume_account_link(&link_b, code())),
        AccountProblem::LinkExpired
    );
    let LinkProgress::Linked { account: owner } = a.resume_account_link(&link_a, code()).unwrap()
    else {
        panic!("A's sign-in survives B's attempt");
    };
    let LinkProgress::Linked { account: friend } = b.resume_account_link(&link_b, code()).unwrap()
    else {
        panic!("B's sign-in survives the root session's attempt");
    };
    assert_eq!(owner.label, "an***@example.com");
    assert_eq!(friend.label, "b***@example.net");
    a.sync_vendor_account(&owner.id).unwrap();
    import(&a, &owner.id, &f.site, &[key("Q12345678", 1)]);
    f.hik.expire_sessions();
    a.sync_vendor_account(&owner.id).unwrap();
    // Sign-out drops pending sign-ins.
    let dropped = begin(&a, HIK_OWNER);
    a.logout();
    a.login("admin_a", PW).unwrap();
    assert_eq!(
        problem(a.resume_account_link(&dropped, code())),
        AccountProblem::LinkExpired
    );

    let mut secrets: Vec<String> = [
        HIK_OWNER.0,
        HIK_OWNER.1,
        HIK_FRIEND.0,
        HIK_FRIEND.1,
        CODE,
        "hik-owner-001",
        "hik-friend-002",
        "sim-hik_connect-session",
        "sim-pending",
    ]
    .map(String::from)
    .to_vec();
    secrets.extend(
        account_refs(&f.store)
            .iter()
            .filter_map(|r| f.store.password(&CredentialRef::from_raw(r.clone()))),
    );
    let events = f.svc.audit_events(1000).unwrap();
    assert!(events.iter().any(|e| e.action == "vendor_account.import"));
    for event in &events {
        let text = format!(
            "{} {} {} {:?}",
            event.action, event.target, event.detail, event.username
        );
        for secret in &secrets {
            assert!(!text.contains(secret.as_str()), "{secret} in audit: {text}");
        }
    }
    drop(f);
    drop((a, b));
    let mut bytes = std::fs::read(&path).unwrap();
    if let Ok(wal) = std::fs::read(dir.path().join("vms.db-wal")) {
        bytes.extend(wal);
    }
    for secret in &secrets {
        assert!(
            !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
            "{secret} reached SQLite"
        );
    }
}

#[test]
fn a_provider_turned_off_stops_its_accounts_and_leaves_others() {
    let f = fixture();
    let ezviz = link(
        &f.svc,
        request(AccountProvider::Ezviz, &f.site, None, EZVIZ),
    );
    f.svc
        .set_account_provider_enabled(AccountProvider::Ezviz, false)
        .unwrap();
    let caps = f.svc.account_capabilities().unwrap();
    for cap in caps {
        if cap.provider == AccountProvider::Ezviz {
            assert_eq!(
                cap.availability,
                AccountAvailability::Unavailable {
                    reason: UnavailableReason::TurnedOff,
                    alternative: AccountAlternative::SearchNetwork,
                }
            );
        } else {
            assert_eq!(cap.availability, AccountAvailability::ImportCameraList);
        }
    }
    let calls = f.ezviz.calls();
    assert_eq!(
        problem(f.svc.sync_vendor_account(&ezviz.id)),
        AccountProblem::NotAvailable
    );
    assert_eq!(
        problem(
            f.svc
                .begin_account_link(request(AccountProvider::Ezviz, &f.site, None, EZVIZ))
        ),
        AccountProblem::NotAvailable
    );
    assert_eq!(f.ezviz.calls(), calls);
    assert_eq!(
        f.svc.vendor_accounts().unwrap().len(),
        1,
        "the account is kept"
    );
    link(
        &f.svc,
        request(AccountProvider::Dmss, &f.site, Some("ID"), DMSS),
    );

    f.svc
        .set_account_provider_enabled(AccountProvider::Ezviz, true)
        .unwrap();
    f.svc.sync_vendor_account(&ezviz.id).unwrap();
}

#[test]
fn a_failed_or_shorter_sync_never_deletes_cameras() {
    let f = fixture();
    let account = link(
        &f.svc,
        request(AccountProvider::Dmss, &f.site, Some("ID"), DMSS),
    );
    f.svc.sync_vendor_account(&account.id).unwrap();
    let before = f.svc.account_cameras(&account.id).unwrap();
    import(&f.svc, &account.id, &f.site, &[key("6J0ABC1234567", 2)]);

    f.dmss.state.lock().list_fails = true;
    assert_eq!(
        problem(f.svc.sync_vendor_account(&account.id)),
        AccountProblem::Unreachable
    );
    assert_eq!(
        f.svc.vendor_accounts().unwrap()[0].status,
        AccountStatus::Active
    );
    let after_failure = f.svc.account_cameras(&account.id).unwrap();
    assert_eq!(after_failure.len(), before.len());

    f.dmss.state.lock().list_fails = false;
    let removed = f.dmss.state.lock().accounts[0].devices[0].channels.pop();
    let counts = f.svc.sync_vendor_account(&account.id).unwrap();
    assert_eq!((counts.listed, counts.new, counts.missing), (1, 0, 1));
    let cameras = f.svc.account_cameras(&account.id).unwrap();
    assert_eq!(cameras.len(), 2);
    assert!(cameras[1].missing_since.is_some());
    assert!(cameras[1].channel_id.is_some(), "its catalog link is kept");
    assert_eq!(f.svc.vendor_accounts().unwrap()[0].cameras, 1);
    let report = import(&f.svc, &account.id, &f.site, &[key("6J0ABC1234567", 2)]);
    assert_eq!(report.items[0].1, AccountImportOutcome::NotListed);
    let device = &f.svc.devices(None).unwrap()[0];
    assert_eq!(f.svc.channels(&device.id).unwrap().len(), 1);

    f.dmss.state.lock().accounts[0].devices[0]
        .channels
        .extend(removed);
    let counts = f.svc.sync_vendor_account(&account.id).unwrap();
    assert_eq!((counts.listed, counts.new, counts.missing), (2, 0, 0));
    assert!(
        f.svc
            .account_cameras(&account.id)
            .unwrap()
            .iter()
            .all(|c| c.missing_since.is_none())
    );
}

#[test]
fn reset_removes_accounts_and_their_sessions() {
    let f = fixture();
    link(
        &f.svc,
        request(AccountProvider::ImouLife, &f.site, None, IMOU),
    );
    let waiting =
        pending(
            f.svc
                .begin_account_link(request(AccountProvider::Ezviz, &f.site, None, EZVIZ)),
        );
    assert_eq!(account_refs(&f.store).len(), 1);
    f.svc.reset_workstation().unwrap();
    assert!(account_refs(&f.store).is_empty());
    assert_eq!(f.ezviz.cancels(), 1);
    assert!(f.svc.needs_bootstrap().unwrap());
    f.svc.bootstrap_admin("admin", "Admin", PW).unwrap();
    f.svc.login("admin", PW).unwrap();
    assert!(f.svc.vendor_accounts().unwrap().is_empty());
    assert_eq!(
        problem(f.svc.resume_account_link(&waiting, SecretString::new(CODE))),
        AccountProblem::LinkExpired
    );
}

#[test]
fn a_store_that_keeps_nothing_asks_for_a_new_sign_in_after_a_restart() {
    let db = Database::open_in_memory().unwrap();
    let svc = AppService::new(db, Arc::new(MemorySecretStore::default()));
    svc.bootstrap_admin("admin", "Admin", PW).unwrap();
    svc.login("admin", PW).unwrap();
    let (svc, [_, dmss, _, _]) = bind(svc);
    let site = Site::new("Kantor Pusat", "Asia/Jakarta").unwrap();
    svc.save_site(&site).unwrap();
    assert!(
        svc.account_capabilities()
            .unwrap()
            .iter()
            .all(|c| !c.persistent_sessions)
    );
    let account = link(
        &svc,
        request(AccountProvider::Dmss, &site, Some("ID"), DMSS),
    );
    // A restart with this store loses the session; the account is kept.
    svc.secrets
        .delete(&CredentialRef::for_vendor_account(&account.id))
        .unwrap();
    let calls = dmss.calls();
    assert_eq!(
        problem(svc.sync_vendor_account(&account.id)),
        AccountProblem::SignInRequired
    );
    assert_eq!(dmss.calls(), calls);
    assert_eq!(
        svc.vendor_accounts().unwrap()[0].status,
        AccountStatus::NeedsSignIn
    );
}
