//! The rules behind the device wizard and device management (spec §6.2), as pure functions
//! and plain data, so they are unit-tested without a window.
use std::collections::HashMap;

use vms_application::{DeviceCredential, ProbeResult, RtspStatus};
use vms_domain::{
    ChannelId, Device, DeviceId, DeviceKind, DeviceProblem, GridSize, SiteId, Vendor, VmsError,
    VmsResult,
};
use vms_media::AuthRefusal;

use crate::organize::grid_for;
use crate::root::DeviceHealth;

/// Brands the wizard offers, with concise captions (welcome card and Brand step).
pub const BRANDS: [(Vendor, &str); 6] = [
    (Vendor::Hikvision, "NVRs, DVRs & IP cameras · HiLook"),
    (Vendor::Dahua, "NVRs, XVRs & IP cameras"),
    (Vendor::Ezviz, "Wi-Fi cameras on local network"),
    (Vendor::Imou, "Wi-Fi cameras · serial or QR"),
    (Vendor::Onvif, "Profile S / G cameras and recorders"),
    (Vendor::GenericRtsp, "Camera with an RTSP stream URL"),
];

/// The username every EZVIZ camera uses for local video.
pub const EZVIZ_USER: &str = "admin";
/// Default web and video ports, and the web port with HTTPS.
pub const WEB_PORT: u16 = 80;
pub const HTTPS_PORT: u16 = 443;
pub const VIDEO_PORT: u16 = 554;

pub const HTTPS_HINT: &str =
    "Compare the device's SHA-256 certificate fingerprint before trusting it";

pub fn parse_rtsp_url(input: &str) -> VmsResult<(String, u16, String)> {
    let invalid =
        || VmsError::Validation("Enter an RTSP URL, for example rtsp://camera:554/live".into());
    let url = url::Url::parse(input.trim()).map_err(|_| invalid())?;
    if url.scheme() != "rtsp" || url.fragment().is_some() {
        return Err(invalid());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(VmsError::Validation(
            "Remove credentials from the URL and use the username and password fields".into(),
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(invalid)?
        .trim_matches(['[', ']'])
        .to_ascii_lowercase();
    vms_domain::validate_host(&host)?;
    let port = url.port().unwrap_or(VIDEO_PORT);
    if port == 0 {
        return Err(invalid());
    }
    let path = if url.path().is_empty() {
        format!("/{}", &url[url::Position::BeforePath..])
    } else {
        url[url::Position::BeforePath..].to_owned()
    };
    vms_domain::validate_rtsp_path(&path)?;
    Ok((host, port, path))
}

/// Web ports people copy from SDK tools (Hikvision 8000, Dahua 37777 and 37778).
const SDK_PORTS: [u16; 3] = [8000, 37777, 37778];
/// Names devices report out of the box, which say nothing about where they are.
const FACTORY_NAMES: [&str; 7] = [
    "IP CAMERA",
    "IP DOME",
    "IPCAMERA",
    "NETWORK VIDEO RECORDER",
    "EMBEDDED NET DVR",
    "NVR",
    "DVR",
];
/// Longest device name the catalog accepts.
const MAX_NAME_CHARS: usize = 120;
/// Cameras Review lists by name before "and {n} more".
const LISTED_CAMERAS: usize = 8;

/// An address typed into Connect, split into the host and the port typed with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub host: String,
    /// A port typed after the host, like `192.168.1.64:8080`.
    pub port: Option<u16>,
    /// The address was an `rtsp://` link, so its port is the video port.
    pub video_port: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressError {
    /// Nothing that could be a host is left.
    Empty,
    /// The port after the host isn't a number from 1 to 65535.
    BadPort,
}

/// Cleans an address the way people paste it: drops the scheme (`http://`, `rtsp://`…), a
/// `user:password@` part, the path, query and trailing slash, and splits off a `:port`
/// (also after a bracketed IPv6 address). A bare IPv6 address keeps its colons.
pub fn normalize_address(input: &str) -> Result<Address, AddressError> {
    let mut rest = input.trim();
    let mut video_port = false;
    if let Some((scheme, after)) = rest.split_once("://") {
        video_port = scheme.trim().to_ascii_lowercase().starts_with("rtsp");
        rest = after;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let mut authority = &rest[..end];
    // Credentials in an address are never kept.
    if let Some(at) = authority.rfind('@') {
        authority = &authority[at + 1..];
    }
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        match bracketed.split_once(']') {
            Some((host, after)) => (host, after.strip_prefix(':')),
            None => (bracketed, None),
        }
    } else if authority.matches(':').count() == 1 {
        match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    } else {
        (authority, None)
    };
    let host = host.trim();
    if host.is_empty() {
        return Err(AddressError::Empty);
    }
    let port = match port.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => Some(parse_port(p).ok_or(AddressError::BadPort)?),
        None => None,
    };
    Ok(Address {
        host: host.to_string(),
        port,
        video_port,
    })
}

/// A port field's value: digits only, 1 to 65535.
pub fn parse_port(text: &str) -> Option<u16> {
    let text = text.trim();
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u16>().ok().filter(|p| *p != 0)
}

/// The warning under the web port when it holds a Hikvision or Dahua SDK port. The check
/// still runs: some devices are set up that way.
pub fn sdk_port_warning(vendor: Vendor, web_port: &str) -> Option<&'static str> {
    let sdk_brand = matches!(vendor, Vendor::Hikvision | Vendor::Dahua);
    let port = parse_port(web_port)?;
    (sdk_brand && SDK_PORTS.contains(&port))
        .then_some("That's the device's SDK port. The web port is usually 80")
}

/// The web port after "Use HTTPS" changes to `https`: the other default when the field
/// holds one default (80 and 443 swap), else `None` to keep what the person typed.
pub fn https_port_swap(web_port: &str, https: bool) -> Option<u16> {
    match (parse_port(web_port), https) {
        (Some(WEB_PORT), true) => Some(HTTPS_PORT),
        (Some(HTTPS_PORT), false) => Some(WEB_PORT),
        _ => None,
    }
}

/// The port a device is found at on its host: the web port, or an EZVIZ camera's video port
/// (EZVIZ cameras have no web port to reach).
fn place_port(device: &Device) -> u16 {
    if device.vendor == Vendor::Ezviz {
        device.rtsp_port
    } else {
        device.http_port
    }
}

/// Whether two devices are reached the same way: brand, host (any case), web port, video
/// port and HTTPS. A saved password is only ever sent to the connection it was saved for.
pub fn same_connection(a: &Device, b: &Device) -> bool {
    a.vendor == b.vendor
        && a.host.trim().eq_ignore_ascii_case(b.host.trim())
        && place_port(a) == place_port(b)
        && a.rtsp_port == b.rtsp_port
        && a.https == b.https
}

/// The name of a saved device at the same host and web port as `draft`, other than
/// `except` (the device being edited).
pub fn already_added<'a>(
    devices: &'a [Device],
    draft: &Device,
    except: Option<&DeviceId>,
) -> Option<&'a str> {
    devices
        .iter()
        .filter(|d| Some(&d.id) != except)
        .find(|d| {
            d.host.trim().eq_ignore_ascii_case(draft.host.trim())
                && (d.http_port == draft.http_port || place_port(d) == place_port(draft))
        })
        .map(|d| d.name.as_str())
}

/// The message for a device that is already added.
pub fn already_added_text(name: &str) -> String {
    format!("This device is already added as “{name}”")
}

/// What the device test ran with, captured when Connect (or Save changes) was clicked.
/// A result only counts while the form still holds exactly these values.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub draft: Device,
    pub credential: Option<DeviceCredential>,
    pub rtsp_path: Option<String>,
}

/// A passed test: the values tested and what the device answered. Save uses only these.
#[derive(Debug, Clone)]
pub struct Tested {
    pub draft: Device,
    pub credential: Option<DeviceCredential>,
    pub probe: ProbeResult,
}

impl Tested {
    pub fn new(snapshot: Snapshot, probe: ProbeResult) -> Self {
        Self {
            draft: snapshot.draft,
            credential: snapshot.credential,
            probe,
        }
    }
}

/// How "Save changes" goes in Edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditSave {
    /// The connection is unchanged and no password was typed: save with the saved password,
    /// without a test.
    WithoutTest,
    /// Test the new values with this username and password first, then save them.
    TestFirst(DeviceCredential),
}

/// Why Edit can't save yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditError {
    /// The address changed: the saved password never goes to another address.
    NewAddressNeedsPassword,
    /// The username changed: the saved password belongs to the old one.
    NewUserNeedsPassword,
    /// A password was typed without a username.
    UsernameRequired,
}

/// The Edit save rule. `stored` is the saved device and `draft` the form's values; the
/// password field is `password` (the verification code for EZVIZ, already without spaces)
/// and `user_changed` says the username differs from the saved one.
pub fn edit_save(
    stored: &Device,
    draft: &Device,
    user: &str,
    user_changed: bool,
    password: &str,
) -> Result<EditSave, EditError> {
    if password.is_empty() {
        return if !same_connection(stored, draft) {
            Err(EditError::NewAddressNeedsPassword)
        } else if user_changed {
            Err(EditError::NewUserNeedsPassword)
        } else {
            Ok(EditSave::WithoutTest)
        };
    }
    let user = user.trim();
    if user.is_empty() {
        return Err(EditError::UsernameRequired);
    }
    Ok(EditSave::TestFirst(DeviceCredential::new(user, password)))
}

/// The line under the password field for an [`EditError`].
pub fn edit_error_text(error: EditError, vendor: Vendor) -> &'static str {
    let code = asks_code(vendor);
    match error {
        EditError::NewAddressNeedsPassword if code => {
            "Enter the verification code to connect to the new address"
        }
        EditError::NewAddressNeedsPassword => "Enter the password to connect to the new address",
        EditError::NewUserNeedsPassword => "Enter the password for the new username",
        EditError::UsernameRequired => "Enter the username",
    }
}

/// The name Review suggests, and whether the device reported it (`false`: the person should
/// name the device). A reported name counts unless it is a factory default or the serial
/// number; then "{model} ({host})", else "{Brand} ({host})".
pub fn default_device_name(
    reported: Option<&str>,
    serial: Option<&str>,
    model: Option<&str>,
    vendor: Vendor,
    host: &str,
) -> (String, bool) {
    fn present(s: Option<&str>) -> Option<&str> {
        s.map(str::trim).filter(|s| !s.is_empty())
    }
    let real = present(reported).filter(|name| {
        let words = name.split_whitespace().collect::<Vec<_>>().join(" ");
        let factory = FACTORY_NAMES.iter().any(|f| f.eq_ignore_ascii_case(&words));
        let serial = present(serial).is_some_and(|s| s.eq_ignore_ascii_case(name));
        !factory && !serial
    });
    let (name, real) = match (real, present(model)) {
        (Some(name), _) => (name.to_string(), true),
        (None, Some(model)) => (format!("{model} ({})", host.trim()), false),
        (None, None) => (format!("{} ({})", vendor.label(), host.trim()), false),
    };
    (name.chars().take(MAX_NAME_CHARS).collect(), real)
}

/// The key wrong passwords are counted under: the host in lower case and the username.
pub fn rejection_key(host: &str, user: &str) -> (String, String) {
    (host.trim().to_lowercase(), user.trim().to_string())
}

/// Whether the password of a `vendor` device is the verification code on its label, with no
/// username next to it.
pub fn asks_code(vendor: Vendor) -> bool {
    vendor == Vendor::Ezviz || vendor.uses_account()
}

/// "{n} wrong passwords from this computer" ("codes" where the device has one).
pub fn wrong_password_line(vendor: Vendor, n: u32) -> String {
    let (one, many) = if asks_code(vendor) {
        ("wrong code", "wrong codes")
    } else {
        ("wrong password", "wrong passwords")
    };
    format!("{n} {} from this computer", if n == 1 { one } else { many })
}

/// The lockout line, shown from the second wrong password on.
pub fn lockout_line(vendor: Vendor) -> &'static str {
    match vendor {
        Vendor::Dahua | Vendor::DahuaEasy4ip | Vendor::Imou => {
            "If you're sure the password is right, the account may be locked. Wait 30 minutes."
        }
        Vendor::Ezviz => {
            "If you're sure the code is right, this computer may be locked out. Wait 30 minutes."
        }
        Vendor::HikConnect | Vendor::EzvizCloud => {
            "Check the access token and its device permissions."
        }
        Vendor::HikConnectAccount | Vendor::EzvizAccount => {
            "If you're sure the code is right, check in the vendor's app whether video \
             encryption uses another password."
        }
        Vendor::Hikvision | Vendor::GenericRtsp | Vendor::Onvif => {
            "If you're sure the password is right, this computer may be locked out. Wait 30 \
             minutes."
        }
    }
}

/// The hint while Connect waits for a changed password after a rejection.
pub fn change_password_hint(vendor: Vendor) -> &'static str {
    if asks_code(vendor) {
        "Change the code to try again"
    } else {
        "Change the password to try again"
    }
}

/// Whether the device refused the sign-in itself, so the same values must not be sent again.
pub fn refused_sign_in(problem: &DeviceProblem) -> bool {
    matches!(
        problem,
        DeviceProblem::CredentialsRejected { .. } | DeviceProblem::Locked { .. }
    )
}

/// Whether Connect waits for a changed username or password: only after the device rejected
/// them. A lock ends with time, and the right password works again once it does.
pub fn needs_new_password(problem: &DeviceProblem) -> bool {
    matches!(problem, DeviceProblem::CredentialsRejected { .. })
}

/// What a device row shows once its saved password was refused (in video, a recording search
/// or a clip export, a lock included) or video found the device asks for Basic sign-in: a
/// failed check with `problem` and the error's redacted `detail`, so Check connection opens
/// Edit connection instead of sending a refused password again (see [`check_action`]). While
/// the password is held back for a refused sign-in (`held`, see [`Refusals::held`]),
/// vms-media and vms-application answer with a refused password themselves: the row shows
/// the held refusal instead, so a lock stays a lock. None leaves the row as it is: a running
/// check decides, and a refused sign-in (or a lock) it already shows says as much.
pub fn refusal_health(
    current: Option<&DeviceHealth>,
    held: Option<&(DeviceProblem, String)>,
    problem: DeviceProblem,
    detail: &str,
) -> Option<DeviceHealth> {
    let (problem, detail) = match held {
        Some((held, detail)) if refused_sign_in(held) => (held.clone(), detail.as_str()),
        _ => (problem, detail),
    };
    match current {
        Some(DeviceHealth::Checking) => None,
        Some(DeviceHealth::Failed { problem: shown, .. })
            if *shown == problem || (refused_sign_in(&problem) && refused_sign_in(shown)) =>
        {
            None
        }
        _ => Some(DeviceHealth::Failed {
            problem,
            detail: detail.to_string(),
        }),
    }
}

/// Wrong passwords this computer sent while the app runs, per host (lower case) and username,
/// for the lockout lines (spec §6.2: "{n} wrong passwords from this computer"), and the
/// devices whose saved password vms-media holds back. Kept across sign-outs: devices count
/// wrong passwords per computer, and the hold lasts as long as the app runs.
///
/// Connection tests and checks always send their password, so each refusal they get counts.
/// Video counts what its sessions say the device refused: a session's own sign-in and the
/// re-proof of the password on a camera that worked (see
/// [`vms_media::SessionStats::wrong_passwords`]). Once a device refused its saved password,
/// video, recording searches and clip exports stop sending it until a connection check passes
/// or the device's password or address changes: only the first refusal of a search or an
/// export reached the device, so it counts once until then.
#[derive(Debug, Default)]
pub struct Refusals {
    counts: HashMap<(String, String), u32>,
    /// Devices whose saved password is held back, with the refusal and its redacted detail.
    held: HashMap<DeviceId, (DeviceProblem, String)>,
}

impl Refusals {
    /// Wrong passwords counted for `host` and `user`.
    pub fn count(&self, host: &str, user: &str) -> u32 {
        self.counts
            .get(&rejection_key(host, user))
            .copied()
            .unwrap_or(0)
    }

    /// The device at `host` refused `user` and a password that reached it.
    pub fn sent(&mut self, host: &str, user: &str) {
        *self.counts.entry(rejection_key(host, user)).or_insert(0) += 1;
    }

    /// A test of `user` at `host` passed: its count starts again.
    pub fn passed(&mut self, host: &str, user: &str) {
        self.counts.remove(&rejection_key(host, user));
    }

    /// `device`'s saved password got `problem`: a wrong password, a lock, or (in video) a
    /// sign-in method the app can't answer, with the error's redacted `detail`. `checked` says
    /// a connection check sent it; otherwise video, a search or an export did, which reach the
    /// device only while its password isn't held back. Returns whether a wrong password
    /// reached the device, for a search or an export to count with [`Refusals::sent`] under the
    /// username it went with (video counts what its sessions say).
    ///
    /// Only an answer from the device changes what is held. While a wrong password or a lock
    /// holds the password back, vms-media and vms-application answer video, searches and
    /// exports themselves, with a refused password: that keeps the hold as it is, so a lock
    /// stays a lock (and Check connection may ask the device again once it ends).
    pub fn saved_refused(
        &mut self,
        device: &DeviceId,
        problem: DeviceProblem,
        detail: &str,
        checked: bool,
    ) -> bool {
        let held_sign_in = self
            .held
            .get(device)
            .is_some_and(|(shown, _)| refused_sign_in(shown));
        let reached = checked || !held_sign_in;
        let wrong = matches!(problem, DeviceProblem::CredentialsRejected { .. });
        if reached {
            self.held
                .insert(device.clone(), (problem, detail.to_string()));
        }
        wrong && reached
    }

    /// The refusal of `device`'s saved password while vms-media holds it back, with its detail.
    pub fn held(&self, device: &DeviceId) -> Option<&(DeviceProblem, String)> {
        self.held.get(device)
    }

    /// A connection check of `device` passed (vms-application let the saved password go out
    /// again), or its password or address changed: the next refusal reaches the device.
    pub fn lift(&mut self, device: &DeviceId) {
        self.held.remove(device);
    }

    /// vms-application lifted the refusals at `host` and `rtsp_port` (a test there passed, or
    /// a device's password or address changed): every device there may sign in again.
    pub fn lift_address(&mut self, devices: &[Device], host: &str, rtsp_port: u16) {
        let host = video_host(host);
        for d in devices {
            if d.rtsp_port == rtsp_port && video_host(&d.host) == host {
                self.held.remove(&d.id);
            }
        }
    }
}

/// A host as vms-media keeps refusals under it: trimmed, lower case, without IPv6 brackets.
fn video_host(host: &str) -> String {
    let host = host.trim();
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
        .to_lowercase()
}

/// What a connection check with the saved password tells about holding it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    /// The device refused the password or locked the account: vms-application now holds it
    /// back from video and searches. The check sent it, so a wrong password counts.
    Refused(DeviceProblem),
    /// The check passed and vms-application let video, searches and exports send the password
    /// again: the device's sign-in accepted it, whatever the video sign-in found. Refused on
    /// the camera it checked, the account may not watch that camera; asking for Basic, video
    /// finds that again before it sends the password.
    Lifted,
    /// Neither: the check failed for another reason.
    Unchanged,
}

/// What `result` of a connection check with the saved password (Check connection, or the
/// checks after an import) means for the password held back (see [`Refusals`]).
pub fn check_outcome(result: &VmsResult<ProbeResult>) -> CheckOutcome {
    match result {
        Ok(_) => CheckOutcome::Lifted,
        Err(e) => match e.device_problem() {
            problem if refused_sign_in(&problem) => CheckOutcome::Refused(problem),
            _ => CheckOutcome::Unchanged,
        },
    }
}

/// What "Check connection" does with a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckAction {
    /// Check it with its saved password.
    Check,
    /// Open Edit connection with the password field: the device has no saved password, or
    /// refused it, so it isn't sent again.
    Edit,
    /// The same once the row shows this refusal and its detail: the saved password is held
    /// back for a refusal the row doesn't show (a later check failed for another reason).
    ShowAndEdit(DeviceProblem, String),
}

/// [`CheckAction`] for a device with or without a saved password (`missing`), whose row shows
/// `health` and whose saved password is held back after `held` (see [`Refusals::held`]). A
/// check that runs decides first. A lock doesn't stop the check: it ends with time and the
/// right password works again then, and a Hikvision device still blocking this computer
/// says so before the password is sent.
pub fn check_action(
    missing: bool,
    health: Option<&DeviceHealth>,
    held: Option<&(DeviceProblem, String)>,
) -> CheckAction {
    let refused = match health {
        Some(DeviceHealth::Checking) if !missing => return CheckAction::Check,
        Some(DeviceHealth::Failed { problem, .. }) => {
            needs_new_password(problem) || *problem == DeviceProblem::PasswordMissing
        }
        _ => false,
    };
    if missing || refused {
        return CheckAction::Edit;
    }
    match held {
        Some((problem, detail)) if needs_new_password(problem) => {
            CheckAction::ShowAndEdit(problem.clone(), detail.clone())
        }
        _ => CheckAction::Check,
    }
}

/// Whether the device's saved password is held back for a lock (`health` is its row,
/// `held` what [`Refusals::held`] keeps): "Save changes" in Edit without a new password then
/// checks the device again, as Check connection does.
pub fn held_for_lock(health: Option<&DeviceHealth>, held: Option<&DeviceProblem>) -> bool {
    matches!(
        held_back(health, held, None),
        Some(DeviceProblem::Locked { .. })
    )
}

/// Which tiles of a device a connection check with its saved password opens again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Reopen {
    /// Tiles whose video the saved password was held back from (refused, or Basic sign-in):
    /// when the check lifted the hold (see [`CheckOutcome::Lifted`]).
    pub refused: bool,
    /// Tiles an edit stopped because its live video check failed: when this check's live
    /// video check didn't fail (see [`live_check_failed`]).
    pub stopped: bool,
}

/// [`Reopen`] after a connection check (Check connection, or the checks after an import)
/// ended with `result`.
pub fn reopen_after_check(result: &VmsResult<ProbeResult>) -> Reopen {
    Reopen {
        refused: check_outcome(result) == CheckOutcome::Lifted,
        stopped: matches!(result, Ok(probe) if !live_check_failed(probe.rtsp)),
    }
}

/// What a tile whose video `refusal` stopped shows: what holds the device's saved password
/// back (see [`held_back`], with the device's row `health` and its hold `held`). vms-media
/// holds a locked device's password back as refused, so its tiles show the lock instead of
/// asking for a new password.
pub fn refused_tile_problem(
    health: Option<&DeviceHealth>,
    held: Option<&DeviceProblem>,
    refusal: AuthRefusal,
) -> DeviceProblem {
    held_back(health, held, Some(refusal)).unwrap_or_else(|| refusal.problem())
}

/// Why recordings of a device can't be searched or exported from here now, if so: the device
/// refused its saved password or locked this computer out, or video found it asks for Basic
/// sign-in, and vms-media holds the password back until a connection check passes or it
/// changes. `health` is the device row's, `held` what [`Refusals::held`] keeps and `video` a
/// refusal a tile of the device got. A refused sign-in wins over Basic.
pub fn held_back(
    health: Option<&DeviceHealth>,
    held: Option<&DeviceProblem>,
    video: Option<AuthRefusal>,
) -> Option<DeviceProblem> {
    let row = match health {
        Some(DeviceHealth::Failed { problem, .. }) if refused_sign_in(problem) => {
            Some(problem.clone())
        }
        _ => None,
    };
    let found: Vec<DeviceProblem> = [row, held.cloned(), video.map(AuthRefusal::problem)]
        .into_iter()
        .flatten()
        .collect();
    found
        .iter()
        .find(|p| refused_sign_in(p))
        .or(found.first())
        .cloned()
}

/// Whether a password held back for `problem` stops recording searches too. Searches sign in
/// over the web API, so video's Basic finding doesn't stop them; exports are video.
pub fn search_held_back(problem: &DeviceProblem) -> bool {
    refused_sign_in(problem)
}

/// What a failed recording search says about the saved password: refused, locked, or asking
/// for a sign-in method the app can't answer.
pub fn search_refusal(e: &VmsError) -> Option<DeviceProblem> {
    let problem = e.device_problem();
    (refused_sign_in(&problem) || problem == DeviceProblem::UnsupportedAuth).then_some(problem)
}

/// The refusal behind a failed clip export, read from its error text (an export job keeps
/// only the text): the device refused the saved password, or asks video for Basic sign-in.
pub fn export_refusal(error: &str) -> Option<AuthRefusal> {
    [AuthRefusal::Rejected, AuthRefusal::Basic]
        .into_iter()
        .find(|refusal| error.trim() == refusal.detail())
}

/// The devices whose connection an import changed: those it moved to another address and
/// those whose saved password now comes from the file. Their row status and running checks
/// are about the old values, and their tiles still sign in with them.
pub fn connections_changed(moved: &[DeviceId], with_file_password: &[DeviceId]) -> Vec<DeviceId> {
    let mut changed: Vec<DeviceId> = Vec::new();
    for id in moved.iter().chain(with_file_password) {
        if !changed.contains(id) {
            changed.push(id.clone());
        }
    }
    changed
}

/// A verification code as it is sent: as typed, without spaces.
pub fn ezviz_code(typed: &str) -> String {
    typed.chars().filter(|c| !c.is_whitespace()).collect()
}

/// After an EZVIZ code of 6 lowercase letters was rejected: the label's codes are capitals.
pub fn lowercase_code_hint(vendor: Vendor, code: &str) -> Option<&'static str> {
    (asks_code(vendor) && code.len() == 6 && code.bytes().all(|b| b.is_ascii_lowercase()))
        .then_some("Codes on the label are capital letters")
}

/// Where a new device's cameras go on the grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    /// Into free tiles of the current view: (tile, camera).
    Fill(Vec<(usize, ChannelId)>),
    /// Instead of the current view: these slots on this grid.
    Replace {
        grid: GridSize,
        slots: Vec<Option<ChannelId>>,
    },
}

impl Placement {
    /// The tile of the first placed camera, which gets selected.
    pub fn first_tile(&self) -> Option<usize> {
        match self {
            Placement::Fill(placed) => placed.first().map(|(tile, _)| *tile),
            Placement::Replace { slots, .. } => slots.iter().position(Option::is_some),
        }
    }
}

/// Where `new` cameras go: into the free tiles when they all fit, else they replace the
/// view with their first 9 on the smallest grid that holds them. An empty view is replaced
/// too, so a lone first camera opens on its own. `None` without cameras.
pub fn placement(current: &[Option<ChannelId>], new: &[ChannelId]) -> Option<Placement> {
    if new.is_empty() {
        return None;
    }
    let free: Vec<usize> = (0..current.len())
        .filter(|i| current[*i].is_none())
        .collect();
    if !replaces_view(current, new.len()) && free.len() < current.len() {
        return Some(Placement::Fill(
            free.into_iter().zip(new.iter().cloned()).collect(),
        ));
    }
    let slots: Vec<Option<ChannelId>> = new
        .iter()
        .take(GridSize::Nine.cells())
        .cloned()
        .map(Some)
        .collect();
    Some(Placement::Replace {
        grid: grid_for(slots.len()),
        slots,
    })
}

/// Whether placing `n` new cameras replaces cameras on screen now, because the free tiles
/// can't hold them.
pub fn replaces_view(current: &[Option<ChannelId>], n: usize) -> bool {
    let free = current.iter().filter(|s| s.is_none()).count();
    n > 0 && free < current.len() && free < n
}

/// The camera names Review lists (the first 8), and "and {n} more" for the rest.
pub fn camera_list(names: &[String]) -> (&[String], Option<String>) {
    if names.len() <= LISTED_CAMERAS {
        (names, None)
    } else {
        (
            &names[..LISTED_CAMERAS],
            Some(format!("and {} more", names.len() - LISTED_CAMERAS)),
        )
    }
}

/// Whether the live video check failed, so the cameras must not start on their own: the
/// camera it checked refused the account, asks for Basic sign-in or couldn't be reached, and
/// each tile could meet the same. After an edit, [`reopens_after_edit`] opens some again.
pub fn live_check_failed(rtsp: RtspStatus) -> bool {
    matches!(
        rtsp,
        RtspStatus::CredentialsRejected | RtspStatus::UnsupportedAuth | RtspStatus::Unreachable
    )
}

/// Whether a tile of a device opens again after an edit saved values whose test ended with
/// `rtsp`: always when the live video check didn't fail, and, when only the camera it checked
/// refused the account (the device's sign-in accepted the password), for a tile that showed
/// video as the tested username (`showed_video`): the account may watch that camera. Other
/// tiles stop with [`crate::tile::LIVE_CHECK_FAILED`]: a second camera that refuses the
/// account would hold the device's password back.
pub fn reopens_after_edit(rtsp: RtspStatus, showed_video: bool) -> bool {
    !live_check_failed(rtsp) || (rtsp == RtspStatus::CredentialsRejected && showed_video)
}

/// Whether Edit offers "Save anyway" after this failure: only when the device couldn't be
/// reached, never after it answered.
pub fn can_save_anyway(problem: &DeviceProblem) -> bool {
    matches!(
        problem,
        DeviceProblem::Unreachable | DeviceProblem::NameNotFound | DeviceProblem::RtspTimeout
    )
}

/// What a failed check's help asks to look at under Advanced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvancedFocus {
    WebPort,
    VideoPort,
    /// The "Use HTTPS" setting, which has no field to focus.
    Https,
}

/// Where to point after a failure whose `help` mentions Advanced; `None` otherwise.
pub fn advanced_focus(
    problem: &DeviceProblem,
    vendor: Vendor,
    help: &str,
) -> Option<AdvancedFocus> {
    if !help.contains("under Advanced") {
        return None;
    }
    Some(match problem {
        DeviceProblem::Refused if vendor == Vendor::Ezviz => AdvancedFocus::VideoPort,
        DeviceProblem::Refused => AdvancedFocus::WebPort,
        DeviceProblem::RtspUnavailable | DeviceProblem::RtspTimeout => AdvancedFocus::VideoPort,
        _ => AdvancedFocus::Https,
    })
}

/// The Connect copy of a brand (spec §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectCopy {
    pub title: &'static str,
    pub help: Option<&'static str>,
    pub placeholder: &'static str,
    pub address_hint: Option<&'static str>,
    pub password_label: &'static str,
    pub password_hint: &'static str,
    pub footnote: Option<&'static str>,
}

pub fn connect_copy(vendor: Vendor) -> ConnectCopy {
    match vendor {
        Vendor::Hikvision => ConnectCopy {
            title: "Connect to a Hikvision device",
            help: Some(
                "Use the IP address shown in SADP or in the device's network settings. The \
                 device must be activated.",
            ),
            placeholder: "192.168.1.64",
            address_hint: None,
            password_label: "Password",
            password_hint: "The password set when the device was activated",
            footnote: Some(
                "Hikvision devices block this computer after a few wrong passwords (5 on many \
                 models), usually for 30 minutes. Wrong tries in the device's web page count \
                 too.",
            ),
        },
        Vendor::Dahua => ConnectCopy {
            title: "Connect to a Dahua device",
            help: Some(
                "Use the IP address shown in ConfigTool or in the device's network settings. \
                 The device must be initialized.",
            ),
            placeholder: "192.168.1.108",
            address_hint: None,
            password_label: "Password",
            password_hint: "The password set when the device was initialized",
            footnote: Some(
                "Dahua locks the account after a few wrong passwords (usually 5), for every \
                 app and recorder that uses it.",
            ),
        },
        Vendor::Ezviz => ConnectCopy {
            title: "Connect to an EZVIZ camera",
            help: None,
            placeholder: "192.168.1.20",
            address_hint: Some("SADP or your router's device list shows it"),
            password_label: "Verification code",
            password_hint: "6 capital letters on the camera label. If you set an encryption \
                            password, use that. Cameras connected to an EZVIZ recorder use the \
                            recorder's password",
            footnote: None,
        },
        Vendor::Imou => ConnectCopy {
            title: "Connect an Imou camera",
            help: Some(
                "An Imou camera has no username or password of its own to type: the serial \
                 number (SN) and the safety code on its label connect it. A photo of the label \
                 fills in both. The camera must be online.",
            ),
            placeholder: "Serial number on the camera",
            address_hint: None,
            password_label: "Safety code",
            password_hint: "On the camera's label, next to the SN. If you set a device password \
                            in the Imou Life app, use that instead",
            footnote: Some(
                "The camera locks after a few wrong codes (usually 5), for every app that uses \
                 it.",
            ),
        },
        Vendor::DahuaEasy4ip => ConnectCopy {
            title: "Connect by serial number",
            help: Some(
                "Like in SmartPSS or DMSS: the serial number (SN) on the label and the device's \
                 own username and password. The device must be online with P2P turned on.",
            ),
            placeholder: "Serial number on the device",
            address_hint: None,
            password_label: "Password",
            password_hint: "The password set when the device was initialized",
            footnote: Some(
                "Dahua locks the account after a few wrong passwords (usually 5), for every \
                 app and recorder that uses it.",
            ),
        },
        Vendor::HikConnectAccount | Vendor::EzvizAccount => ConnectCopy {
            title: "Connect through an account",
            help: None,
            placeholder: "Serial number on the device",
            address_hint: None,
            password_label: "Verification code (only for encrypted video)",
            password_hint: "6 capital letters on the camera label. If you changed the video \
                            encryption password in the vendor's app, use that. It is never the \
                            account's password",
            footnote: None,
        },
        Vendor::HikConnect | Vendor::EzvizCloud => ConnectCopy {
            title: "Connect by serial number",
            help: Some(match vendor {
                Vendor::HikConnect => {
                    "Add the recorder or camera to your Hik-Connect Team first. Use its regional API domain and Team access token."
                }
                _ => {
                    "Use an EZVIZ Open Platform token with permission to view this device and its regional API domain."
                }
            }),
            placeholder: "Serial number on the device",
            address_hint: None,
            password_label: "Cloud access token",
            password_hint: "Saved in the system password store. Replace the token here when it expires.",
            footnote: None,
        },
        Vendor::GenericRtsp => ConnectCopy {
            title: "Connect an RTSP camera",
            help: None,
            placeholder: "rtsp://192.168.1.64:554/live",
            address_hint: None,
            password_label: "Password",
            password_hint: "Leave username and password empty for a public stream",
            footnote: None,
        },
        Vendor::Onvif => ConnectCopy {
            title: "Connect an ONVIF device",
            help: Some("Enable ONVIF on the device, then enter its address and ONVIF account."),
            placeholder: "192.168.1.64",
            address_hint: None,
            password_label: "ONVIF password",
            password_hint: "Use the account configured for ONVIF on the device",
            footnote: None,
        },
    }
}

/// The EZVIZ "Before you connect" steps, then the line about battery cameras.
pub const EZVIZ_STEPS: [&str; 3] = [
    "Put the camera on the same network as this computer. Reserve its IP address in the \
     router so it doesn't change.",
    "In the EZVIZ app, go to Profile › Settings › LAN Live View and tap Start scanning. Pick \
     the camera, open its settings › Local service settings and turn on RTSP.",
    "In the camera's settings › Privacy settings, turn off Video encryption (Image encryption \
     on some models).",
];
pub const EZVIZ_BATTERY: &str =
    "Battery cameras and doorbells usually can't stream on the local network.";

/// The found card's title: the model, else "{Brand} camera".
pub fn found_title(model: Option<&str>, vendor: Vendor) -> String {
    match model.map(str::trim).filter(|m| !m.is_empty()) {
        Some(model) => model.to_string(),
        None => format!("{} camera", vendor.label()),
    }
}

/// "{kind} · {n} cameras", without the kind when it isn't known.
pub fn found_summary(kind: DeviceKind, cameras: usize) -> String {
    let count = cameras_text(cameras);
    match kind {
        DeviceKind::Unknown => count,
        kind => format!("{} · {count}", kind.label()),
    }
}

/// The serial number and firmware line of the found card, when the device reported them.
pub fn found_meta(serial: Option<&str>, firmware: Option<&str>) -> Option<String> {
    let parts: Vec<String> = [("Serial", serial), ("Firmware", firmware)]
        .into_iter()
        .filter_map(|(what, value)| {
            let value = value.map(str::trim).filter(|v| !v.is_empty())?;
            Some(format!("{what} {value}"))
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// "1 camera", "{n} cameras".
pub fn cameras_text(n: usize) -> String {
    format!("{n} {}", if n == 1 { "camera" } else { "cameras" })
}

/// The body of "Remove {name}?".
pub fn remove_body(cameras: usize, has_password: bool) -> String {
    let mut body = match cameras {
        0 => String::new(),
        1 => "Its camera is removed from this computer, including groups and layouts. ".into(),
        n => format!(
            "Its {n} cameras are removed from this computer, including groups and layouts. "
        ),
    };
    if has_password {
        body.push_str("The saved password is deleted. ");
    }
    body.push_str("Recordings stay on the device.");
    body
}

/// A backend warning as a notice: its first sentence as the title, the rest as the body.
pub fn split_warning(text: &str) -> (&str, &str) {
    match text.split_once(". ") {
        Some((first, rest)) => (first, rest.trim()),
        None => (text.trim().trim_end_matches('.'), ""),
    }
}

/// The site Review preselects: the one used last this session, else the only one, else a
/// new site when there is none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteChoice {
    Existing(SiteId),
    New,
}

pub fn preselect_site(sites: &[SiteId], last: Option<&SiteId>) -> Option<SiteChoice> {
    if let Some(last) = last.filter(|l| sites.contains(l)) {
        return Some(SiteChoice::Existing(last.clone()));
    }
    match sites {
        [] => Some(SiteChoice::New),
        [only] => Some(SiteChoice::Existing(only.clone())),
        _ => None,
    }
}

/// Whether a new site's name is taken (names are compared without case).
pub fn site_name_taken<'a>(mut names: impl Iterator<Item = &'a str>, name: &str) -> bool {
    let name = name.trim();
    names.any(|n| n.trim().eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn refused_video_marks_the_device_row_once() {
        let rejected = DeviceProblem::CredentialsRejected { tries_left: None };
        let failed = |problem: DeviceProblem| DeviceHealth::Failed {
            problem,
            detail: "x".into(),
        };
        let after = |current: Option<DeviceHealth>, r: AuthRefusal| {
            refusal_health(current.as_ref(), None, r.problem(), r.detail())
        };
        for current in [
            None,
            Some(DeviceHealth::Ok),
            Some(DeviceHealth::Warn(vec![])),
        ] {
            assert_eq!(
                after(current, AuthRefusal::Rejected),
                Some(DeviceHealth::Failed {
                    problem: rejected.clone(),
                    detail: "the device refused the saved password".into()
                })
            );
        }
        let health = after(None, AuthRefusal::Rejected).unwrap();
        assert!(
            matches!(&health, DeviceHealth::Failed { problem, .. } if refused_sign_in(problem))
        );
        assert_eq!(
            after(Some(failed(DeviceProblem::Unreachable)), AuthRefusal::Basic),
            Some(DeviceHealth::Failed {
                problem: DeviceProblem::UnsupportedAuth,
                detail: AuthRefusal::Basic.detail().into()
            })
        );
        // Already shown, or a check runs: the row stays as it is.
        assert_eq!(
            after(Some(DeviceHealth::Checking), AuthRefusal::Rejected),
            None
        );
        assert_eq!(after(Some(failed(rejected)), AuthRefusal::Rejected), None);
        let locked = DeviceProblem::Locked { unlock_in_s: None };
        assert_eq!(after(Some(failed(locked)), AuthRefusal::Rejected), None);
        assert_eq!(
            after(
                Some(failed(DeviceProblem::UnsupportedAuth)),
                AuthRefusal::Basic
            ),
            None
        );
    }

    #[test]
    fn searches_and_exports_mark_the_row_like_video() {
        let rejected = DeviceProblem::CredentialsRejected { tries_left: None };
        let locked = DeviceProblem::Locked { unlock_in_s: None };
        let failed = |problem: &DeviceProblem| DeviceHealth::Failed {
            problem: problem.clone(),
            detail: "x".into(),
        };
        assert_eq!(
            refusal_health(Some(&DeviceHealth::Ok), None, locked.clone(), "locked"),
            Some(DeviceHealth::Failed {
                problem: locked.clone(),
                detail: "locked".into()
            })
        );
        // A refused sign-in already shown stays, whichever came first.
        assert_eq!(
            refusal_health(Some(&failed(&rejected)), None, locked.clone(), "y"),
            None
        );
        assert_eq!(
            refusal_health(Some(&failed(&locked)), None, rejected.clone(), "y"),
            None
        );
        assert_eq!(
            refusal_health(Some(&DeviceHealth::Checking), None, rejected.clone(), "y"),
            None
        );
        // A refused sign-in replaces another failure.
        assert_eq!(
            refusal_health(
                Some(&failed(&DeviceProblem::Unreachable)),
                None,
                rejected.clone(),
                "y"
            ),
            Some(DeviceHealth::Failed {
                problem: rejected,
                detail: "y".into()
            })
        );
    }

    #[test]
    fn a_lock_stays_a_lock_after_a_check_that_could_not_reach_the_device() {
        let locked = DeviceProblem::Locked {
            unlock_in_s: Some(600),
        };
        let mut r = Refusals::default();
        let dvr = DeviceId::new();
        // Check connection: the device locked the account out. The row shows it, and the
        // password is held back.
        let lock = Err(VmsError::device(locked.clone(), "locked"));
        assert_eq!(check_outcome(&lock), CheckOutcome::Refused(locked.clone()));
        r.saved_refused(&dvr, locked.clone(), "locked", true);
        // The next check can't reach the device: the row shows that, the hold stays.
        let down = Err(VmsError::device(DeviceProblem::Unreachable, "down"));
        assert_eq!(check_outcome(&down), CheckOutcome::Unchanged);
        let mut row = DeviceHealth::Failed {
            problem: DeviceProblem::Unreachable,
            detail: "down".into(),
        };
        // A tile opens: vms-media answers it with a refused password, sending nothing.
        let refusal = AuthRefusal::Rejected;
        r.saved_refused(&dvr, refusal.problem(), refusal.detail(), false);
        if let Some(health) = refusal_health(
            Some(&row),
            r.held(&dvr),
            refusal.problem(),
            refusal.detail(),
        ) {
            row = health;
        }
        assert_eq!(
            row,
            DeviceHealth::Failed {
                problem: locked.clone(),
                detail: "locked".into()
            }
        );
        // Check connection asks the device again instead of asking for a new password, and
        // the tile shows the lock.
        let held = r.held(&dvr).map(|(p, _)| p);
        assert_eq!(
            check_action(false, Some(&row), r.held(&dvr)),
            CheckAction::Check
        );
        assert!(held_for_lock(Some(&row), held));
        assert_eq!(refused_tile_problem(Some(&row), held, refusal), locked);
    }

    #[test]
    fn a_held_back_password_counts_once_until_a_check_passes() {
        let mut r = Refusals::default();
        let nvr = DeviceId::new();
        let rejected = DeviceProblem::CredentialsRejected { tries_left: None };
        let detail = AuthRefusal::Rejected.detail();
        // What the app does with a search's or an export's refusal of the saved password:
        // count it when it reached the device, under the username its tiles sign in with.
        // (Video counts what its sessions say the device refused.)
        let refused = |r: &mut Refusals, checked: bool| {
            let reached = r.saved_refused(&nvr, rejected.clone(), detail, checked);
            if reached {
                r.sent("NVR.local", "admin");
            }
            reached
        };
        // Four searches of the recorder's cameras: the first refusal reached the device,
        // vms-application answered the others itself.
        assert!(refused(&mut r, false));
        for _ in 0..3 {
            assert!(!refused(&mut r, false));
        }
        assert_eq!(r.count("nvr.local", "admin"), 1);
        assert_eq!(r.held(&nvr).map(|(p, _)| p), Some(&rejected));
        // A wrong password typed in Edit then makes 2, so the lockout line shows.
        r.sent("nvr.local ", " admin");
        assert_eq!(r.count("NVR.LOCAL", "admin"), 2);
        // Another search or an export (also after a sign-out): nothing more.
        assert!(!refused(&mut r, false));
        assert_eq!(r.count("nvr.local", "admin"), 2);
        // A connection check sends the saved password even while it is held back.
        assert!(refused(&mut r, true));
        assert_eq!(r.count("nvr.local", "admin"), 3);
        // Once a check passed (or the password changed), the next refusal reached it again.
        r.lift(&nvr);
        assert_eq!(r.held(&nvr), None);
        assert!(refused(&mut r, false));
        assert_eq!(r.count("nvr.local", "admin"), 4);
        // A passed test of these values starts the count again.
        r.passed("nvr.local", "admin");
        assert_eq!(r.count("nvr.local", "admin"), 0);
    }

    #[test]
    fn locks_and_basic_are_held_but_not_counted() {
        let mut r = Refusals::default();
        let rejected = DeviceProblem::CredentialsRejected { tries_left: None };
        let basic = DeviceProblem::UnsupportedAuth;
        let locked = DeviceProblem::Locked { unlock_in_s: None };
        let camera = DeviceId::new();
        // Video found Basic: no password went out.
        assert!(!r.saved_refused(&camera, basic.clone(), AuthRefusal::Basic.detail(), false));
        assert_eq!(r.held(&camera).map(|(p, _)| p), Some(&basic));
        // Basic doesn't stop searches, so a refused search after it reached the device.
        assert!(r.saved_refused(
            &camera,
            rejected.clone(),
            "device rejected credentials",
            false
        ));
        // Video's Basic finding afterwards keeps the refused sign-in.
        assert!(!r.saved_refused(&camera, basic.clone(), "b", false));
        assert_eq!(r.held(&camera).map(|(p, _)| p), Some(&rejected));
        // A lock is held back, never counted as a wrong password.
        let dvr = DeviceId::new();
        assert!(!r.saved_refused(&dvr, locked.clone(), "locked", true));
        assert_eq!(r.held(&dvr).map(|(p, _)| p), Some(&locked));
        // ...and holds back the next refusals like a wrong password does. vms-media answers
        // those itself (as a refused password): the lock stays a lock, so Check connection
        // asks the device again instead of asking for a new password.
        assert!(!r.saved_refused(&dvr, rejected.clone(), "x", false));
        assert!(!r.saved_refused(&dvr, basic, "b", false));
        assert_eq!(r.held(&dvr).map(|(p, _)| p), Some(&locked));
        assert_eq!(check_action(false, None, r.held(&dvr)), CheckAction::Check);
        // Only the device's own answer changes it: a check refused the password.
        assert!(r.saved_refused(&dvr, rejected.clone(), "y", true));
        assert_eq!(r.held(&dvr).map(|(p, _)| p), Some(&rejected));
        assert_eq!(
            check_action(false, None, r.held(&dvr)),
            CheckAction::ShowAndEdit(rejected.clone(), "y".into())
        );
        // A held wrong password stays one, whatever video answers meanwhile.
        assert!(!r.saved_refused(&dvr, locked.clone(), "z", false));
        assert_eq!(r.held(&dvr).map(|(p, _)| p), Some(&rejected));
    }

    #[test]
    fn a_passed_test_lifts_every_device_at_its_video_address() {
        let mut r = Refusals::default();
        let rejected = DeviceProblem::CredentialsRejected { tries_left: None };
        let mut nvr = device(Vendor::Hikvision, "NVR.local");
        nvr.rtsp_port = 554;
        let mut other_port = device(Vendor::Hikvision, "nvr.local");
        other_port.rtsp_port = 1554;
        let mut camera = device(Vendor::Dahua, "[FE80::1]");
        camera.rtsp_port = 554;
        let devices = [nvr.clone(), other_port.clone(), camera.clone()];
        for d in &devices {
            r.saved_refused(&d.id, rejected.clone(), "x", false);
        }
        r.lift_address(&devices, " nvr.LOCAL ", 554);
        assert_eq!(r.held(&nvr.id), None);
        assert!(r.held(&other_port.id).is_some());
        assert!(r.held(&camera.id).is_some());
        r.lift_address(&devices, "fe80::1", 554);
        assert_eq!(r.held(&camera.id), None);
        assert!(r.held(&other_port.id).is_some());
    }

    #[test]
    fn checks_hold_back_or_lift_the_saved_password() {
        let probe = |rtsp: RtspStatus| {
            let mut p = ProbeResult::new(DeviceKind::Nvr, Utc::now());
            p.rtsp = rtsp;
            Ok(p)
        };
        let rejected = DeviceProblem::CredentialsRejected { tries_left: None };
        assert_eq!(
            check_outcome(&probe(RtspStatus::Verified)),
            CheckOutcome::Lifted
        );
        assert_eq!(
            check_outcome(&probe(RtspStatus::NotChecked)),
            CheckOutcome::Lifted
        );
        assert_eq!(
            check_outcome(&probe(RtspStatus::Unreachable)),
            CheckOutcome::Lifted
        );
        // The device's sign-in accepted the password; the video sign-in refused the camera it
        // checked for this account. Nothing was refused, nothing counts.
        assert_eq!(
            check_outcome(&probe(RtspStatus::CredentialsRejected)),
            CheckOutcome::Lifted
        );
        // Video's pre-check finds Basic again without sending the password.
        assert_eq!(
            check_outcome(&probe(RtspStatus::UnsupportedAuth)),
            CheckOutcome::Lifted
        );
        assert_eq!(
            check_outcome(&Err(VmsError::AuthenticationFailed)),
            CheckOutcome::Refused(rejected)
        );
        let locked = DeviceProblem::Locked {
            unlock_in_s: Some(60),
        };
        assert_eq!(
            check_outcome(&Err(VmsError::device(locked.clone(), "locked"))),
            CheckOutcome::Refused(locked)
        );
        assert_eq!(
            check_outcome(&Err(VmsError::device(DeviceProblem::Unreachable, "down"))),
            CheckOutcome::Unchanged
        );
    }

    #[test]
    fn check_connection_checks_a_lock_again_but_not_a_refused_password() {
        let rejected = DeviceProblem::CredentialsRejected { tries_left: None };
        let locked = DeviceProblem::Locked {
            unlock_in_s: Some(1785),
        };
        let failed = |problem: &DeviceProblem| DeviceHealth::Failed {
            problem: problem.clone(),
            detail: "x".into(),
        };
        let held = |problem: &DeviceProblem| (problem.clone(), "held".to_string());
        assert_eq!(check_action(false, None, None), CheckAction::Check);
        assert_eq!(
            check_action(false, Some(&failed(&DeviceProblem::Unreachable)), None),
            CheckAction::Check
        );
        // A lock ends with time; while it lasts a Hikvision device says so before the
        // password is sent, and the row shows the minutes left.
        assert_eq!(
            check_action(false, Some(&failed(&locked)), Some(&held(&locked))),
            CheckAction::Check
        );
        assert_eq!(
            check_action(false, None, Some(&held(&locked))),
            CheckAction::Check
        );
        // No saved password, or the device refused it: Edit, so it isn't sent again.
        assert_eq!(check_action(true, None, None), CheckAction::Edit);
        assert_eq!(
            check_action(true, Some(&DeviceHealth::Checking), None),
            CheckAction::Edit
        );
        assert_eq!(
            check_action(false, Some(&failed(&rejected)), None),
            CheckAction::Edit
        );
        assert_eq!(
            check_action(false, Some(&failed(&DeviceProblem::PasswordMissing)), None),
            CheckAction::Edit
        );
        // Held back for a refusal the row doesn't show: the row shows it, then Edit.
        assert_eq!(
            check_action(
                false,
                Some(&failed(&DeviceProblem::Unreachable)),
                Some(&held(&rejected))
            ),
            CheckAction::ShowAndEdit(rejected.clone(), "held".into())
        );
        // A running check decides first.
        assert_eq!(
            check_action(false, Some(&DeviceHealth::Checking), Some(&held(&rejected))),
            CheckAction::Check
        );
        // Basic sign-in in video doesn't hold the check back.
        assert_eq!(
            check_action(false, None, Some(&held(&DeviceProblem::UnsupportedAuth))),
            CheckAction::Check
        );
        // "Save changes" without a new password checks a locked device again, not a refused
        // one.
        assert!(held_for_lock(Some(&failed(&locked)), None));
        assert!(held_for_lock(None, Some(&locked)));
        assert!(held_for_lock(Some(&DeviceHealth::Ok), Some(&locked)));
        assert!(!held_for_lock(None, Some(&rejected)));
        assert!(!held_for_lock(Some(&failed(&rejected)), Some(&locked)));
        assert!(!held_for_lock(Some(&DeviceHealth::Ok), None));
    }

    #[test]
    fn tiles_of_a_locked_device_show_the_lock() {
        let rejected = DeviceProblem::CredentialsRejected { tries_left: None };
        let locked = DeviceProblem::Locked { unlock_in_s: None };
        let failed = |problem: &DeviceProblem| DeviceHealth::Failed {
            problem: problem.clone(),
            detail: "x".into(),
        };
        // vms-media holds a locked device's password back as refused.
        assert_eq!(
            refused_tile_problem(None, Some(&locked), AuthRefusal::Rejected),
            locked
        );
        assert_eq!(
            refused_tile_problem(Some(&failed(&locked)), None, AuthRefusal::Rejected),
            locked
        );
        assert_eq!(
            refused_tile_problem(Some(&DeviceHealth::Ok), None, AuthRefusal::Rejected),
            rejected
        );
        assert_eq!(
            refused_tile_problem(
                Some(&failed(&rejected)),
                Some(&rejected),
                AuthRefusal::Basic
            ),
            rejected
        );
        assert_eq!(
            refused_tile_problem(None, None, AuthRefusal::Basic),
            DeviceProblem::UnsupportedAuth
        );
    }

    #[test]
    fn a_passing_check_reopens_refused_tiles_and_those_a_failed_live_check_stopped() {
        let probe = |rtsp: RtspStatus| {
            let mut p = ProbeResult::new(DeviceKind::Nvr, Utc::now());
            p.rtsp = rtsp;
            Ok(p)
        };
        let both = Reopen {
            refused: true,
            stopped: true,
        };
        assert_eq!(reopen_after_check(&probe(RtspStatus::Verified)), both);
        assert_eq!(reopen_after_check(&probe(RtspStatus::NotChecked)), both);
        // The live video check failed again: stopped tiles would send the password to it.
        for rtsp in [
            RtspStatus::CredentialsRejected,
            RtspStatus::Unreachable,
            RtspStatus::UnsupportedAuth,
        ] {
            assert_eq!(
                reopen_after_check(&probe(rtsp)),
                Reopen {
                    refused: true,
                    stopped: false
                },
                "{rtsp:?}"
            );
        }
        assert_eq!(
            reopen_after_check(&Err(VmsError::AuthenticationFailed)),
            Reopen::default()
        );
        assert_eq!(
            reopen_after_check(&Err(VmsError::device(DeviceProblem::Unreachable, "down"))),
            Reopen::default()
        );
    }

    #[test]
    fn recordings_are_held_back_while_the_saved_password_is() {
        let rejected = DeviceProblem::CredentialsRejected { tries_left: None };
        let locked = DeviceProblem::Locked { unlock_in_s: None };
        let basic = DeviceProblem::UnsupportedAuth;
        let failed = |problem: &DeviceProblem| DeviceHealth::Failed {
            problem: problem.clone(),
            detail: "x".into(),
        };
        assert_eq!(held_back(None, None, None), None);
        assert_eq!(held_back(Some(&DeviceHealth::Ok), None, None), None);
        // Another failure of the row isn't a refusal.
        assert_eq!(
            held_back(Some(&failed(&DeviceProblem::Unreachable)), None, None),
            None
        );
        // A probe's Basic answer is about the web API, not video.
        assert_eq!(held_back(Some(&failed(&basic)), None, None), None);
        assert_eq!(
            held_back(Some(&failed(&locked)), None, None),
            Some(locked.clone())
        );
        // After a sign-out the row is empty, but the hold stays.
        assert_eq!(
            held_back(None, Some(&rejected), None),
            Some(rejected.clone())
        );
        assert_eq!(
            held_back(None, None, Some(AuthRefusal::Rejected)),
            Some(rejected.clone())
        );
        assert_eq!(
            held_back(None, None, Some(AuthRefusal::Basic)),
            Some(basic.clone())
        );
        // A refused sign-in wins over Basic.
        assert_eq!(
            held_back(None, Some(&basic), Some(AuthRefusal::Rejected)),
            Some(rejected.clone())
        );
        assert!(search_held_back(&rejected));
        assert!(search_held_back(&locked));
        assert!(!search_held_back(&basic));
    }

    #[test]
    fn search_and_export_refusals_are_recognized() {
        let rejected = DeviceProblem::CredentialsRejected { tries_left: None };
        assert_eq!(
            search_refusal(&VmsError::AuthenticationFailed),
            Some(rejected.clone())
        );
        let local = AuthRefusal::Rejected;
        assert_eq!(
            search_refusal(&VmsError::device(local.problem(), local.detail())),
            Some(rejected)
        );
        let locked = DeviceProblem::Locked { unlock_in_s: None };
        assert_eq!(
            search_refusal(&VmsError::device(locked.clone(), "locked")),
            Some(locked)
        );
        assert_eq!(
            search_refusal(&VmsError::device(DeviceProblem::UnsupportedAuth, "basic")),
            Some(DeviceProblem::UnsupportedAuth)
        );
        assert_eq!(
            search_refusal(&VmsError::device(DeviceProblem::Unreachable, "down")),
            None
        );
        assert_eq!(search_refusal(&VmsError::Network("x".into())), None);
        // An export job keeps only the error's text.
        let text = |e: VmsError| e.to_string();
        let refused = AuthRefusal::Rejected;
        assert_eq!(
            export_refusal(&text(VmsError::device(refused.problem(), refused.detail()))),
            Some(AuthRefusal::Rejected)
        );
        let basic = AuthRefusal::Basic;
        assert_eq!(
            export_refusal(&text(VmsError::device(basic.problem(), basic.detail()))),
            Some(AuthRefusal::Basic)
        );
        assert_eq!(
            export_refusal("the device refused this stream for the saved account"),
            None
        );
        assert_eq!(export_refusal("media error: stream has no video"), None);
        assert_eq!(export_refusal(""), None);
    }

    #[test]
    fn an_import_changes_moved_devices_and_those_given_the_files_password() {
        let (moved, both, from_file) = (DeviceId::new(), DeviceId::new(), DeviceId::new());
        // A device moved without a password in the file, one moved with it, and one that got
        // the file's password at the same address.
        let changed = connections_changed(
            &[moved.clone(), both.clone()],
            &[both.clone(), from_file.clone()],
        );
        assert_eq!(changed, vec![moved, both, from_file]);
        assert!(connections_changed(&[], &[]).is_empty());
    }

    #[test]
    fn https_copy_names_the_certificates_the_app_accepts() {
        assert!(HTTPS_HINT.contains("SHA-256 certificate fingerprint"));
        assert!(!HTTPS_HINT.contains("this computer"));
        assert!(!HTTPS_HINT.ends_with('.'));
        assert!(!HTTPS_HINT.contains("  "));
    }

    #[test]
    fn rtsp_url_preserves_path_and_query_but_disallows_credentials() {
        assert_eq!(
            parse_rtsp_url("rtsp://[::1]:8554/live%20one?stream=2").unwrap(),
            ("::1".to_owned(), 8554, "/live%20one?stream=2".to_owned())
        );
        assert_eq!(
            parse_rtsp_url("rtsp://camera").unwrap(),
            ("camera".to_owned(), 554, "/".to_owned())
        );
        assert!(parse_rtsp_url("rtsp://user:password@camera/live").is_err());
        assert!(parse_rtsp_url("https://camera/live").is_err());
    }

    fn device(vendor: Vendor, host: &str) -> Device {
        Device::new(SiteId::new(), "Gudang", vendor, host)
    }

    #[test]
    fn address_drops_scheme_path_credentials_and_trailing_slash() {
        let plain = |host: &str| {
            Ok(Address {
                host: host.into(),
                port: None,
                video_port: false,
            })
        };
        assert_eq!(normalize_address(" 192.168.1.64 "), plain("192.168.1.64"));
        assert_eq!(
            normalize_address("http://192.168.1.64/"),
            plain("192.168.1.64")
        );
        assert_eq!(
            normalize_address("HTTPS://cam.local/doc/page/login.asp?_=1#x"),
            plain("cam.local")
        );
        assert_eq!(
            normalize_address("http://admin:secret@192.168.1.64/"),
            plain("192.168.1.64")
        );
        assert_eq!(normalize_address("192.168.1.64/"), plain("192.168.1.64"));
        assert_eq!(normalize_address("fe80::1"), plain("fe80::1"));
        assert_eq!(normalize_address("[fe80::1]"), plain("fe80::1"));
    }

    #[test]
    fn address_moves_the_port_out() {
        assert_eq!(
            normalize_address("http://192.168.1.64:8080/"),
            Ok(Address {
                host: "192.168.1.64".into(),
                port: Some(8080),
                video_port: false,
            })
        );
        assert_eq!(
            normalize_address("rtsp://admin:x@10.0.0.5:8554/Streaming/Channels/101"),
            Ok(Address {
                host: "10.0.0.5".into(),
                port: Some(8554),
                video_port: true,
            })
        );
        assert_eq!(
            normalize_address("[fe80::1]:81"),
            Ok(Address {
                host: "fe80::1".into(),
                port: Some(81),
                video_port: false,
            })
        );
        // A colon with nothing after it is just a typo.
        assert_eq!(
            normalize_address("192.168.1.64:"),
            Ok(Address {
                host: "192.168.1.64".into(),
                port: None,
                video_port: false,
            })
        );
    }

    #[test]
    fn address_errors() {
        assert_eq!(normalize_address(""), Err(AddressError::Empty));
        assert_eq!(normalize_address("  http:// "), Err(AddressError::Empty));
        assert_eq!(normalize_address("user@"), Err(AddressError::Empty));
        assert_eq!(normalize_address(":80"), Err(AddressError::Empty));
        assert_eq!(
            normalize_address("192.168.1.64:99999"),
            Err(AddressError::BadPort)
        );
        assert_eq!(
            normalize_address("192.168.1.64:web"),
            Err(AddressError::BadPort)
        );
    }

    #[test]
    fn ports_are_numbers_from_1_to_65535() {
        assert_eq!(parse_port("80"), Some(80));
        assert_eq!(parse_port(" 554 "), Some(554));
        assert_eq!(parse_port("65535"), Some(65535));
        assert_eq!(parse_port("0"), None);
        assert_eq!(parse_port("65536"), None);
        assert_eq!(parse_port("-1"), None);
        assert_eq!(parse_port("+80"), None);
        assert_eq!(parse_port("8 0"), None);
        assert_eq!(parse_port(""), None);
    }

    #[test]
    fn sdk_ports_warn_for_hikvision_and_dahua_only() {
        let warning = Some("That's the device's SDK port. The web port is usually 80");
        assert_eq!(sdk_port_warning(Vendor::Hikvision, "8000"), warning);
        assert_eq!(sdk_port_warning(Vendor::Dahua, "37777"), warning);
        assert_eq!(sdk_port_warning(Vendor::Dahua, " 37778"), warning);
        assert_eq!(sdk_port_warning(Vendor::Hikvision, "80"), None);
        assert_eq!(sdk_port_warning(Vendor::Ezviz, "8000"), None);
        assert_eq!(sdk_port_warning(Vendor::Hikvision, "8000x"), None);
    }

    #[test]
    fn https_swaps_only_the_default_ports() {
        assert_eq!(https_port_swap("80", true), Some(443));
        assert_eq!(https_port_swap("443", false), Some(80));
        assert_eq!(https_port_swap("80", false), None);
        assert_eq!(https_port_swap("443", true), None);
        assert_eq!(https_port_swap("8080", true), None);
        assert_eq!(https_port_swap("", true), None);
    }

    #[test]
    fn connection_compares_brand_host_ports_and_https() {
        let saved = device(Vendor::Hikvision, "192.168.1.64");
        let mut other = saved.clone();
        other.name = "Renamed".into();
        other.host = " 192.168.1.64 ".into();
        assert!(same_connection(&saved, &other));
        other.host = "CAM.local".into();
        let mut lower = saved.clone();
        lower.host = "cam.local".into();
        assert!(same_connection(&lower, &other));
        for change in [
            |d: &mut Device| d.host = "192.168.1.65".into(),
            |d: &mut Device| d.http_port = 8080,
            |d: &mut Device| d.rtsp_port = 8554,
            |d: &mut Device| d.https = true,
            |d: &mut Device| d.vendor = Vendor::Dahua,
        ] {
            let mut changed = saved.clone();
            change(&mut changed);
            assert!(!same_connection(&saved, &changed));
        }
        // EZVIZ cameras are found by their video port; the web port doesn't count.
        let ezviz = device(Vendor::Ezviz, "192.168.1.20");
        let mut moved = ezviz.clone();
        moved.http_port = 554;
        assert!(same_connection(&ezviz, &moved));
    }

    #[test]
    fn duplicates_are_found_by_host_and_web_port() {
        let saved = vec![device(Vendor::Hikvision, "192.168.1.64")];
        let draft = device(Vendor::Dahua, "192.168.1.64");
        assert_eq!(already_added(&saved, &draft, None), Some("Gudang"));
        assert_eq!(already_added(&saved, &draft, Some(&saved[0].id)), None);
        let mut other_port = draft.clone();
        other_port.http_port = 8080;
        assert_eq!(already_added(&saved, &other_port, None), None);
        let other_host = device(Vendor::Hikvision, "192.168.1.65");
        assert_eq!(already_added(&saved, &other_host, None), None);
        assert_eq!(
            already_added_text("Gudang"),
            "This device is already added as “Gudang”"
        );
    }

    #[test]
    fn edit_keeps_the_saved_password_only_for_the_same_connection() {
        let stored = device(Vendor::Hikvision, "192.168.1.64");
        let mut renamed = stored.clone();
        renamed.name = "Kasir".into();
        assert_eq!(
            edit_save(&stored, &renamed, "admin", false, ""),
            Ok(EditSave::WithoutTest)
        );
        let mut moved = stored.clone();
        moved.host = "192.168.1.65".into();
        assert_eq!(
            edit_save(&stored, &moved, "admin", false, ""),
            Err(EditError::NewAddressNeedsPassword)
        );
        let mut https = stored.clone();
        https.https = true;
        assert_eq!(
            edit_save(&stored, &https, "admin", false, ""),
            Err(EditError::NewAddressNeedsPassword)
        );
        assert_eq!(
            edit_save(&stored, &renamed, "operator", true, ""),
            Err(EditError::NewUserNeedsPassword)
        );
        assert_eq!(
            edit_save(&stored, &moved, " admin ", false, "Passw0rd!"),
            Ok(EditSave::TestFirst(DeviceCredential::new(
                "admin",
                "Passw0rd!"
            )))
        );
        // A typed password is always tested, even at the same address.
        assert_eq!(
            edit_save(&stored, &renamed, "admin", false, " pass "),
            Ok(EditSave::TestFirst(DeviceCredential::new(
                "admin", " pass "
            )))
        );
        assert_eq!(
            edit_save(&stored, &renamed, " ", true, "Passw0rd!"),
            Err(EditError::UsernameRequired)
        );
        assert_eq!(
            edit_error_text(EditError::NewAddressNeedsPassword, Vendor::Ezviz),
            "Enter the verification code to connect to the new address"
        );
        assert_eq!(
            edit_error_text(EditError::NewAddressNeedsPassword, Vendor::Dahua),
            "Enter the password to connect to the new address"
        );
    }

    #[test]
    fn snapshots_match_only_identical_values() {
        let draft = device(Vendor::Hikvision, "192.168.1.64");
        let tested = Snapshot {
            draft: draft.clone(),
            credential: Some(DeviceCredential::new("admin", "a")),
            rtsp_path: None,
        };
        assert_eq!(tested.clone(), tested);
        let mut other = tested.clone();
        other.credential = Some(DeviceCredential::new("admin", "b"));
        assert_ne!(tested, other);
        let mut moved = tested.clone();
        moved.draft.http_port = 8080;
        assert_ne!(tested, moved);
        let probe = ProbeResult::new(DeviceKind::Nvr, Utc::now());
        let passed = Tested::new(tested.clone(), probe);
        assert_eq!(passed.draft, draft);
        assert_eq!(passed.credential, tested.credential);
    }

    #[test]
    fn default_names_skip_factory_names_and_serials() {
        let name = |reported, serial, model, vendor| {
            default_device_name(reported, serial, model, vendor, "192.168.1.64")
        };
        assert_eq!(
            name(Some(" Gudang NVR "), None, None, Vendor::Hikvision),
            ("Gudang NVR".into(), true)
        );
        for factory in [
            "IP CAMERA",
            "ip camera",
            "IP  Dome",
            "IPCAMERA",
            "Network Video Recorder",
            "Embedded Net DVR",
            "NVR",
            "dvr",
        ] {
            assert_eq!(
                name(Some(factory), None, Some("DS-7608NI-K2"), Vendor::Hikvision),
                ("DS-7608NI-K2 (192.168.1.64)".into(), false),
                "{factory}"
            );
        }
        assert_eq!(
            name(Some("DS-1234"), Some("ds-1234"), None, Vendor::Dahua),
            ("Dahua (192.168.1.64)".into(), false)
        );
        assert_eq!(
            name(None, None, Some(" "), Vendor::Ezviz),
            ("EZVIZ (192.168.1.64)".into(), false)
        );
        let long = "x".repeat(300);
        let (capped, _) = name(Some(&long), None, None, Vendor::Hikvision);
        assert_eq!(capped.chars().count(), 120);
    }

    #[test]
    fn rejections_count_per_host_and_username() {
        assert_eq!(
            rejection_key(" CAM.Local ", " admin "),
            ("cam.local".to_string(), "admin".to_string())
        );
        assert_ne!(
            rejection_key("cam.local", "admin"),
            rejection_key("cam.local", "Admin")
        );
        assert_eq!(
            wrong_password_line(Vendor::Hikvision, 1),
            "1 wrong password from this computer"
        );
        assert_eq!(
            wrong_password_line(Vendor::Dahua, 3),
            "3 wrong passwords from this computer"
        );
        assert_eq!(
            wrong_password_line(Vendor::Ezviz, 2),
            "2 wrong codes from this computer"
        );
        assert!(lockout_line(Vendor::Dahua).contains("the account may be locked"));
        assert!(lockout_line(Vendor::Hikvision).contains("this computer may be locked out"));
        assert_eq!(
            change_password_hint(Vendor::Hikvision),
            "Change the password to try again"
        );
        assert!(refused_sign_in(&DeviceProblem::CredentialsRejected {
            tries_left: None
        }));
        assert!(refused_sign_in(&DeviceProblem::Locked {
            unlock_in_s: None
        }));
        assert!(!refused_sign_in(&DeviceProblem::Unreachable));
        assert!(needs_new_password(&DeviceProblem::CredentialsRejected {
            tries_left: Some(2)
        }));
        assert!(!needs_new_password(&DeviceProblem::Locked {
            unlock_in_s: Some(600)
        }));
        assert!(!needs_new_password(&DeviceProblem::Unreachable));
    }

    #[test]
    fn ezviz_codes_lose_spaces_only() {
        assert_eq!(ezviz_code(" ABC DEF "), "ABCDEF");
        assert_eq!(ezviz_code("abcdef"), "abcdef");
        assert_eq!(
            lowercase_code_hint(Vendor::Ezviz, "abcdef"),
            Some("Codes on the label are capital letters")
        );
        assert_eq!(lowercase_code_hint(Vendor::Ezviz, "ABCDEF"), None);
        assert_eq!(lowercase_code_hint(Vendor::Ezviz, "abcdefg"), None);
        assert_eq!(lowercase_code_hint(Vendor::Ezviz, "abc1ef"), None);
        assert_eq!(lowercase_code_hint(Vendor::Hikvision, "abcdef"), None);
    }

    #[test]
    fn placement_fills_free_tiles_or_replaces_the_view() {
        let ids: Vec<ChannelId> = (0..12).map(|_| ChannelId::new()).collect();
        let old = ChannelId::new();
        // Free tiles hold the new cameras.
        let current = vec![Some(old.clone()), None, None, None];
        let placed = placement(&current, &ids[..2]).unwrap();
        assert_eq!(
            placed,
            Placement::Fill(vec![(1, ids[0].clone()), (2, ids[1].clone())])
        );
        assert_eq!(placed.first_tile(), Some(1));
        assert!(!replaces_view(&current, 2));
        // Not enough free tiles: the device's cameras replace the view.
        assert!(replaces_view(&current, 4));
        assert_eq!(
            placement(&current, &ids[..4]),
            Some(Placement::Replace {
                grid: GridSize::Four,
                slots: ids[..4].iter().cloned().map(Some).collect(),
            })
        );
        // An empty view starts from the smallest grid, capped at 9 cameras.
        let empty = vec![None; 4];
        assert!(!replaces_view(&empty, 12));
        assert_eq!(
            placement(&empty, &ids[..1]),
            Some(Placement::Replace {
                grid: GridSize::One,
                slots: vec![Some(ids[0].clone())],
            })
        );
        let nine = placement(&empty, &ids).unwrap();
        assert_eq!(nine.first_tile(), Some(0));
        match nine {
            Placement::Replace { grid, slots } => {
                assert_eq!(grid, GridSize::Nine);
                assert_eq!(slots.len(), 9);
            }
            Placement::Fill(_) => panic!("expected the view to be replaced"),
        }
        assert_eq!(placement(&current, &[]), None);
        assert!(!replaces_view(&current, 0));
    }

    #[test]
    fn camera_list_shows_eight_names() {
        let names: Vec<String> = (1..=11).map(|i| format!("Camera {i}")).collect();
        let (shown, more) = camera_list(&names);
        assert_eq!(shown.len(), 8);
        assert_eq!(more.as_deref(), Some("and 3 more"));
        let (shown, more) = camera_list(&names[..8]);
        assert_eq!(shown.len(), 8);
        assert_eq!(more, None);
        assert_eq!(camera_list(&[]).0.len(), 0);
    }

    #[test]
    fn failed_live_checks_keep_cameras_off_screen() {
        assert!(live_check_failed(RtspStatus::CredentialsRejected));
        assert!(live_check_failed(RtspStatus::UnsupportedAuth));
        assert!(live_check_failed(RtspStatus::Unreachable));
        assert!(!live_check_failed(RtspStatus::Verified));
        assert!(!live_check_failed(RtspStatus::NotChecked));
    }

    #[test]
    fn an_edit_whose_check_found_the_camera_barred_reopens_the_tiles_that_played() {
        // The live video check passed: every tile opens again.
        for rtsp in [RtspStatus::Verified, RtspStatus::NotChecked] {
            assert!(reopens_after_edit(rtsp, false), "{rtsp:?}");
            assert!(reopens_after_edit(rtsp, true), "{rtsp:?}");
        }
        // The device's sign-in accepted the password, but the account may not watch the
        // camera the check opened: the cameras that showed video for the account open again,
        // the others stay stopped.
        assert!(reopens_after_edit(RtspStatus::CredentialsRejected, true));
        assert!(!reopens_after_edit(RtspStatus::CredentialsRejected, false));
        // Basic or out of reach: every tile stops.
        for rtsp in [RtspStatus::UnsupportedAuth, RtspStatus::Unreachable] {
            assert!(!reopens_after_edit(rtsp, true), "{rtsp:?}");
            assert!(!reopens_after_edit(rtsp, false), "{rtsp:?}");
        }
    }

    #[test]
    fn save_anyway_only_when_the_device_was_out_of_reach() {
        assert!(can_save_anyway(&DeviceProblem::Unreachable));
        assert!(can_save_anyway(&DeviceProblem::NameNotFound));
        assert!(can_save_anyway(&DeviceProblem::RtspTimeout));
        assert!(!can_save_anyway(&DeviceProblem::CredentialsRejected {
            tries_left: None
        }));
        assert!(!can_save_anyway(&DeviceProblem::Refused));
        assert!(!can_save_anyway(&DeviceProblem::Other));
    }

    #[test]
    fn advanced_focus_follows_the_help() {
        let refused = "The web port may be different. Check it in the device's network \
                       settings and under Advanced.";
        assert_eq!(
            advanced_focus(&DeviceProblem::Refused, Vendor::Hikvision, refused),
            Some(AdvancedFocus::WebPort)
        );
        assert_eq!(
            advanced_focus(&DeviceProblem::Refused, Vendor::Ezviz, refused),
            Some(AdvancedFocus::VideoPort)
        );
        assert_eq!(
            advanced_focus(
                &DeviceProblem::RtspTimeout,
                Vendor::Dahua,
                "Check the RTSP port under Advanced."
            ),
            Some(AdvancedFocus::VideoPort)
        );
        assert_eq!(
            advanced_focus(
                &DeviceProblem::Tls,
                Vendor::Dahua,
                "Turn off HTTPS under Advanced."
            ),
            Some(AdvancedFocus::Https)
        );
        assert_eq!(
            advanced_focus(
                &DeviceProblem::RtspUnavailable,
                Vendor::Ezviz,
                "In the EZVIZ app, go to Profile › Settings."
            ),
            None
        );
    }

    #[test]
    fn connect_copy_per_brand() {
        let hik = connect_copy(Vendor::Hikvision);
        assert_eq!(hik.title, "Connect to a Hikvision device");
        assert_eq!(hik.placeholder, "192.168.1.64");
        assert!(hik.footnote.is_some_and(|f| f.contains("5 on many models")));
        let dahua = connect_copy(Vendor::Dahua);
        assert_eq!(dahua.placeholder, "192.168.1.108");
        assert_eq!(
            dahua.password_hint,
            "The password set when the device was initialized"
        );
        let ezviz = connect_copy(Vendor::Ezviz);
        assert_eq!(ezviz.title, "Connect to an EZVIZ camera");
        assert_eq!(ezviz.password_label, "Verification code");
        assert_eq!(ezviz.placeholder, "192.168.1.20");
        assert!(ezviz.password_hint.ends_with("use the recorder's password"));
        assert!(ezviz.help.is_none() && ezviz.footnote.is_none());
        let imou = connect_copy(Vendor::Imou);
        assert_eq!(imou.password_label, "Safety code");
        assert!(imou.help.is_some_and(|h| h.contains("no username")));
        assert_eq!(
            connect_copy(Vendor::DahuaEasy4ip).password_label,
            "Password"
        );
    }

    #[test]
    fn found_card_text() {
        assert_eq!(
            found_title(Some("DS-7608NI-K2"), Vendor::Hikvision),
            "DS-7608NI-K2"
        );
        assert_eq!(found_title(None, Vendor::Ezviz), "EZVIZ camera");
        assert_eq!(found_summary(DeviceKind::Nvr, 6), "NVR · 6 cameras");
        assert_eq!(
            found_summary(DeviceKind::IpCamera, 1),
            "IP camera · 1 camera"
        );
        assert_eq!(found_summary(DeviceKind::Unknown, 0), "0 cameras");
        assert_eq!(
            found_meta(Some("DS123"), Some("V4.1")),
            Some("Serial DS123 · Firmware V4.1".into())
        );
        assert_eq!(
            found_meta(None, Some(" V4.1 ")),
            Some("Firmware V4.1".into())
        );
        assert_eq!(found_meta(Some(" "), None), None);
    }

    #[test]
    fn remove_body_counts_cameras() {
        assert_eq!(
            remove_body(1, true),
            "Its camera is removed from this computer, including groups and layouts. The \
             saved password is deleted. Recordings stay on the device."
        );
        assert_eq!(
            remove_body(4, true),
            "Its 4 cameras are removed from this computer, including groups and layouts. The \
             saved password is deleted. Recordings stay on the device."
        );
        assert_eq!(
            remove_body(0, true),
            "The saved password is deleted. Recordings stay on the device."
        );
        assert_eq!(remove_body(0, false), "Recordings stay on the device.");
    }

    #[test]
    fn warnings_split_into_title_and_body() {
        assert_eq!(
            split_warning(
                "This account can't see everything on the device. Use an admin account for \
                 full access"
            ),
            (
                "This account can't see everything on the device",
                "Use an admin account for full access"
            )
        );
        assert_eq!(
            split_warning("Set RTSP authentication to digest on the device"),
            ("Set RTSP authentication to digest on the device", "")
        );
    }

    #[test]
    fn site_preselection() {
        let (a, b) = (SiteId::new(), SiteId::new());
        assert_eq!(preselect_site(&[], None), Some(SiteChoice::New));
        assert_eq!(
            preselect_site(std::slice::from_ref(&a), None),
            Some(SiteChoice::Existing(a.clone()))
        );
        assert_eq!(preselect_site(&[a.clone(), b.clone()], None), None);
        assert_eq!(
            preselect_site(&[a.clone(), b.clone()], Some(&b)),
            Some(SiteChoice::Existing(b.clone()))
        );
        // A last site that is gone doesn't count.
        assert_eq!(
            preselect_site(std::slice::from_ref(&a), Some(&b)),
            Some(SiteChoice::Existing(a))
        );
        assert!(site_name_taken(["Gudang", "Toko"].into_iter(), " gudang "));
        assert!(!site_name_taken(["Gudang"].into_iter(), "Kantor"));
    }
}
