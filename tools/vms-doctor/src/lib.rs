//! `vms-doctor`: validates real cameras and recorders without touching the source. It asks
//! the tester what it needs, runs the hardware cases of the Easy Connect plan step by step
//! with the app's own adapters, and writes sanitized evidence.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod account;
pub mod advice;
pub mod cases;
pub mod device;
pub mod evidence;
pub mod profile;
pub mod scrub;
pub mod ui;

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use chrono::Utc;
use vms_domain::{AccountProvider, Vendor};
use vms_security::{DeviceCredential, SecretString};
use vms_simulator::account_service::{self, AccountService, Verification};
use vms_simulator::isapi::{IsapiConfig, IsapiServer};
use vms_simulator::vtm::{VtmConfig, VtmServer};
use vms_simulator::{SimConfig, SimServer};
use vms_vendors::{AccountLogin, EzvizFamilyConnector, InstallationId};

use cases::{Case, CaseRef, Expect, Run};
use device::{Plan, Target, has_web_port};
use evidence::{
    Answer, CheckRecord, Client, Commit, Folder, Network, Record, SCHEMA, Status, Verdict,
};
use scrub::SafeText;
use ui::{Asked, Ui};

/// The synthetic sign-in of the simulator. Loopback only, never a real device's.
pub const SIM_USER: &str = "admin";
pub const SIM_PASSWORD: &str = "sim-pass-123";
/// The synthetic vendor account of the simulator. The address can't exist.
pub const SIM_ACCOUNT: &str = "tester@example.invalid";
/// The verification code that opens the synthetic account's encrypted video.
pub const SIM_LABEL_CODE: &str = "SIMLAB";

/// Ports of the loopback simulator a `--simulate` run talks to. Every record of such a run
/// is stamped `simulated` and never counts as hardware evidence.
#[derive(Clone, Copy)]
pub struct Simulated {
    pub web_port: u16,
    pub video_port: u16,
    pub account_port: u16,
}

/// The loopback simulator: a recorder web API (Hikvision ISAPI and Dahua CGI), RTSP video and
/// a vendor account service with its video relay.
pub struct Lab {
    _video: SimServer,
    _web: IsapiServer,
    _accounts: AccountService,
    _relay: VtmServer,
    pub ports: Simulated,
}

pub fn start_lab() -> Result<Lab, String> {
    let video = SimServer::start(&SimConfig {
        port: 0,
        cameras: 2,
        width: 640,
        height: 360,
        credentials: Some((SIM_USER.into(), SIM_PASSWORD.into())),
        ..SimConfig::default()
    })?;
    let web = IsapiServer::start(IsapiConfig {
        port: 0,
        cameras: 2,
        username: SIM_USER.into(),
        password: SIM_PASSWORD.into(),
    })?;
    let relay = sim_relay()?;
    let accounts = AccountService::start(vec![sim_account()], relay.port)?;
    Ok(Lab {
        ports: Simulated {
            web_port: web.port,
            video_port: video.port,
            account_port: accounts.port,
        },
        _video: video,
        _web: web,
        _accounts: accounts,
        _relay: relay,
    })
}

/// The synthetic vendor relay. Its video is encrypted with [`SIM_LABEL_CODE`].
pub fn sim_relay() -> Result<VtmServer, String> {
    VtmServer::start(VtmConfig {
        code: Some(SIM_LABEL_CODE.into()),
        ..VtmConfig::default()
    })
}

/// A synthetic account with one recorder of two cameras, whose sign-in wants an emailed code.
pub fn sim_account() -> account_service::Account {
    let channel = |number| account_service::Channel {
        number,
        name: format!("Synthetic camera {number}"),
    };
    account_service::Account {
        username: SIM_ACCOUNT.into(),
        password: SIM_PASSWORD.into(),
        user_id: "synthetic-user".into(),
        host: "apiieu.ezvizlife.com".into(),
        verification: Verification::Email,
        image_check: false,
        devices: vec![account_service::Device {
            serial: "SYN000001".into(),
            name: "Synthetic recorder".into(),
            online: true,
            local_ip: None,
            channels: vec![channel(1), channel(2)],
        }],
    }
}

/// Runs `case` with the tester, then saves its record and the summary. None when the
/// input ended before the run was complete: nothing is saved then.
pub fn run_case(
    ui: &mut dyn Ui,
    folder: &Folder,
    case: &'static Case,
    sim: Option<Simulated>,
) -> io::Result<Option<(Record, PathBuf)>> {
    ui.say(&format!("\n== {} {} ==", case.id, case.title));
    ui.say(&format!("Before you start: {}", case.prepare));
    ui.say(&format!("Expected: {}", case.expected));
    if sim.is_some() {
        ui.say("Simulated run. It is stamped simulated and never counts as hardware evidence.");
    }
    let asked = match case.run {
        Run::Device { methods, expect } => device_case(ui, case, methods, expect, sim),
        Run::Guided { device } => guided_case(ui, case, device, sim),
        Run::Account => account_case(ui, case, &folder.installation()?, sim),
    };
    let Ok((mut record, serial)) = asked else {
        ui.say("Input ended. Nothing was saved.");
        return Ok(None);
    };
    record.device = serial.map(|s| folder.tag(&s)).transpose()?;
    let path = folder.save(&record)?;
    ui.say(&format!(
        "\nResult: {}. Saved {} and updated {}.",
        record.result.label(),
        path.display(),
        evidence::SUMMARY
    ));
    Ok(Some((record, path)))
}

fn record(case: &'static Case, sim: Option<Simulated>, client: Client, network: Network) -> Record {
    Record {
        schema: SCHEMA,
        case: CaseRef(case),
        at: Utc::now(),
        simulated: sim.is_some(),
        commit: Commit::built(),
        os: SafeText::new(&format!(
            "{} {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )),
        client,
        brand: None,
        region: None,
        kind: None,
        model: None,
        firmware: None,
        device: None,
        method: None,
        network,
        channels_found: None,
        channels_expected: None,
        first_picture: None,
        playback: None,
        reconnect: None,
        restart: None,
        path: None,
        sign_ins: 0,
        steps: Vec::new(),
        checks: Vec::new(),
        result: Verdict::NotRun,
        failure: None,
        note: None,
    }
}

fn brand(ui: &mut dyn Ui, case: &Case) -> Asked<Vendor> {
    let account = matches!(case.run, Run::Guided { device: false } | Run::Account);
    ui::choice(ui, "Brand:", case.brands, |b| {
        if account {
            format!("{} ({})", cases::account(b), b.label())
        } else {
            b.label().to_string()
        }
    })
}

fn network(ui: &mut dyn Ui, sim: Option<Simulated>) -> Asked<Network> {
    match sim {
        Some(_) => Ok(Network::Loopback),
        None => ui::choice(
            ui,
            "Network between this computer and the device:",
            &Network::ASKED,
            |n| n.label().to_string(),
        ),
    }
}

/// Whether `method` can reach a device of `brand`.
fn fits(method: Vendor, brand: Vendor) -> bool {
    match method {
        Vendor::Onvif | Vendor::GenericRtsp => true,
        Vendor::DahuaEasy4ip => brand == Vendor::Dahua,
        method => method == brand,
    }
}

fn device_case(
    ui: &mut dyn Ui,
    case: &'static Case,
    methods: &[Vendor],
    expect: Expect,
    sim: Option<Simulated>,
) -> Asked<(Record, Option<String>)> {
    let brand = brand(ui, case)?;
    let methods: Vec<Vendor> = methods
        .iter()
        .copied()
        .filter(|m| fits(*m, brand))
        .collect();
    let method = ui::choice(ui, "Connect with:", &methods, |m| m.label().to_string())?;
    let network = network(ui, sim)?;
    let p2p = method.uses_p2p();
    if p2p && !vms_vendors::p2p_available() {
        ui.say(
            "\nNOT RUN. This computer has no P2P service profile, so neither this tool nor the \
             app can open a P2P session here. Test the device on its local network or through a \
             site gateway, or run this case on a computer with a P2P service profile.",
        );
        let mut r = record(case, sim, Client::Doctor, network);
        r.brand = Some(brand);
        r.method = Some(method);
        r.failure = Some(SafeText::new("No P2P service profile on this computer."));
        return Ok((r, None));
    }
    let host = if p2p {
        ui::text(ui, "Serial number from the device label", None)?
    } else {
        ui::text(
            ui,
            "Address of the device (IP address or host name)",
            sim.map(|_| "127.0.0.1"),
        )?
    };
    let web_port = if has_web_port(method) {
        let default = sim.map_or(80, |s| s.web_port);
        ui::number(ui, "Web port", u32::from(default), (1, 65535))? as u16
    } else {
        0
    };
    let video_port = if p2p {
        554
    } else {
        let default = sim.map_or(554, |s| s.video_port);
        ui::number(ui, "Video (RTSP) port", u32::from(default), (1, 65535))? as u16
    };
    let rtsp_path = if method == Vendor::GenericRtsp {
        loop {
            let path = ui::text(
                ui,
                "RTSP path of the main stream, as in /Streaming/Channels/101",
                sim.map(|_| "/ch1/main"),
            )?;
            if vms_domain::validate_rtsp_path(&path).is_ok() {
                break Some(path);
            }
            ui.say("  Type only the path, starting with /, without address or password.");
        }
    } else {
        None
    };
    let username = if method == Vendor::Ezviz {
        "admin".to_string()
    } else {
        ui::text(ui, "Username", Some("admin"))?
    };
    if expect == Expect::Refusal {
        ui.say("Type a wrong password on purpose. It is sent once.");
    }
    let password = ui::secret(
        ui,
        match method {
            Vendor::Ezviz => "Verification code from the camera label (hidden)",
            Vendor::Imou => "Device password or safety code (hidden)",
            _ => "Device password (hidden)",
        },
    )?;
    let plan = if expect == Expect::Picture {
        let expected_channels = ui::number(ui, "How many channels do you expect", 1, (1, 256))?;
        let channel = ui::number(ui, "Channel to play", 1, (1, 256))?;
        let minutes = ui::minutes(ui, "Minutes of steady playback", 5.0)?;
        Plan {
            expect,
            expected_channels,
            channel,
            playback: Duration::from_secs_f64(minutes * 60.0),
        }
    } else {
        Plan {
            expect,
            expected_channels: 0,
            channel: 1,
            playback: Duration::ZERO,
        }
    };
    let target = Target {
        method,
        host,
        web_port,
        video_port,
        rtsp_path,
        credential: DeviceCredential { username, password },
    };
    let outcome = device::run(ui, &target, &plan);

    let known = [
        target.host.as_str(),
        target.credential.username.as_str(),
        target.credential.password.expose(),
        target.rtsp_path.as_deref().unwrap_or_default(),
        outcome.serial.as_deref().unwrap_or_default(),
    ];
    let checks = checks(ui, case, &known)?;
    ui.say("\nAnything else to record about this run?");
    let note = ui::note(ui, &known)?;

    let count = |s: Status| outcome.steps.iter().filter(|r| r.status == s).count();
    let answered = |a: Answer| checks.iter().filter(|c| c.answer == a).count();
    let mut failure = outcome.failure.clone();
    let result = match expect {
        Expect::Refusal if outcome.refused && outcome.sign_ins == 1 => {
            failure = Some(format!(
                "Refused as expected after {} sign-in. No retry, no other adapter.",
                outcome.sign_ins
            ));
            Verdict::of(
                1 + answered(Answer::Pass),
                answered(Answer::Fail),
                answered(Answer::NotRun),
            )
        }
        Expect::Refusal if outcome.accepted => {
            failure = Some("The device accepted the password. Run N2 with a wrong one.".into());
            Verdict::NotRun
        }
        _ => Verdict::of(
            count(Status::Pass) + answered(Answer::Pass),
            count(Status::Fail) + answered(Answer::Fail),
            count(Status::NotRun) + answered(Answer::NotRun),
        ),
    };
    let serial = outcome
        .serial
        .clone()
        .or_else(|| p2p.then(|| target.host.clone()));
    let safe = |t: &Option<String>| t.as_deref().map(|t| SafeText::without(t, &known));
    let mut r = record(case, sim, Client::Doctor, network);
    r.brand = Some(brand);
    r.kind = outcome.kind;
    r.model = safe(&outcome.model);
    r.firmware = safe(&outcome.firmware);
    r.method = Some(method);
    r.channels_found = outcome.channels_found;
    r.channels_expected = (expect == Expect::Picture).then_some(plan.expected_channels);
    r.first_picture = outcome.first_picture;
    r.playback = outcome.playback;
    r.reconnect = outcome.reconnect;
    r.restart = outcome.restart;
    r.path = outcome.path;
    r.sign_ins = outcome.sign_ins;
    r.steps = outcome.steps;
    r.checks = checks;
    r.result = result;
    r.failure = safe(&failure);
    r.note = note;
    Ok((r, serial))
}

fn account_case(
    ui: &mut dyn Ui,
    case: &'static Case,
    installation: &InstallationId,
    sim: Option<Simulated>,
) -> Asked<(Record, Option<String>)> {
    let brand = brand(ui, case)?;
    let provider = match brand {
        Vendor::Hikvision => AccountProvider::HikConnect,
        _ => AccountProvider::Ezviz,
    };
    let network = network(ui, sim)?;
    ui.say(&format!(
        "\nThis signs in to {provider} with the service its own app uses. No real account has \
         proven it here yet.\n\
         The username and password go only to the vendor and are not saved. The vendor may \
         send a one-time code,\n\
         and may list this computer as \"Unified VMS\" among the account's devices.\n\
         The vendor's terms may not allow other software than its own app. That is the account \
         owner's decision."
    ));
    let mut r = record(case, sim, Client::Doctor, network);
    r.brand = Some(brand);
    if !ui::text(ui, "Type yes to sign in", Some("no"))?.eq_ignore_ascii_case("yes") {
        return Ok((r, None));
    }
    let login = AccountLogin {
        username: SecretString::new(ui::text(ui, "Account email, phone or name", None)?),
        password: ui::secret(ui, "Account password (hidden)")?,
    };
    let expected_channels = ui::number(ui, "How many cameras does the app show", 1, (1, 2000))?;
    let minutes = ui::minutes(ui, "Minutes of steady playback", 5.0)?;
    let connector = match sim {
        Some(sim) => EzvizFamilyConnector::on_loopback(provider, sim.account_port),
        None => EzvizFamilyConnector::new(provider),
    };
    let plan = account::Plan {
        expected_channels,
        playback: Duration::from_secs_f64(minutes * 60.0),
    };
    let found = account::run(ui, &connector, installation, &login, &plan)?;

    let mut known = vec![login.username.expose(), login.password.expose()];
    known.extend(found.private.iter().map(String::as_str));
    let checks = checks(ui, case, &known)?;
    ui.say("\nAnything else to record about this run?");
    let note = ui::note(ui, &known)?;

    let outcome = found.outcome;
    let count = |s: Status| outcome.steps.iter().filter(|r| r.status == s).count();
    let answered = |a: Answer| checks.iter().filter(|c| c.answer == a).count();
    r.result = Verdict::of(
        count(Status::Pass) + answered(Answer::Pass),
        count(Status::Fail) + answered(Answer::Fail),
        count(Status::NotRun) + answered(Answer::NotRun),
    );
    r.region = found.region;
    r.channels_found = outcome.channels_found;
    r.channels_expected = Some(expected_channels);
    r.first_picture = outcome.first_picture;
    r.playback = outcome.playback;
    r.reconnect = outcome.reconnect;
    r.path = outcome.path;
    r.sign_ins = outcome.sign_ins;
    r.steps = outcome.steps;
    r.failure = outcome.failure.map(|f| SafeText::without(&f, &known));
    r.checks = checks;
    r.note = note;
    Ok((r, outcome.serial))
}

fn guided_case(
    ui: &mut dyn Ui,
    case: &'static Case,
    device: bool,
    sim: Option<Simulated>,
) -> Asked<(Record, Option<String>)> {
    let brand = brand(ui, case)?;
    let client = ui::choice(ui, "Client used:", &Client::ASKED, |c| {
        c.label().to_string()
    })?;
    let network = network(ui, sim)?;
    let (model, firmware) = if device {
        let optional = |ui: &mut dyn Ui, prompt| {
            ui::text(ui, prompt, Some("")).map(|t| (!t.is_empty()).then(|| SafeText::new(&t)))
        };
        (
            optional(ui, "Model, optional")?,
            optional(ui, "Firmware version, optional")?,
        )
    } else {
        (None, None)
    };
    let checks = checks(ui, case, &[])?;
    let answered = |a: Answer| checks.iter().filter(|c| c.answer == a).count();
    let mut r = record(case, sim, client, network);
    r.brand = Some(brand);
    r.model = model;
    r.firmware = firmware;
    r.result = Verdict::of(
        answered(Answer::Pass),
        answered(Answer::Fail),
        answered(Answer::NotRun),
    );
    r.checks = checks;
    Ok((r, None))
}

/// Shows each check of the case and records the tester's answer and note.
fn checks(ui: &mut dyn Ui, case: &Case, known: &[&str]) -> Asked<Vec<CheckRecord>> {
    let mut records = Vec::new();
    for (n, check) in (1..).zip(case.checks) {
        ui.say(&format!(
            "\nCheck {n} of {}: {}",
            case.checks.len(),
            check.instruction
        ));
        ui.say(&format!("Expected: {}", check.expected));
        let answer = ui::answer(ui)?;
        let note = ui::note(ui, known)?;
        records.push(CheckRecord {
            check: n,
            answer,
            note,
        });
    }
    Ok(records)
}
