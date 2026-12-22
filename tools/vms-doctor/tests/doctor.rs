//! The tool's core driven with scripted answers against the loopback simulator, the way a
//! tester drives it at the prompt. No real hardware: these runs are stamped simulated.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::VecDeque;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use vms_doctor::cases::find;
use vms_doctor::evidence::{
    Answer, Client, Commit, ExportError, Folder, Record, Status, Step, Verdict, VideoPath, is_done,
    status,
};
use vms_doctor::profile;
use vms_doctor::scrub::SafeText;
use vms_doctor::ui::Ui;
use vms_doctor::{
    SIM_ACCOUNT, SIM_LABEL_CODE, SIM_PASSWORD, SIM_USER, Simulated, run_case, sim_account,
    sim_relay,
};
use vms_domain::{AccountProblem, CredentialRef, DeviceProblem, Vendor};
use vms_security::{MemorySecretStore, SecretStore, SecretString};
use vms_simulator::account_service::{self, AccountService, Verification};
use vms_simulator::isapi::{IsapiConfig, IsapiServer};
use vms_simulator::{SimConfig, SimServer};

enum Said {
    Text(&'static str),
    Secret(&'static str),
}

/// Answers prompts from a script and keeps everything the tool printed.
struct Script {
    answers: VecDeque<Said>,
    out: Vec<String>,
}

impl Script {
    fn new(answers: impl IntoIterator<Item = Said>) -> Self {
        Self {
            answers: answers.into_iter().collect(),
            out: Vec::new(),
        }
    }

    fn printed(&self) -> String {
        self.out.join("\n")
    }
}

impl Ui for Script {
    fn say(&mut self, text: &str) {
        self.out.push(text.to_string());
    }

    fn ask(&mut self, prompt: &str) -> Option<String> {
        self.out.push(prompt.to_string());
        match self.answers.pop_front()? {
            Said::Text(t) => Some(t.to_string()),
            Said::Secret(_) => panic!("a password was asked as plain text: {prompt}"),
        }
    }

    fn ask_secret(&mut self, prompt: &str) -> Option<SecretString> {
        self.out.push(prompt.to_string());
        match self.answers.pop_front()? {
            Said::Secret(s) => Some(SecretString::new(s)),
            Said::Text(t) => panic!("{t:?} answered a hidden prompt: {prompt}"),
        }
    }
}

use Said::{Secret, Text};

fn video(cameras: u32) -> SimServer {
    vms_media::init().unwrap();
    SimServer::start(&SimConfig {
        port: 0,
        cameras,
        width: 320,
        height: 180,
        credentials: Some((SIM_USER.into(), SIM_PASSWORD.into())),
        ..SimConfig::default()
    })
    .unwrap()
}

fn web(cameras: u32) -> IsapiServer {
    IsapiServer::start(IsapiConfig {
        port: 0,
        cameras,
        username: SIM_USER.into(),
        password: SIM_PASSWORD.into(),
    })
    .unwrap()
}

fn sim(web: &IsapiServer, video: &SimServer) -> Option<Simulated> {
    Some(Simulated {
        web_port: web.port,
        video_port: video.port,
        account_port: 0,
    })
}

/// A run that only has the synthetic account service.
fn account_sim(accounts: &AccountService) -> Option<Simulated> {
    Some(Simulated {
        web_port: 0,
        video_port: 0,
        account_port: accounts.port,
    })
}

/// EZVIZ, the consent, the synthetic account, two expected cameras and a short playback.
fn account_answers(password: &'static str) -> Vec<Said> {
    vec![
        Text("1"),
        Text("yes"),
        Text(SIM_ACCOUNT),
        Secret(password),
        Text("2"),
        Text("0.05"),
    ]
}

/// Address, web and video port as offered, the default username, then `password`.
fn sign_in(password: &'static str) -> Vec<Said> {
    vec![Text(""), Text(""), Text(""), Text(""), Secret(password)]
}

fn run(script: &mut Script, folder: &Folder, case: &str, sim: Option<Simulated>) -> Record {
    let (record, path) = run_case(script, folder, find(case).unwrap(), sim)
        .unwrap()
        .unwrap_or_else(|| panic!("the run ended early:\n{}", script.printed()));
    let saved: Record = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(saved, record);
    record
}

fn status_of(record: &Record, step: Step) -> Status {
    record
        .steps
        .iter()
        .find(|s| s.step == step)
        .unwrap_or_else(|| panic!("no {step:?} in {:?}", record.steps))
        .status
}

/// Every file the folder holds, salt and exports included, as text.
fn all_text(dir: &Path) -> String {
    let mut text = String::new();
    for entry in walk(dir) {
        text.push_str(&std::fs::read_to_string(entry).unwrap());
    }
    text
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[test]
fn a_recorder_passes_every_step_and_counts_only_as_simulated() {
    let (web, video) = (web(2), video(2));
    let dir = tempfile::tempdir().unwrap();
    let folder = Folder::new(dir.path());
    let mut script = Script::new(sign_in(SIM_PASSWORD).into_iter().chain([
        Text("2"),
        Text("2"),
        Text("0.05"),
        Text("p"),
        Text(""),
        Text(""),
    ]));

    let record = run(&mut script, &folder, "H1", sim(&web, &video));

    assert_eq!(record.result, Verdict::Pass, "{}", script.printed());
    assert!(record.simulated);
    assert!(
        record.steps.iter().all(|s| s.status == Status::Pass),
        "{:?}",
        record.steps
    );
    assert_eq!(
        (record.channels_found, record.channels_expected),
        (Some(2), Some(2))
    );
    let picture = record.first_picture.unwrap();
    assert_eq!((picture.width, picture.height), (320, 180));
    let playback = record.playback.unwrap();
    assert!(playback.passed && playback.frames > 0 && playback.gaps == 0);
    assert!(record.reconnect.unwrap().passed && record.restart.unwrap().passed);
    assert_eq!(record.model.unwrap().as_str(), "SIM-NVR");
    assert_eq!(record.checks[0].answer, Answer::Pass);
    for step in ["Step 1 of 11: The address answers", "PASS in"] {
        assert!(script.printed().contains(step), "{step}");
    }

    let summary = std::fs::read_to_string(dir.path().join("summary.md")).unwrap();
    let (hardware, simulated) = summary
        .split_once("## Simulated runs (not hardware evidence)")
        .unwrap();
    assert!(!hardware.contains("| 2/2 |") && simulated.contains("| 2/2 |"));
    assert!(hardware.contains("| H1 | Hikvision recorder on the local network | open |"));
    assert!(!is_done(find("H1").unwrap(), &folder.records().unwrap()));
}

#[test]
fn a_wrong_password_is_sent_once_and_the_run_stops() {
    let (web, video) = (web(1), video(1));
    let dir = tempfile::tempdir().unwrap();
    let folder = Folder::new(dir.path());
    let mut script = Script::new(sign_in("wrong-pass-1").into_iter().chain([
        Text("2"),
        Text("1"),
        Text("1"),
        Text("n"),
        Text(""),
        Text(""),
    ]));

    let record = run(&mut script, &folder, "H1", sim(&web, &video));

    assert_eq!(web.credentialed_requests(), 1, "never retried");
    assert_eq!(record.sign_ins, 1);
    assert_eq!(record.result, Verdict::Fail);
    let refused = record
        .steps
        .iter()
        .find(|s| s.step == Step::SignIn)
        .unwrap();
    assert_eq!(
        refused.problem,
        Some(DeviceProblem::CredentialsRejected { tries_left: None })
    );
    for step in [Step::Identity, Step::FirstPicture, Step::Restart] {
        assert_eq!(status_of(&record, step), Status::NotRun);
    }
    let printed = script.printed();
    assert!(
        printed.contains("Sign-ins sent with it: 1. The run stops here. It does not retry"),
        "{printed}"
    );
    assert!(printed.contains("not the Hik-Connect account password"));

    // N2 expects exactly this, on any brand the tester picks.
    let web = self::web(1);
    let mut script = Script::new(
        [Text("1"), Text("1")]
            .into_iter()
            .chain(sign_in("wrong-pass-2"))
            .chain([Text("p"), Text(""), Text("")]),
    );
    let record = run(&mut script, &folder, "N2", sim(&web, &video));
    assert_eq!(web.credentialed_requests(), 1);
    assert_eq!(record.result, Verdict::Pass, "{}", script.printed());
    assert_eq!(record.brand, Some(Vendor::Hikvision));
    assert_eq!(record.steps.last().unwrap().step, Step::SignIn);
}

#[test]
fn a_closed_web_port_stops_before_any_password_is_sent() {
    let (web, video) = (web(1), video(1));
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let port = Box::leak(closed.to_string().into_boxed_str());
    let dir = tempfile::tempdir().unwrap();
    let mut script = Script::new([
        Text(""),
        Text(port),
        Text(""),
        Text(""),
        Secret(SIM_PASSWORD),
        Text("1"),
        Text("1"),
        Text("1"),
        Text("n"),
        Text(""),
        Text(""),
    ]);

    let record = run(
        &mut script,
        &Folder::new(dir.path()),
        "H1",
        sim(&web, &video),
    );

    assert_eq!(status_of(&record, Step::Address), Status::Pass);
    let step = record
        .steps
        .iter()
        .find(|s| s.step == Step::WebPort)
        .unwrap();
    assert_eq!(
        (step.status, step.problem.clone()),
        (Status::Fail, Some(DeviceProblem::Refused))
    );
    assert_eq!(status_of(&record, Step::SignIn), Status::NotRun);
    assert_eq!((record.sign_ins, web.credentialed_requests()), (0, 0));
    assert_eq!(record.result, Verdict::Fail);
    assert!(script.printed().contains("Next: Check the HTTP port"));
}

#[test]
fn an_offline_channel_is_listed_but_shows_no_picture() {
    // The recorder lists three cameras; the third has no video.
    let (web, video) = (web(3), video(2));
    let dir = tempfile::tempdir().unwrap();
    let mut script = Script::new(sign_in(SIM_PASSWORD).into_iter().chain([
        Text("3"),
        Text("3"),
        Text("1"),
        Text("p"),
        Text(""),
        Text(""),
    ]));

    let record = run(
        &mut script,
        &Folder::new(dir.path()),
        "H1",
        sim(&web, &video),
    );

    assert_eq!(status_of(&record, Step::Channels), Status::Pass);
    assert_eq!(record.channels_found, Some(3));
    let picture = record
        .steps
        .iter()
        .find(|s| s.step == Step::FirstPicture)
        .unwrap();
    assert_eq!(
        (picture.status, picture.problem.clone()),
        (Status::Fail, Some(DeviceProblem::StreamNotFound)),
        "{}",
        script.printed()
    );
    assert_eq!(status_of(&record, Step::Playback), Status::NotRun);
    assert_eq!(record.result, Verdict::Fail);
    assert!(script.printed().contains("Next: Pick another channel"));
}

/// A loopback relay to the video port that can drop its connections, like a network cut.
struct Relay {
    port: u16,
    down: Arc<AtomicBool>,
    open: Arc<Mutex<Vec<TcpStream>>>,
}

impl Relay {
    fn to(upstream: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let down = Arc::new(AtomicBool::new(false));
        let open = Arc::new(Mutex::new(Vec::new()));
        let (cut, streams) = (down.clone(), open.clone());
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                if cut.load(Ordering::SeqCst) {
                    continue;
                }
                let Ok(server) = TcpStream::connect(("127.0.0.1", upstream)) else {
                    continue;
                };
                let mut streams = streams.lock().unwrap();
                streams.extend([client.try_clone().unwrap(), server.try_clone().unwrap()]);
                pipe(client.try_clone().unwrap(), server.try_clone().unwrap());
                pipe(server, client);
            }
        });
        Self { port, down, open }
    }

    /// Drops every connection and refuses new ones for `outage`.
    fn cut(&self, outage: Duration) {
        self.down.store(true, Ordering::SeqCst);
        for stream in self.open.lock().unwrap().drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
        std::thread::sleep(outage);
        self.down.store(false, Ordering::SeqCst);
    }
}

fn pipe(mut from: TcpStream, mut to: TcpStream) {
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut from, &mut to);
        let _ = to.shutdown(Shutdown::Both);
    });
}

#[test]
fn interrupted_playback_records_the_gap_and_the_reconnect() {
    let (web, video) = (web(1), video(1));
    let relay = Arc::new(Relay::to(video.port));
    let ports = Some(Simulated {
        web_port: web.port,
        video_port: relay.port,
        account_port: 0,
    });
    let network = relay.clone();
    let cut = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(6));
        network.cut(Duration::from_secs(2));
    });
    let dir = tempfile::tempdir().unwrap();
    let mut script = Script::new(sign_in(SIM_PASSWORD).into_iter().chain([
        Text("1"),
        Text("1"),
        Text("0.3"),
        Text("p"),
        Text(""),
        Text(""),
    ]));

    let record = run(&mut script, &Folder::new(dir.path()), "H1", ports);
    cut.join().unwrap();

    assert_eq!(status_of(&record, Step::FirstPicture), Status::Pass);
    let playback = record.playback.unwrap();
    assert!(!playback.passed, "{}", script.printed());
    assert!(
        playback.gaps >= 1 && playback.longest_gap_ms >= 2000 && playback.reconnects >= 1,
        "{playback:?}"
    );
    assert_eq!(status_of(&record, Step::Playback), Status::Fail);
    assert!(record.reconnect.unwrap().passed && record.restart.unwrap().passed);
    assert_eq!(record.result, Verdict::Fail);
    assert!(
        script
            .printed()
            .contains("Next: Gaps and reconnects point at the network")
    );
}

#[test]
fn no_secret_typed_or_seen_reaches_any_file() {
    let (web, video) = (web(1), video(1));
    let dir = tempfile::tempdir().unwrap();
    let folder = Folder::new(dir.path());
    let leaky = "pw sim-pass-123 at 192.168.1.64 rtsp://admin:sim-pass-123@10.0.0.5/ch1 \
                 budi@example.com 5E02B4DPAZ12345 call 081234567890 via kamera.ddns.net";
    let mut script = Script::new(sign_in(SIM_PASSWORD).into_iter().chain([
        Text("1"),
        Text("1"),
        Text("0.05"),
        Text("f"),
        Text(leaky),
        Text(leaky),
    ]));
    let record = run(&mut script, &folder, "H1", sim(&web, &video));
    assert_eq!(
        record.note.unwrap().as_str(),
        "pw [removed] at [address] [url] [email] [serial] call [number] via [address]"
    );

    // A device is known only by its salted tag.
    let tag = folder.tag("5E02B4DPAZ12345").unwrap();
    assert_eq!(folder.tag(" 5e02b4dpaz12345 ").unwrap(), tag);
    let elsewhere = tempfile::tempdir().unwrap();
    let other = Folder::new(elsewhere.path());
    assert_ne!(
        other.tag("5E02B4DPAZ12345").unwrap(),
        tag,
        "a new folder has its own salt"
    );

    folder.export().unwrap();
    let text = all_text(dir.path()).to_ascii_lowercase();
    for secret in [
        SIM_PASSWORD,
        "admin",
        "127.0.0.1",
        "192.168.1.64",
        "10.0.0.5",
        "budi@example.com",
        "5e02b4dpaz12345",
        "081234567890",
        "kamera.ddns.net",
        "rtsp://",
        "/streaming/channels",
    ] {
        assert!(!text.contains(secret), "{secret} reached a file");
    }
}

/// A guided account case answered `answer` for `brand` (1 to 4) on the web client.
fn account_run(
    folder: &Folder,
    brand: &'static str,
    answer: &'static str,
    simulated: bool,
) -> Record {
    let network = (!simulated).then_some(Text("1"));
    let mut script = Script::new(
        [Text(brand), Text("3")]
            .into_iter()
            .chain(network)
            .chain([Text(answer), Text("callback opened twice")]),
    );
    let sim = simulated.then_some(Simulated {
        web_port: 1,
        video_port: 1,
        account_port: 0,
    });
    run(&mut script, folder, "A1", sim)
}

#[test]
fn a_guided_case_records_the_answers_and_simulated_runs_never_close_it() {
    let dir = tempfile::tempdir().unwrap();
    let folder = Folder::new(dir.path());
    let case = find("A1").unwrap();

    let failed = account_run(&folder, "2", "f", false);
    assert_eq!(failed.result, Verdict::Fail);
    assert_eq!(
        (failed.brand, failed.client),
        (Some(Vendor::Dahua), Client::Web)
    );
    assert_eq!(
        failed.checks[0].note.as_ref().unwrap().as_str(),
        "callback opened twice"
    );

    for brand in ["1", "2", "3", "4"] {
        account_run(&folder, brand, "p", true);
    }
    let records = folder.records().unwrap();
    assert!(!is_done(case, &records));
    assert_eq!(status(case, &records), "last run fail");

    for brand in ["1", "2", "3"] {
        account_run(&folder, brand, "p", false);
    }
    let records = folder.records().unwrap();
    assert_eq!(
        status(case, &records),
        "last run pass, still needed: Imou Life"
    );
    account_run(&folder, "4", "p", false);
    assert!(is_done(case, &folder.records().unwrap()));
}

#[test]
fn export_checks_every_file_and_leaves_the_salt_behind() {
    let dir = tempfile::tempdir().unwrap();
    let folder = Folder::new(dir.path());
    account_run(&folder, "1", "p", true);
    folder.tag("ABC1234567").unwrap();
    let salt = std::fs::read_to_string(dir.path().join(".device-salt")).unwrap();

    let (bundle, path) = folder.export().unwrap();
    assert_eq!(bundle.records.len(), 1);
    assert!(bundle.records[0].simulated);
    let shared = std::fs::read_to_string(path).unwrap();
    assert!(!shared.contains(salt.trim()));
    assert!(shared.contains("Simulated runs (not hardware evidence)"));

    let record = walk(dir.path())
        .into_iter()
        .find(|p| p.extension().is_some_and(|e| e == "json") && p.parent() == Some(dir.path()))
        .unwrap();
    let original = std::fs::read_to_string(&record).unwrap();
    let refused = |folder: &Folder| match folder.export() {
        Err(ExportError::Refused { file, .. }) => file,
        other => panic!("export went ahead: {other:?}"),
    };

    let edited = original.replace("callback opened twice", "camera at 192.168.1.64");
    std::fs::write(&record, edited).unwrap();
    assert!(refused(&folder).ends_with(".json"));

    let extra = original.replacen("{", "{\n  \"password\": \"hunter2\",", 1);
    std::fs::write(&record, extra).unwrap();
    assert!(refused(&folder).ends_with(".json"));

    std::fs::write(&record, &original).unwrap();
    let summary = dir.path().join("summary.md");
    let clean = std::fs::read_to_string(&summary).unwrap();
    std::fs::write(&summary, format!("{clean}\nserial 5E02B4DPAZ12345\n")).unwrap();
    assert_eq!(refused(&folder), "summary.md");

    std::fs::write(&summary, clean).unwrap();
    std::fs::write(dir.path().join("label.jpg"), b"photo").unwrap();
    assert_eq!(refused(&folder), "label.jpg");
    std::fs::remove_file(dir.path().join("label.jpg")).unwrap();
    folder.export().unwrap();
}

/// The commit is checked as a commit when its record is read. Its digits must not pass for
/// a serial number afterwards.
#[test]
fn a_build_whose_commit_looks_like_a_number_can_still_be_exported() {
    for commit in ["a194297", "1942970-dirty", "5e02b4d45123"] {
        let dir = tempfile::tempdir().unwrap();
        let folder = Folder::new(dir.path());
        let mut record = account_run(&folder, "1", "p", true);
        record.commit = Commit::parse(commit).unwrap();
        folder.save(&record).unwrap();

        let (bundle, _) = folder.export().unwrap();
        assert!(bundle.summary.contains(commit));

        let summary = dir.path().join("summary.md");
        let clean = std::fs::read_to_string(&summary).unwrap();
        std::fs::write(&summary, format!("{clean}\n{commit} serial 1942971\n")).unwrap();
        assert!(folder.export().is_err(), "{commit}");
    }
}

#[test]
fn a_run_with_a_long_note_can_still_be_exported() {
    let dir = tempfile::tempdir().unwrap();
    let folder = Folder::new(dir.path());
    let mut record = account_run(&folder, "1", "p", true);
    record.note = Some(SafeText::new(&"the picture froze ".repeat(40)));
    folder.save(&record).unwrap();
    folder.export().unwrap();
}

/// The rest of an account run after the password: the emailed code, the first camera, its
/// label code, then the check and notes.
fn watch_answers(label: &'static str) -> Vec<Said> {
    vec![
        Secret(account_service::CODE),
        Text("1"),
        Secret(label),
        Text("p"),
        Text(""),
        Text("Synthetic recorder of tester@example.invalid"),
    ]
}

#[test]
fn an_account_goes_from_sign_in_to_a_picture_and_is_signed_out() {
    vms_media::init().unwrap();
    let relay = sim_relay().unwrap();
    let accounts = AccountService::start(vec![sim_account()], relay.port).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let folder = Folder::new(dir.path());
    let answers = account_answers(SIM_PASSWORD).into_iter();
    let mut script = Script::new(answers.chain(watch_answers(SIM_LABEL_CODE)));

    let record = run(&mut script, &folder, "S1", account_sim(&accounts));

    assert_eq!(record.result, Verdict::Pass, "{}", script.printed());
    assert_eq!(record.steps.len(), 7);
    assert_eq!(
        (record.channels_found, record.channels_expected),
        (Some(2), Some(2))
    );
    assert_eq!(record.region.unwrap().as_str(), "IEU");
    assert_eq!(record.first_picture.unwrap().width, 640);
    assert!(record.reconnect.unwrap().passed);
    let path = record.path.unwrap();
    assert!(
        matches!(&path, VideoPath::AccountRelay { container: Some(c), codec: Some(v), encryption: Some(_), .. }
            if c.as_str() == "mpeg_ps" && v.as_str() == "h264"),
        "{path:?}"
    );
    let saved = serde_json::to_string(&path).unwrap();
    assert_eq!(serde_json::from_str::<VideoPath>(&saved).unwrap(), path);
    assert_eq!(
        relay.requests().len(),
        2,
        "the reconnect asked for a new stream"
    );
    assert_eq!(accounts.open_sessions(), 0);
    folder.export().unwrap();
    let text = all_text(dir.path());
    for private in [
        SIM_ACCOUNT,
        SIM_PASSWORD,
        SIM_LABEL_CODE,
        account_service::CODE,
        "Synthetic recorder",
        "Synthetic camera",
        "SYN000001",
    ] {
        assert!(!text.contains(private), "{private} reached a file");
    }
}

#[test]
fn a_wrong_label_code_fails_the_picture_and_still_signs_out() {
    vms_media::init().unwrap();
    let relay = sim_relay().unwrap();
    let accounts = AccountService::start(vec![sim_account()], relay.port).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let folder = Folder::new(dir.path());
    let answers = account_answers(SIM_PASSWORD).into_iter();
    let mut script = Script::new(answers.chain(watch_answers("WRONGC")));

    let record = run(&mut script, &folder, "S1", account_sim(&accounts));

    assert_eq!(record.result, Verdict::Fail);
    assert_eq!(status_of(&record, Step::FirstPicture), Status::Fail);
    assert_eq!(status_of(&record, Step::AccountSignOut), Status::Pass);
    assert!(
        script
            .printed()
            .contains("Type the verification code from its label"),
        "{}",
        script.printed()
    );
    assert_eq!(relay.requests().len(), 1, "a wrong code is not tried again");
}

#[test]
fn a_p2p_identity_is_kept_only_after_a_yes_and_is_never_printed() {
    const KEY: &str = "synthetic-only-for-the-unit-test";
    let service = CredentialRef::from_raw("unified-vms/auth/easy4ip-service");
    let store = MemorySecretStore::default();

    let mut unsure = Script::new([Text("")]);
    assert!(!profile::provision(&mut unsure, &store));
    let mut short = Script::new([
        Text("yes"),
        Text("synthetic"),
        Secret("fixture-key"),
        Secret("too short"),
    ]);
    assert!(!profile::provision(&mut short, &store));
    assert!(store.get(&service).unwrap().is_none());

    let mut issued = Script::new([
        Text("yes"),
        Text("synthetic"),
        Secret("fixture-key"),
        Secret(KEY),
    ]);
    assert!(profile::provision(&mut issued, &store));
    assert_eq!(store.get(&service).unwrap().unwrap().username, "synthetic");
    for script in [&short, &issued] {
        assert!(!script.printed().contains("fixture-key"));
        assert!(!script.printed().contains(KEY));
    }

    let mut done = Script::new([]);
    assert!(profile::remove(&mut done, &store));
    assert!(store.get(&service).unwrap().is_none());
}

#[test]
fn a_serial_number_case_without_a_p2p_profile_asks_for_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let folder = Folder::new(dir.path());
    let mut script = Script::new([]);
    let ports = Some(Simulated {
        web_port: 0,
        video_port: 0,
        account_port: 0,
    });

    let record = run(&mut script, &folder, "D2", ports);

    assert_eq!(record.result, Verdict::NotRun);
    assert_eq!(
        record.failure.unwrap().as_str(),
        "No P2P service profile on this computer."
    );
}

#[test]
fn a_refused_account_password_is_sent_once_and_names_the_next_step() {
    let accounts = AccountService::start(vec![sim_account()], 0).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let folder = Folder::new(dir.path());
    let mut script = Script::new(account_answers("not-the-password").into_iter().chain([
        Text("n"),
        Text(""),
        Text(""),
    ]));

    let record = run(&mut script, &folder, "S1", account_sim(&accounts));

    assert_eq!(record.sign_ins, 1);
    assert_eq!(status_of(&record, Step::AccountSignIn), Status::Fail);
    assert_eq!(
        record.steps[0].account,
        Some(AccountProblem::CredentialsRejected)
    );
    assert_eq!(status_of(&record, Step::AccountSignOut), Status::NotRun);
    assert_eq!(record.result, Verdict::Fail);
    assert!(
        script
            .printed()
            .contains("Every wrong try counts toward a block")
    );
    assert!(!all_text(dir.path()).contains(SIM_ACCOUNT));
}

#[test]
fn nothing_is_sent_before_the_tester_agrees() {
    let accounts = AccountService::start(vec![sim_account()], 0).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let folder = Folder::new(dir.path());
    let mut script = Script::new([Text("1"), Text("")]);

    let record = run(&mut script, &folder, "S1", account_sim(&accounts));

    assert_eq!(accounts.requests(), 0);
    assert_eq!(record.result, Verdict::NotRun);
}

#[test]
fn an_account_is_signed_out_when_the_input_ends_in_the_middle() {
    let accounts = AccountService::start(vec![sim_account()], 0).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let folder = Folder::new(dir.path());
    // The input ends at the choice of a camera.
    let mut script = Script::new(
        account_answers(SIM_PASSWORD)
            .into_iter()
            .chain([Secret(account_service::CODE)]),
    );

    let saved = run_case(
        &mut script,
        &folder,
        find("S1").unwrap(),
        account_sim(&accounts),
    )
    .unwrap();

    assert!(saved.is_none());
    assert_eq!(accounts.open_sessions(), 0, "{}", script.printed());
}

#[test]
fn an_image_check_is_shown_as_a_file_and_removed_after_the_answer() {
    let mut account = sim_account();
    account.image_check = true;
    account.verification = Verification::None;
    let accounts = AccountService::start(vec![account], 0).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let folder = Folder::new(dir.path());
    // An empty answer stops at the check.
    let mut script = Script::new(account_answers(SIM_PASSWORD).into_iter().chain([
        Secret(""),
        Text("n"),
        Text(""),
        Text(""),
    ]));

    let record = run(&mut script, &folder, "S1", account_sim(&accounts));

    let printed = script.printed();
    let file = printed
        .lines()
        .find_map(|l| l.split_once("Open ").map(|(_, path)| path.trim()))
        .unwrap_or_else(|| panic!("no image file in\n{printed}"));
    assert!(file.ends_with(".gif"), "{file}");
    assert!(!Path::new(file).exists());
    assert_eq!(
        record.failure.unwrap().as_str(),
        "The vendor accepts the account: failed."
    );
    assert_eq!(accounts.open_sessions(), 0);
}
