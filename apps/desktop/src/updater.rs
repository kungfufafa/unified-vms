//! In-app software update discovery, SHA-256 verification, and OS-specific install helpers.
//!
//! All network and filesystem operations run off the UI thread. When automatic replacement is
//! not possible (dev builds, App Translocation, mounted DMGs, or read-only install folders),
//! the updater falls back to downloading and verifying the installer for manual opening.

use std::cmp::Ordering;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering as AtomicOrdering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use sha2::{Digest, Sha256};

#[allow(dead_code)]
pub const DEFAULT_REPO: &str = "kungfufafa/unified-vms";
pub const DEFAULT_RELEASES_URL: &str =
    "https://api.github.com/repos/kungfufafa/unified-vms/releases?per_page=15";

pub const MAX_API_BYTES: u64 = 2 * 1024 * 1024;
pub const MAX_SUMS_BYTES: u64 = 64 * 1024;
pub const MAX_ASSET_BYTES: u64 = 512 * 1024 * 1024;

pub const STAGE_DOWNLOADING: u8 = 0;
pub const STAGE_VERIFYING: u8 = 1;
pub const STAGE_INSTALLING: u8 = 2;

const MAX_CHANGELOG_CHARS: usize = 4000;
const DEFAULT_TRUSTED_HOSTS: &[&str] = &["api.github.com", "github.com", ".githubusercontent.com"];

fn env_truthy(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// SemVer 2.0.0 version (major.minor.patch with optional pre-release).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl Version {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let s = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        // Strip optional +build metadata.
        let without_build = s.split('+').next()?;
        let (core, pre) = match without_build.split_once('-') {
            Some((c, p)) => {
                if p.is_empty()
                    || p.split('.').any(|id| {
                        id.is_empty()
                            || !id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
                    })
                {
                    return None;
                }
                (c, Some(p.to_string()))
            }
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parse_numeric_part(parts.next()?)?;
        let minor = parse_numeric_part(parts.next()?)?;
        let patch = parse_numeric_part(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

fn parse_numeric_part(s: &str) -> Option<u64> {
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    s.parse::<u64>().ok()
}

fn compare_pre_identifiers(a: &str, b: &str) -> Ordering {
    let mut ia = a.split('.');
    let mut ib = b.split('.');
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(pa), Some(pb)) => {
                let na = pa
                    .bytes()
                    .all(|c| c.is_ascii_digit())
                    .then(|| pa.parse::<u64>().ok())
                    .flatten();
                let nb = pb
                    .bytes()
                    .all(|c| c.is_ascii_digit())
                    .then(|| pb.parse::<u64>().ok())
                    .flatten();
                let ord = match (na, nb) {
                    (Some(x), Some(y)) => x.cmp(&y),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => pa.cmp(pb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => compare_pre_identifiers(a, b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

/// Running application version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurrentVersion {
    pub display: String,
    pub version: Version,
    pub is_dev: bool,
}

impl CurrentVersion {
    pub fn detect() -> Self {
        let runtime = std::env::var("VMS_CURRENT_VERSION").ok();
        let build = option_env!("VMS_RELEASE");
        let raw = runtime
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| build.map(str::trim).filter(|s| !s.is_empty()));
        Self::from_raw(raw, env!("CARGO_PKG_VERSION"))
    }

    pub fn from_raw(raw: Option<&str>, pkg_version: &str) -> Self {
        let fallback_ver = Version::parse(pkg_version).unwrap_or(Version {
            major: 0,
            minor: 1,
            patch: 0,
            pre: None,
        });
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            Some(r) => {
                if let Some(v) = Version::parse(r) {
                    Self {
                        display: format!("v{v}"),
                        version: v,
                        is_dev: false,
                    }
                } else {
                    Self {
                        display: r.to_string(),
                        version: fallback_ver,
                        is_dev: true,
                    }
                }
            }
            None => Self {
                display: format!("v{fallback_ver}"),
                version: fallback_ver,
                is_dev: cfg!(debug_assertions),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateConfig {
    pub releases_url: String,
    pub allow_insecure_local: bool,
    pub trusted_hosts: Option<Vec<String>>,
    pub include_prereleases: bool,
    pub disabled: bool,
}

impl UpdateConfig {
    pub fn from_env(current: &CurrentVersion) -> Self {
        let override_url = std::env::var("VMS_UPDATE_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let (releases_url, allow_insecure_local, trusted_hosts) = match override_url {
            Some(url) => {
                let local =
                    url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:");
                (url, local, None)
            }
            None => (
                DEFAULT_RELEASES_URL.to_string(),
                false,
                Some(
                    DEFAULT_TRUSTED_HOSTS
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect(),
                ),
            ),
        };
        Self {
            releases_url,
            allow_insecure_local,
            trusted_hosts,
            include_prereleases: current.version.pre.is_some()
                || env_truthy("VMS_UPDATE_INCLUDE_PRERELEASE"),
            disabled: env_truthy("VMS_UPDATE_DISABLE"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetPlatform {
    MacosUniversal,
    WindowsX86_64,
    LinuxX86_64,
    Unsupported,
}

impl TargetPlatform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacosUniversal
        } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
            Self::WindowsX86_64
        } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            Self::LinuxX86_64
        } else {
            Self::Unsupported
        }
    }

    #[allow(dead_code)]
    pub fn asset_suffix(self) -> Option<&'static str> {
        preferred_asset_suffixes(self, None).first().copied()
    }
}

pub fn preferred_asset_suffixes(
    platform: TargetPlatform,
    target: Option<&InstallTarget>,
) -> &'static [&'static str] {
    match platform {
        TargetPlatform::MacosUniversal => &["-macos-universal.dmg"],
        TargetPlatform::WindowsX86_64 => match target {
            Some(InstallTarget::WindowsPortable { .. }) => {
                &["-windows-x86_64.zip", "-windows-x86_64-setup.exe"]
            }
            _ => &["-windows-x86_64-setup.exe", "-windows-x86_64.zip"],
        },
        TargetPlatform::LinuxX86_64 => &["-linux-x86_64.tar.gz"],
        TargetPlatform::Unsupported => &[],
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManualReason {
    DevBuild,
    TranslocatedOrReadOnly,
    NotWritable,
    UnsupportedPlatform,
}

impl ManualReason {
    pub fn explanation(self) -> &'static str {
        match self {
            Self::DevBuild => {
                "Running a development build — download the verified installer to install manually."
            }
            Self::TranslocatedOrReadOnly => {
                "Move Unified VMS to /Applications to enable automatic updates, or download the installer."
            }
            Self::NotWritable => {
                "Unified VMS is in a read-only folder — download the verified installer to update manually."
            }
            Self::UnsupportedPlatform => {
                "Automatic updates are unavailable on this platform — download the release from GitHub."
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallTarget {
    MacosApp {
        app_bundle: PathBuf,
    },
    WindowsInstaller {
        install_dir: PathBuf,
        writable: bool,
    },
    WindowsPortable {
        install_dir: PathBuf,
    },
    LinuxBinary {
        exe_path: PathBuf,
    },
    ManualOnly(ManualReason),
}

impl InstallTarget {
    pub fn can_auto_update(&self) -> bool {
        !matches!(self, Self::ManualOnly(_))
    }
}

fn looks_like_cargo_build(path: &Path) -> bool {
    let parts: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    for w in parts.windows(2) {
        if w[0] == "target" && matches!(w[1].as_str(), "debug" | "release") {
            return true;
        }
    }
    for w in parts.windows(3) {
        if w[0] == "target" && matches!(w[2].as_str(), "debug" | "release") {
            return true;
        }
    }
    false
}

fn find_macos_app_bundle(exe_path: &Path) -> Option<PathBuf> {
    let macos_dir = exe_path.parent()?;
    if macos_dir.file_name().and_then(|s| s.to_str()) != Some("MacOS") {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name().and_then(|s| s.to_str()) != Some("Contents") {
        return None;
    }
    let app_bundle = contents_dir.parent()?;
    let name = app_bundle.file_name().and_then(|s| s.to_str())?;
    if name.ends_with(".app") {
        Some(app_bundle.to_path_buf())
    } else {
        None
    }
}

pub fn classify_install_target(
    platform: TargetPlatform,
    exe_path: &Path,
    has_windows_gst: impl Fn(&Path) -> bool,
    has_windows_uninstaller: impl Fn(&Path) -> bool,
    is_writable: impl Fn(&Path) -> bool,
) -> InstallTarget {
    match platform {
        TargetPlatform::Unsupported => InstallTarget::ManualOnly(ManualReason::UnsupportedPlatform),
        TargetPlatform::MacosUniversal => {
            let Some(app_bundle) = find_macos_app_bundle(exe_path) else {
                return InstallTarget::ManualOnly(ManualReason::DevBuild);
            };
            let is_translocated_or_mounted = app_bundle.starts_with("/Volumes/")
                || app_bundle.components().any(|c| {
                    matches!(c, Component::Normal(s) if s.to_string_lossy() == "AppTranslocation")
                });
            if is_translocated_or_mounted {
                return InstallTarget::ManualOnly(ManualReason::TranslocatedOrReadOnly);
            }
            let can_write =
                app_bundle.parent().is_some_and(&is_writable) && is_writable(&app_bundle);
            if can_write {
                InstallTarget::MacosApp { app_bundle }
            } else {
                InstallTarget::ManualOnly(ManualReason::NotWritable)
            }
        }
        TargetPlatform::WindowsX86_64 => {
            let is_bin = exe_path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("bin"));
            if !is_bin {
                return InstallTarget::ManualOnly(ManualReason::DevBuild);
            }
            let Some(install_dir) = exe_path.parent().and_then(|p| p.parent()) else {
                return InstallTarget::ManualOnly(ManualReason::DevBuild);
            };
            if !has_windows_gst(install_dir) {
                return InstallTarget::ManualOnly(ManualReason::DevBuild);
            }
            if has_windows_uninstaller(install_dir) {
                InstallTarget::WindowsInstaller {
                    install_dir: install_dir.to_path_buf(),
                    writable: is_writable(install_dir),
                }
            } else if is_writable(install_dir) {
                InstallTarget::WindowsPortable {
                    install_dir: install_dir.to_path_buf(),
                }
            } else {
                InstallTarget::ManualOnly(ManualReason::NotWritable)
            }
        }
        TargetPlatform::LinuxX86_64 => {
            if looks_like_cargo_build(exe_path) {
                return InstallTarget::ManualOnly(ManualReason::DevBuild);
            }
            if exe_path.parent().is_some_and(&is_writable) {
                InstallTarget::LinuxBinary {
                    exe_path: exe_path.to_path_buf(),
                }
            } else {
                InstallTarget::ManualOnly(ManualReason::NotWritable)
            }
        }
    }
}

fn is_dir_writable(dir: &Path) -> bool {
    dir.is_dir() && tempfile::NamedTempFile::new_in(dir).is_ok()
}

pub fn detect_install_target() -> InstallTarget {
    let exe_path = match std::env::current_exe() {
        Ok(p) => fs::canonicalize(&p).unwrap_or(p),
        Err(_) => return InstallTarget::ManualOnly(ManualReason::DevBuild),
    };
    classify_install_target(
        TargetPlatform::current(),
        &exe_path,
        |dir| dir.join("lib").join("gstreamer-1.0").is_dir(),
        |dir| dir.join("unins000.exe").is_file(),
        is_dir_writable,
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub version: Version,
    pub published_at: Option<String>,
    pub html_url: String,
    pub notes: String,
    pub asset: Option<ReleaseAsset>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    UpToDate,
    Available(Box<ReleaseInfo>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateError {
    Network(String),
    RateLimited,
    HttpStatus(u16),
    InvalidResponse(String),
    UntrustedUrl(String),
    MissingChecksum,
    ChecksumMismatch,
    Cancelled,
    TooLarge,
    VerificationFailed(String),
    InstallFailed(String),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(msg) => write!(f, "Network error: {msg}"),
            Self::RateLimited => {
                write!(
                    f,
                    "GitHub API rate limit reached. Try again in a few minutes."
                )
            }
            Self::HttpStatus(code) => write!(f, "Update server returned HTTP {code}"),
            Self::InvalidResponse(msg) => write!(f, "Unexpected update response: {msg}"),
            Self::UntrustedUrl(url) => write!(f, "Refused untrusted download URL: {url}"),
            Self::MissingChecksum => {
                write!(
                    f,
                    "Release checksum (SHA256SUMS.txt) is missing for this package"
                )
            }
            Self::ChecksumMismatch => {
                write!(
                    f,
                    "Downloaded file failed SHA-256 verification and was discarded"
                )
            }
            Self::Cancelled => write!(f, "Download cancelled"),
            Self::TooLarge => write!(f, "Downloaded file exceeded the maximum allowed size"),
            Self::VerificationFailed(msg) => write!(f, "Verification failed: {msg}"),
            Self::InstallFailed(msg) => write!(f, "Could not install update: {msg}"),
        }
    }
}

impl std::error::Error for UpdateError {}

#[derive(Clone, Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    size: u64,
}

#[derive(Clone, Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    draft: bool,
    #[serde(default)]
    published_at: Option<String>,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

pub fn validate_download_url(url: &str, config: &UpdateConfig) -> Result<(), UpdateError> {
    let rest = if let Some(r) = url.strip_prefix("https://") {
        r
    } else if config.allow_insecure_local
        && (url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:"))
    {
        url.strip_prefix("http://")
            .ok_or_else(|| UpdateError::UntrustedUrl(url.to_string()))?
    } else {
        return Err(UpdateError::UntrustedUrl(url.to_string()));
    };

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(UpdateError::UntrustedUrl(url.to_string()));
    }
    let host = authority
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if host.is_empty() {
        return Err(UpdateError::UntrustedUrl(url.to_string()));
    }

    if let Some(trusted) = &config.trusted_hosts {
        let ok = trusted.iter().any(|pattern| {
            let p = pattern.to_ascii_lowercase();
            if p.starts_with('.') {
                host.ends_with(&p) && host.len() > p.len()
            } else {
                host == p
            }
        });
        if !ok {
            return Err(UpdateError::UntrustedUrl(url.to_string()));
        }
    }
    Ok(())
}

fn is_safe_asset_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && name != "."
        && name != ".."
        && !name.contains("..")
}

pub fn parse_sha256sums(text: &str, asset_name: &str) -> Result<String, UpdateError> {
    let mut found: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let Some(hash_part) = parts.next() else {
            continue;
        };
        let Some(rest) = parts.next() else {
            continue;
        };
        if hash_part.len() != 64 || !hash_part.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let file_part = rest.trim_start();
        let file_part = file_part.strip_prefix('*').unwrap_or(file_part);
        let file_part = file_part.strip_prefix("./").unwrap_or(file_part);
        if file_part == asset_name {
            let lower = hash_part.to_ascii_lowercase();
            if let Some(prev) = &found {
                if prev != &lower {
                    return Err(UpdateError::InvalidResponse(
                        "conflicting SHA-256 entries in SHA256SUMS.txt".to_string(),
                    ));
                }
            } else {
                found = Some(lower);
            }
        }
    }
    found.ok_or(UpdateError::MissingChecksum)
}

pub fn extract_changelog(body: &str) -> String {
    let slice = ["## What's Changed", "## Changelog", "## Changes"]
        .iter()
        .filter_map(|marker| body.find(marker))
        .min()
        .map(|idx| &body[idx..])
        .unwrap_or(body);
    let trimmed = slice.trim();
    if trimmed.is_empty() {
        return "No release notes provided.".to_string();
    }
    if trimmed.chars().count() <= MAX_CHANGELOG_CHARS {
        return trimmed.to_string();
    }
    let end = trimmed
        .char_indices()
        .nth(MAX_CHANGELOG_CHARS)
        .map(|(i, _)| i)
        .unwrap_or(trimmed.len());
    format!("{}…", trimmed[..end].trim_end())
}

#[cfg_attr(not(any(target_os = "windows", target_os = "linux")), allow(dead_code))]
pub fn validate_archive_entry(entry: &str) -> Result<(), UpdateError> {
    if entry.is_empty() || entry.contains('\0') {
        return Err(UpdateError::VerificationFailed(
            "archive contains empty or invalid entry".to_string(),
        ));
    }
    if entry.starts_with('/') || entry.starts_with('\\') {
        return Err(UpdateError::VerificationFailed(format!(
            "archive contains absolute path: {entry}"
        )));
    }
    let bytes = entry.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(UpdateError::VerificationFailed(format!(
            "archive contains drive path: {entry}"
        )));
    }
    if entry.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(UpdateError::VerificationFailed(format!(
            "archive contains path traversal: {entry}"
        )));
    }
    Ok(())
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn validate_pe_executable(bytes: &[u8]) -> Result<(), UpdateError> {
    let err = || {
        UpdateError::VerificationFailed(
            "downloaded installer is not a valid Windows x86_64 executable".to_string(),
        )
    };
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        return Err(err());
    }
    let pe_off = u32::from_le_bytes([bytes[0x3C], bytes[0x3D], bytes[0x3E], bytes[0x3F]]) as usize;
    if pe_off.checked_add(6).is_none_or(|end| end > bytes.len()) {
        return Err(err());
    }
    if &bytes[pe_off..pe_off + 4] != b"PE\0\0" {
        return Err(err());
    }
    let machine = u16::from_le_bytes([bytes[pe_off + 4], bytes[pe_off + 5]]);
    // Accept native x64 (0x8664) and 32-bit x86 installer bootstrapper stubs (0x014C).
    if !matches!(machine, 0x8664 | 0x014C) {
        return Err(err());
    }
    Ok(())
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn build_inno_setup_arg_line(
    install_dir: &Path,
    needs_elevation: bool,
) -> Result<String, UpdateError> {
    let raw = install_dir.to_string_lossy();
    if raw.is_empty() || raw.contains('"') || raw.contains('\0') {
        return Err(UpdateError::InstallFailed(
            "install directory path contains unsupported characters".to_string(),
        ));
    }
    if needs_elevation {
        Ok(format!(
            "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /DIR=\"{raw}\""
        ))
    } else {
        Ok(format!(
            "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /CURRENTUSER /DIR=\"{raw}\""
        ))
    }
}

pub fn is_direct_installer_package(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "exe" | "msi" | "dmg" | "pkg"
        )
    })
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn parse_team_identifier(codesign_stderr: &str) -> Option<String> {
    for line in codesign_stderr.lines() {
        if let Some(val) = line.trim().strip_prefix("TeamIdentifier=") {
            let trimmed = val.trim();
            if !trimmed.is_empty() && trimmed != "not set" {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn read_limited_string(
    resp: &mut ureq::http::Response<ureq::Body>,
    max_bytes: u64,
) -> Result<String, UpdateError> {
    let mut reader = resp
        .body_mut()
        .as_reader()
        .take(max_bytes.saturating_add(1));
    let mut buf = Vec::new();
    reader
        .read_to_end(&mut buf)
        .map_err(|e| UpdateError::Network(e.to_string()))?;
    if buf.len() as u64 > max_bytes {
        return Err(UpdateError::TooLarge);
    }
    String::from_utf8(buf).map_err(|e| UpdateError::InvalidResponse(e.to_string()))
}

fn build_api_agent(config: &UpdateConfig) -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(!config.allow_insecure_local)
        .timeout_global(Some(Duration::from_secs(15)))
        .max_redirects(5)
        .http_status_as_error(false)
        .build()
        .into()
}

fn build_download_agent(config: &UpdateConfig) -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(!config.allow_insecure_local)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .timeout_global(None)
        .max_redirects(5)
        .http_status_as_error(false)
        .build()
        .into()
}

struct SelectedRelease<'a> {
    gh: &'a GhRelease,
    version: Version,
    platform_asset: Option<&'a GhAsset>,
    sums_asset: Option<&'a GhAsset>,
}

fn select_release<'a>(
    releases: &'a [GhRelease],
    current: &Version,
    platform: TargetPlatform,
    target: Option<&InstallTarget>,
    include_prereleases: bool,
) -> Option<SelectedRelease<'a>> {
    let suffixes = preferred_asset_suffixes(platform, target);
    let mut best: Option<SelectedRelease<'a>> = None;
    for gh in releases {
        if gh.draft {
            continue;
        }
        let Some(version) = Version::parse(&gh.tag_name) else {
            continue;
        };
        if !include_prereleases && version.pre.is_some() {
            continue;
        }
        if version <= *current {
            continue;
        }
        let is_newer = best.as_ref().is_none_or(|b| version > b.version);
        if is_newer {
            let platform_asset = suffixes.iter().find_map(|sfx| {
                gh.assets
                    .iter()
                    .find(|a| a.name.ends_with(sfx) && is_safe_asset_filename(&a.name))
            });
            let sums_asset = gh.assets.iter().find(|a| a.name == "SHA256SUMS.txt");
            best = Some(SelectedRelease {
                gh,
                version,
                platform_asset,
                sums_asset,
            });
        }
    }
    best
}

#[allow(dead_code)]
pub fn check_for_update(
    current: &CurrentVersion,
    platform: TargetPlatform,
    config: &UpdateConfig,
) -> Result<CheckOutcome, UpdateError> {
    check_for_update_for_target(current, platform, None, config)
}

pub fn check_for_update_for_target(
    current: &CurrentVersion,
    platform: TargetPlatform,
    target: Option<&InstallTarget>,
    config: &UpdateConfig,
) -> Result<CheckOutcome, UpdateError> {
    validate_download_url(&config.releases_url, config)?;
    let agent = build_api_agent(config);
    let ua = format!("unified-vms/{}", current.version);
    let mut resp = agent
        .get(&config.releases_url)
        .header("User-Agent", &ua)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| UpdateError::Network(e.to_string()))?;

    let status = resp.status().as_u16();
    if status == 403 || status == 429 {
        return Err(UpdateError::RateLimited);
    }
    if status == 404 {
        return Ok(CheckOutcome::UpToDate);
    }
    if !(200..300).contains(&status) {
        return Err(UpdateError::HttpStatus(status));
    }

    let body = read_limited_string(&mut resp, MAX_API_BYTES)?;
    let releases: Vec<GhRelease> =
        serde_json::from_str(&body).map_err(|e| UpdateError::InvalidResponse(e.to_string()))?;

    let Some(selected) = select_release(
        &releases,
        &current.version,
        platform,
        target,
        config.include_prereleases,
    ) else {
        return Ok(CheckOutcome::UpToDate);
    };

    let mut verified_asset = None;
    if let (Some(asset), Some(sums)) = (selected.platform_asset, selected.sums_asset)
        && validate_download_url(&asset.browser_download_url, config).is_ok()
        && validate_download_url(&sums.browser_download_url, config).is_ok()
    {
        let sums_resp = agent
            .get(&sums.browser_download_url)
            .header("User-Agent", &ua)
            .call();
        if let Ok(mut r) = sums_resp
            && (200..300).contains(&r.status().as_u16())
            && let Ok(sums_text) = read_limited_string(&mut r, MAX_SUMS_BYTES)
            && let Ok(sha256) = parse_sha256sums(&sums_text, &asset.name)
        {
            verified_asset = Some(ReleaseAsset {
                name: asset.name.clone(),
                download_url: asset.browser_download_url.clone(),
                size: asset.size,
                sha256,
            });
        }
    }

    let notes = extract_changelog(selected.gh.body.as_deref().unwrap_or(""));
    Ok(CheckOutcome::Available(Box::new(ReleaseInfo {
        tag: selected.gh.tag_name.clone(),
        version: selected.version,
        published_at: selected.gh.published_at.clone(),
        html_url: selected.gh.html_url.clone(),
        notes,
        asset: verified_asset,
    })))
}

pub struct UpdateProgress {
    pub downloaded: AtomicU64,
    pub total: AtomicU64,
    pub stage: AtomicU8,
    pub cancel: AtomicBool,
}

impl UpdateProgress {
    pub fn new(total: u64) -> Self {
        Self {
            downloaded: AtomicU64::new(0),
            total: AtomicU64::new(total),
            stage: AtomicU8::new(STAGE_DOWNLOADING),
            cancel: AtomicBool::new(false),
        }
    }
}

pub fn download_and_verify(
    asset: &ReleaseAsset,
    dest_dir: &Path,
    config: &UpdateConfig,
    progress: &UpdateProgress,
) -> Result<PathBuf, UpdateError> {
    if !is_safe_asset_filename(&asset.name) {
        return Err(UpdateError::InvalidResponse(
            "unsafe package filename".to_string(),
        ));
    }
    if asset.sha256.len() != 64 || !asset.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(UpdateError::MissingChecksum);
    }
    validate_download_url(&asset.download_url, config)?;

    fs::create_dir_all(dest_dir).map_err(|e| UpdateError::InstallFailed(e.to_string()))?;
    let part_path = dest_dir.join(format!("{}.part", asset.name));
    let final_path = dest_dir.join(&asset.name);

    let agent = build_download_agent(config);
    let mut resp = agent
        .get(&asset.download_url)
        .header("User-Agent", "unified-vms-updater")
        .call()
        .map_err(|e| UpdateError::Network(e.to_string()))?;

    let status = resp.status().as_u16();
    if status == 403 || status == 429 {
        return Err(UpdateError::RateLimited);
    }
    if !(200..300).contains(&status) {
        return Err(UpdateError::HttpStatus(status));
    }

    let content_len = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(asset.size);
    if content_len > MAX_ASSET_BYTES {
        return Err(UpdateError::TooLarge);
    }
    progress.total.store(content_len, AtomicOrdering::Relaxed);
    progress.downloaded.store(0, AtomicOrdering::Relaxed);
    progress
        .stage
        .store(STAGE_DOWNLOADING, AtomicOrdering::Relaxed);

    let mut file =
        File::create(&part_path).map_err(|e| UpdateError::InstallFailed(e.to_string()))?;
    let mut hasher = Sha256::new();
    let mut reader = resp.body_mut().as_reader();
    let mut buf = [0u8; 64 * 1024];
    let mut total_read: u64 = 0;

    loop {
        if progress.cancel.load(AtomicOrdering::Relaxed) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(UpdateError::Cancelled);
        }
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                drop(file);
                let _ = fs::remove_file(&part_path);
                return Err(UpdateError::Network(e.to_string()));
            }
        };
        total_read = total_read.saturating_add(n as u64);
        if total_read > MAX_ASSET_BYTES {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(UpdateError::TooLarge);
        }
        if let Err(e) = file.write_all(&buf[..n]) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(UpdateError::InstallFailed(e.to_string()));
        }
        hasher.update(&buf[..n]);
        progress
            .downloaded
            .store(total_read, AtomicOrdering::Relaxed);
    }

    progress
        .stage
        .store(STAGE_VERIFYING, AtomicOrdering::Relaxed);
    if let Err(e) = file.flush() {
        drop(file);
        let _ = fs::remove_file(&part_path);
        return Err(UpdateError::InstallFailed(e.to_string()));
    }
    drop(file);

    let actual_sha = hex::encode(hasher.finalize());
    if actual_sha != asset.sha256.to_ascii_lowercase() {
        let _ = fs::remove_file(&part_path);
        return Err(UpdateError::ChecksumMismatch);
    }

    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    fs::rename(&part_path, &final_path).map_err(|e| {
        let _ = fs::remove_file(&part_path);
        UpdateError::InstallFailed(e.to_string())
    })?;
    Ok(final_path)
}

fn sanitize_tag_for_path(tag: &str) -> String {
    let cleaned: String = tag
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "release".to_string()
    } else {
        cleaned
    }
}

pub fn cleanup_stale_staging(updates_dir: &Path) {
    let Ok(entries) = fs::read_dir(updates_dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let is_staging = path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.starts_with("staging-"));
        if !is_staging {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|mtime| {
                now.duration_since(mtime)
                    .is_ok_and(|age| age > Duration::from_secs(60))
            });
        if stale {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

pub fn download_for_manual_install(
    release: &ReleaseInfo,
    data_dir: &Path,
    config: &UpdateConfig,
    progress: &UpdateProgress,
) -> Result<PathBuf, UpdateError> {
    let asset = release.asset.as_ref().ok_or(UpdateError::MissingChecksum)?;
    let dest = data_dir
        .join("updates")
        .join("downloads")
        .join(sanitize_tag_for_path(&release.tag));
    download_and_verify(asset, &dest, config, progress)
}

pub fn prepare_and_launch_update(
    release: &ReleaseInfo,
    target: &InstallTarget,
    data_dir: &Path,
    config: &UpdateConfig,
    progress: &UpdateProgress,
) -> Result<(), UpdateError> {
    let asset = release.asset.as_ref().ok_or(UpdateError::MissingChecksum)?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let staging = data_dir.join("updates").join(format!(
        "staging-{}-{}-{}",
        sanitize_tag_for_path(&release.tag),
        std::process::id(),
        nanos
    ));

    let res = (|| -> Result<(), UpdateError> {
        let archive = download_and_verify(asset, &staging, config, progress)?;
        progress
            .stage
            .store(STAGE_INSTALLING, AtomicOrdering::Relaxed);
        launch_platform_update(target, &archive, &staging)
    })();

    if res.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    res
}

#[cfg(target_os = "macos")]
const MACOS_SWAP_SCRIPT: &str = r#"
pid="$1"
target="$2"
staged="$3"
staging_root="$4"
i=0
while kill -0 "$pid" 2>/dev/null; do
  i=$((i + 1))
  if [ "$i" -ge 150 ]; then
    exit 1
  fi
  sleep 0.2
done
backup="${target}.old"
rm -rf "$backup"
if ! mv "$target" "$backup"; then
  exit 1
fi
if mv "$staged" "$target" || ditto "$staged" "$target"; then
  rm -rf "$backup" "$staging_root"
  open -n "$target"
else
  mv "$backup" "$target" || true
  exit 1
fi
"#;

#[cfg(target_os = "macos")]
struct MountedDmg {
    mount_point: PathBuf,
}

#[cfg(target_os = "macos")]
impl Drop for MountedDmg {
    fn drop(&mut self) {
        let _ = Command::new("hdiutil")
            .arg("detach")
            .arg(&self.mount_point)
            .arg("-force")
            .arg("-quiet")
            .status();
    }
}

#[cfg(target_os = "macos")]
fn launch_platform_update(
    target: &InstallTarget,
    archive: &Path,
    staging: &Path,
) -> Result<(), UpdateError> {
    let InstallTarget::MacosApp { app_bundle } = target else {
        return Err(UpdateError::InstallFailed(
            "this installation cannot update automatically".to_string(),
        ));
    };

    let mount_point = staging.join("mnt");
    fs::create_dir_all(&mount_point).map_err(|e| UpdateError::InstallFailed(e.to_string()))?;
    let attach = Command::new("hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-mountpoint"])
        .arg(&mount_point)
        .arg(archive)
        .output()
        .map_err(|e| UpdateError::InstallFailed(e.to_string()))?;
    if !attach.status.success() {
        return Err(UpdateError::InstallFailed(
            String::from_utf8_lossy(&attach.stderr).trim().to_string(),
        ));
    }
    let mounted = MountedDmg {
        mount_point: mount_point.clone(),
    };

    let mnt_app = mount_point.join("Unified VMS.app");
    if !mnt_app.is_dir() {
        return Err(UpdateError::VerificationFailed(
            "Unified VMS.app was not found inside the disk image".to_string(),
        ));
    }

    let verify_mnt = Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&mnt_app)
        .output()
        .map_err(|e| UpdateError::VerificationFailed(e.to_string()))?;
    if !verify_mnt.status.success() {
        return Err(UpdateError::VerificationFailed(
            "downloaded app failed codesign verification".to_string(),
        ));
    }

    let running_info = Command::new("codesign")
        .args(["-dvv"])
        .arg(app_bundle)
        .output()
        .map_err(|e| UpdateError::VerificationFailed(e.to_string()))?;
    if let Some(running_team) =
        parse_team_identifier(&String::from_utf8_lossy(&running_info.stderr))
    {
        let new_info = Command::new("codesign")
            .args(["-dvv"])
            .arg(&mnt_app)
            .output()
            .map_err(|e| UpdateError::VerificationFailed(e.to_string()))?;
        let new_team = parse_team_identifier(&String::from_utf8_lossy(&new_info.stderr));
        if new_team.as_deref() != Some(running_team.as_str()) {
            return Err(UpdateError::VerificationFailed(
                "signing team identifier mismatch".to_string(),
            ));
        }
    }

    let staged_app = staging.join("Unified VMS.app");
    let copy = Command::new("ditto")
        .arg(&mnt_app)
        .arg(&staged_app)
        .output()
        .map_err(|e| UpdateError::InstallFailed(e.to_string()))?;
    if !copy.status.success() {
        return Err(UpdateError::InstallFailed(
            String::from_utf8_lossy(&copy.stderr).trim().to_string(),
        ));
    }
    drop(mounted);

    let verify_staged = Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&staged_app)
        .output()
        .map_err(|e| UpdateError::VerificationFailed(e.to_string()))?;
    if !verify_staged.status.success() {
        return Err(UpdateError::VerificationFailed(
            "staged app failed codesign verification".to_string(),
        ));
    }

    Command::new("/bin/sh")
        .arg("-c")
        .arg(MACOS_SWAP_SCRIPT)
        .arg("_")
        .arg(std::process::id().to_string())
        .arg(app_bundle)
        .arg(&staged_app)
        .arg(staging)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| UpdateError::InstallFailed(e.to_string()))?;

    Ok(())
}

#[cfg(target_os = "windows")]
const WINDOWS_SWAP_SCRIPT: &str = r#"param(
    [int]$AppPid,
    [string]$InstallDir,
    [string]$StagedDir,
    [string]$StagingRoot
)
$ErrorActionPreference = 'Stop'
for ($i = 0; $i -lt 150; $i++) {
    if (-not (Get-Process -Id $AppPid -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 200
}
Start-Sleep -Milliseconds 300
$backup = Join-Path $InstallDir '.update-backup'
if (Test-Path $backup) { Remove-Item -Recurse -Force $backup }
New-Item -ItemType Directory -Path $backup | Out-Null
$items = @('bin', 'lib', 'libexec', 'README.txt')
$moved = @()
try {
    foreach ($name in $items) {
        $src = Join-Path $InstallDir $name
        if (Test-Path $src) {
            for ($attempt = 0; $attempt -lt 5; $attempt++) {
                try {
                    Move-Item -Path $src -Destination (Join-Path $backup $name) -Force
                    $moved += $name
                    break
                } catch {
                    if ($attempt -eq 4) { throw }
                    Start-Sleep -Milliseconds 500
                }
            }
        }
    }
    foreach ($name in $items) {
        $src = Join-Path $StagedDir $name
        if (Test-Path $src) {
            Copy-Item -Path $src -Destination (Join-Path $InstallDir $name) -Recurse -Force
        }
    }
} catch {
    foreach ($name in $moved) {
        $dst = Join-Path $InstallDir $name
        if (Test-Path $dst) { Remove-Item -Recurse -Force $dst -ErrorAction SilentlyContinue }
        Move-Item -Path (Join-Path $backup $name) -Destination $dst -Force -ErrorAction SilentlyContinue
    }
    exit 1
}
Remove-Item -Recurse -Force $backup -ErrorAction SilentlyContinue
Remove-Item -Recurse -Force $StagingRoot -ErrorAction SilentlyContinue
Start-Process -FilePath (Join-Path $InstallDir 'bin\unified-vms.exe') -WorkingDirectory $InstallDir
"#;

#[cfg(target_os = "windows")]
const WINDOWS_INSTALLER_SCRIPT: &str = r#"param(
    [int]$AppPid,
    [string]$InstallDir,
    [string]$InstallerPath,
    [string]$InstallerArgs,
    [string]$NeedsElevation,
    [string]$StagingRoot
)
$ErrorActionPreference = 'Stop'
for ($i = 0; $i -lt 150; $i++) {
    if (-not (Get-Process -Id $AppPid -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 200
}
Start-Sleep -Milliseconds 300
$proc = if ($NeedsElevation -eq '1') {
    Start-Process -FilePath $InstallerPath -ArgumentList $InstallerArgs -Verb RunAs -Wait -PassThru
} else {
    Start-Process -FilePath $InstallerPath -ArgumentList $InstallerArgs -Wait -PassThru
}
if ($proc.ExitCode -ne 0) { exit $proc.ExitCode }
Remove-Item -Recurse -Force $StagingRoot -ErrorAction SilentlyContinue
Start-Process -FilePath (Join-Path $InstallDir 'bin\unified-vms.exe') -WorkingDirectory $InstallDir
"#;

#[cfg(target_os = "windows")]
fn read_authenticode_subject(path: &Path) -> Result<Option<String>, UpdateError> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            "$s = Get-AuthenticodeSignature -LiteralPath $env:VMS_SIG_PATH; if ($s.Status -eq 'Valid' -and $s.SignerCertificate) { Write-Output $s.SignerCertificate.Subject }",
        ])
        .env("VMS_SIG_PATH", path)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| UpdateError::VerificationFailed(e.to_string()))?;
    if !out.status.success() {
        return Err(UpdateError::VerificationFailed(
            "could not inspect installer Authenticode signature".to_string(),
        ));
    }
    let subject = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok((!subject.is_empty()).then_some(subject))
}

#[cfg(target_os = "windows")]
fn launch_platform_update(
    target: &InstallTarget,
    archive: &Path,
    staging: &Path,
) -> Result<(), UpdateError> {
    use std::os::windows::process::CommandExt;

    let (install_dir, writable) = match target {
        InstallTarget::WindowsInstaller {
            install_dir,
            writable,
        } => (install_dir.clone(), *writable),
        InstallTarget::WindowsPortable { install_dir } => (install_dir.clone(), true),
        _ => {
            return Err(UpdateError::InstallFailed(
                "this installation cannot update automatically".to_string(),
            ));
        }
    };

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    let pid = std::process::id().to_string();

    let is_exe = archive
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));

    if is_exe {
        let mut head = Vec::new();
        File::open(archive)
            .map_err(|e| UpdateError::VerificationFailed(e.to_string()))?
            .take(4096)
            .read_to_end(&mut head)
            .map_err(|e| UpdateError::VerificationFailed(e.to_string()))?;
        validate_pe_executable(&head)?;

        if let Ok(current_exe) = std::env::current_exe()
            && let Some(running_subject) = read_authenticode_subject(&current_exe)?
        {
            let staged_subject = read_authenticode_subject(archive)?;
            if staged_subject.as_deref() != Some(running_subject.as_str()) {
                return Err(UpdateError::VerificationFailed(
                    "downloaded installer signature does not match the running application"
                        .to_string(),
                ));
            }
        }

        let installer_args = build_inno_setup_arg_line(&install_dir, !writable)?;
        let script_path = staging.join("run-installer.ps1");
        fs::write(&script_path, WINDOWS_INSTALLER_SCRIPT)
            .map_err(|e| UpdateError::InstallFailed(e.to_string()))?;

        Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&script_path)
            .args(["-AppPid", &pid, "-InstallDir"])
            .arg(&install_dir)
            .arg("-InstallerPath")
            .arg(archive)
            .args([
                "-InstallerArgs",
                &installer_args,
                "-NeedsElevation",
                if writable { "0" } else { "1" },
            ])
            .arg("-StagingRoot")
            .arg(staging)
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| UpdateError::InstallFailed(e.to_string()))?;

        return Ok(());
    }

    if !writable {
        return Err(UpdateError::InstallFailed(
            "install directory is not writable for zip update".to_string(),
        ));
    }

    let list = Command::new("tar.exe")
        .arg("-tf")
        .arg(archive)
        .output()
        .map_err(|e| UpdateError::InstallFailed(e.to_string()))?;
    if !list.status.success() {
        return Err(UpdateError::VerificationFailed(
            "could not inspect zip archive".to_string(),
        ));
    }
    for line in String::from_utf8_lossy(&list.stdout).lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            validate_archive_entry(trimmed)?;
        }
    }

    let extracted = staging.join("extracted");
    fs::create_dir_all(&extracted).map_err(|e| UpdateError::InstallFailed(e.to_string()))?;
    let extract = Command::new("tar.exe")
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(&extracted)
        .output()
        .map_err(|e| UpdateError::InstallFailed(e.to_string()))?;
    if !extract.status.success() {
        return Err(UpdateError::InstallFailed(
            String::from_utf8_lossy(&extract.stderr).trim().to_string(),
        ));
    }

    let staged_dir = find_single_extracted_root(&extracted)?;
    if !staged_dir.join("bin").join("unified-vms.exe").is_file()
        || !staged_dir.join("lib").join("gstreamer-1.0").is_dir()
    {
        return Err(UpdateError::VerificationFailed(
            "extracted archive is missing expected application files".to_string(),
        ));
    }

    let script_path = staging.join("apply-update.ps1");
    fs::write(&script_path, WINDOWS_SWAP_SCRIPT)
        .map_err(|e| UpdateError::InstallFailed(e.to_string()))?;

    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&script_path)
        .args(["-AppPid", &pid, "-InstallDir"])
        .arg(install_dir)
        .arg("-StagedDir")
        .arg(&staged_dir)
        .arg("-StagingRoot")
        .arg(staging)
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| UpdateError::InstallFailed(e.to_string()))?;

    Ok(())
}

#[cfg(target_os = "linux")]
const LINUX_SWAP_SCRIPT: &str = r#"
pid="$1"
target="$2"
staged="$3"
staging_root="$4"
i=0
while kill -0 "$pid" 2>/dev/null; do
  i=$((i + 1))
  if [ "$i" -ge 150 ]; then
    exit 1
  fi
  sleep 0.2
done
if cp -p "$staged" "${target}.new" && chmod 0755 "${target}.new" && mv -f "${target}.new" "$target"; then
  rm -rf "$staging_root"
  "$target" >/dev/null 2>&1 &
else
  rm -f "${target}.new"
  exit 1
fi
"#;

#[cfg(target_os = "linux")]
fn launch_platform_update(
    target: &InstallTarget,
    archive: &Path,
    staging: &Path,
) -> Result<(), UpdateError> {
    let InstallTarget::LinuxBinary { exe_path } = target else {
        return Err(UpdateError::InstallFailed(
            "this installation cannot update automatically".to_string(),
        ));
    };

    let list = Command::new("tar")
        .arg("-tzf")
        .arg(archive)
        .output()
        .map_err(|e| UpdateError::InstallFailed(e.to_string()))?;
    if !list.status.success() {
        return Err(UpdateError::VerificationFailed(
            "could not inspect tar.gz archive".to_string(),
        ));
    }
    for line in String::from_utf8_lossy(&list.stdout).lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            validate_archive_entry(trimmed)?;
        }
    }

    let extracted = staging.join("extracted");
    fs::create_dir_all(&extracted).map_err(|e| UpdateError::InstallFailed(e.to_string()))?;
    let extract = Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(&extracted)
        .output()
        .map_err(|e| UpdateError::InstallFailed(e.to_string()))?;
    if !extract.status.success() {
        return Err(UpdateError::InstallFailed(
            String::from_utf8_lossy(&extract.stderr).trim().to_string(),
        ));
    }

    let root = find_single_extracted_root(&extracted)?;
    let staged_exe = root.join("unified-vms");
    let meta = fs::symlink_metadata(&staged_exe).map_err(|_| {
        UpdateError::VerificationFailed("unified-vms binary missing from archive".to_string())
    })?;
    if !meta.file_type().is_file() {
        return Err(UpdateError::VerificationFailed(
            "staged unified-vms is not a regular file".to_string(),
        ));
    }

    Command::new("/bin/sh")
        .arg("-c")
        .arg(LINUX_SWAP_SCRIPT)
        .arg("_")
        .arg(std::process::id().to_string())
        .arg(exe_path)
        .arg(&staged_exe)
        .arg(staging)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| UpdateError::InstallFailed(e.to_string()))?;

    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn launch_platform_update(
    _target: &InstallTarget,
    _archive: &Path,
    _staging: &Path,
) -> Result<(), UpdateError> {
    Err(UpdateError::InstallFailed(
        "automatic updates are not supported on this platform".to_string(),
    ))
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
fn find_single_extracted_root(extracted: &Path) -> Result<PathBuf, UpdateError> {
    let mut dirs = Vec::new();
    let entries = fs::read_dir(extracted).map_err(|e| UpdateError::InstallFailed(e.to_string()))?;
    for entry in entries {
        let entry = entry.map_err(|e| UpdateError::InstallFailed(e.to_string()))?;
        if entry.path().is_dir() {
            dirs.push(entry.path());
        }
    }
    if dirs.len() == 1 {
        Ok(dirs.remove(0))
    } else {
        Err(UpdateError::VerificationFailed(
            "unexpected archive directory layout".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn ver(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn version_parsing_and_semver_ordering() {
        assert_eq!(
            ver("v0.2.0"),
            Version {
                major: 0,
                minor: 2,
                patch: 0,
                pre: None
            }
        );
        assert_eq!(ver("1.2.3+build.9"), ver("1.2.3"));
        assert!(ver("0.2.0") > ver("0.1.9"));
        assert!(ver("0.2.0") > ver("0.2.0-rc.1"));
        assert!(ver("0.2.0-rc.10") > ver("0.2.0-rc.2"));
        assert!(ver("0.2.0-beta") > ver("0.2.0-alpha.1"));
        assert!(ver("0.2.0-1") < ver("0.2.0-alpha"));

        assert!(Version::parse("").is_none());
        assert!(Version::parse("v01.0.0").is_none());
        assert!(Version::parse("1.2").is_none());
        assert!(Version::parse("dev-abc123").is_none());
    }

    #[test]
    fn current_version_from_raw_handles_release_and_dev() {
        let rel = CurrentVersion::from_raw(Some("v0.2.0"), "0.1.0");
        assert!(!rel.is_dev);
        assert_eq!(rel.display, "v0.2.0");
        assert_eq!(rel.version, ver("0.2.0"));

        let dev = CurrentVersion::from_raw(Some("dev-1234abc"), "0.1.0");
        assert!(dev.is_dev);
        assert_eq!(dev.display, "dev-1234abc");
        assert_eq!(dev.version, ver("0.1.0"));
    }

    #[test]
    fn select_release_handles_v0_prerelease_flag_and_skips_semver_rc() {
        let releases = vec![
            GhRelease {
                tag_name: "v0.3.0".to_string(),
                draft: true,
                published_at: None,
                html_url: "https://github.com/kungfufafa/unified-vms/releases/tag/v0.3.0"
                    .to_string(),
                body: None,
                assets: vec![],
            },
            GhRelease {
                tag_name: "v0.2.0-rc.1".to_string(),
                draft: false,
                published_at: None,
                html_url: "https://github.com/kungfufafa/unified-vms/releases/tag/v0.2.0-rc.1"
                    .to_string(),
                body: None,
                assets: vec![],
            },
            GhRelease {
                tag_name: "v0.2.0".to_string(),
                draft: false,
                published_at: Some("2026-12-01T00:00:00Z".to_string()),
                html_url: "https://github.com/kungfufafa/unified-vms/releases/tag/v0.2.0"
                    .to_string(),
                body: Some("## What's Changed\n- Fixed grid".to_string()),
                assets: vec![
                    GhAsset {
                        name: "unified-vms-v0.2.0-macos-universal.dmg".to_string(),
                        browser_download_url: "https://github.com/kungfufafa/unified-vms/releases/download/v0.2.0/unified-vms-v0.2.0-macos-universal.dmg".to_string(),
                        size: 1000,
                    },
                    GhAsset {
                        name: "SHA256SUMS.txt".to_string(),
                        browser_download_url: "https://github.com/kungfufafa/unified-vms/releases/download/v0.2.0/SHA256SUMS.txt".to_string(),
                        size: 120,
                    },
                ],
            },
        ];

        let sel = select_release(
            &releases,
            &ver("0.1.0"),
            TargetPlatform::MacosUniversal,
            None,
            false,
        )
        .unwrap();
        assert_eq!(sel.version, ver("0.2.0"));
        assert_eq!(
            sel.platform_asset.unwrap().name,
            "unified-vms-v0.2.0-macos-universal.dmg"
        );
        assert!(sel.sums_asset.is_some());

        // Including prereleases picks up rc over 0.1.0 if 0.2.0 wasn't there, or 0.2.0 > 0.2.0-rc.1
        let sel_pre = select_release(
            &releases,
            &ver("0.2.0-alpha"),
            TargetPlatform::MacosUniversal,
            None,
            true,
        )
        .unwrap();
        assert_eq!(sel_pre.version, ver("0.2.0"));
    }

    #[test]
    fn windows_release_selection_prefers_setup_exe_for_installer_and_zip_for_portable() {
        let dual_assets = vec![
            GhAsset {
                name: "unified-vms-v0.2.0-windows-x86_64.zip".to_string(),
                browser_download_url: "https://github.com/kungfufafa/unified-vms/releases/download/v0.2.0/unified-vms-v0.2.0-windows-x86_64.zip".to_string(),
                size: 1000,
            },
            GhAsset {
                name: "unified-vms-v0.2.0-windows-x86_64-setup.exe".to_string(),
                browser_download_url: "https://github.com/kungfufafa/unified-vms/releases/download/v0.2.0/unified-vms-v0.2.0-windows-x86_64-setup.exe".to_string(),
                size: 900,
            },
            GhAsset {
                name: "SHA256SUMS.txt".to_string(),
                browser_download_url: "https://github.com/kungfufafa/unified-vms/releases/download/v0.2.0/SHA256SUMS.txt".to_string(),
                size: 120,
            },
        ];
        let releases = vec![GhRelease {
            tag_name: "v0.2.0".to_string(),
            draft: false,
            published_at: None,
            html_url: "https://github.com/kungfufafa/unified-vms/releases/tag/v0.2.0".to_string(),
            body: None,
            assets: dual_assets.clone(),
        }];

        let installer_target = InstallTarget::WindowsInstaller {
            install_dir: PathBuf::from("C:/Users/demo/AppData/Local/Programs/Unified VMS"),
            writable: true,
        };
        let sel_inst = select_release(
            &releases,
            &ver("0.1.0"),
            TargetPlatform::WindowsX86_64,
            Some(&installer_target),
            false,
        )
        .unwrap();
        assert_eq!(
            sel_inst.platform_asset.unwrap().name,
            "unified-vms-v0.2.0-windows-x86_64-setup.exe"
        );

        let portable_target = InstallTarget::WindowsPortable {
            install_dir: PathBuf::from("D:/Portable/UnifiedVMS"),
        };
        let sel_port = select_release(
            &releases,
            &ver("0.1.0"),
            TargetPlatform::WindowsX86_64,
            Some(&portable_target),
            false,
        )
        .unwrap();
        assert_eq!(
            sel_port.platform_asset.unwrap().name,
            "unified-vms-v0.2.0-windows-x86_64.zip"
        );

        // Fallback: if only portable .zip is published, installer builds still match it.
        let zip_only = vec![GhRelease {
            assets: vec![dual_assets[0].clone(), dual_assets[2].clone()],
            ..releases[0].clone()
        }];
        let sel_fallback = select_release(
            &zip_only,
            &ver("0.1.0"),
            TargetPlatform::WindowsX86_64,
            Some(&installer_target),
            false,
        )
        .unwrap();
        assert_eq!(
            sel_fallback.platform_asset.unwrap().name,
            "unified-vms-v0.2.0-windows-x86_64.zip"
        );
    }

    #[test]
    fn parse_sha256sums_supports_formats_and_rejects_conflicts() {
        let sum_mac = "a".repeat(64);
        let sum_win = "B".repeat(64);
        let text = format!(
            "{sum_mac}  unified-vms-v0.2.0-macos-universal.dmg\n\
             {sum_win} *./unified-vms-v0.2.0-windows-x86_64.zip\n"
        );
        assert_eq!(
            parse_sha256sums(&text, "unified-vms-v0.2.0-macos-universal.dmg").unwrap(),
            "a".repeat(64)
        );
        assert_eq!(
            parse_sha256sums(&text, "unified-vms-v0.2.0-windows-x86_64.zip").unwrap(),
            "b".repeat(64)
        );
        assert_eq!(
            parse_sha256sums(&text, "missing.tar.gz"),
            Err(UpdateError::MissingChecksum)
        );

        let conflict = format!(
            "{}  file.dmg\n{}  file.dmg\n",
            "a".repeat(64),
            "c".repeat(64)
        );
        assert!(matches!(
            parse_sha256sums(&conflict, "file.dmg"),
            Err(UpdateError::InvalidResponse(_))
        ));
    }

    #[test]
    fn validate_download_url_checks_https_and_hosts() {
        let cfg = UpdateConfig {
            releases_url: DEFAULT_RELEASES_URL.to_string(),
            allow_insecure_local: false,
            trusted_hosts: Some(vec![
                "api.github.com".to_string(),
                "github.com".to_string(),
                ".githubusercontent.com".to_string(),
            ]),
            include_prereleases: false,
            disabled: false,
        };
        assert!(validate_download_url("https://github.com/a/b", &cfg).is_ok());
        assert!(validate_download_url("https://objects.githubusercontent.com/a/b", &cfg).is_ok());
        assert!(validate_download_url("http://github.com/a/b", &cfg).is_err());
        assert!(validate_download_url("https://evil.com/a/b", &cfg).is_err());
        assert!(validate_download_url("https://user@github.com/a/b", &cfg).is_err());

        let local_cfg = UpdateConfig {
            releases_url: "http://127.0.0.1:8080/releases".to_string(),
            allow_insecure_local: true,
            trusted_hosts: None,
            include_prereleases: false,
            disabled: false,
        };
        assert!(validate_download_url("http://127.0.0.1:8080/asset.dmg", &local_cfg).is_ok());
        assert!(validate_download_url("http://10.0.0.1:8080/asset.dmg", &local_cfg).is_err());
    }

    #[test]
    fn validate_archive_entry_rejects_traversal_and_absolute_paths() {
        assert!(validate_archive_entry("unified-vms-v0.2.0/bin/unified-vms.exe").is_ok());
        assert!(validate_archive_entry("").is_err());
        assert!(validate_archive_entry("/etc/passwd").is_err());
        assert!(validate_archive_entry("\\Windows\\System32").is_err());
        assert!(validate_archive_entry("C:\\temp\\a").is_err());
        assert!(validate_archive_entry("foo/../bar").is_err());
        assert!(validate_archive_entry("foo\\..\\bar").is_err());
    }

    #[test]
    fn extract_changelog_strips_install_boilerplate() {
        let body = "## Install\nDownload zip...\n\n## What's Changed\n* Added updater\n* Fixed bug";
        assert_eq!(
            extract_changelog(body),
            "## What's Changed\n* Added updater\n* Fixed bug"
        );
        assert_eq!(extract_changelog("   "), "No release notes provided.");
    }

    #[test]
    fn parse_team_identifier_extracts_valid_id() {
        let out = "Executable=/Applications/Unified VMS.app/Contents/MacOS/unified-vms\nTeamIdentifier=ABC123XYZ\n";
        assert_eq!(parse_team_identifier(out).as_deref(), Some("ABC123XYZ"));
        let adhoc = "TeamIdentifier=not set\n";
        assert!(parse_team_identifier(adhoc).is_none());
    }

    #[test]
    fn classify_install_target_covers_platforms_and_dev_paths() {
        assert_eq!(
            classify_install_target(
                TargetPlatform::MacosUniversal,
                Path::new("/Applications/Unified VMS.app/Contents/MacOS/unified-vms"),
                |_| false,
                |_| false,
                |_| true
            ),
            InstallTarget::MacosApp {
                app_bundle: PathBuf::from("/Applications/Unified VMS.app")
            }
        );
        assert_eq!(
            classify_install_target(
                TargetPlatform::MacosUniversal,
                Path::new("/Volumes/Unified VMS/Unified VMS.app/Contents/MacOS/unified-vms"),
                |_| false,
                |_| false,
                |_| true
            ),
            InstallTarget::ManualOnly(ManualReason::TranslocatedOrReadOnly)
        );
        assert_eq!(
            classify_install_target(
                TargetPlatform::MacosUniversal,
                Path::new("/Users/dev/unified-vms/target/debug/unified-vms"),
                |_| false,
                |_| false,
                |_| true
            ),
            InstallTarget::ManualOnly(ManualReason::DevBuild)
        );
        let per_user_inst = classify_install_target(
            TargetPlatform::WindowsX86_64,
            Path::new("C:/Users/demo/AppData/Local/Programs/Unified VMS/bin/unified-vms.exe"),
            |_| true,
            |_| true,
            |_| true,
        );
        assert_eq!(
            per_user_inst,
            InstallTarget::WindowsInstaller {
                install_dir: PathBuf::from("C:/Users/demo/AppData/Local/Programs/Unified VMS"),
                writable: true,
            }
        );
        assert!(per_user_inst.can_auto_update());

        let system_inst = classify_install_target(
            TargetPlatform::WindowsX86_64,
            Path::new("C:/Program Files/Unified VMS/bin/unified-vms.exe"),
            |_| true,
            |_| true,
            |_| false,
        );
        assert_eq!(
            system_inst,
            InstallTarget::WindowsInstaller {
                install_dir: PathBuf::from("C:/Program Files/Unified VMS"),
                writable: false,
            }
        );
        assert!(system_inst.can_auto_update());

        assert_eq!(
            classify_install_target(
                TargetPlatform::WindowsX86_64,
                Path::new("C:/UnifiedVMS/bin/unified-vms.exe"),
                |_| true,
                |_| false,
                |_| true
            ),
            InstallTarget::WindowsPortable {
                install_dir: PathBuf::from("C:/UnifiedVMS")
            }
        );
        assert_eq!(
            classify_install_target(
                TargetPlatform::WindowsX86_64,
                Path::new("C:/ReadOnly/UnifiedVMS/bin/unified-vms.exe"),
                |_| true,
                |_| false,
                |_| false
            ),
            InstallTarget::ManualOnly(ManualReason::NotWritable)
        );
        assert_eq!(
            classify_install_target(
                TargetPlatform::LinuxX86_64,
                Path::new("/home/user/unified-vms/unified-vms"),
                |_| false,
                |_| false,
                |_| false
            ),
            InstallTarget::ManualOnly(ManualReason::NotWritable)
        );
        assert_eq!(
            classify_install_target(
                TargetPlatform::Unsupported,
                Path::new("/bin/unified-vms"),
                |_| false,
                |_| false,
                |_| true
            ),
            InstallTarget::ManualOnly(ManualReason::UnsupportedPlatform)
        );
    }

    #[test]
    fn validate_pe_executable_accepts_x64_pe_and_rejects_invalid_headers() {
        let mut pe = vec![0u8; 0x90];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        assert!(validate_pe_executable(&pe).is_ok());

        let mut x86_stub = pe.clone();
        x86_stub[0x84..0x86].copy_from_slice(&0x014Cu16.to_le_bytes());
        assert!(validate_pe_executable(&x86_stub).is_ok());

        let mut wrong_arch = pe.clone();
        wrong_arch[0x84..0x86].copy_from_slice(&0xAA64u16.to_le_bytes());
        assert!(matches!(
            validate_pe_executable(&wrong_arch),
            Err(UpdateError::VerificationFailed(_))
        ));
        assert!(validate_pe_executable(b"not-a-pe").is_err());
    }

    #[test]
    fn build_inno_setup_arg_line_quotes_spaces_and_handles_elevation() {
        let p = Path::new(r"C:\Users\A B\AppData\Local\Programs\Unified VMS");
        assert_eq!(
            build_inno_setup_arg_line(p, false).unwrap(),
            r#"/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /CURRENTUSER /DIR="C:\Users\A B\AppData\Local\Programs\Unified VMS""#
        );
        assert_eq!(
            build_inno_setup_arg_line(p, true).unwrap(),
            r#"/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /DIR="C:\Users\A B\AppData\Local\Programs\Unified VMS""#
        );
        assert!(build_inno_setup_arg_line(Path::new(r#"C:\bad"path"#), false).is_err());
    }

    #[test]
    fn is_direct_installer_package_recognizes_setup_binaries() {
        assert!(is_direct_installer_package(Path::new(
            "unified-vms-setup.exe"
        )));
        assert!(is_direct_installer_package(Path::new("UNIFIED-VMS.MSI")));
        assert!(is_direct_installer_package(Path::new("UnifiedVMS.dmg")));
        assert!(!is_direct_installer_package(Path::new(
            "unified-vms-windows.zip"
        )));
        assert!(!is_direct_installer_package(Path::new(
            "unified-vms-linux.tar.gz"
        )));
    }

    #[test]
    fn cleanup_stale_staging_leaves_recent_and_non_staging_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let recent = dir.path().join("staging-recent");
        let other = dir.path().join("downloads");
        fs::create_dir_all(&recent).unwrap();
        fs::create_dir_all(&other).unwrap();
        cleanup_stale_staging(dir.path());
        assert!(recent.is_dir());
        assert!(other.is_dir());
    }

    #[test]
    fn format_bytes_formats_units() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn check_for_update_and_download_verify_against_mock_server() {
        let payload = b"fake-installer-binary-content-for-sha256-test";
        let sha = hex::encode(Sha256::digest(payload));
        let asset_name = "unified-vms-v0.2.0-macos-universal.dmg";

        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let base_clone = base.clone();
        let sha_clone = sha.clone();

        let handle = thread::spawn(move || {
            for _ in 0..3 {
                let req = server.recv().unwrap();
                match req.url() {
                    "/releases" => {
                        let json = serde_json::json!([{
                            "tag_name": "v0.2.0",
                            "draft": false,
                            "published_at": "2026-12-07T00:00:00Z",
                            "html_url": format!("{base_clone}/releases/v0.2.0"),
                            "body": "## What's Changed\n- In-app updater",
                            "assets": [
                                {
                                    "name": asset_name,
                                    "browser_download_url": format!("{base_clone}/dl/{asset_name}"),
                                    "size": payload.len()
                                },
                                {
                                    "name": "SHA256SUMS.txt",
                                    "browser_download_url": format!("{base_clone}/dl/SHA256SUMS.txt"),
                                    "size": 128
                                }
                            ]
                        }])
                        .to_string();
                        let _ = req.respond(tiny_http::Response::from_string(json));
                    }
                    "/dl/SHA256SUMS.txt" => {
                        let body = format!("{sha_clone}  {asset_name}\n");
                        let _ = req.respond(tiny_http::Response::from_string(body));
                    }
                    "/dl/unified-vms-v0.2.0-macos-universal.dmg" => {
                        let _ = req.respond(tiny_http::Response::from_data(payload.to_vec()));
                    }
                    _ => {
                        let _ = req.respond(tiny_http::Response::empty(404));
                    }
                }
            }
        });

        let current = CurrentVersion::from_raw(Some("v0.1.0"), "0.1.0");
        let cfg = UpdateConfig {
            releases_url: format!("{base}/releases"),
            allow_insecure_local: true,
            trusted_hosts: None,
            include_prereleases: false,
            disabled: false,
        };
        let outcome = check_for_update(&current, TargetPlatform::MacosUniversal, &cfg).unwrap();
        let CheckOutcome::Available(rel) = outcome else {
            panic!("expected available release");
        };
        assert_eq!(rel.tag, "v0.2.0");
        assert_eq!(rel.notes, "## What's Changed\n- In-app updater");
        let asset = rel.asset.as_ref().unwrap();
        assert_eq!(asset.sha256, sha);

        let dest = tempfile::tempdir().unwrap();
        let progress = UpdateProgress::new(asset.size);
        let path = download_and_verify(asset, dest.path(), &cfg, &progress).unwrap();
        assert_eq!(fs::read(&path).unwrap(), payload);
        assert_eq!(
            progress.downloaded.load(AtomicOrdering::Relaxed),
            payload.len() as u64
        );

        handle.join().unwrap();
    }

    #[test]
    fn check_for_update_handles_up_to_date_and_rate_limit() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let handle = thread::spawn(move || {
            let req1 = server.recv().unwrap();
            let _ = req1.respond(tiny_http::Response::from_string("[]"));
            let req2 = server.recv().unwrap();
            let _ = req2.respond(tiny_http::Response::empty(403));
        });

        let current = CurrentVersion::from_raw(Some("v0.1.0"), "0.1.0");
        let cfg = UpdateConfig {
            releases_url: format!("{base}/releases"),
            allow_insecure_local: true,
            trusted_hosts: None,
            include_prereleases: false,
            disabled: false,
        };
        assert_eq!(
            check_for_update(&current, TargetPlatform::MacosUniversal, &cfg).unwrap(),
            CheckOutcome::UpToDate
        );
        assert_eq!(
            check_for_update(&current, TargetPlatform::MacosUniversal, &cfg),
            Err(UpdateError::RateLimited)
        );
        handle.join().unwrap();
    }

    #[test]
    fn download_and_verify_rejects_mismatch_and_cancellation() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let handle = thread::spawn(move || {
            for _ in 0..2 {
                let req = server.recv().unwrap();
                let _ = req.respond(tiny_http::Response::from_data(b"corrupted-bytes".to_vec()));
            }
        });

        let cfg = UpdateConfig {
            releases_url: format!("{base}/releases"),
            allow_insecure_local: true,
            trusted_hosts: None,
            include_prereleases: false,
            disabled: false,
        };
        let asset = ReleaseAsset {
            name: "pkg.dmg".to_string(),
            download_url: format!("{base}/pkg.dmg"),
            size: 15,
            sha256: "0".repeat(64),
        };
        let dest = tempfile::tempdir().unwrap();
        let p1 = UpdateProgress::new(asset.size);
        assert_eq!(
            download_and_verify(&asset, dest.path(), &cfg, &p1),
            Err(UpdateError::ChecksumMismatch)
        );
        assert!(!dest.path().join("pkg.dmg.part").exists());

        let p2 = UpdateProgress::new(asset.size);
        p2.cancel.store(true, AtomicOrdering::Relaxed);
        assert_eq!(
            download_and_verify(&asset, dest.path(), &cfg, &p2),
            Err(UpdateError::Cancelled)
        );
        assert!(!dest.path().join("pkg.dmg.part").exists());

        handle.join().unwrap();
    }
}
