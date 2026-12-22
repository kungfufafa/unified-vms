//! What a run leaves behind: one JSON record per run and `summary.md` in the evidence
//! folder. A record has no field for a password, code, username, full serial, address or
//! stream URL, and every free text in it went through [`crate::scrub`].

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use vms_domain::{
    AccountProblem, AccountRegion, Device, DeviceId, DeviceKind, DeviceProblem, Vendor,
};
use vms_vendors::{InstallationId, P2pRoute, P2pStage};

use crate::cases::{CASES, Case, CaseRef, Run};
use crate::scrub::{SafeText, is_clean, scrub};

pub const SCHEMA: u32 = 1;
pub const SUMMARY: &str = "summary.md";
/// The salt of the device tags. It stays in the folder and is never exported, so a tag can
/// only be matched to a serial number here.
const SALT: &str = ".device-salt";
const EXPORTS: &str = "exports";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub schema: u32,
    pub case: CaseRef,
    pub at: DateTime<Utc>,
    /// Run against the loopback simulator. Never hardware evidence.
    pub simulated: bool,
    pub commit: Commit,
    pub os: SafeText,
    pub client: Client,
    pub brand: Option<Vendor>,
    /// The region the vendor reported for the account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<AccountRegion>,
    pub kind: Option<DeviceKind>,
    pub model: Option<SafeText>,
    pub firmware: Option<SafeText>,
    /// Salted hash of the serial number, so two runs of one device can be matched.
    pub device: Option<DeviceTag>,
    /// The adapter the tool connected with.
    pub method: Option<Vendor>,
    pub network: Network,
    pub channels_found: Option<u32>,
    pub channels_expected: Option<u32>,
    pub first_picture: Option<Picture>,
    pub playback: Option<Playback>,
    pub reconnect: Option<Timed>,
    pub restart: Option<Timed>,
    /// How video that doesn't come straight from the device's address travelled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<VideoPath>,
    /// Steps that sent the password. Each signs in at most once per endpoint, and a run
    /// stops at the first refusal.
    pub sign_ins: u32,
    pub steps: Vec<StepRecord>,
    pub checks: Vec<CheckRecord>,
    pub result: Verdict,
    pub failure: Option<SafeText>,
    pub note: Option<SafeText>,
}

/// What the app's own P2P or relay report said: fixed names and counts, nothing of the
/// device or the account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum VideoPath {
    P2p {
        stage: SafeText,
        route: Option<SafeText>,
        problem: Option<SafeText>,
        attempts: u32,
        resent: u64,
        out_of_order: u64,
    },
    AccountRelay {
        container: Option<SafeText>,
        codec: Option<SafeText>,
        encryption: Option<SafeText>,
        redirects: u32,
        damaged: u64,
        outcome: Option<SafeText>,
    },
}

impl VideoPath {
    pub fn p2p(device: &Device) -> Option<Self> {
        let report = vms_vendors::p2p_report(device)?;
        let route = report.route.map(|route| match route {
            P2pRoute::Direct => "direct",
            P2pRoute::Relay => "relay",
        });
        Some(Self::P2p {
            stage: SafeText::new(match report.stage {
                P2pStage::Idle => "idle",
                P2pStage::Service => "service",
                P2pStage::Device => "device",
                P2pStage::SignIn => "sign_in",
                P2pStage::Path => "path",
                P2pStage::Connected => "connected",
                P2pStage::Lost => "lost",
            }),
            route: route.map(SafeText::new),
            problem: report.last_problem.map(SafeText::new),
            attempts: report.attempts,
            resent: report.packets.resent,
            out_of_order: report.packets.out_of_order,
        })
    }

    pub fn account_relay(device: &DeviceId) -> Option<Self> {
        let report = vms_vendors::relay_report(device)?;
        Some(Self::AccountRelay {
            container: report.container.map(SafeText::new),
            codec: report.codec.map(SafeText::new),
            encryption: report.encryption.map(SafeText::new),
            redirects: report.redirects,
            damaged: report.damaged,
            outcome: report.outcome.map(SafeText::new),
        })
    }

    fn label(&self) -> String {
        let named = |parts: &[&Option<SafeText>]| {
            let known: Vec<&str> = parts
                .iter()
                .filter_map(|part| part.as_ref().map(SafeText::as_str))
                .collect();
            known.join(", ")
        };
        match self {
            Self::P2p { stage, route, .. } => match route {
                Some(route) => route.as_str().to_string(),
                None => format!("stopped at {}", stage.as_str()),
            },
            Self::AccountRelay {
                container,
                codec,
                encryption,
                ..
            } => named(&[container, codec, encryption]),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Client {
    Doctor,
    DesktopLocal,
    DesktopRemote,
    Web,
    MobilePwa,
}

impl Client {
    pub const ASKED: [Client; 4] = [
        Client::DesktopLocal,
        Client::DesktopRemote,
        Client::Web,
        Client::MobilePwa,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Doctor => "vms-doctor",
            Self::DesktopLocal => "desktop",
            Self::DesktopRemote => "desktop through gateway",
            Self::Web => "web",
            Self::MobilePwa => "phone app",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Network {
    SameLan,
    OtherNetwork,
    Cellular,
    Gateway,
    Loopback,
}

impl Network {
    pub const ASKED: [Network; 4] = [
        Network::SameLan,
        Network::OtherNetwork,
        Network::Cellular,
        Network::Gateway,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::SameLan => "same local network",
            Self::OtherNetwork => "another network",
            Self::Cellular => "cellular",
            Self::Gateway => "site gateway",
            Self::Loopback => "loopback simulator",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Picture {
    pub ms: u64,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Playback {
    pub seconds: u64,
    pub frames: u64,
    /// Pauses of [`crate::device::GAP`] or more without a new picture.
    pub gaps: u32,
    pub longest_gap_ms: u64,
    pub reconnects: u64,
    pub passed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timed {
    pub passed: bool,
    pub ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    P2pService,
    Address,
    WebPort,
    VideoPort,
    SignIn,
    Identity,
    Channels,
    StreamDescription,
    FirstPicture,
    Playback,
    Reconnect,
    Restart,
    AccountSignIn,
    AccountCameras,
    AccountRenewal,
    AccountSignOut,
}

impl Step {
    pub fn label(self) -> &'static str {
        match self {
            Self::P2pService => "This computer has a P2P service profile",
            Self::Address => "The address answers",
            Self::WebPort => "The web port accepts a connection",
            Self::VideoPort => "The video port accepts a connection",
            Self::SignIn => "The device accepts the password (one sign-in)",
            Self::Identity => "The device reports what it is",
            Self::Channels => "The channel list matches the expected count",
            Self::StreamDescription => "The video port describes a stream to this account",
            Self::FirstPicture => "A first picture is decoded",
            Self::Playback => "Playback stays steady",
            Self::Reconnect => "Video comes back after a deliberate reconnect",
            Self::Restart => "A second start with fresh state works",
            Self::AccountSignIn => "The vendor accepts the account",
            Self::AccountCameras => "The account's camera list matches the expected count",
            Self::AccountRenewal => "The session is renewed without the password",
            Self::AccountSignOut => "Signing out ends the session at the vendor",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pass,
    Fail,
    /// Does not apply to this connection method.
    Skipped,
    /// The run stopped before this step.
    NotRun,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepRecord {
    pub step: Step,
    pub status: Status,
    pub ms: u64,
    pub problem: Option<DeviceProblem>,
    /// Why the vendor's account service refused, for account steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<AccountProblem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Pass,
    Fail,
    NotRun,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckRecord {
    /// Position of the check in its case, from 1.
    pub check: u32,
    pub answer: Answer,
    pub note: Option<SafeText>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
    /// Nothing failed but something was not run.
    Incomplete,
    NotRun,
}

impl Verdict {
    /// Fail when anything failed, pass when everything passed, else incomplete or not run.
    pub fn of(passed: usize, failed: usize, not_run: usize) -> Self {
        match (passed, failed, not_run) {
            (_, 1.., _) => Self::Fail,
            (0, 0, _) => Self::NotRun,
            (_, 0, 0) => Self::Pass,
            _ => Self::Incomplete,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Incomplete => "incomplete",
            Self::NotRun => "not run",
        }
    }
}

/// The source commit the tool was built from: 7 to 12 hex digits, `-dirty` when the
/// checkout had changes, or `unknown`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Commit(String);

impl Commit {
    pub fn parse(text: &str) -> Option<Self> {
        let hash = text.strip_suffix("-dirty").unwrap_or(text);
        let ok = text == "unknown"
            || (7..=12).contains(&hash.len())
                && hash
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase());
        ok.then(|| Self(text.to_string()))
    }

    pub fn built() -> Self {
        Self::parse(env!("VMS_DOCTOR_COMMIT")).unwrap_or_else(|| Self("unknown".into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for Commit {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Self::parse(&raw).ok_or_else(|| serde::de::Error::custom("not a commit"))
    }
}

/// 16 hex digits of SHA-256 over the folder's salt and the serial number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct DeviceTag(String);

impl<'de> Deserialize<'de> for DeviceTag {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        if raw.len() != 16 || !raw.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
            return Err(serde::de::Error::custom("not a device tag"));
        }
        Ok(Self(raw))
    }
}

#[derive(Debug)]
pub enum ExportError {
    Io(io::Error),
    /// A file of the folder failed the check. Nothing was exported.
    Refused {
        file: String,
        reason: String,
    },
}

impl std::fmt::Display for ExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Refused { file, reason } => write!(f, "{file}: {reason}"),
        }
    }
}

impl From<io::Error> for ExportError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// One JSON file to share: the records of the folder and their summary, never the salt.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    pub schema: u32,
    pub exported_at: DateTime<Utc>,
    pub records: Vec<Record>,
    pub summary: String,
}

pub struct Folder {
    root: PathBuf,
}

impl Folder {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The tag of a serial number in this folder. Creates the folder's salt on first use.
    pub fn tag(&self, serial: &str) -> io::Result<DeviceTag> {
        let hash = self.salted(serial.trim().to_ascii_uppercase().as_bytes())?;
        Ok(DeviceTag(hex::encode(&hash[..8])))
    }

    /// How a vendor's account service knows this folder's computer. It stays the same, so
    /// signing in again adds no second device to the account.
    pub fn installation(&self) -> io::Result<InstallationId> {
        let id = hex::encode(&self.salted(b"account terminal")?[..16]);
        InstallationId::parse(&id).ok_or_else(|| io::ErrorKind::InvalidData.into())
    }

    fn salted(&self, value: &[u8]) -> io::Result<[u8; 32]> {
        let path = self.root.join(SALT);
        let salt = match fs::read_to_string(&path) {
            Ok(salt) => salt,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir_all(&self.root)?;
                let salt = hex::encode(rand::random::<[u8; 32]>());
                match fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                {
                    Ok(mut file) => file.write_all(salt.as_bytes())?,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        return self.salted(value);
                    }
                    Err(e) => return Err(e),
                }
                salt
            }
            Err(e) => return Err(e),
        };
        let mut hash = Sha256::new();
        hash.update(salt.trim().as_bytes());
        hash.update([0]);
        hash.update(value);
        Ok(hash.finalize().into())
    }

    /// Writes `record` as `<time>-<case>.json` and rewrites the summary. Returns the file.
    pub fn save(&self, record: &Record) -> io::Result<PathBuf> {
        fs::create_dir_all(&self.root)?;
        let stem = format!(
            "{}-{}",
            record.at.format("%Y%m%dT%H%M%SZ"),
            record.case.0.id
        );
        let json = serde_json::to_string_pretty(record).map_err(io::Error::other)?;
        let mut n = 1;
        let path = loop {
            let name = match n {
                1 => format!("{stem}.json"),
                n => format!("{stem}-{n}.json"),
            };
            let path = self.root.join(name);
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut file) => {
                    file.write_all(json.as_bytes())?;
                    break path;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
                Err(e) => return Err(e),
            }
        };
        let records = self.records().map_err(|e| match e {
            ExportError::Io(e) => e,
            refused => io::Error::other(refused.to_string()),
        })?;
        fs::write(self.root.join(SUMMARY), summary(&records))?;
        Ok(path)
    }

    /// Every record of the folder, oldest first. Fails on a file that is not a valid
    /// record or holds text the filter would change.
    pub fn records(&self) -> Result<Vec<Record>, ExportError> {
        let mut records = Vec::new();
        for (name, path) in self.files()? {
            if !name.ends_with(".json") {
                continue;
            }
            let text = fs::read_to_string(&path)?;
            let record: Record = serde_json::from_str(&text).map_err(|e| ExportError::Refused {
                file: name.clone(),
                reason: e.to_string(),
            })?;
            records.push(record);
        }
        records.sort_by_key(|r| r.at);
        Ok(records)
    }

    /// The records and their summary as one bundle, after checking every file in the
    /// folder. Refuses when a record fails to read back, `summary.md` holds text the
    /// filter would change, or the folder holds any other file.
    pub fn export(&self) -> Result<(Bundle, PathBuf), ExportError> {
        let records = self.records()?;
        // Seven to twelve hex digits often read like a serial number.
        let commits: Vec<&str> = records.iter().map(|r| r.commit.as_str()).collect();
        for (name, path) in self.files()? {
            if name == SUMMARY {
                let text = fs::read_to_string(&path)?;
                if let Some(line) = text.lines().find(|l| !is_clean(l, &commits)) {
                    return Err(ExportError::Refused {
                        file: name,
                        reason: format!(
                            "a line looks like it holds an address, serial or link: {}",
                            scrub(line, &[])
                        ),
                    });
                }
            } else if !name.ends_with(".json") {
                return Err(ExportError::Refused {
                    file: name,
                    reason: "not written by vms-doctor. Move it out of the evidence folder.".into(),
                });
            }
        }
        let exported_at = Utc::now();
        let bundle = Bundle {
            schema: SCHEMA,
            exported_at,
            summary: summary(&records),
            records,
        };
        let dir = self.root.join(EXPORTS);
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!(
            "hardware-evidence-{}.json",
            exported_at.format("%Y%m%dT%H%M%SZ")
        ));
        let json = serde_json::to_string_pretty(&bundle).map_err(io::Error::other)?;
        fs::write(&path, json)?;
        Ok((bundle, path))
    }

    /// The files of the folder by name, without the salt and the exports.
    fn files(&self) -> io::Result<Vec<(String, PathBuf)>> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut files = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == SALT || name == EXPORTS {
                continue;
            }
            files.push((name, entry.path()));
        }
        files.sort();
        Ok(files)
    }
}

/// Where a case stands on real hardware. Simulated records never count.
pub fn status(case: &Case, records: &[Record]) -> String {
    let hardware: Vec<&Record> = records
        .iter()
        .filter(|r| !r.simulated && r.case.0.id == case.id)
        .collect();
    let passed: HashSet<Vendor> = hardware
        .iter()
        .filter(|r| r.result == Verdict::Pass)
        .filter_map(|r| r.brand)
        .collect();
    let missing: Vec<&str> = case
        .brands
        .iter()
        .filter(|b| !passed.contains(b))
        .map(|b| label(*b, case))
        .collect();
    let any_pass = hardware.iter().any(|r| r.result == Verdict::Pass);
    if any_pass && (!case.each_brand || missing.is_empty()) {
        return "passed".into();
    }
    let last = hardware.last().map_or("open".to_string(), |r| {
        format!("last run {}", r.result.label())
    });
    if case.each_brand && any_pass {
        format!("{last}, still needed: {}", missing.join(", "))
    } else {
        last
    }
}

pub fn is_done(case: &Case, records: &[Record]) -> bool {
    status(case, records) == "passed"
}

/// The brand as the case knows it: the account service for account cases.
fn label(brand: Vendor, case: &Case) -> &'static str {
    match case.run {
        Run::Guided { device: false } | Run::Account => crate::cases::account(brand),
        _ => brand.label(),
    }
}

/// The summary in the row format of section 6 of the plan.
pub fn summary(records: &[Record]) -> String {
    let mut out = String::from(
        "# Hardware validation summary\n\n\
         Written by vms-doctor. Do not edit. Simulated runs never count as hardware evidence.\n\n\
         ## Case status on hardware\n\n\
         | Case | Title | Status |\n|---|---|---|\n",
    );
    for case in &CASES {
        out.push_str(&format!(
            "| {} | {} | {} |\n",
            case.id,
            case.title,
            status(case, records)
        ));
    }
    for (title, simulated) in [
        ("Hardware runs", false),
        ("Simulated runs (not hardware evidence)", true),
    ] {
        out.push_str(&format!(
            "\n## {title}\n\n\
             | Time UTC | Case | Commit | OS and client | Vendor/model | Firmware | Method | \
             Network | Channels found/expected | First picture | Five minute live | Reconnect | \
             Restart | Result | Failure note |\n\
             |---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n"
        ));
        for r in records.iter().filter(|r| r.simulated == simulated) {
            out.push_str(&row(r));
        }
    }
    out
}

fn row(r: &Record) -> String {
    let text = |t: &Option<SafeText>| {
        t.as_ref()
            .map_or("-".to_string(), |t| t.as_str().replace('|', "/"))
    };
    let count = |n: Option<u32>| n.map_or("-".to_string(), |n| n.to_string());
    let timed = |t: &Option<Timed>| {
        t.map_or("-".to_string(), |t| {
            format!(
                "{} {}",
                if t.passed { "pass" } else { "fail" },
                seconds(t.ms)
            )
        })
    };
    let brand = r.brand.map_or("-", |b| label(b, r.case.0));
    let cells = [
        r.at.format("%Y-%m-%d %H:%M").to_string(),
        r.case.0.id.to_string(),
        r.commit.as_str().to_string(),
        format!("{}, {}", r.os.as_str(), r.client.label()),
        match &r.region {
            Some(region) => format!("{brand} / region {region}"),
            None => format!("{brand} / {}", text(&r.model)),
        },
        text(&r.firmware),
        match (r.method, &r.path) {
            (None, _) => "-".into(),
            (Some(method), None) => method.label().to_string(),
            (Some(method), Some(path)) => format!("{} ({})", method.label(), path.label()),
        },
        r.network.label().to_string(),
        format!("{}/{}", count(r.channels_found), count(r.channels_expected)),
        r.first_picture.map_or("-".into(), |p| {
            format!("{} at {}x{}", seconds(p.ms), p.width, p.height)
        }),
        r.playback.map_or("-".into(), |p| {
            format!(
                "{} {} s, {} gaps, {} reconnects",
                if p.passed { "pass" } else { "fail" },
                p.seconds,
                p.gaps,
                p.reconnects
            )
        }),
        timed(&r.reconnect),
        timed(&r.restart),
        r.result.label().to_string(),
        match (&r.failure, &r.note) {
            (Some(f), Some(n)) => format!("{} Note: {}", f.as_str(), n.as_str()).replace('|', "/"),
            (failure, note) => text(if failure.is_some() { failure } else { note }),
        },
    ];
    format!("| {} |\n", cells.join(" | "))
}

pub fn seconds(ms: u64) -> String {
    format!("{:.1} s", ms as f64 / 1000.0)
}
