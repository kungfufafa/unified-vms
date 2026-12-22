//! The EZVIZ and Hik-Connect connector against a synthetic account service.
#![allow(clippy::unwrap_used)]

use vms_domain::{
    AccountProblem, AccountProvider, AccountRegion, ConnectorEvidence, DeviceKind, DeviceProblem,
    RegionRule, Vendor, VmsError,
};
use vms_security::SecretString;
use vms_simulator::account_service::{
    Account, AccountService, CODE, Channel, Device, Faults, IMAGE, IMAGE_TEXT, Verification,
    sample_account,
};
use vms_vendors::{
    AccountConnector, AccountLogin, CodePrompt, EzvizFamilyConnector, InstallationId,
    LinkedAccount, PendingSignIn, SignInStep,
};

const TERMINAL: &str = "0123456789abcdef0123456789abcdef";
const USER: &str = "owner@example.com";
const PASSWORD: &str = "Kata Sandi+1&2";
const EZVIZ_HOST: &str = "apiisgp.ezvizlife.com";

fn account(verification: Verification, image_check: bool) -> Account {
    Account {
        verification,
        image_check,
        ..sample_account(USER, PASSWORD, EZVIZ_HOST)
    }
}

fn start(account: Account) -> (AccountService, EzvizFamilyConnector) {
    let provider = if account.host.contains("hik-connect") {
        AccountProvider::HikConnect
    } else {
        AccountProvider::Ezviz
    };
    let service = AccountService::start(vec![account], 9).unwrap();
    let connector = EzvizFamilyConnector::on_loopback(provider, service.port);
    (service, connector)
}

fn installation() -> InstallationId {
    InstallationId::parse(TERMINAL).unwrap()
}

fn login(password: &str) -> AccountLogin {
    AccountLogin {
        username: SecretString::new(USER),
        password: SecretString::new(password),
    }
}

fn linked(step: Result<SignInStep, AccountProblem>) -> LinkedAccount {
    match step.unwrap() {
        SignInStep::Linked(linked) => linked,
        other => panic!("{other:?}"),
    }
}

fn asked(step: Result<SignInStep, AccountProblem>) -> (PendingSignIn, CodePrompt, bool) {
    match step.unwrap() {
        SignInStep::NeedsCode {
            pending,
            prompt,
            wrong,
            ..
        } => (pending, prompt, wrong),
        other => panic!("{other:?}"),
    }
}

fn answer(text: &str) -> SecretString {
    SecretString::new(text)
}

#[test]
fn signs_in_at_the_accounts_own_region_and_lists_every_camera() {
    for (host, region) in [
        (EZVIZ_HOST, "ISGP"),
        ("api.hik-connect.com", "GLOBAL"),
        ("apiius.hik-connect.com", "IUS"),
    ] {
        let (service, connector) = start(sample_account(USER, PASSWORD, host));
        assert_eq!(connector.regions(), RegionRule::Detected);
        assert_eq!(connector.evidence(), ConnectorEvidence::NONE);
        let linked = linked(connector.sign_in(&installation(), None, &login(PASSWORD)));
        assert_eq!(linked.region.as_str(), region);
        assert_eq!(linked.display.expose(), USER);
        assert_eq!(service.hosts().last().unwrap(), host);
        assert!(!service.saw("Sandi"), "the password itself never travels");

        let devices = connector.devices(&linked.region, &linked.session).unwrap();
        assert_eq!(devices.len(), 2, "{host}: a lamp isn't a camera");
        let (recorder, camera) = (&devices[0], &devices[1]);
        assert_eq!(recorder.kind, DeviceKind::Nvr);
        assert_eq!(
            recorder
                .channels
                .iter()
                .map(|c| (c.number, c.name.as_str(), c.online))
                .collect::<Vec<_>>(),
            (1..=4)
                .zip(["Gudang 1", "Gudang 2", "Gudang 3", "Gudang 4"])
                .map(|(n, name)| (n, name, Some(true)))
                .collect::<Vec<_>>()
        );
        let (relay, local) = if host.contains("hik-connect") {
            (Vendor::HikConnectAccount, Vendor::Hikvision)
        } else {
            (Vendor::EzvizAccount, Vendor::Ezviz)
        };
        let route = recorder.route.clone().unwrap();
        assert_eq!((route.vendor, route.host.as_str()), (relay, "SIMQ10000001"));
        let route = recorder.local_route.clone().unwrap();
        assert_eq!((route.vendor, route.host.as_str()), (local, "192.168.1.64"));
        assert_eq!(camera.kind, DeviceKind::IpCamera);
        assert_eq!(camera.channels[0].online, Some(false));
        assert_eq!(camera.local_route, None, "0.0.0.0 is no address");
    }
}

#[test]
fn a_wrong_password_is_sent_once() {
    let (service, connector) = start(account(Verification::None, false));
    assert_eq!(
        connector
            .sign_in(&installation(), None, &login("salah"))
            .unwrap_err(),
        AccountProblem::CredentialsRejected
    );
    // Once per region it was sent to, never again.
    assert_eq!(service.calls("/v3/users/login/v5"), 2);
}

#[test]
fn a_one_time_code_goes_to_the_contact_the_vendor_names() {
    for (verification, contact, kind) in [
        (Verification::Email, "owner@example.com", "3"),
        (Verification::Phone, "+628120000777", "1"),
    ] {
        let (service, connector) = start(account(verification, false));
        let (pending, prompt, wrong) =
            asked(connector.sign_in(&installation(), None, &login(PASSWORD)));
        assert!(!wrong);
        let CodePrompt::Sent { to: Some(to) } = prompt else {
            panic!("{prompt:?}");
        };
        assert_eq!(to.expose(), contact);
        assert_eq!(
            service.codes_sent(),
            [(contact.to_string(), kind.to_string())]
        );
        let shown = format!("{pending:?}");
        assert!(!shown.contains("owner"), "{shown}");

        let (pending, _, wrong) = asked(connector.submit_code(pending, &answer("000000")));
        assert!(wrong, "another try without typing the password again");
        assert_eq!(service.codes_sent().len(), 1, "no second code is sent");
        linked(connector.submit_code(pending, &answer(CODE)));
        // The terminal is known now: signing in again needs no code and adds no terminal.
        linked(connector.sign_in(&installation(), None, &login(PASSWORD)));
        assert_eq!(service.codes_sent().len(), 1);
        assert_eq!(service.terminals(&account(verification, false).user_id), 1);
    }
}

#[test]
fn too_many_wrong_codes_stop_the_sign_in() {
    let (_service, connector) = start(account(Verification::Email, false));
    let (mut pending, _, _) = asked(connector.sign_in(&installation(), None, &login(PASSWORD)));
    for _ in 0..4 {
        pending = asked(connector.submit_code(pending, &answer("111111"))).0;
    }
    assert_eq!(
        connector
            .submit_code(pending, &answer("111111"))
            .unwrap_err(),
        AccountProblem::Locked
    );
}

#[test]
fn an_image_check_is_shown_to_the_person_and_never_answered_for_them() {
    let (service, connector) = start(account(Verification::Email, true));
    let (pending, prompt, wrong) =
        asked(connector.sign_in(&installation(), None, &login(PASSWORD)));
    let CodePrompt::Image(image) = prompt else {
        panic!("{prompt:?}");
    };
    assert_eq!((image.bytes(), image.media_type()), (IMAGE, "image/gif"));
    assert!(!wrong);
    assert_eq!(service.calls("/v3/users/login/v5"), 2);

    let (pending, prompt, wrong) = asked(connector.submit_code(pending, &answer("XXXX")));
    assert!(wrong && matches!(prompt, CodePrompt::Image(_)));
    let (pending, prompt, _) = asked(connector.submit_code(pending, &answer(IMAGE_TEXT)));
    assert!(matches!(prompt, CodePrompt::Sent { .. }));
    linked(connector.submit_code(pending, &answer(CODE)));
}

#[test]
fn a_check_only_the_vendors_app_can_make_says_so() {
    let (service, connector) = start(account(Verification::InApp, false));
    assert_eq!(
        connector
            .sign_in(&installation(), None, &login(PASSWORD))
            .unwrap_err(),
        AccountProblem::VerifyInApp
    );
    assert!(service.codes_sent().is_empty());
}

#[test]
fn passwords_and_sessions_stay_inside_the_vendors_domains() {
    let (service, connector) = start(account(Verification::None, false));
    let session = linked(connector.sign_in(&installation(), None, &login(PASSWORD))).session;
    service.set_faults(Faults {
        foreign_redirect: true,
        ..Faults::default()
    });
    assert_eq!(
        connector
            .sign_in(&installation(), None, &login(PASSWORD))
            .unwrap_err(),
        AccountProblem::WrongRegion
    );
    assert!(!service.hosts().contains(&"login.example.net".to_string()));

    let before = service.requests();
    let region = AccountRegion::new("SG").unwrap();
    for host in [
        "evil.example.net",
        "ezvizlife.com.example.net",
        "xezvizlife.com",
        "a@b.ezvizlife.com",
        "127.0.0.1",
    ] {
        let moved = SecretString::new(session.expose().replace(EZVIZ_HOST, host));
        assert_eq!(
            connector.devices(&region, &moved).unwrap_err(),
            AccountProblem::SignInRequired
        );
        connector.sign_out(&region, &moved);
    }
    assert_eq!(service.requests(), before);
}

#[test]
fn sessions_renew_once_expired_and_end_at_sign_out() {
    let (service, connector) = start(account(Verification::None, false));
    let linked = linked(connector.sign_in(&installation(), None, &login(PASSWORD)));
    service.expire_sessions();
    let (region, old) = (linked.region, linked.session);
    assert_eq!(
        connector.devices(&region, &old).unwrap_err(),
        AccountProblem::SignInRequired
    );
    let new = connector.refresh(&region, &old).unwrap();
    assert_ne!(new.expose(), old.expose());
    assert!(new.expose().len() <= 2048);
    assert_eq!(connector.devices(&region, &new).unwrap().len(), 2);
    assert_eq!(
        connector.refresh(&region, &old).unwrap_err(),
        AccountProblem::SignInRequired,
        "a renewal token works once"
    );
    connector.sign_out(&region, &new);
    assert_eq!(service.open_sessions(), 0);
}

#[test]
fn long_lists_come_whole_or_not_at_all() {
    let mut owner = account(Verification::None, false);
    owner.devices = (0..120)
        .map(|n| Device {
            serial: format!("SIMP{n:08}"),
            name: format!("Kamera {n}"),
            online: true,
            local_ip: None,
            channels: vec![Channel {
                number: 1,
                name: String::new(),
            }],
        })
        .collect();
    for host in [EZVIZ_HOST, "api.hik-connect.com"] {
        let (service, connector) = start(Account {
            host: host.into(),
            ..owner.clone()
        });
        let linked = linked(connector.sign_in(&installation(), None, &login(PASSWORD)));
        let devices = connector.devices(&linked.region, &linked.session).unwrap();
        assert_eq!(devices.len(), 120);
        assert_eq!(devices[119].channels[0].name, "Kamera 119");
        service.set_faults(Faults {
            second_page_fails: true,
            ..Faults::default()
        });
        assert_eq!(
            connector
                .devices(&linked.region, &linked.session)
                .unwrap_err(),
            AccountProblem::UnexpectedResponse
        );
    }
}

#[test]
fn outages_and_limits_are_told_apart() {
    let (service, connector) = start(account(Verification::None, false));
    service.set_faults(Faults {
        down: true,
        ..Faults::default()
    });
    assert_eq!(
        connector
            .sign_in(&installation(), None, &login(PASSWORD))
            .unwrap_err(),
        AccountProblem::Unreachable
    );
    service.set_faults(Faults {
        max_terminals: Some(0),
        ..Faults::default()
    });
    assert_eq!(
        connector
            .sign_in(&installation(), None, &login(PASSWORD))
            .unwrap_err(),
        AccountProblem::DeviceLimit
    );
}

#[test]
fn video_tickets_name_the_relay_and_reuse_the_relay_list() {
    let (service, connector) = start(account(Verification::None, false));
    let linked = linked(connector.sign_in(&installation(), None, &login(PASSWORD)));
    let ticket =
        |serial: &str, channel| connector.video(&linked.region, &linked.session, serial, channel);
    for channel in [2, 3] {
        let ticket = ticket("SIMQ10000001", channel).unwrap();
        assert_eq!((ticket.host.as_str(), ticket.port), ("127.0.0.1", 9));
        assert_eq!(ticket.channel, channel);
        assert_eq!(ticket.biz_url, "biz=1&sim=yes");
        assert!(ticket.loopback);
        assert!(service.issued_stream_token(ticket.token.expose()));
    }
    assert_eq!(service.calls("/v3/userdevices/v1/resources/pagelist"), 1);
    let gone = ticket("SIMQ10000001", 9).err().unwrap();
    assert_eq!(gone.device_problem(), DeviceProblem::StreamNotFound);
    service.set_faults(Faults {
        no_stream_tokens: true,
        ..Faults::default()
    });
    assert!(ticket("SIMQ10000001", 2).is_err());
    service.set_faults(Faults::default());
    service.expire_sessions();
    assert_eq!(
        ticket("SIMQ10000001", 2).err(),
        Some(VmsError::VendorAccount(AccountProblem::SignInRequired))
    );
}
