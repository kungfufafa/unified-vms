//! Moving a setup to another computer (spec §6.3): the "Setup file" chooser, the Export
//! and Import dialogs, and the connection checks after an import.
//!
//! Exporting, opening and importing run Argon2 and use the password store, and the setup
//! file is read and written there too, so all of it runs on the background executor. Each
//! task carries a number from [`Root::next_gen`]; its result counts only while the dialog
//! still waits for that number in the same session. Passphrase and password inputs are
//! emptied as soon as their secret is used and when the dialog closes, and the opened file
//! ([`OpenedSetup`], which holds the file's device passwords) goes with the dialog. The
//! rules themselves are pure functions at the top, covered by the unit tests at the end.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use chrono::{Local, NaiveDate, NaiveDateTime};
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_application::{
    AccountOutcome, AccountRow, AddressChange, Counts, DeviceRow, ExportOptions, ImportOptions,
    ImportReport, ImportStats, MAX_SETUP_FILE_BYTES, PasswordPlan, ProbeResult, RowKind,
    SecretString, SetupCounts, SetupPreview, SiteCollision, SkipReason, SkippedRow,
    canonical_passphrase, generate_passphrase, looks_like_setup_file, validate_setup_passphrase,
};
use vms_domain::{Action, Device, DeviceId, DeviceProblem, Role, Vendor, VmsError, VmsResult};

use crate::assets::{ICON_CHECK, ICON_COPY, ICON_DOWNLOAD, ICON_GROUP, ICON_KEY, ICON_LOADER};
use crate::backend::OpenedSetup;
use crate::device_rules::{connections_changed, needs_new_password, reopen_after_check};
use crate::dialog::{Dialog, DialogFrame};
use crate::problem_text::{message, sentence};
use crate::root::{DeviceHealth, Root, SECRETS_TITLE, Screen, input, secrets_help};
use crate::sidebar::probe_counting_refusal;
use crate::text_input::{Edited, TextInput};
use crate::theme::*;

/// File name extension of setup files.
const EXTENSION: &str = "uvms";
/// Most devices one "Check connections" checks.
const MAX_CHECKS: usize = 64;
/// Rows a list shows before "and {n} more".
const LISTED: usize = 8;
/// The notice on the first-run card after an import that brought no account.
const IMPORTED_NOTICE: &str = "Setup imported. Create the first account to finish";

// Texts of vms-application errors that go somewhere special.
const NOT_SETUP: &str = "not a Unified VMS setup file";
const TOO_LARGE: &str = "This file is too large to be a setup file";
const WRONG_PASSPHRASE: &str = "wrong passphrase or damaged file";
const NEWER: &str = "This file was made by a newer version of Unified VMS";
const WRONG_ACCOUNT_PASSWORD: &str = "your account password is wrong";
const PROOF_NEEDED: &str =
    "enter the username and password of an administrator account from the file";
const NO_LASTING_STORE: &str = "this computer can't store device passwords";

const OPEN_FAILED: &str = "Couldn't open the setup file";
const EXPORT_FAILED: &str = "Couldn't export the setup";
const IMPORT_FAILED: &str = "Couldn't import the setup";

// ---------------------------------------------------------------------------------------
// Rules (pure, unit-tested)

/// The name the save panel suggests for `date` (the local date):
/// "unified-vms-setup-YYYY-MM-DD.uvms".
pub fn default_file_name(date: NaiveDate) -> String {
    format!("unified-vms-setup-{}.{EXTENSION}", date.format("%Y-%m-%d"))
}

/// `path` ending in ".uvms" (in any letter case), and whether ".uvms" had to be added.
pub fn with_setup_extension(path: PathBuf) -> (PathBuf, bool) {
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(EXTENSION))
    {
        return (path, false);
    }
    let Some(name) = path.file_name() else {
        return (path, false);
    };
    let mut name = name.to_os_string();
    if !name.to_string_lossy().ends_with('.') {
        name.push(".");
    }
    name.push(EXTENSION);
    (path.with_file_name(name), true)
}

/// Why a chosen file can't be a setup file, found before decrypting it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileProblem {
    /// Not a regular file, or one that doesn't start like a setup file.
    NotSetupFile,
    /// Larger than [`MAX_SETUP_FILE_BYTES`].
    TooLarge,
    /// The file couldn't be opened or read.
    Unreadable(io::ErrorKind),
}

impl FileProblem {
    /// The line under the chosen file.
    pub fn text(self) -> &'static str {
        match self {
            Self::NotSetupFile => "This isn't a Unified VMS setup file",
            Self::TooLarge => TOO_LARGE,
            Self::Unreadable(io::ErrorKind::PermissionDenied) => {
                "You don't have permission to open this file"
            }
            Self::Unreadable(io::ErrorKind::NotFound) => "This file isn't there anymore",
            Self::Unreadable(_) => "Couldn't read this file",
        }
    }
}

/// Whether a file of `len` bytes is small enough to be a setup file.
pub fn size_ok(len: u64) -> bool {
    len <= MAX_SETUP_FILE_BYTES as u64
}

/// What a stat of a chosen file allows.
fn check_stat(is_file: bool, len: u64) -> Result<(), FileProblem> {
    if !is_file {
        Err(FileProblem::NotSetupFile)
    } else if !size_ok(len) {
        Err(FileProblem::TooLarge)
    } else {
        Ok(())
    }
}

/// Reads a chosen setup file: a regular file of at most [`MAX_SETUP_FILE_BYTES`] that
/// starts like a setup file. Never reads more than one byte past the limit. File I/O: call
/// it off the UI thread.
pub fn read_setup_file(path: &Path) -> Result<Vec<u8>, FileProblem> {
    let unreadable = |e: io::Error| FileProblem::Unreadable(e.kind());
    // Stat before opening: opening a named pipe would wait for a writer.
    let stat = fs::metadata(path).map_err(unreadable)?;
    check_stat(stat.is_file(), stat.len())?;
    let mut file = File::open(path).map_err(unreadable)?;
    // The path may name another file by now.
    let stat = file.metadata().map_err(unreadable)?;
    check_stat(stat.is_file(), stat.len())?;
    let expected = usize::try_from(stat.len()).unwrap_or(MAX_SETUP_FILE_BYTES);
    let mut bytes = Vec::with_capacity(expected.min(MAX_SETUP_FILE_BYTES) + 1);
    (&mut file)
        .take(MAX_SETUP_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if !size_ok(bytes.len() as u64) {
        return Err(FileProblem::TooLarge);
    }
    if !looks_like_setup_file(&bytes) {
        return Err(FileProblem::NotSetupFile);
    }
    Ok(bytes)
}

/// Source of unique names for the temporary files of [`write_atomically`].
static TEMP_SEQ: AtomicU32 = AtomicU32::new(0);

/// Writes `bytes` to `path` without ever leaving a partial file there: through a new sibling
/// file only the owner can read (mode 0600 on Unix), written, synced to disk and renamed
/// over `path`. The temporary file is removed when anything fails. File I/O: call it off
/// the UI thread.
pub fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let folder = match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    let (temp, mut file) = create_temp(folder)?;
    let mut result = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if result.is_ok() {
        result = fs::rename(&temp, path);
    }
    if result.is_err() {
        // The first error is the one that counts.
        let _ = fs::remove_file(&temp);
        return result;
    }
    sync_folder(folder);
    Ok(())
}

/// A new, empty file in `folder` for [`write_atomically`], created only if no file has its
/// name, readable by the owner only.
fn create_temp(folder: &Path) -> io::Result<(PathBuf, File)> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut tries = 0;
    loop {
        let n = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let temp = folder.join(format!(".unified-vms-setup-{}-{n}.tmp", std::process::id()));
        match options.open(&temp) {
            Ok(file) => return Ok((temp, file)),
            // Left behind by a process that had the same id.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 100 => tries += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Makes a rename in `folder` last through a crash (Unix; elsewhere renaming is enough).
fn sync_folder(folder: &Path) {
    #[cfg(unix)]
    {
        if let Ok(folder) = File::open(folder) {
            let _ = folder.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = folder;
}

/// Host names that mean this computer.
const LOCAL_NAMES: [&str; 4] = [
    "localhost",
    "localhost.localdomain",
    "ip6-localhost",
    "ip6-loopback",
];

/// Whether "Check connections" may contact `host`: not this computer, and not a link-local,
/// multicast, broadcast or unspecified address. IP addresses count in every form a resolver
/// takes ("127.1", "[::1]", "::ffff:127.0.0.1"); other host names are taken as they are,
/// without resolving them, and only "localhost" names count as this computer.
pub fn checkable_host(host: &str) -> bool {
    let host = host.trim();
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    // A zone ("fe80::1%en0") only goes with link-local and multicast addresses.
    if host.is_empty() || host.contains('%') {
        return false;
    }
    if LOCAL_NAMES.contains(&host.as_str()) || host.ends_with(".localhost") {
        return false;
    }
    match host
        .parse::<IpAddr>()
        .ok()
        .or_else(|| loose_ipv4(&host).map(IpAddr::V4))
    {
        Some(ip) => checkable_ip(ip),
        None => true,
    }
}

fn checkable_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !(v4.is_loopback()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_broadcast()
                // 0.0.0.0/8, the unspecified address included, means this computer.
                || v4.octets()[0] == 0)
        }
        // IPv4-mapped and IPv4-compatible addresses (`::1` and `::` too) go to the IPv4
        // address.
        IpAddr::V6(v6) => match v6.to_ipv4() {
            Some(v4) => checkable_ip(IpAddr::V4(v4)),
            None => !(v6.is_multicast() || v6.is_unicast_link_local()),
        },
    }
}

/// `host` as an IPv4 address in the shorthand resolvers still take ("127.1",
/// "0x7f.0.0.1", "2130706433"), which [`Ipv4Addr`]'s parser refuses.
fn loose_ipv4(host: &str) -> Option<Ipv4Addr> {
    let parts = host
        .split('.')
        .map(loose_number)
        .collect::<Option<Vec<u32>>>()?;
    let (last, head) = parts.split_last()?;
    if head.len() > 3 || head.iter().any(|p| *p > 0xff) {
        return None;
    }
    // The last part fills the bytes the others leave.
    let free_bits = 32 - 8 * head.len() as u32;
    if free_bits < 32 && *last >> free_bits != 0 {
        return None;
    }
    let high = head
        .iter()
        .enumerate()
        .fold(0u32, |acc, (i, p)| acc | p << (24 - 8 * i as u32));
    Some(Ipv4Addr::from(high | last))
}

/// A part of [`loose_ipv4`]: decimal, octal with a leading 0, or hex with 0x.
fn loose_number(part: &str) -> Option<u32> {
    let (digits, radix) =
        if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
            (hex, 16)
        } else if let Some(octal) = part.strip_prefix('0').filter(|rest| !rest.is_empty()) {
            (octal, 8)
        } else {
            (part, 10)
        };
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    u32::from_str_radix(digits, radix).ok()
}

/// The devices "Check connections" checks after an import: those whose password came from
/// the file, in that order, without Generic RTSP devices (they have no check) and devices
/// at addresses that must not be contacted ([`checkable_host`]), at most [`MAX_CHECKS`].
pub fn devices_to_check(devices: &[Device], ids: &[DeviceId]) -> Vec<DeviceId> {
    ids.iter()
        .filter_map(|id| devices.iter().find(|d| &d.id == id))
        .filter(|d| d.vendor != Vendor::GenericRtsp && checkable_host(&d.host))
        .take(MAX_CHECKS)
        .map(|d| d.id.clone())
        .collect()
}

/// What the checks after an import do with a device when its turn comes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckTurn {
    /// Check it with its saved password.
    Check,
    /// Leave it out: it's gone, now has an address that must not be contacted, or a check of
    /// its own runs.
    Skip,
    /// It failed without a check: the device refused its saved password since the import and
    /// it is held back, so checking would send it to the device again.
    Refused,
}

/// [`CheckTurn`] for `device` (`None`: removed meanwhile), whose row shows `health` and whose
/// saved password is held back after `held` (see [`crate::device_rules::Refusals`]). A lock
/// is checked like Check connection checks it: it ends with time, and a Hikvision device
/// still blocking this computer says so before the password is sent.
pub fn check_turn(
    device: Option<&Device>,
    health: Option<&DeviceHealth>,
    held: Option<&DeviceProblem>,
) -> CheckTurn {
    if !device.is_some_and(|d| checkable_host(&d.host)) || health == Some(&DeviceHealth::Checking) {
        return CheckTurn::Skip;
    }
    let shown =
        matches!(health, Some(DeviceHealth::Failed { problem, .. }) if needs_new_password(problem));
    if shown || held.is_some_and(needs_new_password) {
        CheckTurn::Refused
    } else {
        CheckTurn::Check
    }
}

/// What the running checks after an import do next.
enum CheckStep {
    /// Check this device (as it is now), under this [`Root::device_checks`] number.
    Check(Box<Device>, u64),
    Skip,
    /// The session ended, or these checks are no longer the current run.
    Stop,
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// "a", "a and b", "a, b and c".
pub fn join_list(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.clone(),
        [head @ .., last] => format!("{} and {last}", head.join(", ")),
    }
}

/// Names in a sentence: [`join_list`], or past [`LISTED`] names "a, b, … and {n} more".
pub fn names_text(names: &[String]) -> String {
    match names.get(..LISTED) {
        Some(shown) if names.len() > LISTED => {
            format!("{} and {} more", shown.join(", "), names.len() - LISTED)
        }
        _ => join_list(names),
    }
}

/// List rows: the first [`LISTED`], then "and {n} more".
pub fn listed(mut rows: Vec<String>) -> Vec<String> {
    if rows.len() > LISTED {
        let more = rows.len() - LISTED;
        rows.truncate(LISTED);
        rows.push(format!("and {more} more"));
    }
    rows
}

/// "2 sites · 5 devices · 40 cameras": what a setup file holds, non-zero counts only.
pub fn counts_line(c: &SetupCounts) -> Option<String> {
    let parts: Vec<String> = [
        (c.sites, "site", "sites"),
        (c.areas, "area", "areas"),
        (c.devices, "device", "devices"),
        (c.channels, "camera", "cameras"),
        (c.groups, "group", "groups"),
        (c.layouts, "layout", "layouts"),
        (c.users, "account", "accounts"),
    ]
    .into_iter()
    .filter(|(n, _, _)| *n > 0)
    .map(|(n, one, many)| plural(n, one, many))
    .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// "Device passwords included for {k} of {n} devices", when the file has devices and was
/// exported with their passwords.
pub fn passwords_line(c: &SetupCounts, included: bool) -> Option<String> {
    (included && c.devices > 0).then(|| {
        format!(
            "Device passwords included for {} of {}",
            c.passwords,
            plural(c.devices, "device", "devices")
        )
    })
}

/// "2 sites, 3 devices and 40 cameras": the non-zero counts `pick` takes from `stats`.
fn count_parts(stats: &ImportStats, pick: fn(&Counts) -> usize) -> Vec<String> {
    [
        (stats.sites, "site", "sites"),
        (stats.areas, "area", "areas"),
        (stats.devices, "device", "devices"),
        (stats.channels, "camera", "cameras"),
        (stats.groups, "group", "groups"),
        (stats.layouts, "layout", "layouts"),
        (stats.users, "account", "accounts"),
    ]
    .iter()
    .map(|(c, one, many)| (pick(c), *one, *many))
    .filter(|(n, _, _)| *n > 0)
    .map(|(n, one, many)| plural(n, one, many))
    .collect()
}

/// What an import changes among the rows already here ("1 device and 2 cameras"), if
/// anything.
pub fn updated_here(stats: &ImportStats) -> Option<String> {
    let parts = count_parts(stats, |c| c.updated);
    (!parts.is_empty()).then(|| join_list(&parts))
}

/// "Added …", "Updated …" and "Skipped …": what an import did, non-zero counts only. The
/// `kept` accounts that already exist here are listed on their own, so "Skipped" leaves
/// them out.
pub fn result_lines(stats: &ImportStats, kept: usize) -> Vec<String> {
    let mut skipped = stats.clone();
    skipped.users.skipped = skipped.users.skipped.saturating_sub(kept);
    [
        ("Added", count_parts(stats, |c| c.created)),
        ("Updated", count_parts(stats, |c| c.updated)),
        ("Skipped", count_parts(&skipped, |c| c.skipped)),
    ]
    .into_iter()
    .filter(|(_, parts)| !parts.is_empty())
    .map(|(what, parts)| format!("{what} {}", join_list(&parts)))
    .collect()
}

/// "Exported {local time} from Unified VMS {version}".
pub fn exported_line(at: NaiveDateTime, version: &str) -> String {
    format!(
        "Exported {} from Unified VMS {version}",
        at.format("%Y-%m-%d %H:%M")
    )
}

/// "Check connections ({n})".
pub fn check_button_label(n: usize) -> String {
    format!("Check connections ({n})")
}

/// "Checking connections… {k}/{n}".
pub fn check_progress(k: usize, n: usize) -> String {
    format!("Checking connections… {k}/{n}")
}

/// "{a} connected · {b} couldn't connect".
pub fn checks_summary(connected: usize, failed: usize) -> String {
    format!("{connected} connected · {failed} couldn't connect")
}

/// A site of the file whose name a site here has: where it goes.
pub fn collision_line(c: &SiteCollision, merge: bool) -> String {
    if merge {
        format!("{} → {} (merged)", c.file_name, c.local_name)
    } else {
        format!("{} → {}", c.file_name, c.new_name)
    }
}

/// "{name}: {old} → {new}" for a device the file moves, with what happens to its password.
pub fn address_line(change: &AddressChange) -> String {
    let password = match change.password {
        PasswordPlan::FromFile => " · password from the file",
        PasswordPlan::None | PasswordPlan::DropLocal => " · enter its password again",
        PasswordPlan::KeepLocal => "",
    };
    format!("{change}{password}")
}

/// The file's devices left out because a device here already uses their address.
pub fn conflict_lines(skipped: &[SkippedRow]) -> Vec<String> {
    skipped
        .iter()
        .filter_map(|row| match (row.kind, &row.reason) {
            (RowKind::Device, SkipReason::Conflict { name }) => {
                Some(format!("{}: same address as “{name}”", row.name))
            }
            _ => None,
        })
        .collect()
}

/// An account of the file: who it is ("budi · Budi Santoso") and what it is here
/// ("Administrator · Disabled · Already here").
pub fn account_text(a: &AccountRow) -> (String, String) {
    let role = if a.demoted {
        Role::Administrator
    } else {
        a.role
    };
    let mut what = vec![role.label()];
    if a.disabled {
        what.push("Disabled");
    }
    match a.outcome {
        AccountOutcome::New => {}
        AccountOutcome::Kept => what.push("Already here"),
        AccountOutcome::Duplicate => what.push("Listed twice"),
    }
    let display = a.display_name.trim();
    let who = if display.is_empty() || display == a.username {
        a.username.clone()
    } else {
        format!("{} · {display}", a.username)
    };
    (who, what.join(" · "))
}

/// Five-segment progress and Crockford Base32 hint for `.uvms` setup passphrases.
pub fn passphrase_segments(raw: &str) -> (usize, bool, String) {
    let canonical = canonical_passphrase(raw);
    let len = canonical.chars().count();
    let valid = validate_setup_passphrase(&canonical).is_ok();
    let trimmed = raw.trim();
    let looks_like_crockford = !trimmed.is_empty()
        && !trimmed.contains(char::is_whitespace)
        && trimmed.contains('-')
        && trimmed.chars().all(|c| !c.is_ascii_lowercase())
        && trimmed.split('-').all(|g| {
            (1..=5).contains(&g.chars().count()) && g.chars().all(|c| c.is_ascii_alphanumeric())
        });
    let has_excluded =
        looks_like_crockford && trimmed.chars().any(|c| matches!(c, 'I' | 'L' | 'O' | 'U'));
    let segments = if len == 0 {
        0
    } else if valid && !has_excluded {
        5
    } else {
        (len / 5).clamp(1, 4)
    };
    let note = if has_excluded {
        "Excluded Crockford letters (I/L/O/U) detected — check characters".to_string()
    } else if !canonical.chars().all(|c| c == ' ' || c.is_ascii_graphic()) {
        "ASCII letters, digits, punctuation and spaces only".to_string()
    } else if len > 256 {
        "Passphrase is too long (256 max)".to_string()
    } else if valid {
        format!("{len} chars · Passphrase ready")
    } else {
        format!("{len}/16 min characters (or 25-char code)")
    };
    (segments, valid && !has_excluded, note)
}

fn render_passphrase_meter(raw: &str) -> Div {
    let (segments, ok, msg) = passphrase_segments(raw);
    div()
        .flex()
        .flex_col()
        .gap(px(5.))
        .child(div().h(px(4.)).flex().gap(px(4.)).children((0..5).map(|i| {
            let on = i < segments;
            let col = if !on {
                colors().border
            } else if ok {
                colors().ok
            } else {
                colors().accent
            };
            div().flex_1().h_full().bg(rgb(col))
        })))
        .child(
            div()
                .font_family(MONO)
                .text_size(px(11.))
                .text_color(rgb(if ok { colors().ok } else { colors().muted }))
                .child(msg),
        )
}

/// What's wrong with an own passphrase.
#[derive(Debug, PartialEq, Eq)]
pub enum OwnPassphrase {
    /// The passphrase itself breaks a rule.
    Passphrase(String),
    /// The repeat differs.
    Repeat(&'static str),
}

/// An own passphrase in the canonical form the file is sealed with, once it passes the
/// rules and its repeat matches.
pub fn check_own_passphrase(typed: &str, repeat: &str) -> Result<SecretString, OwnPassphrase> {
    let passphrase = SecretString::new(canonical_passphrase(typed));
    if let Err(e) = validate_setup_passphrase(passphrase.expose()) {
        return Err(OwnPassphrase::Passphrase(message(&e)));
    }
    if SecretString::new(canonical_passphrase(repeat)) != passphrase {
        return Err(OwnPassphrase::Repeat("Passphrases don't match"));
    }
    Ok(passphrase)
}

/// Where an export error goes.
#[derive(Debug, PartialEq, Eq)]
pub enum ExportError {
    /// Under "Your account password".
    Password(String),
    /// Under the passphrase.
    Passphrase(String),
    /// A notice under the form.
    Form(String),
}

pub fn export_error(e: &VmsError) -> ExportError {
    match e {
        VmsError::Validation(m) if m == WRONG_ACCOUNT_PASSWORD => {
            ExportError::Password(sentence(m))
        }
        VmsError::Validation(m) if m.starts_with("passphrase ") => {
            ExportError::Passphrase(sentence(m))
        }
        e => ExportError::Form(message(e)),
    }
}

/// Where an error of opening a setup file goes.
#[derive(Debug, PartialEq, Eq)]
pub enum OpenError {
    /// Under the chosen file.
    File(&'static str),
    /// Under the passphrase.
    Passphrase(String),
    /// A notice: title and help.
    Form(String, String),
}

pub fn open_error(e: &VmsError) -> OpenError {
    let VmsError::Validation(m) = e else {
        return OpenError::Form(OPEN_FAILED.into(), message(e));
    };
    if m == NOT_SETUP {
        OpenError::File(FileProblem::NotSetupFile.text())
    } else if m == TOO_LARGE {
        OpenError::File(FileProblem::TooLarge.text())
    } else if m == WRONG_PASSPHRASE || m.starts_with("passphrase ") {
        OpenError::Passphrase(sentence(m))
    } else if m == NEWER
        || (m.starts_with("setup file version ") && m.ends_with(" newer than this app supports"))
    {
        OpenError::Form(
            NEWER.into(),
            "Update Unified VMS on this computer, then try again".into(),
        )
    } else {
        OpenError::Form(OPEN_FAILED.into(), sentence(m))
    }
}

/// Where an import error goes.
#[derive(Debug, PartialEq, Eq)]
pub enum ImportError {
    /// Under the administrator account of a first-run import.
    Proof(String),
    /// A notice: title and help.
    Form(String, String),
}

pub fn import_error(e: &VmsError) -> ImportError {
    match e {
        VmsError::Validation(m) if m == PROOF_NEEDED => ImportError::Proof(sentence(m)),
        VmsError::Validation(m) if m == NO_LASTING_STORE => keyring_error(),
        e if e.device_problem() == DeviceProblem::SecretStoreUnavailable => keyring_error(),
        e => ImportError::Form(IMPORT_FAILED.into(), message(e)),
    }
}

fn keyring_error() -> ImportError {
    ImportError::Form(SECRETS_TITLE.into(), secrets_help().into())
}

/// The notice when a file picker can't open (on Linux, without a desktop portal).
fn picker_error() -> (SharedString, SharedString) {
    let help = if cfg!(target_os = "linux") {
        "Install xdg-desktop-portal-gtk or -kde"
    } else {
        ""
    };
    ("Can't open the file picker".into(), help.into())
}

/// Where the save panel starts: Documents in the home folder, else the home folder. Reads
/// the disk: call it off the UI thread.
pub(crate) fn start_folder() -> PathBuf {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    match home {
        Some(home) => {
            let documents = home.join("Documents");
            if documents.is_dir() { documents } else { home }
        }
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    }
}

/// What a native file panel returned.
enum Picked {
    Path(PathBuf),
    Cancelled,
    /// The panel couldn't open.
    Failed,
}

/// A file panel's answer: the first path, cancelled (also when the panel went away), or
/// failed.
fn picked<T, E: std::fmt::Display, C>(
    answer: Result<Result<Option<T>, E>, C>,
    first: impl FnOnce(T) -> Option<PathBuf>,
) -> Picked {
    match answer {
        Ok(Ok(Some(paths))) => first(paths).map_or(Picked::Cancelled, Picked::Path),
        Ok(Ok(None)) | Err(_) => Picked::Cancelled,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "the file picker couldn't open");
            Picked::Failed
        }
    }
}

// ---------------------------------------------------------------------------------------
// Dialog state

/// The setup file dialogs: one [`Dialog`] kind.
pub enum SetupTransfer {
    /// "Move setup to another computer": export or import.
    Chooser,
    Export(ExportSetup),
    Import(ImportSetup),
}

/// What a setup dialog waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Job {
    /// The native file panel is open.
    Picker,
    /// Whether a file has the chosen name (after ".uvms" was added).
    Check,
    /// Exporting and saving the file.
    Save,
    /// Reading the chosen file.
    Read,
    /// Decrypting and checking it.
    Open,
    /// Importing it.
    Import,
}

/// "Export this setup", then "Replace …?" when needed, then "Setup saved".
pub struct ExportSetup {
    step: ExportStep,
    /// The signed-in account is a system owner, the only role that may include device
    /// passwords and accounts.
    owner: bool,
    include_passwords: bool,
    include_users: bool,
    /// The passphrase made for this export: `None` once the file is saved, or when none
    /// could be made.
    generated: Option<SecretString>,
    /// "Copy" was clicked.
    copied: bool,
    /// "Use my own passphrase".
    own: bool,
    passphrase: Entity<TextInput>,
    repeat: Entity<TextInput>,
    password: Entity<TextInput>,
    errors: ExportErrors,
    job: Option<(u64, Job)>,
    /// Clear a field's error as soon as the person edits it.
    _edits: [Subscription; 3],
}

#[derive(Default)]
struct ExportErrors {
    passphrase: Option<SharedString>,
    repeat: Option<SharedString>,
    password: Option<SharedString>,
    /// A notice under the form: title and help.
    form: Option<(SharedString, SharedString)>,
}

#[derive(Clone, Copy)]
enum ExportField {
    Passphrase,
    Repeat,
    Password,
}

enum ExportStep {
    Form,
    /// ".uvms" was added to the chosen name, and a file with that name exists.
    Replace(PathBuf),
    Saved(Box<SavedSetup>),
}

/// A saved setup file, for "Setup saved".
struct SavedSetup {
    path: PathBuf,
    counts: SetupCounts,
    passwords: bool,
    sha256_prefix: String,
    missing_passwords: Vec<DeviceRow>,
}

/// Why exporting and saving failed.
enum SaveFailure {
    Export(VmsError),
    Write(io::Error),
}

/// "Import a setup file": choose and open the file, look at what importing it does, then
/// see what it did.
pub struct ImportSetup {
    /// Opened from the first-run card: no account exists yet.
    first_run: bool,
    step: ImportStep,
    /// Name of the chosen file.
    file_name: Option<String>,
    /// Its bytes, once read and recognized.
    file: Option<Arc<Vec<u8>>>,
    passphrase: Entity<TextInput>,
    file_error: Option<SharedString>,
    passphrase_error: Option<SharedString>,
    /// A notice under the step: title and help.
    error: Option<(SharedString, SharedString)>,
    job: Option<(u64, Job)>,
    /// The opened file with "Exported … from …" in local time (Preview).
    opened: Option<(Arc<OpenedSetup>, String)>,
    /// The file's accounts can come in: signed in with ManageUsers, or on a first run with
    /// an administrator of the file to sign in as.
    users_offered: bool,
    merge_sites: bool,
    replace_passwords: bool,
    import_users: bool,
    /// The administrator of the file a first-run import signs in as.
    proof_user: Entity<TextInput>,
    proof_pass: Entity<TextInput>,
    proof_error: Option<SharedString>,
    report: Option<Box<ImportReport>>,
    /// Devices "Check connections" checks (Result, signed in).
    to_check: Vec<DeviceId>,
    checks_started: bool,
    /// Clear a field's error as soon as the person edits it.
    _edits: [Subscription; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImportStep {
    Choose,
    Preview,
    Result,
}

#[derive(Clone, Copy)]
enum ImportField {
    Passphrase,
    Proof,
}

/// The connection checks after an import, one device at a time. They live on [`Root`],
/// so closing the dialog doesn't stop them; dropping them (at sign-out) stops the next ones.
/// A check already talking to the device finishes, so a wrong password it got is counted.
pub struct SetupChecks {
    /// This run (a [`Root::next_gen`] number): checks of an earlier run don't count here.
    run: u64,
    total: usize,
    /// The device being checked, from 1.
    current: usize,
    connected: usize,
    failed: usize,
    done: bool,
}

impl SetupTransfer {
    /// The fields of the current step in Tab order.
    pub fn focus_order(&self, cx: &App) -> Vec<FocusHandle> {
        match self {
            Self::Chooser => Vec::new(),
            Self::Export(e) => match e.step {
                ExportStep::Form if e.own => vec![
                    e.passphrase.focus_handle(cx),
                    e.repeat.focus_handle(cx),
                    e.password.focus_handle(cx),
                ],
                ExportStep::Form => vec![e.password.focus_handle(cx)],
                ExportStep::Replace(_) | ExportStep::Saved(_) => Vec::new(),
            },
            Self::Import(d) => match d.step {
                ImportStep::Choose => vec![d.passphrase.focus_handle(cx)],
                ImportStep::Preview if d.asks_proof() => {
                    vec![d.proof_user.focus_handle(cx), d.proof_pass.focus_handle(cx)]
                }
                ImportStep::Preview | ImportStep::Result => Vec::new(),
            },
        }
    }

    /// Whether the dialog can't be dismissed now: while a file panel is open, while an
    /// export is saved and while an import runs.
    pub fn busy(&self) -> bool {
        match self {
            Self::Chooser => false,
            Self::Export(e) => e.job.is_some(),
            Self::Import(d) => d.busy(),
        }
    }

    /// Clears the passphrase and password fields.
    pub fn forget_secrets(&self, cx: &mut App) {
        let inputs = match self {
            Self::Chooser => Vec::new(),
            Self::Export(e) => vec![&e.passphrase, &e.repeat, &e.password],
            Self::Import(d) => vec![&d.passphrase, &d.proof_pass],
        };
        for i in inputs {
            i.update(cx, |t, cx| t.set_text("", cx));
        }
    }

    /// Whether an import finished: closing the dialog then reloads and fills an empty grid.
    pub fn imported(&self) -> bool {
        matches!(self, Self::Import(d) if d.step == ImportStep::Result)
    }

    /// Whether the export asks "Replace …?": Escape then goes back to the form, as Cancel
    /// does, instead of closing the dialog.
    pub fn replacing(&self) -> bool {
        matches!(self, Self::Export(e) if matches!(e.step, ExportStep::Replace(_)))
    }
}

impl ExportSetup {
    fn new(owner: bool, generated: Option<SecretString>, cx: &mut Context<Root>) -> Self {
        let passphrase = input(cx, "passphrase", true, "");
        let repeat = input(cx, "passphrase", true, "");
        let password = input(cx, "password", true, "");
        let edits = [
            (&passphrase, ExportField::Passphrase),
            (&repeat, ExportField::Repeat),
            (&password, ExportField::Password),
        ]
        .map(|(entity, field)| {
            cx.subscribe(entity, move |root, _, _: &Edited, cx| {
                if let Some(e) = root.export_mut() {
                    match field {
                        ExportField::Passphrase => e.errors.passphrase = None,
                        ExportField::Repeat => e.errors.repeat = None,
                        ExportField::Password => e.errors.password = None,
                    }
                    e.errors.form = None;
                    cx.notify();
                }
            })
        });
        Self {
            step: ExportStep::Form,
            owner,
            include_passwords: owner,
            include_users: false,
            own: generated.is_none(),
            generated,
            copied: false,
            passphrase,
            repeat,
            password,
            errors: ExportErrors::default(),
            job: None,
            _edits: edits,
        }
    }

    /// The passphrase (canonical) and account password to export with, or the field to
    /// fix, its error shown.
    fn secrets(
        &mut self,
        cx: &mut Context<Root>,
    ) -> Result<(SecretString, SecretString), FocusHandle> {
        self.errors = ExportErrors::default();
        let passphrase = match (&self.generated, self.own) {
            (Some(generated), false) => generated.clone(),
            _ => {
                let typed = self.passphrase.read(cx).text();
                let repeat = self.repeat.read(cx).text();
                match check_own_passphrase(&typed, &repeat) {
                    Ok(passphrase) => passphrase,
                    Err(OwnPassphrase::Passphrase(text)) => {
                        self.errors.passphrase = Some(text.into());
                        return Err(self.passphrase.focus_handle(cx));
                    }
                    Err(OwnPassphrase::Repeat(text)) => {
                        self.errors.repeat = Some(text.into());
                        self.repeat.update(cx, |t, cx| t.set_text("", cx));
                        return Err(self.repeat.focus_handle(cx));
                    }
                }
            }
        };
        let password = self.password.read(cx).text();
        if password.is_empty() {
            self.errors.password = Some("Enter your account password".into());
            return Err(self.password.focus_handle(cx));
        }
        Ok((passphrase, SecretString::new(password)))
    }

    /// Empties the passphrase and password fields once their secrets are in use.
    fn clear_inputs(&self, cx: &mut Context<Root>) {
        for i in [&self.passphrase, &self.repeat, &self.password] {
            i.update(cx, |t, cx| t.set_text("", cx));
        }
    }
}

impl ImportSetup {
    fn new(first_run: bool, cx: &mut Context<Root>) -> Self {
        let passphrase = input(cx, "passphrase", true, "");
        let proof_user = input(cx, "username", false, "");
        let proof_pass = input(cx, "password", true, "");
        let edits = [
            (&passphrase, ImportField::Passphrase),
            (&proof_user, ImportField::Proof),
            (&proof_pass, ImportField::Proof),
        ]
        .map(|(entity, field)| {
            cx.subscribe(entity, move |root, _, _: &Edited, cx| {
                if let Some(d) = root.import_mut() {
                    match field {
                        ImportField::Passphrase => d.passphrase_error = None,
                        ImportField::Proof => d.proof_error = None,
                    }
                    d.error = None;
                    cx.notify();
                }
            })
        });
        Self {
            first_run,
            step: ImportStep::Choose,
            file_name: None,
            file: None,
            passphrase,
            file_error: None,
            passphrase_error: None,
            error: None,
            job: None,
            opened: None,
            users_offered: false,
            merge_sites: false,
            replace_passwords: false,
            import_users: false,
            proof_user,
            proof_pass,
            proof_error: None,
            report: None,
            to_check: Vec::new(),
            checks_started: false,
            _edits: edits,
        }
    }

    /// While a file panel is open or the import runs. Reading and opening the file can be
    /// cancelled: their results are dropped.
    fn busy(&self) -> bool {
        matches!(self.job, Some((_, Job::Picker | Job::Import)))
    }

    /// A first-run import with accounts asks for an administrator account of the file.
    fn asks_proof(&self) -> bool {
        self.first_run && self.users_offered && self.import_users
    }

    /// Whether importing as chosen changes anything already here: then Enter doesn't
    /// import, only the button does.
    fn overwrites(&self) -> bool {
        self.opened.as_ref().is_some_and(|(opened, _)| {
            let preview = opened.preview();
            preview.overwrites()
                || (self.merge_sites && !preview.site_collisions.is_empty())
                || (self.replace_passwords && !preview.replaceable_passwords.is_empty())
        })
    }
}

// ---------------------------------------------------------------------------------------
// Actions

impl Root {
    fn export_mut(&mut self) -> Option<&mut ExportSetup> {
        match self.dialog.as_mut()? {
            Dialog::Setup(s) => match s.as_mut() {
                SetupTransfer::Export(e) => Some(e),
                _ => None,
            },
            _ => None,
        }
    }

    fn import_mut(&mut self) -> Option<&mut ImportSetup> {
        match self.dialog.as_mut()? {
            Dialog::Setup(s) => match s.as_mut() {
                SetupTransfer::Import(d) => Some(d),
                _ => None,
            },
            _ => None,
        }
    }

    /// "Setup file" in the top bar (administrators): export or import.
    pub fn open_setup_chooser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.app.remote().is_some() {
            self.open_import_setup(window, cx);
            return;
        }
        if !self.app.can(Action::ManageDevice) {
            return;
        }
        self.open_dialog(Dialog::Setup(Box::new(SetupTransfer::Chooser)), window, cx);
    }

    /// "Import a setup file": signed in from the welcome card or the chooser, or from the
    /// first-run card while no account exists.
    pub fn open_import_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let first_run = match self.screen {
            Screen::Login if self.bootstrap && !self.login.busy => true,
            Screen::Main if self.app.can_connect_devices() => false,
            Screen::Login | Screen::Main => return,
        };
        let dialog = ImportSetup::new(first_run, cx);
        self.open_dialog(
            Dialog::Setup(Box::new(SetupTransfer::Import(dialog))),
            window,
            cx,
        );
    }

    pub fn open_export_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.app.remote().is_some()
            || !self.app.can(Action::ManageDevice)
            || self.devices.is_empty()
        {
            return;
        }
        let owner = self
            .app
            .current_user()
            .is_some_and(|u| u.role == Role::SystemOwner);
        let generated = match generate_passphrase() {
            Ok(p) => Some(SecretString::new(p)),
            Err(_) => {
                tracing::warn!("couldn't make a passphrase; asking for one instead");
                None
            }
        };
        let export = ExportSetup::new(owner, generated, cx);
        self.open_dialog(
            Dialog::Setup(Box::new(SetupTransfer::Export(export))),
            window,
            cx,
        );
    }

    /// Enter in a setup dialog's field.
    pub fn confirm_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Setup(s)) = &self.dialog else {
            return;
        };
        match s.as_ref() {
            SetupTransfer::Export(e) if matches!(e.step, ExportStep::Form) => {
                self.export_clicked(window, cx)
            }
            SetupTransfer::Import(d) => match d.step {
                ImportStep::Choose => self.open_chosen_file(window, cx),
                // Changing what's already here takes a click.
                ImportStep::Preview if !d.overwrites() => self.import_opened(window, cx),
                ImportStep::Preview | ImportStep::Result => {}
            },
            SetupTransfer::Chooser | SetupTransfer::Export(_) => {}
        }
    }

    fn toggle_export_option(&mut self, users: bool, cx: &mut Context<Self>) {
        let Some(e) = self.export_mut() else { return };
        if !e.owner || e.job.is_some() {
            return;
        }
        if users {
            e.include_users = !e.include_users;
        } else {
            e.include_passwords = !e.include_passwords;
        }
        cx.notify();
    }

    fn toggle_own_passphrase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = self.export_mut() else { return };
        if e.job.is_some() || e.generated.is_none() {
            return;
        }
        e.own = !e.own;
        e.errors.passphrase = None;
        e.errors.repeat = None;
        if !e.own {
            for i in [&e.passphrase, &e.repeat] {
                i.update(cx, |t, cx| t.set_text("", cx));
            }
        }
        let focus = if e.own {
            e.passphrase.focus_handle(cx)
        } else {
            e.password.focus_handle(cx)
        };
        window.focus(&focus);
        cx.notify();
    }

    fn copy_passphrase(&mut self, cx: &mut Context<Self>) {
        let Some(e) = self.export_mut() else { return };
        let Some(text) = e.generated.as_ref().map(|p| p.expose().to_string()) else {
            return;
        };
        e.copied = true;
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        cx.notify();
    }

    /// "Export…": checks the form, then asks where to save the file.
    fn export_clicked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // macOS panels don't block the window: one at a time.
        if self.picker_open {
            return;
        }
        let generation = self.next_gen();
        let session = self.session_gen;
        let Some(e) = self.export_mut() else { return };
        if e.job.is_some() || !matches!(e.step, ExportStep::Form) {
            return;
        }
        if let Err(field) = e.secrets(cx) {
            window.focus(&field);
            cx.notify();
            return;
        }
        e.job = Some((generation, Job::Picker));
        self.picker_open = true;
        cx.spawn_in(window, async move |this, cx| {
            let (folder, name) = cx
                .background_executor()
                .spawn(async { (start_folder(), default_file_name(Local::now().date_naive())) })
                .await;
            let answer = match cx.update(|_, app| app.prompt_for_new_path(&folder, Some(&name))) {
                Ok(answer) => picked(answer.await, Some),
                Err(_) => Picked::Cancelled,
            };
            let _ = this.update_in(cx, |root, window, cx| {
                root.picker_open = false;
                root.export_path_picked(session, generation, answer, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn export_path_picked(
        &mut self,
        session: u64,
        generation: u64,
        answer: Picked,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if session != self.session_gen {
            return;
        }
        let next = self.next_gen();
        let Some(e) = self.export_mut() else { return };
        if e.job != Some((generation, Job::Picker)) {
            return;
        }
        e.job = None;
        let target = match answer {
            Picked::Path(path) => path,
            Picked::Cancelled => {
                self.refocus_dialog(window, cx);
                cx.notify();
                return;
            }
            Picked::Failed => {
                e.errors.form = Some(picker_error());
                self.refocus_dialog(window, cx);
                cx.notify();
                return;
            }
        };
        let (target, changed) = with_setup_extension(target);
        if !changed {
            // The panel itself asked before replacing the name it showed.
            self.start_export(target, window, cx);
            return;
        }
        e.job = Some((next, Job::Check));
        cx.spawn_in(window, async move |this, cx| {
            let (target, taken) = cx
                .background_executor()
                .spawn(async move {
                    let taken = fs::symlink_metadata(&target).is_ok();
                    (target, taken)
                })
                .await;
            let _ = this.update_in(cx, |root, window, cx| {
                root.export_target_checked(session, next, target, taken, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn export_target_checked(
        &mut self,
        session: u64,
        generation: u64,
        target: PathBuf,
        taken: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if session != self.session_gen {
            return;
        }
        let Some(e) = self.export_mut() else { return };
        if e.job != Some((generation, Job::Check)) {
            return;
        }
        e.job = None;
        if taken {
            e.step = ExportStep::Replace(target);
            self.refocus_dialog(window, cx);
            cx.notify();
        } else {
            self.start_export(target, window, cx);
        }
    }

    /// "Cancel" (or Escape) on "Replace …?": back to the form.
    pub fn keep_existing_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = self.export_mut() else { return };
        if e.job.is_some() {
            return;
        }
        e.step = ExportStep::Form;
        self.refocus_dialog(window, cx);
        cx.notify();
    }

    fn replace_existing_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = self.export_mut() else { return };
        if e.job.is_some() {
            return;
        }
        let ExportStep::Replace(target) = std::mem::replace(&mut e.step, ExportStep::Form) else {
            return;
        };
        self.start_export(target, window, cx);
    }

    /// Exports with the form's choices and saves the file at `target`, in the background.
    /// The passphrase and password fields are emptied as their secrets go to the task.
    fn start_export(&mut self, target: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let session = self.session_gen;
        let app = self.app.clone();
        let Some(e) = self.export_mut() else { return };
        if e.job.is_some() {
            return;
        }
        e.step = ExportStep::Form;
        // The fields could change while the save panel was open.
        let (passphrase, password) = match e.secrets(cx) {
            Ok(secrets) => secrets,
            Err(field) => {
                window.focus(&field);
                cx.notify();
                return;
            }
        };
        e.clear_inputs(cx);
        let opts = ExportOptions {
            include_passwords: e.owner && e.include_passwords,
            include_users: e.owner && e.include_users,
        };
        e.job = Some((generation, Job::Save));
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let exported = app
                        .export_setup(opts, password.expose(), passphrase.expose())
                        .map_err(SaveFailure::Export)?;
                    write_atomically(&target, &exported.bytes).map_err(SaveFailure::Write)?;
                    Ok(SavedSetup {
                        path: target,
                        counts: exported.counts,
                        passwords: opts.include_passwords,
                        sha256_prefix: exported.sha256_prefix,
                        missing_passwords: exported.missing_passwords,
                    })
                })
                .await;
            let _ = this.update_in(cx, |root, window, cx| {
                root.finish_export(session, generation, result, window, cx)
            });
        })
        .detach();
        self.refocus_dialog(window, cx);
        cx.notify();
    }

    fn finish_export(
        &mut self,
        session: u64,
        generation: u64,
        result: Result<SavedSetup, SaveFailure>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if session != self.session_gen {
            return;
        }
        let Some(e) = self.export_mut() else { return };
        if e.job != Some((generation, Job::Save)) {
            return;
        }
        e.job = None;
        let mut focus = None;
        match result {
            Ok(saved) => {
                // The file is sealed: its passphrase goes.
                e.generated = None;
                e.step = ExportStep::Saved(Box::new(saved));
            }
            Err(SaveFailure::Export(err)) => match export_error(&err) {
                ExportError::Password(text) => {
                    e.errors.password = Some(text.into());
                    focus = Some(e.password.focus_handle(cx));
                }
                ExportError::Passphrase(text) if e.own => {
                    e.errors.passphrase = Some(text.into());
                    focus = Some(e.passphrase.focus_handle(cx));
                }
                ExportError::Passphrase(text) | ExportError::Form(text) => {
                    e.errors.form = Some((EXPORT_FAILED.into(), text.into()));
                }
            },
            Err(SaveFailure::Write(err)) => {
                e.errors.form = Some((
                    "Couldn't save the setup file".into(),
                    sentence(&err.to_string()).into(),
                ));
            }
        }
        match focus {
            Some(field) => window.focus(&field),
            None => self.refocus_dialog(window, cx),
        }
        cx.notify();
    }

    /// "Choose file…": asks for the setup file, then reads it in the background.
    fn choose_setup_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker_open {
            return;
        }
        let generation = self.next_gen();
        let session = self.session_gen;
        let Some(d) = self.import_mut() else { return };
        if d.job.is_some() || d.step != ImportStep::Choose {
            return;
        }
        d.job = Some((generation, Job::Picker));
        d.error = None;
        self.picker_open = true;
        let answer = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = picked(answer.await, |paths: Vec<PathBuf>| paths.into_iter().next());
            let _ = this.update_in(cx, |root, window, cx| {
                root.picker_open = false;
                root.setup_file_picked(session, generation, answer, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn setup_file_picked(
        &mut self,
        session: u64,
        generation: u64,
        answer: Picked,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if session != self.session_gen {
            return;
        }
        let next = self.next_gen();
        let Some(d) = self.import_mut() else { return };
        if d.job != Some((generation, Job::Picker)) {
            return;
        }
        d.job = None;
        match answer {
            Picked::Path(path) => {
                d.job = Some((next, Job::Read));
                d.file_error = None;
                cx.spawn_in(window, async move |this, cx| {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string());
                    let read = cx
                        .background_executor()
                        .spawn(async move { read_setup_file(&path) })
                        .await;
                    let _ = this.update_in(cx, |root, window, cx| {
                        root.setup_file_read(session, next, name, read, window, cx)
                    });
                })
                .detach();
            }
            Picked::Cancelled => {}
            Picked::Failed => d.error = Some(picker_error()),
        }
        self.refocus_dialog(window, cx);
        cx.notify();
    }

    fn setup_file_read(
        &mut self,
        session: u64,
        generation: u64,
        name: String,
        read: Result<Vec<u8>, FileProblem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if session != self.session_gen {
            return;
        }
        let Some(d) = self.import_mut() else { return };
        if d.job != Some((generation, Job::Read)) {
            return;
        }
        d.job = None;
        d.file_name = Some(name);
        match read {
            Ok(bytes) => {
                d.file = Some(Arc::new(bytes));
                d.file_error = None;
            }
            Err(problem) => {
                d.file = None;
                d.file_error = Some(problem.text().into());
            }
        }
        self.refocus_dialog(window, cx);
        cx.notify();
    }

    /// "Open": decrypts and checks the chosen file in the background.
    fn open_chosen_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let session = self.session_gen;
        let app = self.app.clone();
        let Some(d) = self.import_mut() else { return };
        if d.job.is_some() || d.step != ImportStep::Choose {
            return;
        }
        d.error = None;
        d.passphrase_error = None;
        let Some(file) = d.file.clone() else {
            d.file_error = Some("Choose a file first".into());
            cx.notify();
            return;
        };
        let passphrase = SecretString::new(canonical_passphrase(&d.passphrase.read(cx).text()));
        // A passphrase the rules refuse can't be the file's.
        if let Err(e) = validate_setup_passphrase(passphrase.expose()) {
            d.passphrase_error = Some(message(&e).into());
            window.focus(&d.passphrase.focus_handle(cx));
            cx.notify();
            return;
        }
        d.passphrase.update(cx, |t, cx| t.set_text("", cx));
        d.job = Some((generation, Job::Open));
        cx.spawn_in(window, async move |this, cx| {
            let opened = cx
                .background_executor()
                .spawn(async move {
                    let opened = app.open_setup(&file, passphrase.expose())?;
                    let summary = opened.summary();
                    let exported = exported_line(
                        summary.exported_at.with_timezone(&Local).naive_local(),
                        &summary.app_version,
                    );
                    Ok((opened, exported))
                })
                .await;
            let _ = this.update_in(cx, |root, window, cx| {
                root.setup_opened(session, generation, opened, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn setup_opened(
        &mut self,
        session: u64,
        generation: u64,
        opened: VmsResult<(OpenedSetup, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if session != self.session_gen {
            return;
        }
        let manage_users = self.app.can_import_users();
        let Some(d) = self.import_mut() else { return };
        if d.job != Some((generation, Job::Open)) {
            return;
        }
        d.job = None;
        let mut focus = None;
        match opened {
            Ok((opened, exported)) => {
                let summary = opened.summary();
                let admins = &summary.admin_usernames;
                d.users_offered = !opened.preview().accounts.is_empty()
                    && if d.first_run {
                        !admins.is_empty()
                    } else {
                        manage_users
                    };
                // On a first run the accounts come in unless turned off; signed in, only
                // when turned on.
                d.import_users = d.first_run && d.users_offered;
                d.merge_sites = false;
                d.replace_passwords = false;
                d.proof_error = None;
                if let [only] = admins.as_slice()
                    && d.first_run
                {
                    let only = only.clone();
                    d.proof_user.update(cx, |t, cx| t.set_text(only, cx));
                }
                d.opened = Some((Arc::new(opened), exported));
                d.step = ImportStep::Preview;
            }
            Err(e) => match open_error(&e) {
                OpenError::File(text) => d.file_error = Some(text.into()),
                OpenError::Passphrase(text) => {
                    d.passphrase_error = Some(text.into());
                    focus = Some(d.passphrase.focus_handle(cx));
                }
                OpenError::Form(title, help) => d.error = Some((title.into(), help.into())),
            },
        }
        match focus {
            Some(field) => window.focus(&field),
            None => self.refocus_dialog(window, cx),
        }
        cx.notify();
    }

    /// "Back" on the preview: lets go of the opened file to choose or open one again.
    fn import_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.import_mut() else { return };
        if d.job.is_some() || d.step != ImportStep::Preview {
            return;
        }
        d.opened = None;
        d.error = None;
        d.proof_error = None;
        d.proof_pass.update(cx, |t, cx| t.set_text("", cx));
        d.step = ImportStep::Choose;
        self.refocus_dialog(window, cx);
        cx.notify();
    }

    fn toggle_import_choice(
        &mut self,
        choice: ImportChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(d) = self.import_mut() else { return };
        if d.job.is_some() || d.step != ImportStep::Preview {
            return;
        }
        match choice {
            ImportChoice::MergeSites => d.merge_sites = !d.merge_sites,
            ImportChoice::ReplacePasswords => d.replace_passwords = !d.replace_passwords,
            ImportChoice::Users if d.users_offered => {
                d.import_users = !d.import_users;
                d.proof_error = None;
                if !d.import_users {
                    d.proof_pass.update(cx, |t, cx| t.set_text("", cx));
                }
                self.refocus_dialog(window, cx);
            }
            ImportChoice::Users => {}
        }
        cx.notify();
    }

    /// "Import": imports the opened file as chosen, in the background. The dialog can't
    /// be dismissed until it's done.
    fn import_opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.secrets_ok {
            return;
        }
        let generation = self.next_gen();
        let session = self.session_gen;
        let app = self.app.clone();
        let Some(d) = self.import_mut() else { return };
        if d.job.is_some() || d.step != ImportStep::Preview {
            return;
        }
        let Some((opened, _)) = d.opened.clone() else {
            return;
        };
        d.error = None;
        d.proof_error = None;
        let admin_proof = if d.asks_proof() {
            let user = d.proof_user.read(cx).text().trim().to_string();
            let pass = d.proof_pass.read(cx).text();
            if user.is_empty() || pass.is_empty() {
                d.proof_error = Some(sentence(PROOF_NEEDED).into());
                let empty = if user.is_empty() {
                    &d.proof_user
                } else {
                    &d.proof_pass
                };
                window.focus(&empty.focus_handle(cx));
                cx.notify();
                return;
            }
            d.proof_pass.update(cx, |t, cx| t.set_text("", cx));
            Some((user, SecretString::new(pass)))
        } else {
            None
        };
        let preview = opened.preview();
        // The import moves exactly these devices (it refuses a plan that changed).
        let moved: Vec<DeviceId> = preview
            .address_changes
            .iter()
            .map(|c| c.id.clone())
            .collect();
        let opts = ImportOptions {
            import_users: d.users_offered && d.import_users,
            merge_sites_by_name: d.merge_sites && !preview.site_collisions.is_empty(),
            replace_saved_passwords: d.replace_passwords
                && !preview.replaceable_passwords.is_empty(),
            admin_proof,
        };
        d.job = Some((generation, Job::Import));
        cx.spawn_in(window, async move |this, cx| {
            let (result, no_account) = cx
                .background_executor()
                .spawn(async move {
                    let result = app.import_setup(&opened, &opts);
                    // Whether the computer still has no account, for the first-run card.
                    (result, app.needs_bootstrap())
                })
                .await;
            let _ = this.update_in(cx, |root, window, cx| {
                let job = (session, generation);
                root.setup_imported(job, moved, result, no_account, window, cx)
            });
        })
        .detach();
        self.refocus_dialog(window, cx);
        cx.notify();
    }

    /// The import of `job` (the session and the dialog's number) ended; it moved the devices
    /// `moved` to another address.
    fn setup_imported(
        &mut self,
        job: (u64, u64),
        moved: Vec<DeviceId>,
        result: VmsResult<ImportReport>,
        no_account: VmsResult<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (session, generation) = job;
        if session != self.session_gen {
            return;
        }
        let Some(d) = self.import_mut() else { return };
        if d.job != Some((generation, Job::Import)) {
            return;
        }
        d.job = None;
        let first_run = d.first_run;
        if first_run && let Ok(no_account) = no_account {
            // An account may have been created meanwhile, or by this import.
            self.bootstrap = no_account;
        }
        let report = match result {
            Ok(report) => report,
            Err(e) => {
                let Some(d) = self.import_mut() else { return };
                let mut focus = None;
                match import_error(&e) {
                    ImportError::Proof(text) => {
                        d.proof_error = Some(text.into());
                        focus = Some(d.proof_pass.focus_handle(cx));
                    }
                    ImportError::Form(title, help) => d.error = Some((title.into(), help.into())),
                }
                match focus {
                    Some(field) => window.focus(&field),
                    None => self.refocus_dialog(window, cx),
                }
                cx.notify();
                return;
            }
        };
        let signed_in = report.signed_in.clone();
        let with_file_password = report.devices_with_file_password.clone();
        if let Some(d) = self.import_mut() {
            // Used up: the file's passwords go with it.
            d.opened = None;
            d.file = None;
            d.report = Some(Box::new(report));
            d.step = ImportStep::Result;
        }
        match (first_run, signed_in) {
            (false, _) => {
                // What the rows and tiles of devices the import moved or gave the file's
                // password show is about the old values: the rows start over, the tiles open
                // again, and a password held back after a refusal isn't any more.
                let changed = connections_changed(&moved, &with_file_password);
                for id in &changed {
                    self.device_health.remove(id);
                    self.device_checks.remove(id);
                    self.refusals.lift(id);
                }
                self.reload();
                for id in &changed {
                    self.restart_device_tiles(id, window, cx);
                }
                self.refresh_tile_names();
                self.set_status("Setup imported", false);
            }
            (true, Some(user)) => {
                self.show_main(&user, window, cx);
                // The dialog now covers the main screen: closing it focuses nothing.
                self.dialog_prev_focus = None;
            }
            // Still no account: the first-run card asks for the first one.
            (true, None) if self.bootstrap => self.login.notice = Some(IMPORTED_NOTICE.into()),
            (true, None) => {}
        }
        let to_check = if self.screen == crate::root::Screen::Main {
            devices_to_check(&self.devices, &with_file_password)
        } else {
            Vec::new()
        };
        if let Some(d) = self.import_mut() {
            d.to_check = to_check;
        }
        self.refocus_dialog(window, cx);
        cx.notify();
    }

    /// "Done" (or Escape) after an import: closes the dialog, reloads and, when no camera
    /// is on screen, shows the cameras.
    pub fn close_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_dialog(window, cx);
        if self.screen != Screen::Main {
            return;
        }
        self.reload();
        if self.page == crate::root::Page::Users {
            self.reload_users(cx);
        }
        if self.tile_slots().iter().all(Option::is_none) {
            let channels = self.channels_in_sidebar_order();
            self.auto_place(&channels, window, cx);
        }
        cx.notify();
    }

    /// "Check connections ({n})": checks the devices whose password came from the file,
    /// one at a time. The checks live on `Root`, so closing the dialog doesn't stop them and
    /// signing out stops the next ones.
    fn start_setup_checks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.setup_checks.as_ref().is_some_and(|c| !c.done) {
            return;
        }
        let run = self.next_gen();
        let on_main = self.screen == crate::root::Screen::Main;
        let Some(d) = self.import_mut() else { return };
        if !on_main || d.step != ImportStep::Result || d.checks_started || d.to_check.is_empty() {
            return;
        }
        d.checks_started = true;
        let ids = d.to_check.clone();
        let total = ids.len();
        let app = self.app.clone();
        let session = self.session_gen;
        // Detached: a check talking to the device when the session ends still reports, so a
        // wrong password the device counted is counted here too.
        cx.spawn_in(window, async move |this, cx| {
            for (i, id) in ids.into_iter().enumerate() {
                let step = this.update(cx, |root, cx| {
                    root.setup_check_starting(session, run, i, &id, cx)
                });
                let (device, generation) = match step {
                    Ok(CheckStep::Check(device, generation)) => (device, generation),
                    Ok(CheckStep::Skip) => continue,
                    Ok(CheckStep::Stop) | Err(_) => return,
                };
                let app = app.clone();
                let (result, refused) = cx
                    .background_executor()
                    .spawn(async move { probe_counting_refusal(&app, &id) })
                    .await;
                let done = this.update_in(cx, |root, window, cx| {
                    let check = (session, run, generation);
                    root.setup_check_done(check, &device, result, refused, window, cx)
                });
                if done.is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |root, cx| root.setup_checks_done(session, run, cx));
        })
        .detach();
        self.setup_checks = Some(SetupChecks {
            run,
            total,
            current: 0,
            connected: 0,
            failed: 0,
            done: false,
        });
        cx.notify();
    }

    /// The `i`th check of `run` starts: the device as it is now and the check's number, or
    /// skipped (see [`check_turn`]; a device held back counts as failed), or the checks stop.
    fn setup_check_starting(
        &mut self,
        session: u64,
        run: u64,
        i: usize,
        id: &DeviceId,
        cx: &mut Context<Self>,
    ) -> CheckStep {
        if session != self.session_gen {
            return CheckStep::Stop;
        }
        let Some(checks) = self.setup_checks.as_mut().filter(|c| c.run == run) else {
            return CheckStep::Stop;
        };
        checks.current = i + 1;
        let total = checks.total;
        let here = self.devices.iter().find(|d| &d.id == id).cloned();
        let held = self.refusals.held(id).map(|(problem, _)| problem);
        match check_turn(here.as_ref(), self.device_health.get(id), held) {
            CheckTurn::Check => {}
            CheckTurn::Skip => return CheckStep::Skip,
            CheckTurn::Refused => {
                checks.failed += 1;
                cx.notify();
                return CheckStep::Skip;
            }
        }
        let Some(device) = here else {
            return CheckStep::Skip;
        };
        // Registered like Check connection's checks: saving new values or removing the device
        // meanwhile drops the result.
        let generation = self.next_gen();
        self.device_checks.insert(id.clone(), generation);
        self.device_health
            .insert(id.clone(), DeviceHealth::Checking);
        self.set_status(check_progress(i + 1, total), false);
        cx.notify();
        CheckStep::Check(Box::new(device), generation)
    }

    /// A check of `device` ended. `check` is the session, the run and the check's number.
    fn setup_check_done(
        &mut self,
        check: (u64, u64, u64),
        device: &Device,
        result: VmsResult<ProbeResult>,
        refused: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (session, run, generation) = check;
        let signed_out = session != self.session_gen;
        let current = signed_out || self.device_checks.get(&device.id) == Some(&generation);
        // Devices count wrong passwords per computer, across sign-outs.
        self.note_check(device, &result, refused.as_deref(), current);
        if signed_out {
            return;
        }
        if !current {
            // It tried values that were replaced meanwhile, or the device is gone; the cameras
            // it may have refreshed still show.
            self.reload();
            cx.notify();
            return;
        }
        self.device_checks.remove(&device.id);
        let connected = result.is_ok();
        let reopen = reopen_after_check(&result);
        let health = match result {
            Ok(r) if r.warnings.is_empty() => DeviceHealth::Ok,
            Ok(r) => DeviceHealth::Warn(r.warnings),
            Err(e) => DeviceHealth::Failed {
                problem: e.device_problem(),
                detail: e.to_string(),
            },
        };
        self.device_health.insert(device.id.clone(), health);
        if let Some(checks) = self.setup_checks.as_mut().filter(|c| c.run == run) {
            if connected {
                checks.connected += 1;
            } else {
                checks.failed += 1;
            }
        }
        // A check can refresh the device's cameras.
        self.reload();
        self.reopen_checked_tiles(&device.id, reopen, window, cx);
        cx.notify();
    }

    fn setup_checks_done(&mut self, session: u64, run: u64, cx: &mut Context<Self>) {
        if session != self.session_gen {
            return;
        }
        let Some(checks) = self.setup_checks.as_mut().filter(|c| c.run == run) else {
            return;
        };
        checks.done = true;
        let summary = checks_summary(checks.connected, checks.failed);
        self.set_status(summary, false);
        cx.notify();
    }
}

/// A checkbox of the import preview.
#[derive(Clone, Copy)]
enum ImportChoice {
    MergeSites,
    ReplacePasswords,
    Users,
}

// ---------------------------------------------------------------------------------------
// Rendering

/// A choice in the chooser: an icon, a title and what it does. Disabled, the subtitle says
/// why and the card takes no clicks.
fn option_card(
    id: &'static str,
    path: &'static str,
    title: &'static str,
    subtitle: &'static str,
    enabled: bool,
) -> Stateful<Div> {
    let card = div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(12.))
        .px(px(16.))
        .py(px(12.))
        .rounded(px(RADIUS_L))
        .bg(rgb(colors().raised))
        .border_1()
        .border_color(hairline())
        .child(icon(path).text_color(rgb(colors().text_2)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors().text))
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(colors().text_2))
                        .child(subtitle),
                ),
        );
    if enabled {
        card.cursor_pointer().hover(|s| s.bg(rgb(colors().hover)))
    } else {
        card.opacity(0.5)
    }
}

/// A checkbox that takes clicks only when `enabled`, sized to its label.
fn choice_box(
    id: &'static str,
    label_text: &'static str,
    on: bool,
    enabled: bool,
) -> Stateful<Div> {
    let c = checkbox(id, label_text, on);
    if enabled {
        c
    } else {
        c.opacity(0.5).cursor_default()
    }
}

/// A checkbox with a hint under its label.
fn with_hint(control: impl IntoElement, text: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_col()
        .child(div().flex().child(control))
        .child(hint(text).pl(px(24.)))
}

/// A labelled list of short lines.
fn section(title: &'static str, rows: Vec<String>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(label(title))
        .children(listed(rows).into_iter().map(|row| {
            div()
                .text_size(px(12.))
                .line_height(px(16.))
                .text_color(rgb(colors().text_2))
                .child(row)
        }))
}

/// A line of body text.
fn body_line(text: impl Into<SharedString>) -> Div {
    div().text_color(rgb(colors().text_2)).child(text.into())
}

/// "Cancel" in a footer; it does nothing (and looks it) while the dialog is busy.
fn cancel_button(id: &'static str, busy: bool, cx: &mut Context<Root>) -> Stateful<Div> {
    button(id, "Cancel")
        .when(busy, |b| b.opacity(0.5).cursor_default())
        .on_click(cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)))
}

/// The devices of an export that went without a password.
fn missing_notice(rows: &[DeviceRow]) -> Div {
    let names: Vec<String> = rows.iter().map(|r| r.name.clone()).collect();
    notice_lines(
        NoticeKind::Warn,
        "These devices have no password in the file",
        vec![
            notice_text(names_text(&names)).into_any_element(),
            notice_text("Enter each device's password after import").into_any_element(),
        ],
    )
}

impl Root {
    /// The current step of a setup dialog.
    pub fn setup_frame(&self, s: &SetupTransfer, cx: &mut Context<Self>) -> DialogFrame {
        match s {
            SetupTransfer::Chooser => self.chooser_frame(cx),
            SetupTransfer::Export(e) => match &e.step {
                ExportStep::Form => self.export_form_frame(e, cx),
                ExportStep::Replace(path) => replace_frame(path, cx),
                ExportStep::Saved(saved) => saved_frame(saved, cx),
            },
            SetupTransfer::Import(d) => match (d.step, &d.opened, &d.report) {
                (ImportStep::Preview, Some((opened, exported)), _) => {
                    self.preview_frame(d, opened, exported, cx)
                }
                (ImportStep::Result, _, Some(report)) => self.result_frame(d, report, cx),
                _ => self.choose_frame(d, cx),
            },
        }
    }

    fn chooser_frame(&self, cx: &mut Context<Self>) -> DialogFrame {
        let can_export = !self.devices.is_empty();
        let export = option_card(
            "setup-export",
            ICON_DOWNLOAD,
            "Export this setup",
            if can_export {
                "Save an encrypted file to set up another computer"
            } else {
                "Add a device first"
            },
            can_export,
        )
        .when(can_export, |c| {
            c.on_click(cx.listener(|this, _, window, cx| this.open_export_setup(window, cx)))
        });
        let import = option_card(
            "setup-import",
            ICON_GROUP,
            "Import a setup file",
            "Add sites, devices and layouts from another computer",
            true,
        )
        .on_click(cx.listener(|this, _, window, cx| this.open_import_setup(window, cx)));
        DialogFrame::new("Move setup to another computer")
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(export)
                    .child(import),
            )
            .footer_right(cancel_button("setup-cancel", false, cx))
    }

    fn export_form_frame(&self, e: &ExportSetup, cx: &mut Context<Self>) -> DialogFrame {
        let busy = e.job.is_some();
        let primary_button = match e.job {
            Some((_, Job::Picker)) => primary_disabled("export-primary", "Export…"),
            Some(_) => primary_busy("export-primary", "Exporting…"),
            None => primary("export-primary", "Export…")
                .on_click(cx.listener(|this, _, window, cx| this.export_clicked(window, cx))),
        };
        let options = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(with_hint(
                choice_box(
                    "export-passwords",
                    "Include device passwords",
                    e.owner && e.include_passwords,
                    e.owner && !busy,
                )
                .when(e.owner, |c| {
                    c.on_click(cx.listener(|this, _, _, cx| this.toggle_export_option(false, cx)))
                }),
                if e.owner {
                    "Without them, enter each device's password again on the other computer"
                } else {
                    "Only the system owner can export passwords"
                },
            ))
            .child(with_hint(
                choice_box(
                    "export-users",
                    "Include user accounts",
                    e.owner && e.include_users,
                    e.owner && !busy,
                )
                .when(e.owner, |c| {
                    c.on_click(cx.listener(|this, _, _, cx| this.toggle_export_option(true, cx)))
                }),
                if e.owner {
                    "Brings the same sign-ins to the other computer. Accounts that already exist \
                     there are left as they are"
                } else {
                    "Only the system owner can export user accounts"
                },
            ));
        DialogFrame::new("Export this setup")
            .width(480.)
            .body_id("setup-export-form")
            .child(body_line(
                "Save sites, devices, cameras, groups and layouts to an encrypted file. Import \
                 it on another computer to get the same setup.",
            ))
            .child(options)
            .child(self.passphrase_section(e, busy, cx))
            .child(
                field("Your account password", e.password.clone())
                    .when_some(e.errors.password.clone(), |f, t| f.child(field_error(t))),
            )
            .when_some(e.errors.form.clone(), |f, (title, help)| {
                f.child(notice(NoticeKind::Error, title, help))
            })
            .footer_right(cancel_button("export-cancel", busy, cx))
            .footer_right(primary_button)
    }

    /// The generated passphrase with "Copy", or the own passphrase and its repeat.
    fn passphrase_section(&self, e: &ExportSetup, busy: bool, cx: &mut Context<Self>) -> Div {
        let mut section = div().flex().flex_col().gap(px(12.));
        if let (Some(generated), false) = (&e.generated, e.own) {
            let (copy_icon, copy_label) = if e.copied {
                (ICON_CHECK, "Copied")
            } else {
                (ICON_COPY, "Copy")
            };
            section = section.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(label("Passphrase"))
                    .child(
                        div()
                            .h(px(44.))
                            .pl(px(12.))
                            .pr(px(6.))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .rounded(px(RADIUS))
                            .bg(rgb(colors().bg_deep))
                            .border_1()
                            .border_color(hairline())
                            .child(icon(ICON_KEY))
                            .child(
                                div()
                                    .flex_1()
                                    .clip_line()
                                    .font_family(MONO)
                                    .text_size(px(13.))
                                    .text_color(rgb(colors().text))
                                    .child(generated.expose().to_string()),
                            )
                            .child(
                                icon_label_button("export-copy", copy_icon, copy_label).on_click(
                                    cx.listener(|this, _, _, cx| this.copy_passphrase(cx)),
                                ),
                            ),
                    )
                    .child(hint("You need it to import, and it can't be recovered")),
            );
        }
        if e.generated.is_some() {
            section = section.child(div().flex().child(
                choice_box("export-own", "Use my own passphrase", e.own, !busy).on_click(
                    cx.listener(|this, _, window, cx| this.toggle_own_passphrase(window, cx)),
                ),
            ));
        }
        if e.own {
            let typed = e.passphrase.read(cx).text();
            section = section
                .child(
                    field("Passphrase", e.passphrase.clone())
                        .child(render_passphrase_meter(&typed))
                        .when_some(e.errors.passphrase.clone(), |f, t| f.child(field_error(t)))
                        .child(hint(
                            "At least 16 characters. You need it to import, and it can't be \
                             recovered",
                        )),
                )
                .child(
                    field("Repeat passphrase", e.repeat.clone())
                        .when_some(e.errors.repeat.clone(), |f, t| f.child(field_error(t))),
                );
        }
        section
    }

    fn choose_frame(&self, d: &ImportSetup, cx: &mut Context<Self>) -> DialogFrame {
        let primary_button = match d.job {
            Some((_, Job::Open)) => primary_busy("import-primary", "Opening…"),
            Some(_) => primary_disabled("import-primary", "Open"),
            None => primary("import-primary", "Open")
                .on_click(cx.listener(|this, _, window, cx| this.open_chosen_file(window, cx))),
        };
        let file_row = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .child(
                icon_label_button("import-choose", ICON_GROUP, "Choose file…")
                    .when(d.job.is_some(), |b| b.opacity(0.5).cursor_default())
                    .on_click(
                        cx.listener(|this, _, window, cx| this.choose_setup_file(window, cx)),
                    ),
            )
            .when_some(d.file_name.clone(), |r, name| {
                r.child(
                    div()
                        .flex_1()
                        .clip_line()
                        .font_family(MONO)
                        .text_size(px(12.))
                        .text_color(rgb(colors().text_2))
                        .child(name),
                )
            });
        let typed_pp = d.passphrase.read(cx).text();
        DialogFrame::new("Import a setup file")
            .width(480.)
            .body_id("setup-import-file")
            .child(
                div()
                    .p(px(10.))
                    .bg(rgb(colors().bg_deep))
                    .border_1()
                    .border_color(hairline())
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        img(crate::assets::AUTH_ART_VAULT)
                            .size(px(52.))
                            .flex_none()
                            .object_fit(ObjectFit::Cover),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(heading("Encrypted AES-256-GCM .uvms restore"))
                            .child(hint(
                                "Paste your 25-character code or custom passphrase to preview changes before importing.",
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(label("Setup file"))
                    .child(file_row)
                    .when_some(d.file_error.clone(), |f, t| f.child(field_error(t))),
            )
            .child(
                field("Passphrase", d.passphrase.clone())
                    .child(render_passphrase_meter(&typed_pp))
                    .when_some(d.passphrase_error.clone(), |f, t| f.child(field_error(t))),
            )
            .when_some(d.error.clone(), |f, (title, help)| {
                f.child(notice(NoticeKind::Error, title, help))
            })
            .footer_right(cancel_button("import-cancel", d.busy(), cx))
            .footer_right(primary_button)
    }

    fn preview_frame(
        &self,
        d: &ImportSetup,
        opened: &OpenedSetup,
        exported: &str,
        cx: &mut Context<Self>,
    ) -> DialogFrame {
        let summary = opened.summary();
        let preview = opened.preview();
        let importing = d.job.is_some();
        let primary_button = if importing {
            primary_busy("import-primary", "Importing…")
        } else if !self.secrets_ok {
            primary_disabled("import-primary", "Import")
        } else {
            primary("import-primary", "Import")
                .on_click(cx.listener(|this, _, window, cx| this.import_opened(window, cx)))
        };
        let about = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().child(exported.to_string()))
            .when_some(counts_line(&summary.counts), |a, line| {
                a.child(body_line(line))
            })
            .child(meta(format!("sha256 {}", summary.sha256_prefix)));
        let passwords = if summary.counts.devices == 0 {
            None
        } else if summary.includes_passwords {
            passwords_line(&summary.counts, true).map(body_line)
        } else {
            Some(notice(
                NoticeKind::Warn,
                "Device passwords not included",
                "Enter each device's password after import",
            ))
        };
        let conflicts = conflict_lines(&preview.skipped);
        DialogFrame::new("Import a setup file")
            .width(520.)
            .body_id("setup-import-preview")
            .when_some(self.secrets_notice(), |f, n| f.child(n))
            .child(about)
            .when_some(passwords, |f, p| f.child(p))
            .when_some(updated_here(&preview.stats), |f, what| {
                f.child(field_warning(format!("Already here and updated: {what}")))
            })
            .when(!preview.site_collisions.is_empty(), |f| {
                f.child(collisions_section(d, preview, importing, cx))
            })
            .when(!preview.address_changes.is_empty(), |f| {
                f.child(section(
                    "Devices moving to another address",
                    preview.address_changes.iter().map(address_line).collect(),
                ))
            })
            .when(!conflicts.is_empty(), |f| {
                f.child(section("Not imported", conflicts))
            })
            .when(!preview.replaceable_passwords.is_empty(), |f| {
                f.child(replace_section(d, preview, importing, cx))
            })
            .when(!preview.accounts.is_empty(), |f| {
                f.child(accounts_section(d, preview, importing, cx))
            })
            .when_some(d.error.clone(), |f, (title, help)| {
                f.child(notice(NoticeKind::Error, title, help))
            })
            .footer_left(
                button("import-back", "Back")
                    .when(importing, |b| b.opacity(0.5).cursor_default())
                    .on_click(cx.listener(|this, _, window, cx| this.import_back(window, cx))),
            )
            .footer_right(cancel_button("import-cancel", importing, cx))
            .footer_right(primary_button)
    }

    fn result_frame(
        &self,
        d: &ImportSetup,
        report: &ImportReport,
        cx: &mut Context<Self>,
    ) -> DialogFrame {
        let lines = result_lines(&report.stats, report.kept_users.len());
        let needing: Vec<String> = report
            .devices_needing_password
            .iter()
            .map(|r| r.name.clone())
            .collect();
        DialogFrame::new("Setup imported")
            .width(480.)
            .body_id("setup-import-result")
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .children(lines.into_iter().map(body_line)),
            )
            .when(!report.renamed_sites.is_empty(), |f| {
                f.child(section(
                    "Renamed sites",
                    report
                        .renamed_sites
                        .iter()
                        .map(|s| format!("{} → {}", s.file_name, s.name))
                        .collect(),
                ))
            })
            .when(!report.kept_users.is_empty(), |f| {
                f.child(hint(format!(
                    "Accounts already here were left as they are: {}",
                    names_text(&report.kept_users)
                )))
            })
            .when(!report.demoted_users.is_empty(), |f| {
                f.child(hint(format!(
                    "Imported as administrators: {}",
                    names_text(&report.demoted_users)
                )))
            })
            .when(!needing.is_empty(), |f| {
                f.child(notice(
                    NoticeKind::Warn,
                    "These devices need their password",
                    names_text(&needing),
                ))
            })
            .when(
                self.screen == crate::root::Screen::Main && !d.to_check.is_empty(),
                |f| f.child(self.checks_row(d, cx)),
            )
            .footer_right(
                primary("import-done", "Done")
                    .on_click(cx.listener(|this, _, window, cx| this.close_import(window, cx))),
            )
    }

    /// "Check connections ({n})", then how the checks go.
    fn checks_row(&self, d: &ImportSetup, cx: &mut Context<Self>) -> Div {
        match (&self.setup_checks, d.checks_started) {
            (checks, false) => {
                let other_running = checks.as_ref().is_some_and(|c| !c.done);
                div().flex().child(
                    button("import-check", check_button_label(d.to_check.len()))
                        .when(other_running, |b| b.opacity(0.5).cursor_default())
                        .on_click(
                            cx.listener(|this, _, window, cx| this.start_setup_checks(window, cx)),
                        ),
                )
            }
            (Some(c), true) if !c.done => div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(icon(ICON_LOADER))
                .child(
                    body_line(check_progress(c.current.max(1), c.total))
                        .flex_1()
                        .min_w_0(),
                ),
            (Some(c), true) => body_line(checks_summary(c.connected, c.failed)),
            (None, true) => div(),
        }
    }
}

/// "Replace “{name}”?" after ".uvms" was added to a name that's taken.
fn replace_frame(path: &Path, cx: &mut Context<Root>) -> DialogFrame {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    DialogFrame::new(format!("Replace “{name}”?"))
        .width(400.)
        .child(body_line(
            "A file with this name already exists in this folder",
        ))
        .footer_right(
            button("export-keep", "Cancel")
                .on_click(cx.listener(|this, _, window, cx| this.keep_existing_file(window, cx))),
        )
        .footer_right(
            danger("export-replace", "Replace").on_click(
                cx.listener(|this, _, window, cx| this.replace_existing_file(window, cx)),
            ),
        )
}

/// "Setup saved": where, what, the fingerprint and what's missing.
fn saved_frame(saved: &SavedSetup, cx: &mut Context<Root>) -> DialogFrame {
    let file_name = saved
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let folder = saved
        .path
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let reveal = saved.path.clone();
    DialogFrame::new("Setup saved")
        .width(480.)
        .body_id("setup-export-saved")
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .truncate_at(438.)
                        .font_family(MONO)
                        .text_size(px(13.))
                        .text_color(rgb(colors().text))
                        .child(file_name),
                )
                .child(meta(folder).truncate_at(438.)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .when_some(counts_line(&saved.counts), |d, line| {
                    d.child(body_line(line))
                })
                .when_some(passwords_line(&saved.counts, saved.passwords), |d, line| {
                    d.child(body_line(line))
                })
                .child(meta(format!("sha256 {}", saved.sha256_prefix))),
        )
        .when(!saved.missing_passwords.is_empty(), |f| {
            f.child(missing_notice(&saved.missing_passwords))
        })
        .child(notice(
            NoticeKind::Info,
            "Delete the file after the other computer is set up",
            "",
        ))
        .footer_left(
            icon_label_button("export-reveal", ICON_GROUP, "Show in folder")
                .on_click(cx.listener(move |_, _, _, cx| cx.reveal_path(&reveal))),
        )
        .footer_right(
            primary("export-done", "Done")
                .on_click(cx.listener(|this, _, window, cx| this.close_dialog(window, cx))),
        )
}

/// Sites of the file whose name a site here has, and "Merge into the existing site with the
/// same name".
fn collisions_section(
    d: &ImportSetup,
    preview: &SetupPreview,
    importing: bool,
    cx: &mut Context<Root>,
) -> Div {
    let rows = preview
        .site_collisions
        .iter()
        .map(|c| collision_line(c, d.merge_sites))
        .collect();
    section("Sites with a name already used here", rows).child(
        div().flex().pt(px(4.)).child(
            choice_box(
                "import-merge",
                "Merge into the existing site with the same name",
                d.merge_sites,
                !importing,
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_import_choice(ImportChoice::MergeSites, window, cx)
            })),
        ),
    )
}

/// "Use the file's passwords for devices already here" and those devices.
fn replace_section(
    d: &ImportSetup,
    preview: &SetupPreview,
    importing: bool,
    cx: &mut Context<Root>,
) -> Div {
    let names: Vec<String> = preview
        .replaceable_passwords
        .iter()
        .map(|r| r.name.clone())
        .collect();
    with_hint(
        choice_box(
            "import-replace",
            "Use the file's passwords for devices already here",
            d.replace_passwords,
            !importing,
        )
        .on_click(cx.listener(|this, _, window, cx| {
            this.toggle_import_choice(ImportChoice::ReplacePasswords, window, cx)
        })),
        names_text(&names),
    )
}

/// The file's accounts (administrators flagged), "Import user accounts" and, on a first
/// run, the administrator account to sign in with.
fn accounts_section(
    d: &ImportSetup,
    preview: &SetupPreview,
    importing: bool,
    cx: &mut Context<Root>,
) -> Div {
    let rows = preview.accounts.iter().take(LISTED).map(|a| {
        let (who, what) = account_text(a);
        let admin = a.role.implicit_global();
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(px(12.))
            .line_height(px(16.))
            .child(
                div()
                    .flex_1()
                    .clip_line()
                    .text_color(rgb(colors().text))
                    .child(who),
            )
            .child(
                div()
                    .flex_none()
                    .when(admin, |d| {
                        d.text_color(rgb(colors().text))
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!admin, |d| d.text_color(rgb(colors().muted)))
                    .child(what),
            )
    });
    let more = preview.accounts.len().saturating_sub(LISTED);
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(label("Accounts"))
        .children(rows)
        .when(more > 0, |s| s.child(hint(format!("and {more} more"))))
        .when(d.users_offered, |s| {
            let toggle = choice_box(
                "import-users",
                "Import user accounts",
                d.import_users,
                !importing,
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_import_choice(ImportChoice::Users, window, cx)
            }));
            s.child(div().pt(px(4.)).child(if d.first_run {
                with_hint(
                    toggle,
                    "Turn off to create a new administrator on this computer instead",
                )
            } else {
                div().flex().child(toggle)
            }))
        })
        .when(d.asks_proof(), |s| {
            s.child(
                div()
                    .pt(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(heading(
                        "Sign in with an administrator account from the file",
                    ))
                    .child(field("Username", d.proof_user.clone()))
                    .child(
                        field("Password", d.proof_pass.clone())
                            .when_some(d.proof_error.clone(), |f, t| f.child(field_error(t)))
                            .child(hint("You'll use this account on this computer")),
                    ),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui::*` above brings gpui's own `test` attribute: these are plain tests.
    use std::prelude::v1::test;
    use vms_application::DeviceAddress;
    use vms_domain::SiteId;

    /// A new, empty folder under the system temp folder.
    fn temp_folder(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("unified-vms-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn entries(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn default_file_name_uses_the_local_date() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();
        assert_eq!(default_file_name(date), "unified-vms-setup-2026-12-06.uvms");
        let date = NaiveDate::from_ymd_opt(2027, 1, 9).unwrap();
        assert_eq!(default_file_name(date), "unified-vms-setup-2027-01-09.uvms");
        let today = Local::now().date_naive();
        assert_eq!(
            default_file_name(today),
            format!("unified-vms-setup-{}.uvms", today.format("%Y-%m-%d"))
        );
    }

    #[test]
    fn setup_extension_is_added_only_when_missing() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(
            with_setup_extension(p("/home/a/setup.uvms")),
            (p("/home/a/setup.uvms"), false)
        );
        assert_eq!(
            with_setup_extension(p("/home/a/Setup.UVMS")),
            (p("/home/a/Setup.UVMS"), false)
        );
        assert_eq!(
            with_setup_extension(p("/home/a/setup")),
            (p("/home/a/setup.uvms"), true)
        );
        assert_eq!(
            with_setup_extension(p("/home/a/setup.zip")),
            (p("/home/a/setup.zip.uvms"), true)
        );
        assert_eq!(
            with_setup_extension(p("/home/a/setup.")),
            (p("/home/a/setup.uvms"), true)
        );
        assert_eq!(with_setup_extension(p("setup")), (p("setup.uvms"), true));
        assert_eq!(with_setup_extension(p("/")), (p("/"), false));
    }

    #[test]
    fn size_limit_is_32_mib() {
        assert!(size_ok(0));
        assert!(size_ok(32 * 1024 * 1024));
        assert!(!size_ok(32 * 1024 * 1024 + 1));
        assert_eq!(check_stat(true, 10), Ok(()));
        assert_eq!(check_stat(false, 10), Err(FileProblem::NotSetupFile));
        assert_eq!(
            check_stat(true, 32 * 1024 * 1024 + 1),
            Err(FileProblem::TooLarge)
        );
    }

    #[test]
    fn reading_a_setup_file_checks_size_kind_and_magic() {
        let folder = temp_folder("read");
        let good = folder.join("good.uvms");
        let contents = b"UVMSETUP\x01\x00rest of the file";
        fs::write(&good, contents).unwrap();
        assert_eq!(read_setup_file(&good).unwrap(), contents);

        let other = folder.join("notes.txt");
        fs::write(&other, b"hello, this is not a setup file").unwrap();
        assert_eq!(read_setup_file(&other), Err(FileProblem::NotSetupFile));

        let empty = folder.join("empty.uvms");
        fs::write(&empty, b"").unwrap();
        assert_eq!(read_setup_file(&empty), Err(FileProblem::NotSetupFile));

        // Sparse: nothing is written, the stat alone refuses it.
        let large = folder.join("large.uvms");
        let file = File::create(&large).unwrap();
        file.set_len(MAX_SETUP_FILE_BYTES as u64 + 1).unwrap();
        drop(file);
        assert_eq!(read_setup_file(&large), Err(FileProblem::TooLarge));

        assert_eq!(read_setup_file(&folder), Err(FileProblem::NotSetupFile));
        assert_eq!(
            read_setup_file(&folder.join("missing.uvms")),
            Err(FileProblem::Unreadable(io::ErrorKind::NotFound))
        );
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn file_problems_have_their_copy() {
        assert_eq!(
            FileProblem::NotSetupFile.text(),
            "This isn't a Unified VMS setup file"
        );
        assert_eq!(
            FileProblem::TooLarge.text(),
            "This file is too large to be a setup file"
        );
        assert_eq!(
            FileProblem::Unreadable(io::ErrorKind::Other).text(),
            "Couldn't read this file"
        );
    }

    #[test]
    fn atomic_write_replaces_the_file_and_leaves_nothing_behind() {
        let folder = temp_folder("write");
        let target = folder.join("setup.uvms");
        write_atomically(&target, b"first").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"first");
        write_atomically(&target, b"second").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"second");
        assert_eq!(entries(&folder), ["setup.uvms"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&target).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_failed_atomic_write_removes_its_temporary_file() {
        let folder = temp_folder("write-fail");
        // A folder can't be replaced by a file.
        let target = folder.join("taken");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("inside"), b"x").unwrap();
        assert!(write_atomically(&target, b"data").is_err());
        assert_eq!(entries(&folder), ["taken"]);
        // A folder that doesn't exist fails before anything is written.
        assert!(write_atomically(&folder.join("missing").join("setup.uvms"), b"data").is_err());
        assert_eq!(entries(&folder), ["taken"]);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn connection_checks_skip_this_computer_and_special_addresses() {
        for host in [
            "192.168.1.64",
            "10.0.0.5",
            "172.16.4.2",
            "8.8.8.8",
            "nvr.example.com",
            "nvr-gudang",
            "2001:db8::10",
            "[2001:db8::10]",
            "fd12:3456::1",
            " 192.168.1.64 ",
            "1.2.3",
        ] {
            assert!(checkable_host(host), "{host} should be checked");
        }
        for host in [
            "",
            "localhost",
            "LOCALHOST",
            "localhost.",
            "cam.localhost",
            "ip6-localhost",
            "127.0.0.1",
            "127.1.2.3",
            "127.1",
            "0x7f.0.0.1",
            "0177.0.0.1",
            "2130706433",
            "0.0.0.0",
            "0",
            "0.1.2.3",
            "169.254.10.20",
            "224.0.0.1",
            "239.255.255.250",
            "255.255.255.255",
            "::1",
            "[::1]",
            "::",
            "::ffff:127.0.0.1",
            "::ffff:169.254.1.1",
            "fe80::1",
            "fe80::1%en0",
            "[fe80::1%25en0]",
            "ff02::1",
        ] {
            assert!(!checkable_host(host), "{host} should be skipped");
        }
    }

    #[test]
    fn loose_ipv4_reads_resolver_shorthand() {
        assert_eq!(loose_ipv4("127.1"), Some(Ipv4Addr::new(127, 0, 0, 1)));
        assert_eq!(loose_ipv4("10.1.258"), Some(Ipv4Addr::new(10, 1, 1, 2)));
        assert_eq!(loose_ipv4("0x0a.0.0.1"), Some(Ipv4Addr::new(10, 0, 0, 1)));
        assert_eq!(loose_ipv4("012.0.0.1"), Some(Ipv4Addr::new(10, 0, 0, 1)));
        assert_eq!(loose_ipv4("167772161"), Some(Ipv4Addr::new(10, 0, 0, 1)));
        assert_eq!(loose_ipv4("256.0.0.1"), None);
        assert_eq!(loose_ipv4("1.2.3.4.5"), None);
        assert_eq!(loose_ipv4("1.2.65536"), None);
        assert_eq!(loose_ipv4("08.0.0.1"), None);
        assert_eq!(loose_ipv4("nvr.local"), None);
        assert_eq!(loose_ipv4("1..2"), None);
    }

    #[test]
    fn devices_to_check_keep_order_and_skip_what_has_no_check() {
        let site = SiteId::new();
        let device = |host: &str, vendor: Vendor| Device::new(site.clone(), "Device", vendor, host);
        let a = device("192.168.1.10", Vendor::Hikvision);
        let b = device("127.0.0.1", Vendor::Dahua);
        let c = device("192.168.1.12", Vendor::GenericRtsp);
        let d = device("nvr.example.com", Vendor::Ezviz);
        let devices = vec![a.clone(), b.clone(), c.clone(), d.clone()];
        let unknown = DeviceId::new();
        let ids = vec![
            d.id.clone(),
            unknown,
            b.id.clone(),
            c.id.clone(),
            a.id.clone(),
        ];
        assert_eq!(devices_to_check(&devices, &ids), vec![d.id, a.id]);

        let many: Vec<Device> = (0..70)
            .map(|i| device(&format!("10.0.0.{i}"), Vendor::Hikvision))
            .filter(|d| checkable_host(&d.host))
            .collect();
        let ids: Vec<DeviceId> = many.iter().map(|d| d.id.clone()).collect();
        let checked = devices_to_check(&many, &ids);
        assert_eq!(checked.len(), MAX_CHECKS);
        assert_eq!(checked[..], ids[..MAX_CHECKS]);
    }

    #[test]
    fn checks_after_an_import_never_send_a_held_back_password() {
        let nvr = Device::new(SiteId::new(), "NVR", Vendor::Hikvision, "192.168.1.20");
        let rejected = DeviceProblem::CredentialsRejected { tries_left: None };
        let locked = DeviceProblem::Locked { unlock_in_s: None };
        let failed = |problem: &DeviceProblem| DeviceHealth::Failed {
            problem: problem.clone(),
            detail: "x".into(),
        };
        assert_eq!(check_turn(Some(&nvr), None, None), CheckTurn::Check);
        assert_eq!(
            check_turn(Some(&nvr), Some(&DeviceHealth::Ok), None),
            CheckTurn::Check
        );
        // Another failure, or video's Basic finding, doesn't stop the check.
        let unreachable = failed(&DeviceProblem::Unreachable);
        assert_eq!(
            check_turn(Some(&nvr), Some(&unreachable), None),
            CheckTurn::Check
        );
        assert_eq!(
            check_turn(Some(&nvr), None, Some(&DeviceProblem::UnsupportedAuth)),
            CheckTurn::Check
        );
        // Gone, at an address that isn't checked, or a check of its own runs.
        assert_eq!(check_turn(None, None, None), CheckTurn::Skip);
        let local = Device::new(SiteId::new(), "NVR", Vendor::Hikvision, "127.0.0.1");
        assert_eq!(check_turn(Some(&local), None, None), CheckTurn::Skip);
        assert_eq!(
            check_turn(Some(&nvr), Some(&DeviceHealth::Checking), Some(&rejected)),
            CheckTurn::Skip
        );
        // Refused since the import (its tiles, a search, Check connection): no second try.
        assert_eq!(
            check_turn(Some(&nvr), Some(&failed(&rejected)), None),
            CheckTurn::Refused
        );
        assert_eq!(
            check_turn(Some(&nvr), Some(&unreachable), Some(&rejected)),
            CheckTurn::Refused
        );
        // A lock ends with time: the device is checked again, as Check connection does.
        assert_eq!(
            check_turn(Some(&nvr), Some(&unreachable), Some(&locked)),
            CheckTurn::Check
        );
        assert_eq!(
            check_turn(Some(&nvr), Some(&failed(&locked)), Some(&locked)),
            CheckTurn::Check
        );
    }

    #[test]
    fn counts_show_only_what_the_file_holds() {
        let counts = SetupCounts {
            sites: 1,
            areas: 0,
            devices: 3,
            channels: 40,
            groups: 1,
            layouts: 2,
            passwords: 2,
            users: 0,
        };
        assert_eq!(
            counts_line(&counts).as_deref(),
            Some("1 site · 3 devices · 40 cameras · 1 group · 2 layouts")
        );
        assert_eq!(counts_line(&SetupCounts::default()), None);
        assert_eq!(
            passwords_line(&counts, true).as_deref(),
            Some("Device passwords included for 2 of 3 devices")
        );
        assert_eq!(passwords_line(&counts, false), None);
        let one = SetupCounts {
            devices: 1,
            passwords: 1,
            ..SetupCounts::default()
        };
        assert_eq!(
            passwords_line(&one, true).as_deref(),
            Some("Device passwords included for 1 of 1 device")
        );
        assert_eq!(passwords_line(&SetupCounts::default(), true), None);
    }

    #[test]
    fn import_results_read_as_sentences() {
        let counts = |created, updated, skipped| Counts {
            created,
            updated,
            skipped,
        };
        let stats = ImportStats {
            sites: counts(2, 1, 0),
            devices: counts(3, 0, 1),
            channels: counts(40, 2, 0),
            users: counts(1, 0, 2),
            layouts: counts(0, 0, 1),
            ..ImportStats::default()
        };
        assert_eq!(
            result_lines(&stats, 2),
            [
                "Added 2 sites, 3 devices, 40 cameras and 1 account",
                "Updated 1 site and 2 cameras",
                "Skipped 1 device and 1 layout",
            ]
        );
        assert_eq!(
            result_lines(&stats, 1)[2],
            "Skipped 1 device, 1 layout and 1 account"
        );
        assert_eq!(
            updated_here(&stats).as_deref(),
            Some("1 site and 2 cameras")
        );
        assert_eq!(updated_here(&ImportStats::default()), None);
        assert!(result_lines(&ImportStats::default(), 0).is_empty());
    }

    #[test]
    fn check_texts() {
        assert_eq!(check_button_label(3), "Check connections (3)");
        assert_eq!(check_progress(2, 5), "Checking connections… 2/5");
        assert_eq!(checks_summary(4, 1), "4 connected · 1 couldn't connect");
    }

    #[test]
    fn exported_line_shows_the_local_time_and_version() {
        let at = NaiveDate::from_ymd_opt(2026, 12, 6)
            .unwrap()
            .and_hms_opt(9, 5, 30)
            .unwrap();
        assert_eq!(
            exported_line(at, "0.4.0"),
            "Exported 2026-12-06 09:05 from Unified VMS 0.4.0"
        );
    }

    #[test]
    fn lists_stop_after_eight() {
        let names: Vec<String> = (1..=10).map(|i| format!("cam{i}")).collect();
        assert_eq!(join_list(&names[..1]), "cam1");
        assert_eq!(join_list(&names[..2]), "cam1 and cam2");
        assert_eq!(join_list(&names[..3]), "cam1, cam2 and cam3");
        assert_eq!(join_list(&[]), "");
        assert_eq!(
            names_text(&names),
            "cam1, cam2, cam3, cam4, cam5, cam6, cam7, cam8 and 2 more"
        );
        assert_eq!(names_text(&names[..8]), join_list(&names[..8]));
        let rows = listed(names.clone());
        assert_eq!(rows.len(), 9);
        assert_eq!(rows[8], "and 2 more");
        assert_eq!(listed(names[..8].to_vec()), names[..8].to_vec());
    }

    #[test]
    fn preview_rows() {
        let collision = SiteCollision {
            file_name: "Shop".into(),
            local_id: SiteId::new(),
            local_name: "shop".into(),
            new_name: "Shop (2)".into(),
        };
        assert_eq!(collision_line(&collision, false), "Shop → Shop (2)");
        assert_eq!(collision_line(&collision, true), "Shop → shop (merged)");

        let address = |host: &str| DeviceAddress {
            vendor: Vendor::Hikvision,
            host: host.into(),
            http_port: 80,
            rtsp_port: 554,
            https: false,
        };
        let mut change = AddressChange {
            id: DeviceId::new(),
            name: "NVR".into(),
            old: address("192.168.1.10"),
            new: address("192.168.1.20"),
            password: PasswordPlan::FromFile,
        };
        assert_eq!(
            address_line(&change),
            "NVR: 192.168.1.10:80 → 192.168.1.20:80 · password from the file"
        );
        change.password = PasswordPlan::DropLocal;
        assert_eq!(
            address_line(&change),
            "NVR: 192.168.1.10:80 → 192.168.1.20:80 · enter its password again"
        );

        let skipped = [
            SkippedRow {
                kind: RowKind::Device,
                name: "Gate".into(),
                reason: SkipReason::Conflict {
                    name: "Front gate".into(),
                },
            },
            SkippedRow {
                kind: RowKind::Layout,
                name: "Last view".into(),
                reason: SkipReason::LastView,
            },
        ];
        assert_eq!(
            conflict_lines(&skipped),
            ["Gate: same address as “Front gate”"]
        );
    }

    #[test]
    fn accounts_show_role_and_outcome() {
        let mut account = AccountRow {
            username: "budi".into(),
            display_name: "Budi Santoso".into(),
            role: Role::SystemOwner,
            demoted: false,
            disabled: false,
            grants: 0,
            outcome: AccountOutcome::New,
        };
        assert_eq!(
            account_text(&account),
            ("budi · Budi Santoso".into(), "IT / System owner".into())
        );
        account.demoted = true;
        account.disabled = true;
        account.outcome = AccountOutcome::Kept;
        account.display_name = "budi".into();
        assert_eq!(
            account_text(&account),
            (
                "budi".into(),
                "Administrator · Disabled · Already here".into()
            )
        );
        account.outcome = AccountOutcome::Duplicate;
        assert!(account_text(&account).1.ends_with("Listed twice"));
    }

    #[test]
    fn own_passphrases_are_checked_in_canonical_form() {
        assert_eq!(
            check_own_passphrase("short", "short"),
            Err(OwnPassphrase::Passphrase(
                "Passphrase must be at least 16 characters".into()
            ))
        );
        assert_eq!(
            check_own_passphrase("kopi susu gula aren", "kopi susu gula arem"),
            Err(OwnPassphrase::Repeat("Passphrases don't match"))
        );
        assert_eq!(
            check_own_passphrase(" kopi susu gula aren ", "kopi susu gula aren")
                .unwrap()
                .expose(),
            "kopi susu gula aren"
        );
        // A generated-style passphrase matches in any letter case and grouping.
        assert_eq!(
            check_own_passphrase("7g2kq-m4xzt-0b9rw-hn3pc-v8sje", "7G2KQM4XZT0B9RWHN3PCV8SJE")
                .unwrap()
                .expose(),
            "7G2KQ-M4XZT-0B9RW-HN3PC-V8SJE"
        );
        assert!(matches!(
            check_own_passphrase("kata sandi panjang sekali é", "kata sandi panjang sekali é"),
            Err(OwnPassphrase::Passphrase(_))
        ));
    }

    #[test]
    fn errors_go_where_they_belong() {
        let v = |m: &str| VmsError::Validation(m.into());
        assert_eq!(
            open_error(&v("not a Unified VMS setup file")),
            OpenError::File("This isn't a Unified VMS setup file")
        );
        assert_eq!(
            open_error(&v("This file is too large to be a setup file")),
            OpenError::File("This file is too large to be a setup file")
        );
        assert_eq!(
            open_error(&v("wrong passphrase or damaged file")),
            OpenError::Passphrase("Wrong passphrase or damaged file".into())
        );
        let newer = OpenError::Form(
            "This file was made by a newer version of Unified VMS".into(),
            "Update Unified VMS on this computer, then try again".into(),
        );
        assert_eq!(
            open_error(&v("setup file version 2 is newer than this app supports")),
            newer
        );
        assert_eq!(
            open_error(&v("This file was made by a newer version of Unified VMS")),
            newer
        );
        assert_eq!(
            open_error(&v("The setup file is damaged (devices)")),
            OpenError::Form(
                "Couldn't open the setup file".into(),
                "The setup file is damaged (devices)".into()
            )
        );

        assert_eq!(
            export_error(&v("your account password is wrong")),
            ExportError::Password("Your account password is wrong".into())
        );
        assert_eq!(
            export_error(&v("passphrase is too long")),
            ExportError::Passphrase("Passphrase is too long".into())
        );
        assert_eq!(
            export_error(&v("a setup file holds at most 1000 sites")),
            ExportError::Form("A setup file holds at most 1000 sites".into())
        );

        assert_eq!(
            import_error(&v(
                "enter the username and password of an administrator account from the file"
            )),
            ImportError::Proof(
                "Enter the username and password of an administrator account from the file".into()
            )
        );
        assert_eq!(
            import_error(&v("this computer can't store device passwords")),
            ImportError::Form(SECRETS_TITLE.into(), secrets_help().into())
        );
        assert_eq!(
            import_error(&v("this computer's setup changed; open the file again")),
            ImportError::Form(
                "Couldn't import the setup".into(),
                "This computer's setup changed; open the file again".into()
            )
        );
    }

    #[test]
    fn passphrase_meter_tracks_length_and_excluded_crockford_letters() {
        assert_eq!(super::passphrase_segments("").0, 0);
        let (seg_ok, ok, _) = super::passphrase_segments("7G2KQ-M4XZT-0B9RW-HN3PC-V8SJE");
        assert_eq!((seg_ok, ok), (5, true));
        let (phrase_seg, phrase_ok, _) = super::passphrase_segments("correct-horse-battery-staple");
        assert_eq!((phrase_seg, phrase_ok), (5, true));
        let (_, bad_ok, note) = super::passphrase_segments("7G2IQ-M4XZT");
        assert!(!bad_ok);
        assert!(note.contains("Crockford"));
    }
}
