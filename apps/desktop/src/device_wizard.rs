//! Adding, editing, checking and removing devices (spec §6.2).
//!
//! The wizard is a [`Dialog`]. Add starts with how to connect (the guided flow in
//! [`guided`]: an account, a search, a label or an address), then Connect → Review; Advanced
//! setup, or the classic wizard chosen in Settings, goes Brand → Connect → Review as before.
//! Edit is one form. Calls that talk to a device or the password store run on the background
//! executor. Each task carries a number from [`Root::next_gen`]; its result counts only while
//! the dialog still waits for that number and, for a connection test, while the form still
//! holds exactly the values that were tested. The rules themselves live in
//! [`crate::device_rules`] and [`crate::connect_rules`].
mod guided;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_application::{CredentialChange, ProbeResult, RtspStatus, normalize_timezone};
use vms_domain::{
    Action, Channel, ChannelId, Device, DeviceId, DeviceKind, DeviceProblem, Site, SiteId, Vendor,
    VmsError, VmsResult, validate_host, validate_name,
};

use crate::connect_rules::{
    CLASSIC_FILE, Method, first_channel, label_brand, may_save, parse_classic, preview_allowed,
};
use crate::device_rules::*;
use crate::dialog::{Dialog, DialogFrame};
use crate::problem_text::{edit_problem_text, error_text, message, sentence};
use crate::root::{DeviceHealth, RecState, Root, SidebarRow, input};
use crate::text_input::{Edited, TextInput};
use crate::theme::*;
use crate::tile::{LIVE_CHECK_FAILED, Tile, Want};
#[cfg(test)]
pub(crate) use guided::PictureState;
use guided::{GUIDED_STEPS, Guided};

/// Step labels of Add.
const STEPS: [&str; 3] = ["Brand", "Connect", "Review"];

thread_local! {
    /// The choice of [`classic_wizard`], once read from its file.
    static CLASSIC: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether Add device opens the classic wizard (brand first) instead of the guided one.
/// Settings switches it; saved devices are the same either way.
pub fn classic_wizard() -> bool {
    CLASSIC.get().unwrap_or_else(|| {
        let classic = std::fs::read_to_string(crate::data_dir().join(CLASSIC_FILE))
            .is_ok_and(|text| parse_classic(&text));
        CLASSIC.set(Some(classic));
        classic
    })
}

/// Saves the choice of [`classic_wizard`]. It holds for this run even when the file can't be
/// written.
pub fn set_classic_wizard(classic: bool) -> std::io::Result<()> {
    CLASSIC.set(Some(classic));
    crate::setup_transfer::write_atomically(
        &crate::data_dir().join(CLASSIC_FILE),
        if classic { "classic" } else { "guided" }.as_bytes(),
    )
}

const PORT_RANGE: &str = "Use a port from 1 to 65535";
/// Site names longer than this (in characters) may not fit a chip and get a tooltip.
const LONG_CHIP: usize = 32;

/// Add a new device, or edit a saved one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WizardMode {
    Add,
    Edit,
}

/// Where Add is. Edit is a single form and stays on `Connect`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Guided: how to connect.
    Method,
    /// Guided: what each brand's account offers, with a route that works.
    Account,
    /// Guided: create a site before linking an account.
    AccountSite,
    /// Guided: the devices a search of the network found, to tick.
    Find,
    /// Guided: the serial number from a label photo or typed, and where it leads.
    Label,
    /// Guided: the addresses the password goes to, confirmed before it's asked.
    Destinations,
    /// Guided: one username and password for several confirmed devices.
    Bulk,
    Brand,
    Connect,
    Review,
}

/// The dialog owns the stop signal while a worker is testing a device.
#[derive(Default)]
pub struct RunningProbe {
    stop: Arc<AtomicBool>,
    remote: Option<(Arc<crate::gateway::Gateway>, DeviceId)>,
}

impl Drop for RunningProbe {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some((gateway, draft)) = &self.remote {
            gateway.discard_test(draft);
        }
    }
}

/// The connection test of the form.
pub enum TestState {
    Idle,
    /// A test runs with the values in `tried`.
    Running {
        generation: u64,
        tried: Box<Snapshot>,
        guard: RunningProbe,
    },
    Failed(Box<Failure>),
    Passed(Box<Tested>),
}

impl TestState {
    fn clear_before(&mut self, test_generation: u64, pin_generation: u64) {
        if test_generation < pin_generation {
            *self = Self::Idle;
        }
    }
}

/// Why the last test or check failed.
pub struct Failure {
    pub problem: DeviceProblem,
    pub title: String,
    pub help: String,
    /// The error's redacted detail, for the details line.
    pub detail: Option<String>,
    /// The values that failed; `None` for the last check of the device row.
    pub tried: Option<Box<Snapshot>>,
}

impl Failure {
    /// The failure of a device row's last check, as Edit shows it.
    fn from_check(problem: &DeviceProblem, detail: &str, device: &Device) -> Self {
        let detail = detail.trim();
        let (title, help) = if *problem == DeviceProblem::Tls
            && detail.starts_with("HTTPS certificate changed. Pinned SHA-256:")
        {
            crate::problem_text::certificate_changed()
        } else {
            edit_problem_text(
                problem,
                device.vendor,
                &device.host,
                device.http_port,
                device.rtsp_port,
            )
        };
        let (help, detail) = match problem {
            DeviceProblem::Other => (sentence(detail), None),
            _ => (help, (!detail.is_empty()).then(|| detail.to_string())),
        };
        Self {
            problem: problem.clone(),
            title,
            help,
            detail,
            tried: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Device, DeviceKind, DeviceProblem, Failure, ProbeResult, SiteId, Snapshot, TestState,
        Tested, Vendor, VmsError,
    };

    #[test]
    fn pin_completion_preserves_a_newer_connection_test() {
        let device = Device::new(SiteId::new(), "Camera", Vendor::Onvif, "camera.example");
        let tried = Snapshot {
            draft: device.clone(),
            credential: None,
            rtsp_path: None,
        };
        let mut running = TestState::Running {
            generation: 3,
            tried: Box::new(tried.clone()),
            guard: super::RunningProbe::default(),
        };
        running.clear_before(3, 2);
        assert!(matches!(running, TestState::Running { generation: 3, .. }));

        let probe = ProbeResult::new(DeviceKind::IpCamera, chrono::Utc::now());
        let mut passed = TestState::Passed(Box::new(Tested::new(tried, probe)));
        passed.clear_before(3, 2);
        assert!(matches!(passed, TestState::Passed(_)));

        let mut failed = TestState::Failed(Box::new(Failure::from_check(
            &DeviceProblem::Tls,
            "TLS handshake failed",
            &device,
        )));
        failed.clear_before(1, 2);
        assert!(matches!(failed, TestState::Idle));
    }

    #[test]
    fn edit_reports_a_changed_certificate_from_the_last_check() {
        let device = Device::new(SiteId::new(), "Camera", Vendor::Onvif, "camera.example");
        let mismatch = VmsError::CertificateMismatch {
            expected: "0".repeat(64),
            presented: "1".repeat(64),
        };
        let detail = mismatch.to_string();
        let failure = Failure::from_check(&mismatch.device_problem(), &detail, &device);
        assert_eq!(failure.title, "The device's HTTPS certificate changed");
        assert_eq!(failure.detail.as_deref(), Some(detail.as_str()));
        let generic = Failure::from_check(&DeviceProblem::Tls, "TLS handshake failed", &device);
        assert_ne!(generic.title, failure.title);
    }
}

/// The fields of the form, for errors and edit events.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Field {
    Host,
    User,
    Pass,
    WebPort,
    VideoPort,
    Name,
    Site,
    SiteName,
    SiteTz,
    SiteLatitude,
    SiteLongitude,
    /// The typed serial number of the guided label step.
    Serial,
}

/// The device wizard (Add) and the Edit form.
pub struct DeviceWizard {
    pub mode: WizardMode,
    pub step: Step,
    /// Add: the device being added (its id and brand); Edit: the saved device as it was
    /// when the dialog opened.
    pub base: Device,
    pub host: Entity<TextInput>,
    pub http_port: Entity<TextInput>,
    pub rtsp_port: Entity<TextInput>,
    pub user: Entity<TextInput>,
    /// The password, or an EZVIZ camera's verification code. Cleared when the dialog closes.
    pub pass: Entity<TextInput>,
    pub name: Entity<TextInput>,
    pub site_name: Entity<TextInput>,
    pub site_tz: Entity<TextInput>,
    site_latitude: Entity<TextInput>,
    site_longitude: Entity<TextInput>,
    pub https: bool,
    pub advanced_open: bool,
    pub test: TestState,
    test_generation: u64,
    /// A save runs with this number; the dialog can't be dismissed meanwhile.
    pub saving: Option<u64>,
    pub photo_scan: Option<u64>,
    /// Add: this device comes from a SmartPSS file, with the ones still to add.
    import: Option<Import>,
    /// Edit: where "Restart device" stands.
    pub restart: crate::device_tools::Restart,
    /// Edit: where "Set clock" stands.
    pub clock: crate::device_tools::Restart,
    pub site_choice: Option<SiteChoice>,
    pub show_on_grid: bool,
    errors: HashMap<Field, SharedString>,
    /// A failed save: title and help.
    error: Option<(SharedString, SharedString)>,
    certificate: Option<Certificate>,
    certificate_check: Option<u64>,
    /// A result arrived for values that are no longer in the form.
    stale: bool,
    /// The device refused this username and password: Connect waits until one changes.
    blocked: bool,
    /// Warnings of the device row's last check (Edit opened from an amber dot).
    warnings: Vec<String>,
    /// Edit: the username the form started with (the saved one once it is read).
    saved_user: String,
    /// The person typed in the username field.
    user_edited: bool,
    /// Edit: the device has a saved password.
    has_password: bool,
    /// Edit: the number the dialog opened with, for reading the saved username.
    opened: u64,
    /// The time zone of a new site started with this computer's.
    tz_prefilled: bool,
    /// Add: the guided flow, `None` in the classic wizard.
    pub guided: Option<Box<Guided>>,
    _edits: Vec<Subscription>,
}

/// The form's values, read without changing anything.
struct FormValues {
    draft: Device,
    rtsp_path: Option<String>,
    /// The username as sent: trimmed, or "admin" for EZVIZ.
    user: String,
    /// The password as typed, or the verification code without spaces.
    pass: String,
}

impl FormValues {
    fn snapshot(self) -> Snapshot {
        let FormValues {
            draft,
            user,
            pass,
            rtsp_path,
        } = self;
        let credential =
            (!pass.is_empty()).then(|| vms_application::DeviceCredential::new(user, pass));
        Snapshot {
            draft,
            credential,
            rtsp_path,
        }
    }
}

enum Certificate {
    Offered(String),
    Pinned(String),
    SystemTrusted,
    Changed { pinned: String, presented: String },
}

/// "Remove {name}?".
pub struct RemoveDevice {
    pub id: DeviceId,
    pub name: String,
    pub cameras: usize,
    pub has_password: bool,
    /// The removal runs with this number; the dialog can't be dismissed meanwhile.
    pub removing: Option<u64>,
    pub error: Option<SharedString>,
}

/// What a saved edit does to the device's tiles.
#[derive(Clone, PartialEq, Eq)]
enum TileRestart {
    /// The connection didn't change: only the camera names are refreshed.
    Keep,
    /// Reopen every tile of the device with fresh stream details.
    Restart,
    /// The live video check failed with `rtsp`: stop the tiles instead of sending the
    /// password again, but for those [`reopens_after_edit`] opens again. `user` is the
    /// username tested; None when the saved one was.
    Stop {
        rtsp: RtspStatus,
        user: Option<String>,
    },
}

/// What follows a saved edit.
struct AfterSave {
    /// The device's new health; `None` keeps the last one.
    health: Option<DeviceHealth>,
    tiles: TileRestart,
    /// Check the device's connection afterwards, as Check connection does: its saved
    /// password was kept while held back for a lock.
    check: bool,
}

/// Where a failed save is shown.
enum SaveError {
    Field(Field, SharedString),
    Form(SharedString, SharedString),
}

/// A SmartPSS file being added one device at a time.
struct Import {
    /// The name SmartPSS has for the device in the wizard.
    name: String,
    /// Its place in the file's devices, from 1.
    index: usize,
    total: usize,
    /// The devices after it.
    rest: Vec<crate::smartpss::Entry>,
}

fn default_account(vendor: Vendor) -> &'static str {
    match vendor {
        Vendor::GenericRtsp => "",
        Vendor::HikConnect => "isgp-team.hikcentralconnect.com",
        Vendor::DahuaEasy4ip | Vendor::Imou => "admin",
        Vendor::EzvizCloud => "isgpopen.ezvizlife.com",
        _ => EZVIZ_USER,
    }
}

fn keep_placeholder(vendor: Vendor) -> &'static str {
    if vendor.uses_access_token() {
        "Leave empty to keep the saved token"
    } else if asks_code(vendor) || vendor == Vendor::Imou {
        "Leave empty to keep the saved code"
    } else {
        "Leave empty to keep the saved password"
    }
}

fn watch(cx: &mut Context<Root>, input: &Entity<TextInput>, field: Field) -> Subscription {
    cx.subscribe(input, move |root, _, _: &Edited, cx| {
        root.wizard_edited(field, cx)
    })
}

impl DeviceWizard {
    fn clear_typed_secret(&mut self, cx: &mut Context<Root>) {
        self.pass.update(cx, |input, cx| input.set_text("", cx));
        self.errors.remove(&Field::Pass);
    }

    fn new(
        mode: WizardMode,
        base: Device,
        step: Step,
        local_tz: Option<&str>,
        cx: &mut Context<Root>,
    ) -> Self {
        let edit = mode == WizardMode::Edit;
        let vendor = base.vendor;
        let has_password = edit && base.credential_ref.is_some();
        // A saved username is read in the background; until then the field is empty.
        let user_text = if has_password && !asks_code(vendor) {
            ""
        } else {
            default_account(vendor)
        };
        let host = input(cx, connect_copy(vendor).placeholder, false, &base.host);
        let http_port = input(cx, "80", false, &base.http_port.to_string());
        let rtsp_port = input(cx, "554", false, &base.rtsp_port.to_string());
        let user = input(cx, default_account(vendor), false, user_text);
        let pass = input(
            cx,
            if has_password {
                keep_placeholder(vendor)
            } else {
                ""
            },
            true,
            "",
        );
        let name = input(cx, "e.g. Kasir", false, if edit { &base.name } else { "" });
        let site_name = input(cx, "e.g. Jakarta office", false, "");
        let site_tz = input(cx, "Asia/Jakarta", false, local_tz.unwrap_or(""));
        let site_latitude = input(cx, "e.g. -6.2088", false, "");
        let site_longitude = input(cx, "e.g. 106.8456", false, "");
        let edits = [
            (&host, Field::Host),
            (&http_port, Field::WebPort),
            (&rtsp_port, Field::VideoPort),
            (&user, Field::User),
            (&pass, Field::Pass),
            (&name, Field::Name),
            (&site_name, Field::SiteName),
            (&site_tz, Field::SiteTz),
            (&site_latitude, Field::SiteLatitude),
            (&site_longitude, Field::SiteLongitude),
        ]
        .into_iter()
        .map(|(input, field)| watch(cx, input, field))
        .collect();
        Self {
            mode,
            step,
            site_choice: edit.then(|| SiteChoice::Existing(base.site_id.clone())),
            https: base.https,
            advanced_open: vendor == Vendor::Onvif || base.https,
            base,
            host,
            http_port,
            rtsp_port,
            user,
            pass,
            name,
            site_name,
            site_tz,
            site_latitude,
            site_longitude,
            test: TestState::Idle,
            test_generation: 0,
            saving: None,
            photo_scan: None,
            import: None,
            restart: crate::device_tools::Restart::Idle,
            clock: crate::device_tools::Restart::Idle,
            show_on_grid: true,
            errors: HashMap::new(),
            error: None,
            certificate: None,
            certificate_check: None,
            stale: false,
            blocked: false,
            warnings: Vec::new(),
            saved_user: user_text.to_string(),
            user_edited: false,
            has_password,
            opened: 0,
            tz_prefilled: local_tz.is_some(),
            guided: None,
            _edits: edits,
        }
    }

    fn running(&self) -> bool {
        matches!(self.test, TestState::Running { .. })
    }

    fn invalidate_running_test(&mut self) {
        self.stale = self.running();
        if self.stale {
            self.test = TestState::Idle;
        }
    }

    /// Whether the wizard waits for a task it can't be dismissed during: a save, a label
    /// photo being read or an import of several devices.
    pub fn busy(&self) -> bool {
        self.saving.is_some()
            || self.photo_scan.is_some()
            || self
                .guided
                .as_ref()
                .and_then(|g| g.accounts.as_ref())
                .is_some_and(|f| f.busy())
            || self.guided.as_ref().is_some_and(|g| g.importing())
    }

    /// Connect and Review show the guided parts: the adapter choice and the picture.
    fn guides(&self) -> bool {
        self.mode == WizardMode::Add && self.guided.as_ref().is_some_and(|g| g.guides())
    }

    /// The step labels of the progress line and the index of `step` in them.
    fn marks(&self, step: Step) -> (&'static [&'static str], usize) {
        if self.guides() {
            let at = match step {
                Step::Method => 0,
                Step::Connect | Step::Bulk => 2,
                Step::Review => 3,
                _ => 1,
            };
            (&GUIDED_STEPS, at)
        } else {
            let at = match step {
                Step::Connect => 1,
                Step::Review => 2,
                _ => 0,
            };
            (&STEPS, at)
        }
    }

    fn ezviz(&self) -> bool {
        self.base.vendor == Vendor::Ezviz
    }

    /// Whether the form asks for a username. EZVIZ cameras have one fixed account, cameras of
    /// a linked account have none, and Imou cameras have "admin": theirs shows only when
    /// another one was saved.
    fn asks_username(&self, cx: &App) -> bool {
        match self.base.vendor {
            vendor if asks_code(vendor) => false,
            Vendor::Imou => {
                let user = self.user.read(cx).text();
                !matches!(user.trim(), "" | "admin")
            }
            _ => true,
        }
    }

    /// The fields of the current step in Tab order.
    pub fn focus_order(&self, cx: &App) -> Vec<FocusHandle> {
        let mut order = Vec::new();
        let connection = |order: &mut Vec<FocusHandle>| {
            if !self.base.vendor.uses_account() {
                order.push(self.host.focus_handle(cx));
            }
            if self.asks_username(cx) {
                order.push(self.user.focus_handle(cx));
            }
            order.push(self.pass.focus_handle(cx));
            if self.advanced_open
                && !self.base.vendor.uses_serial()
                && self.base.vendor != Vendor::GenericRtsp
            {
                if !self.ezviz() {
                    order.push(self.http_port.focus_handle(cx));
                }
                order.push(self.rtsp_port.focus_handle(cx));
            }
        };
        match (self.mode, self.step) {
            (WizardMode::Add, Step::Brand | Step::Method | Step::Find | Step::Destinations) => {}
            (WizardMode::Add, Step::Account) => {
                if let Some(flow) = self.guided.as_ref().and_then(|g| g.accounts.as_ref()) {
                    order.extend(flow.focus_order(cx));
                }
            }
            (WizardMode::Add, Step::AccountSite) => {
                order.push(self.site_name.focus_handle(cx));
                order.push(self.site_tz.focus_handle(cx));
            }
            (WizardMode::Add, Step::Label) => {
                if let Some(g) = self
                    .guided
                    .as_ref()
                    .filter(|g| g.brand.is_some() && g.serial.is_none())
                {
                    order.push(g.serial_input.focus_handle(cx));
                }
            }
            (WizardMode::Add, Step::Bulk) => {
                // As the import step shows them: the account and site before it starts, then
                // only the password, to change after a failure.
                use crate::connect_rules::ItemOutcome;
                let bulk = self.guided.as_ref().and_then(|g| g.bulk.as_ref());
                let items = bulk.map_or(&[][..], |b| b.items.as_slice());
                let started = items.iter().any(|i| i.outcome != ItemOutcome::Waiting);
                let running = bulk.is_some_and(|b| b.running.is_some());
                let failed = items
                    .iter()
                    .any(|i| matches!(i.outcome, ItemOutcome::Failed { .. }));
                if !started {
                    order.push(self.user.focus_handle(cx));
                    order.push(self.pass.focus_handle(cx));
                    if self.site_choice == Some(SiteChoice::New) {
                        order.push(self.site_name.focus_handle(cx));
                        order.push(self.site_tz.focus_handle(cx));
                    }
                } else if failed && !running {
                    order.push(self.pass.focus_handle(cx));
                }
            }
            (WizardMode::Add, Step::Connect) => connection(&mut order),
            (WizardMode::Add, Step::Review) => {
                order.push(self.name.focus_handle(cx));
                if self.site_choice == Some(SiteChoice::New) {
                    order.push(self.site_name.focus_handle(cx));
                    order.push(self.site_tz.focus_handle(cx));
                    order.push(self.site_latitude.focus_handle(cx));
                    order.push(self.site_longitude.focus_handle(cx));
                }
            }
            (WizardMode::Edit, _) => {
                connection(&mut order);
                order.push(self.name.focus_handle(cx));
            }
        }
        order
    }

    fn input(&self, field: Field) -> &Entity<TextInput> {
        match field {
            Field::Host => &self.host,
            Field::User => &self.user,
            Field::Pass => &self.pass,
            Field::WebPort => &self.http_port,
            Field::VideoPort => &self.rtsp_port,
            Field::Name | Field::Site => &self.name,
            Field::SiteName => &self.site_name,
            Field::SiteTz => &self.site_tz,
            Field::SiteLatitude => &self.site_latitude,
            Field::SiteLongitude => &self.site_longitude,
            Field::Serial => self.guided.as_ref().map_or(&self.host, |g| &g.serial_input),
        }
    }

    /// Cleans the address field as typed (scheme, credentials, path) and moves a port typed
    /// with it into its port field, opening Advanced to show it.
    fn normalize(&mut self, cx: &mut Context<Root>) {
        if self.base.vendor.uses_serial() || self.base.vendor == Vendor::GenericRtsp {
            return;
        }
        let typed = self.host.read(cx).text();
        let Ok(address) = normalize_address(&typed) else {
            return;
        };
        if address.host != typed {
            self.host
                .update(cx, |t, cx| t.set_text(address.host.clone(), cx));
        }
        if let Some(port) = address.port {
            let field = if address.video_port || self.ezviz() {
                &self.rtsp_port
            } else {
                &self.http_port
            };
            field.update(cx, |t, cx| t.set_text(port.to_string(), cx));
            self.advanced_open = true;
        }
    }

    /// The form's connection values (and in Edit its name and site), or what is wrong with
    /// them.
    fn values(&self, cx: &App) -> Result<FormValues, Vec<(Field, SharedString)>> {
        if self.base.vendor == Vendor::GenericRtsp {
            let (host, port, path) = parse_rtsp_url(&self.host.read(cx).text())
                .map_err(|e| vec![(Field::Host, message(&e).into())])?;
            let mut draft = self.base.clone();
            draft.host = host;
            draft.http_port = port;
            draft.rtsp_port = port;
            draft.https = false;
            let user = self.user.read(cx).text().trim().to_owned();
            let pass = self.pass.read(cx).text();
            return Ok(FormValues {
                draft,
                user,
                pass,
                rtsp_path: Some(path),
            });
        }
        let ezviz = self.ezviz();
        let mut errors: Vec<(Field, SharedString)> = Vec::new();
        let host = if self.base.vendor.uses_serial() {
            let serial = self.host.read(cx).text().trim().to_string();
            match vms_domain::validate_device_serial(&serial) {
                Ok(()) => Some(serial),
                Err(e) => {
                    errors.push((Field::Host, message(&e).into()));
                    None
                }
            }
        } else {
            match normalize_address(&self.host.read(cx).text()) {
                Ok(address) if address.port.is_none() => match validate_host(&address.host) {
                    Ok(()) => Some(address.host),
                    Err(e) => {
                        errors.push((Field::Host, message(&e).into()));
                        None
                    }
                },
                Ok(_) | Err(AddressError::BadPort) => {
                    errors.push((Field::Host, PORT_RANGE.into()));
                    None
                }
                Err(AddressError::Empty) => {
                    errors.push((Field::Host, "Enter the IP address".into()));
                    None
                }
            }
        };
        let mut port = |input: &Entity<TextInput>, field: Field| {
            let port = parse_port(&input.read(cx).text());
            if port.is_none() {
                errors.push((field, PORT_RANGE.into()));
            }
            port
        };
        let web = if ezviz {
            None
        } else {
            port(&self.http_port, Field::WebPort)
        };
        let video = port(&self.rtsp_port, Field::VideoPort);
        let (Some(host), Some(video), true) = (host, video, errors.is_empty()) else {
            return Err(errors);
        };
        let user = if asks_code(self.base.vendor) {
            EZVIZ_USER.to_string()
        } else {
            self.user.read(cx).text().trim().to_string()
        };
        let typed = self.pass.read(cx).text();
        let pass = if asks_code(self.base.vendor) {
            ezviz_code(&typed)
        } else {
            typed
        };
        let mut draft = self.base.clone();
        draft.host = host;
        draft.rtsp_port = video;
        // EZVIZ cameras are found by their video port, as the catalog stores them.
        draft.http_port = web.unwrap_or(video);
        draft.https = !ezviz && self.https;
        if self.mode == WizardMode::Edit {
            draft.name = self.name.read(cx).text().trim().to_string();
            if let Some(SiteChoice::Existing(site)) = &self.site_choice {
                draft.site_id = site.clone();
            }
        }
        Ok(FormValues {
            draft,
            user,
            pass,
            rtsp_path: None,
        })
    }

    /// The form's values as a test snapshot, `None` when they don't parse.
    fn current(&self, cx: &App) -> Option<Snapshot> {
        self.values(cx).ok().map(FormValues::snapshot)
    }

    /// Checks the Connect fields (Add) or the Edit form, shows what is wrong under each
    /// field and returns the field to focus when anything is.
    fn check(&mut self, devices: &[Device], cx: &App) -> Result<FormValues, FocusHandle> {
        let ezviz = self.ezviz();
        self.errors.clear();
        self.error = None;
        self.stale = false;
        let mut errors: Vec<(Field, SharedString)> = Vec::new();
        match self.mode {
            WizardMode::Add => {
                let user = self.user.read(cx).text();
                let typed = self.pass.read(cx).text();
                let optional = self.base.vendor == Vendor::GenericRtsp
                    && user.trim().is_empty()
                    && typed.is_empty();
                if !optional && !ezviz && user.trim().is_empty() {
                    errors.push((
                        Field::User,
                        if self.base.vendor.uses_access_token() {
                            "Enter the regional API domain"
                        } else {
                            "Enter the username"
                        }
                        .into(),
                    ));
                }
                if !optional && (if ezviz { ezviz_code(&typed) } else { typed }).is_empty() {
                    let text = if self.base.vendor.uses_access_token() {
                        "Enter the cloud access token"
                    } else if ezviz {
                        "Enter the verification code"
                    } else if self.base.vendor == Vendor::Imou {
                        "Enter the safety code on the camera's label"
                    } else {
                        "Enter the password"
                    };
                    errors.push((Field::Pass, text.into()));
                }
            }
            WizardMode::Edit => {
                if let Some(e) = name_error(self.name.read(cx).text().trim()) {
                    errors.push((Field::Name, e));
                }
            }
        }
        let values = match self.values(cx) {
            Ok(values) => Some(values),
            Err(e) => {
                errors.extend(e);
                None
            }
        };
        if let Some(values) = &values {
            let except = (self.mode == WizardMode::Edit).then_some(&self.base.id);
            if let Some(name) = already_added(devices, &values.draft, except) {
                errors.push((Field::Host, already_added_text(name).into()));
            }
        }
        match (values, errors.is_empty()) {
            (Some(values), true) => Ok(values),
            _ => Err(self.show_errors(errors, cx)),
        }
    }

    /// Puts `errors` under their fields (the first one per field) and returns the input of
    /// the first field to focus.
    fn show_errors(&mut self, mut errors: Vec<(Field, SharedString)>, cx: &App) -> FocusHandle {
        errors.sort_by_key(|(field, _)| *field);
        if errors
            .iter()
            .any(|(f, _)| matches!(f, Field::WebPort | Field::VideoPort))
        {
            self.advanced_open = true;
        }
        let first = errors.first().map_or(Field::Host, |(field, _)| *field);
        for (field, text) in errors.into_iter().rev() {
            self.errors.insert(field, text);
        }
        self.input(first).focus_handle(cx)
    }
}

/// The site Add saves to: an existing one, or a new one with its fields checked (`Some`
/// site to create). What is wrong goes to `errors`.
fn site_for_add(
    sites: &[Site],
    w: &DeviceWizard,
    errors: &mut Vec<(Field, SharedString)>,
    cx: &App,
) -> Option<(SiteId, Option<Site>)> {
    match &w.site_choice {
        Some(SiteChoice::Existing(id)) => Some((id.clone(), None)),
        Some(SiteChoice::New) => {
            let name = w.site_name.read(cx).text().trim().to_string();
            let typed = w.site_tz.read(cx).text();
            let zone = normalize_timezone(&typed);
            if name.is_empty() {
                errors.push((Field::SiteName, "Enter the site name".into()));
            } else if site_name_taken(sites.iter().map(|s| s.name.as_str()), &name) {
                errors.push((
                    Field::SiteName,
                    "A site with this name already exists".into(),
                ));
            }
            if zone.is_none() {
                let text = if typed.trim().is_empty() {
                    "Enter the time zone"
                } else {
                    "Unknown time zone"
                };
                errors.push((Field::SiteTz, text.into()));
            }
            let zone = zone.filter(|_| !name.is_empty())?;
            match Site::new(name, zone) {
                Ok(mut site) => {
                    if let Err(e) = crate::dialog::set_site_coordinates(
                        &mut site,
                        &w.site_latitude.read(cx).text(),
                        &w.site_longitude.read(cx).text(),
                    ) {
                        let field = match &e {
                            VmsError::Validation(message) if message.starts_with("longitude") => {
                                Field::SiteLongitude
                            }
                            _ => Field::SiteLatitude,
                        };
                        errors.push((field, message(&e).into()));
                    }
                    Some((site.id.clone(), Some(site)))
                }
                Err(e) => {
                    errors.push((Field::SiteName, message(&e).into()));
                    None
                }
            }
        }
        None => {
            errors.push((Field::Site, "Choose a site".into()));
            None
        }
    }
}

/// The error for a device name, `None` when it is fine.
fn name_error(name: &str) -> Option<SharedString> {
    if name.is_empty() {
        return Some("Enter the device name".into());
    }
    validate_name(name).err().map(|e| message(&e).into())
}

/// A failed add (or, with `edit`, a failed edit), mapped to the field it is about or to the
/// form.
fn save_error(
    e: &VmsError,
    new_site: bool,
    edit: bool,
    what: &'static str,
    device: &Device,
) -> SaveError {
    if let VmsError::Validation(m) = e {
        let text: SharedString = sentence(m).into();
        return if m.starts_with("this device is already added")
            || m.starts_with("a device with this host")
        {
            SaveError::Form(text, SharedString::default())
        } else if new_site && m.contains("site") {
            SaveError::Field(Field::SiteName, text)
        } else if m.starts_with("name") || m.starts_with("device name") {
            SaveError::Field(Field::Name, text)
        } else if m.contains("password") {
            SaveError::Field(Field::Pass, text)
        } else {
            SaveError::Form(what.into(), text)
        };
    }
    let problem = e.device_problem();
    let (title, help) = error_text(
        e,
        device.vendor,
        &device.host,
        device.http_port,
        device.rtsp_port,
        edit,
    );
    match problem {
        DeviceProblem::SecretStoreUnavailable => SaveError::Form(
            "Couldn't save the password on this computer".into(),
            help.into(),
        ),
        DeviceProblem::Other => SaveError::Form(what.into(), help.into()),
        _ => SaveError::Form(title.into(), help.into()),
    }
}

/// A labelled input with its error.
fn form_field(
    label_text: impl Into<SharedString>,
    input: &Entity<TextInput>,
    error: Option<&SharedString>,
) -> Div {
    field(label_text, input.clone()).when_some(error.cloned(), |d, e| d.child(field_error(e)))
}

/// The EZVIZ "Before you connect" box.
fn ezviz_steps() -> Div {
    let mut lines: Vec<AnyElement> = EZVIZ_STEPS
        .iter()
        .enumerate()
        .map(|(i, step)| {
            div()
                .flex()
                .gap(px(6.))
                .child(notice_text(format!("{}.", i + 1)).flex_none())
                .child(notice_text(*step).flex_1().min_w_0())
                .into_any_element()
        })
        .collect();
    lines.push(notice_text(EZVIZ_BATTERY).into_any_element());
    notice_lines(NoticeKind::Info, "Before you connect", lines)
}

/// The brand's lockout note under the form, with a WARN dot.
fn footnote(vendor: Vendor) -> Option<Div> {
    connect_copy(vendor).footnote.map(|text| {
        div()
            .flex()
            .gap(px(8.))
            .child(dot(colors().warn).mt(px(4.)))
            .child(hint(text).flex_1().min_w_0())
    })
}

/// A single camera carries its device's name (as adding it does): when the device is
/// renamed and its camera still has the old name, the camera follows. Runs with the save,
/// off the UI thread.
fn rename_single_camera(
    app: &crate::backend::Backend,
    stored: &Device,
    saved: &Device,
    channels: &[Channel],
) {
    let [camera] = channels else {
        return;
    };
    if stored.kind != DeviceKind::IpCamera
        || saved.name.trim() == stored.name
        || camera.name != stored.name
    {
        return;
    }
    let mut camera = camera.clone();
    camera.name = saved.name.trim().to_string();
    if let Err(e) = app.save_channel(&camera) {
        tracing::warn!(
            problem = e.device_problem().code(),
            "couldn't rename the camera of a renamed device"
        );
    }
}

/// "Cancel" in a dialog footer; it does nothing (and looks it) while a save runs.
fn cancel_button(busy: bool, cx: &mut Context<Root>) -> Stateful<Div> {
    button("wizard-cancel", "Cancel")
        .when(busy, |b| b.opacity(0.5).cursor_default())
        .on_click(cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)))
}

fn vendor_identity_bar(vendor: Vendor, tag_text: impl Into<SharedString>) -> Div {
    let mark = match brand_logo(vendor, BrandLogoSize::Inline) {
        Some(logo) => logo.into_any_element(),
        None => heading(vendor.label()).into_any_element(),
    };
    div()
        .w_full()
        .pb(px(10.))
        .border_b_1()
        .border_color(hairline())
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .child(mark)
        .child(meta(tag_text))
}

impl Root {
    /// Opens Add device: the guided wizard at how to connect or, with a brand, at the way that
    /// brand is added (the label for Imou, the address for the others). With the classic
    /// wizard chosen in Settings, the Brand step or, with a brand, Connect. A serial
    /// connection whose P2P isn't offered opens the label step instead.
    pub fn open_add_device(
        &mut self,
        vendor: Option<Vendor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.app.can_connect_devices() {
            return;
        }
        let unsupported_p2p = vendor.filter(|v| v.uses_p2p() && !self.offers_p2p(*v));
        if let Some(adapter) = unsupported_p2p {
            return self.open_guided(Step::Label, label_brand(adapter), window, cx);
        }
        if !classic_wizard() {
            match vendor {
                None => return self.open_guided(Step::Method, None, window, cx),
                Some(Vendor::Imou) => {
                    return self.open_guided(Step::Label, Some(Vendor::Imou), window, cx);
                }
                Some(v @ (Vendor::Hikvision | Vendor::Dahua | Vendor::Ezviz)) => {
                    return self.open_guided(Step::Connect, Some(v), window, cx);
                }
                Some(_) => {}
            }
        }
        let brand = vendor.unwrap_or(Vendor::Hikvision);
        // The site and name are placeholders until Review: the test doesn't use them.
        let base = Device::new(SiteId::new(), brand.label(), brand, "");
        let step = if vendor.is_some() {
            Step::Connect
        } else {
            Step::Brand
        };
        let wizard = DeviceWizard::new(WizardMode::Add, base, step, self.local_tz.as_deref(), cx);
        self.open_dialog(Dialog::Device(Box::new(wizard)), window, cx);
    }

    /// "Import from SmartPSS": asks for the exported XML file and opens the wizard for its
    /// first device that isn't saved yet.
    fn choose_smartpss_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker_open || !self.app.can_connect_devices() {
            return;
        }
        self.picker_open = true;
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose SmartPSS file".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = picker.await;
            let result = match answer {
                Ok(Ok(Some(paths))) if !paths.is_empty() => {
                    cx.background_executor()
                        .spawn(async move { crate::smartpss::read(&paths[0]).map(Some) })
                        .await
                }
                Ok(Err(_)) => Err("Couldn't open the file picker. Try again."),
                _ => Ok(None),
            };
            let _ = this.update_in(cx, |root, window, cx| {
                root.picker_open = false;
                match result {
                    Ok(Some(entries)) => {
                        let total = entries.len();
                        let fresh: Vec<_> = entries
                            .into_iter()
                            .filter(|e| {
                                !root
                                    .devices
                                    .iter()
                                    .any(|d| d.host.eq_ignore_ascii_case(&e.host))
                            })
                            .collect();
                        if fresh.is_empty() {
                            root.set_status(
                                format!(
                                    "All {total} devices of that SmartPSS file are already added"
                                ),
                                false,
                            );
                        } else {
                            root.open_smartpss_device(0, fresh.len(), fresh, window, cx);
                        }
                    }
                    Err(why) => root.set_status(why, true),
                    Ok(None) => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Opens the wizard at Connect for the first of `entries`, the `done + 1`th of `total`.
    fn open_smartpss_device(
        &mut self,
        done: usize,
        total: usize,
        mut entries: Vec<crate::smartpss::Entry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if entries.is_empty() {
            return self.close_dialog(window, cx);
        }
        let entry = entries.remove(0);
        let import = Import {
            name: entry.name,
            index: done + 1,
            total,
            rest: entries,
        };
        // A device SmartPSS reaches by serial number, while P2P isn't offered: look for that
        // serial number on the network.
        if entry.vendor.uses_p2p() && !self.offers_p2p(entry.vendor) {
            let brand = label_brand(entry.vendor);
            self.open_guided(Step::Method, brand, window, cx);
            if let Some(Dialog::Device(w)) = &mut self.dialog {
                w.import = Some(import);
                w.user.update(cx, |t, cx| t.set_text(entry.username, cx));
                if let Some(g) = w.guided.as_deref_mut() {
                    g.serial = Some(entry.host.to_ascii_uppercase());
                    g.connect_from = Step::Label;
                }
            }
            return self.choose_method(Method::Label, window, cx);
        }
        let base = Device::new(SiteId::new(), entry.vendor.label(), entry.vendor, "");
        let mut wizard = DeviceWizard::new(
            WizardMode::Add,
            base,
            Step::Connect,
            self.local_tz.as_deref(),
            cx,
        );
        wizard.host.update(cx, |t, cx| t.set_text(entry.host, cx));
        wizard
            .user
            .update(cx, |t, cx| t.set_text(entry.username, cx));
        wizard.import = Some(import);
        let pass = wizard.pass.focus_handle(cx);
        self.open_dialog(Dialog::Device(Box::new(wizard)), window, cx);
        // The password is the one thing SmartPSS doesn't hand over.
        window.focus(&pass);
    }

    /// "Skip": leaves the SmartPSS device in the wizard out and goes to the next one.
    fn skip_smartpss_device(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        if w.running() || w.saving.is_some() {
            return;
        }
        let Some(import) = w.import.take() else {
            return;
        };
        if import.rest.is_empty() {
            self.set_status("No more devices in the SmartPSS file", false);
        }
        self.open_smartpss_device(import.index, import.total, import.rest, window, cx);
    }

    /// Opens "Edit {name}" for a saved device with the failure or warnings of its last
    /// check, reading its saved username in the background. `focus_password` puts the cursor
    /// in the password field (for "Enter password" and refused passwords).
    pub fn open_edit_device(
        &mut self,
        id: &DeviceId,
        focus_password: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.app.can(Action::ManageDevice) {
            return;
        }
        let Some(device) = self.devices.iter().find(|d| &d.id == id).cloned() else {
            return;
        };
        // Generic RTSP devices have no connection form (spec §0 follow-ups).
        if device.vendor == Vendor::GenericRtsp {
            return;
        }
        let generation = self.next_gen();
        let session = self.session_gen;
        let mut wizard =
            DeviceWizard::new(WizardMode::Edit, device.clone(), Step::Connect, None, cx);
        wizard.opened = generation;
        match self.device_health.get(id) {
            Some(DeviceHealth::Failed { problem, detail }) => {
                wizard.test =
                    TestState::Failed(Box::new(Failure::from_check(problem, detail, &device)));
            }
            Some(DeviceHealth::Warn(warnings)) => wizard.warnings = warnings.clone(),
            Some(DeviceHealth::Ok | DeviceHealth::Checking) | None => {}
        }
        let read_user = wizard.has_password && !asks_code(wizard.base.vendor);
        let pass = wizard.pass.focus_handle(cx);
        self.open_dialog(Dialog::Device(Box::new(wizard)), window, cx);
        if focus_password {
            window.focus(&pass);
        }
        if read_user {
            let app = self.app.clone();
            let id = device.id.clone();
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { app.device_username(&id) })
                    .await;
                let _ = this.update(cx, |root, cx| {
                    root.finish_username(session, generation, result, cx)
                });
            })
            .detach();
        }
    }

    fn finish_username(
        &mut self,
        session: u64,
        generation: u64,
        result: VmsResult<Option<String>>,
        cx: &mut Context<Self>,
    ) {
        if session != self.session_gen {
            return;
        }
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        if w.mode != WizardMode::Edit || w.opened != generation {
            return;
        }
        let user = match result {
            Ok(Some(user)) => user,
            Ok(None) => {
                // No usable saved password after all.
                w.has_password = false;
                w.pass.update(cx, |t, cx| t.set_placeholder("", cx));
                EZVIZ_USER.to_string()
            }
            Err(e) => {
                // The field stays empty: better than guessing the username.
                tracing::warn!(
                    problem = e.device_problem().code(),
                    "couldn't read a device's saved username"
                );
                return;
            }
        };
        if !w.user_edited {
            w.user.update(cx, |t, cx| t.set_text(user.clone(), cx));
        }
        w.saved_user = user;
        cx.notify();
    }

    /// "Check connection": checks the device again, or opens Edit with the password field
    /// when it has no saved password or the device refused it (so the same password isn't
    /// sent again). A lock is checked again (see [`check_action`]).
    pub fn check_connection(&mut self, id: &DeviceId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(device) = self.devices.iter().find(|d| &d.id == id) else {
            return;
        };
        let missing = device.credential_ref.is_none();
        match check_action(missing, self.device_health.get(id), self.refusals.held(id)) {
            CheckAction::Check => self.probe(id.clone(), window, cx),
            CheckAction::Edit => self.open_edit_device(id, true, window, cx),
            CheckAction::ShowAndEdit(problem, detail) => {
                self.device_health
                    .insert(id.clone(), DeviceHealth::Failed { problem, detail });
                self.open_edit_device(id, true, window, cx);
            }
        }
    }

    pub fn open_remove_device(
        &mut self,
        id: &DeviceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.app.can(Action::ManageDevice) {
            return;
        }
        let Some(device) = self.devices.iter().find(|d| &d.id == id) else {
            return;
        };
        let dialog = RemoveDevice {
            id: device.id.clone(),
            name: device.name.clone(),
            cameras: self.channels.get(id).map_or(0, Vec::len),
            has_password: device.credential_ref.is_some(),
            removing: None,
            error: None,
        };
        self.open_dialog(Dialog::RemoveDevice(dialog), window, cx);
    }

    /// Enter in the wizard: Connect runs the test, Review adds the device, Edit saves.
    pub fn confirm_device_wizard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Device(w)) = &self.dialog else {
            return;
        };
        match (w.mode, w.step) {
            (WizardMode::Edit, _) => self.save_edit(window, cx),
            (WizardMode::Add, Step::Connect) => self.connect(window, cx),
            (WizardMode::Add, Step::Review) => self.save_add(window, cx),
            (WizardMode::Add, Step::Label | Step::Find | Step::Destinations | Step::Bulk) => {
                self.confirm_guided(window, cx)
            }
            (WizardMode::Add, Step::Account) => self.confirm_accounts(window, cx),
            (WizardMode::Add, Step::AccountSite) => self.save_account_site(window, cx),
            (WizardMode::Add, Step::Brand | Step::Method) => {}
        }
    }

    /// A field of the wizard was edited: its error goes, and a changed username or
    /// password lets Connect run again.
    fn wizard_edited(&mut self, field: Field, cx: &mut Context<Self>) {
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        w.errors.remove(&field);
        w.error = None;
        w.invalidate_running_test();
        if matches!(field, Field::Host | Field::WebPort) {
            w.certificate = None;
            w.certificate_check = None;
        }
        if matches!(field, Field::Host | Field::WebPort | Field::VideoPort)
            || (field == Field::User && w.base.vendor.uses_access_token())
        {
            w.clear_typed_secret(cx);
        }
        match field {
            Field::Host => w.photo_scan = None,
            Field::User => {
                w.user_edited = true;
                w.blocked = false;
            }
            Field::Pass => w.blocked = false,
            Field::Serial => {
                if let Some(g) = w.guided.as_deref_mut() {
                    g.serial_error = None;
                }
            }
            _ => {}
        }
        // A changed account may go to the devices of an import that refused the last one.
        if matches!(field, Field::User | Field::Pass)
            && let Some(bulk) = w.guided.as_deref_mut().and_then(|g| g.bulk.as_mut())
        {
            for item in &mut bulk.items {
                if item.outcome == (crate::connect_rules::ItemOutcome::Failed { blocked: true }) {
                    item.outcome = crate::connect_rules::ItemOutcome::Failed { blocked: false };
                }
            }
        }
        cx.notify();
    }

    fn choose_label_photo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker_open {
            return;
        }
        let generation = self.next_gen();
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let vendor = w.base.vendor;
        if !vendor.uses_serial()
            || w.step != Step::Connect
            || w.running()
            || w.saving.is_some()
            || w.photo_scan.is_some()
        {
            return;
        }
        w.photo_scan = Some(generation);
        self.picker_open = true;
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose label photo".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = picker.await;
            let current = this.update(cx, |root, cx| {
                root.picker_open = false;
                cx.notify();
                matches!(&root.dialog, Some(Dialog::Device(w)) if w.photo_scan == Some(generation))
            });
            if !matches!(current, Ok(true)) {
                return;
            }
            let result = match answer {
                Ok(Ok(Some(paths))) if !paths.is_empty() => {
                    cx.background_executor()
                        .spawn(async move { crate::label_qr::scan(&paths[0], vendor).map(Some) })
                        .await
                }
                Ok(Err(_)) => Err("Couldn't open the photo picker. Try again."),
                _ => Ok(None),
            };
            let _ = this.update_in(cx, |root, _, cx| {
                let Some(Dialog::Device(w)) = &mut root.dialog else {
                    return;
                };
                if w.photo_scan != Some(generation) {
                    return;
                }
                w.photo_scan = None;
                if w.step == Step::Connect
                    && w.base.vendor == vendor
                    && !w.running()
                    && w.saving.is_none()
                {
                    match result {
                        Ok(Some(label)) => {
                            w.clear_typed_secret(cx);
                            w.host
                                .update(cx, |field, cx| field.set_text(label.serial, cx));
                            // An Imou label's QR holds the safety code too.
                            if let Some(code) = label.code {
                                w.pass.update(cx, |field, cx| field.set_text(code, cx));
                                w.errors.remove(&Field::Pass);
                                w.blocked = false;
                            }
                            w.errors.remove(&Field::Host);
                            w.error = None;
                            w.test = TestState::Idle;
                            w.stale = false;
                        }
                        Err(msg) => {
                            w.errors.insert(Field::Host, msg.into());
                        }
                        Ok(None) => {}
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn choose_brand(
        &mut self,
        vendor: Vendor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let offered = self.offers_p2p(vendor);
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        w.photo_scan = None;
        if w.base.vendor != vendor {
            w.clear_typed_secret(cx);
        }
        // P2P by serial number isn't offered for this brand: its label leads to a search of
        // the network instead.
        if vendor.uses_p2p() && !offered {
            if w.guided.is_none() {
                let mut guided = Guided::new(cx);
                guided.advanced = true;
                w.guided = Some(Box::new(guided));
            }
            if let Some(g) = w.guided.as_deref_mut() {
                g.brand = label_brand(vendor);
                g.serial = None;
                g.code = None;
                g.label_from = if w.step == Step::Brand {
                    Step::Brand
                } else {
                    Step::Method
                };
            }
            w.step = Step::Label;
            w.errors.clear();
            w.test = TestState::Idle;
            self.refocus_dialog(window, cx);
            cx.notify();
            return;
        }
        if w.base.vendor != vendor {
            if vendor.uses_serial()
                || w.base.vendor.uses_serial()
                || vendor == Vendor::GenericRtsp
                || w.base.vendor == Vendor::GenericRtsp
            {
                w.advanced_open = false;
                w.host.update(cx, |t, cx| t.set_text(String::new(), cx));
                let account = default_account(vendor);
                w.user
                    .update(cx, |t, cx| t.set_text(account.to_owned(), cx));
            }
            w.base.vendor = vendor;
            w.advanced_open = vendor == Vendor::Onvif;
            w.base.name = vendor.label().to_string();
            w.host.update(cx, |t, cx| {
                t.set_placeholder(connect_copy(vendor).placeholder, cx)
            });
            w.http_port
                .update(cx, |t, cx| t.set_text(WEB_PORT.to_string(), cx));
            w.rtsp_port
                .update(cx, |t, cx| t.set_text(VIDEO_PORT.to_string(), cx));
            w.https = false;
            w.certificate = None;
            w.certificate_check = None;
            w.errors.clear();
            w.test = TestState::Idle;
            w.blocked = false;
            w.stale = false;
        }
        w.step = Step::Connect;
        self.refocus_dialog(window, cx);
        cx.notify();
    }

    /// "Back": Review → Connect (the passed test no longer counts, and the gateway's copy of
    /// it is discarded), Connect → where it was reached from (Brand in the classic wizard),
    /// a guided step → the one before it.
    pub(crate) fn wizard_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(&self.dialog, Some(Dialog::Device(w)) if w.step == Step::AccountSite && !w.busy())
        {
            self.close_account_sign_in(window, cx);
        }
        if matches!(&self.dialog, Some(Dialog::Device(w)) if w.step == Step::Account && !w.busy()) {
            self.release_accounts(cx);
            if let Some(Dialog::Device(w)) = &mut self.dialog
                && let Some(flow) = w.guided.as_mut().and_then(|g| g.accounts.take())
            {
                flow.forget_secrets(cx);
            }
        }
        if matches!(&self.dialog, Some(Dialog::Device(w)) if w.step == Step::Review && w.saving.is_none())
        {
            self.release_review();
        }
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        if w.mode != WizardMode::Add || w.busy() {
            return;
        }
        if matches!(w.step, Step::Connect | Step::Bulk) {
            w.clear_typed_secret(cx);
            if let Some(g) = &mut w.guided {
                g.account_channel = None;
            }
        }
        w.photo_scan = None;
        if let Some(g) = &mut w.guided {
            g.camera = None;
        }
        let guided = w.guided.as_deref();
        let advanced = guided.is_none_or(|g| g.advanced);
        let from_serial = guided.is_some_and(|g| g.by_serial);
        w.step = match w.step {
            Step::Review => Step::Connect,
            Step::Connect if !advanced => guided.map_or(Step::Method, |g| g.connect_from),
            Step::Connect => Step::Brand,
            Step::Brand if guided.is_some() => Step::Method,
            Step::Brand => Step::Brand,
            Step::Find if from_serial => Step::Label,
            Step::Label => guided.map_or(Step::Method, |g| g.label_from),
            Step::Destinations => Step::Find,
            Step::Bulk => Step::Destinations,
            Step::AccountSite => Step::Account,
            Step::Method | Step::Account | Step::Find => Step::Method,
        };
        if w.step == Step::Method
            && let Some(g) = w.guided.as_deref_mut()
        {
            g.advanced = false;
        }
        w.test = TestState::Idle;
        w.errors.clear();
        w.error = None;
        w.stale = false;
        self.refocus_dialog(window, cx);
        cx.notify();
    }

    fn toggle_advanced(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Dialog::Device(w)) = &mut self.dialog {
            w.advanced_open = !w.advanced_open;
            if !w.advanced_open
                && [&w.http_port, &w.rtsp_port]
                    .iter()
                    .any(|i| i.focus_handle(cx).is_focused(window))
            {
                // The port fields go away: keep Enter and Tab working.
                window.focus(&w.host.focus_handle(cx));
            }
            cx.notify();
        }
    }

    /// "Use HTTPS"; the web port follows when it holds the other default.
    fn toggle_https(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        w.https = !w.https;
        w.clear_typed_secret(cx);
        w.certificate = None;
        w.certificate_check = None;
        if let Some(port) = https_port_swap(&w.http_port.read(cx).text(), w.https) {
            w.http_port
                .update(cx, |t, cx| t.set_text(port.to_string(), cx));
        }
        w.invalidate_running_test();
        cx.notify();
    }

    fn choose_site(&mut self, choice: SiteChoice, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let new = choice == SiteChoice::New;
        w.site_choice = Some(choice);
        w.errors.remove(&Field::Site);
        if new {
            window.focus(&w.site_name.focus_handle(cx));
        } else if [
            &w.site_name,
            &w.site_tz,
            &w.site_latitude,
            &w.site_longitude,
        ]
        .iter()
        .any(|i| i.focus_handle(cx).is_focused(window))
        {
            // The new site's fields go away: keep Enter and Tab working.
            window.focus(&w.name.focus_handle(cx));
        }
        cx.notify();
    }

    fn toggle_show_on_grid(&mut self, cx: &mut Context<Self>) {
        if let Some(Dialog::Device(w)) = &mut self.dialog
            && w.saving.is_none()
        {
            w.show_on_grid = !w.show_on_grid;
            cx.notify();
        }
    }

    /// Connect (Add): checks the fields, then tests the connection in the background.
    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        if w.mode != WizardMode::Add
            || w.step != Step::Connect
            || w.blocked
            || w.running()
            || w.saving.is_some()
            || (!self.secrets_ok
                && (w.base.vendor != Vendor::GenericRtsp || !w.pass.read(cx).text().is_empty()))
        {
            return;
        }
        w.normalize(cx);
        match w.check(&self.devices, cx) {
            Ok(values) => self.start_test(values.snapshot(), window, cx),
            Err(focus) => {
                window.focus(&focus);
                cx.notify();
            }
        }
    }

    /// Tests `tried` in the background. A result counts only while the form still holds
    /// exactly these values; closing the dialog drops it.
    fn start_test(&mut self, mut tried: Snapshot, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let session = self.session_gen;
        let app = self.app.clone();
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        w.photo_scan = None;
        let existing = (w.mode == WizardMode::Edit).then(|| w.base.id.clone());
        if existing.is_none() {
            // A late result can only discard its own gateway ticket or P2P tunnel.
            w.base.id = DeviceId::new();
            tried.draft.id = w.base.id.clone();
        }
        let user = tried
            .credential
            .as_ref()
            .map_or_else(String::new, |c| c.username.clone());
        let (draft, credential) = (tried.draft.clone(), tried.credential.clone());
        let rtsp_path = tried.rtsp_path.clone();
        let at = (draft.host.clone(), draft.rtsp_port, user, draft.vendor);
        let sent = draft.clone();
        let guard = RunningProbe {
            remote: match &app {
                crate::backend::Backend::Remote(gateway) => {
                    Some((gateway.clone(), draft.id.clone()))
                }
                crate::backend::Backend::Local(_) | crate::backend::Backend::Fleet(_) => None,
            },
            stop: Arc::new(AtomicBool::new(false)),
        };
        let stop = guard.stop.clone();
        w.test_generation = generation;
        w.test = TestState::Running {
            generation,
            tried: Box::new(tried),
            guard,
        };
        w.error = None;
        w.stale = false;
        w.warnings.clear();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    app.test_device(
                        &draft,
                        credential.as_ref(),
                        existing.as_ref(),
                        rtsp_path.as_deref(),
                        stop,
                    )
                })
                .await;
            let _ = this.update_in(cx, |root, window, cx| {
                root.finish_test(session, generation, at, &sent, result, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    /// A test of the values at `at` (host, video port and username) ended. A passed test whose
    /// result is dropped is discarded, so a gateway doesn't keep it.
    #[allow(clippy::too_many_arguments)]
    fn finish_test(
        &mut self,
        session: u64,
        generation: u64,
        at: (String, u16, String, Vendor),
        sent: &Device,
        result: VmsResult<ProbeResult>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (host, rtsp_port, user, vendor) = at;
        // The device counted the attempt, whatever became of the dialog.
        match &result {
            Err(e)
                if matches!(
                    e.device_problem(),
                    DeviceProblem::CredentialsRejected { .. }
                ) =>
            {
                self.refusals.sent(&host, &user);
            }
            Ok(_) => self.refusals.passed(&host, &user),
            Err(_) => {}
        }
        // A test that passed lets saved passwords at this address sign in again.
        if !vendor.uses_serial() && check_outcome(&result) == CheckOutcome::Lifted {
            self.refusals.lift_address(&self.devices, &host, rtsp_port);
        }
        let app = self.app.clone();
        let passed = result.is_ok();
        let dropped = || {
            if passed {
                app.discard_test(sent);
            }
        };
        if session != self.session_gen {
            return dropped();
        }
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return dropped();
        };
        let w = w.as_mut();
        if !matches!(&w.test, TestState::Running { generation: running, .. } if *running == generation)
        {
            return dropped();
        }
        let TestState::Running {
            tried, mut guard, ..
        } = std::mem::replace(&mut w.test, TestState::Idle)
        else {
            return dropped();
        };
        guard.remote = None;
        if w.current(cx).as_ref() != Some(tried.as_ref()) {
            dropped();
            w.stale = true;
            cx.notify();
            return;
        }
        if let Some(channel) = w.guided.as_ref().and_then(|g| g.account_channel)
            && result
                .as_ref()
                .is_ok_and(|p| !p.channels.iter().any(|c| c.index == channel))
        {
            dropped();
            w.error = Some((
                format!("Channel {channel} was not found").into(),
                "Check the recorder address or select another camera from the account.".into(),
            ));
            cx.notify();
            return;
        }
        let mode = w.mode;
        match (result, mode) {
            (Ok(probe), WizardMode::Add) => self.show_review(*tried, probe, window, cx),
            (Ok(probe), WizardMode::Edit) => self.save_tested_edit(*tried, probe, window, cx),
            (Err(e), _) => self.show_failure(*tried, &e, window, cx),
        }
    }

    fn show_failure(
        &mut self,
        tried: Snapshot,
        e: &VmsError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        let d = &tried.draft;
        match e {
            VmsError::CertificateUntrusted { fingerprint } => {
                w.certificate = Some(Certificate::Offered(fingerprint.clone()))
            }
            VmsError::CertificateMismatch {
                expected,
                presented,
            } => {
                w.certificate = Some(Certificate::Changed {
                    pinned: expected.clone(),
                    presented: presented.clone(),
                });
            }
            _ => {}
        }
        let problem = e.device_problem();
        let edit = w.mode == WizardMode::Edit;
        let (title, help) = error_text(e, d.vendor, &d.host, d.http_port, d.rtsp_port, edit);
        let detail = (problem != DeviceProblem::Other)
            .then(|| e.to_string())
            .filter(|detail| !detail.trim().is_empty());
        let point = advanced_focus(&problem, d.vendor, &help);
        let refused = refused_sign_in(&problem);
        // A lock ends with time: Connect may run again with the same password.
        if needs_new_password(&problem) {
            w.blocked = true;
        }
        if point.is_some() {
            w.advanced_open = true;
        }
        let target = match point {
            Some(AdvancedFocus::WebPort) => Some(w.http_port.focus_handle(cx)),
            Some(AdvancedFocus::VideoPort) => Some(w.rtsp_port.focus_handle(cx)),
            Some(AdvancedFocus::Https) => None,
            None => refused.then(|| w.pass.focus_handle(cx)),
        };
        w.test = TestState::Failed(Box::new(Failure {
            problem,
            title,
            help,
            detail,
            tried: Some(Box::new(tried)),
        }));
        if let Some(target) = target {
            window.focus(&target);
        }
        cx.notify();
    }

    /// The test passed (Add): on to Review with a suggested name and site.
    fn show_review(
        &mut self,
        tried: Snapshot,
        probe: ProbeResult,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (name, real) = default_device_name(
            probe.name.as_deref(),
            probe.serial.as_deref(),
            probe.model.as_deref(),
            tried.draft.vendor,
            &tried.draft.host,
        );
        let sites: Vec<SiteId> = self.sites.iter().map(|s| s.id.clone()).collect();
        let choice = preselect_site(&sites, self.last_site.as_ref());
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        // The name the person gave the device in SmartPSS beats the device's own.
        let (name, real) = match w.import.as_ref().filter(|i| !i.name.is_empty()) {
            Some(import) => (import.name.clone(), true),
            None => (name, real),
        };
        w.name.update(cx, |t, cx| t.set_text(name, cx));
        w.site_choice = choice;
        w.show_on_grid = true;
        w.errors.clear();
        w.error = None;
        w.step = Step::Review;
        let picture = match w.guided.as_deref_mut().filter(|g| g.guides()) {
            Some(g) => {
                g.picture.reset(&mut self.rec.stale_thumbs);
                g.picture.channel = g
                    .account_channel
                    .or_else(|| first_channel(probe.channels.iter().map(|c| c.index)));
                g.inventory_only = false;
                g.picture
                    .channel
                    .filter(|_| !probe.management_refused && preview_allowed(probe.rtsp))
            }
            None => None,
        };
        w.test = TestState::Passed(Box::new(Tested::new(tried, probe)));
        let name_input = w.name.clone();
        self.refocus_dialog(window, cx);
        // No real name: select the suggestion so typing replaces it.
        if !real {
            name_input.update(cx, |t, cx| t.select_all_text(cx));
        }
        if let Some(channel) = picture {
            self.start_picture(channel, window, cx);
        }
        cx.notify();
    }

    /// "Add device" (Review): saves the tested values with the name and site in the
    /// background.
    fn save_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let session = self.session_gen;
        let app = self.app.clone();
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        if w.mode != WizardMode::Add || w.step != Step::Review || w.saving.is_some() {
            return;
        }
        let TestState::Passed(tested) = &w.test else {
            return;
        };
        if !self.secrets_ok && tested.credential.is_some() {
            return;
        }
        let guided = w.guided.as_ref().filter(|g| g.guides());
        let picture =
            guided.is_some_and(|g| matches!(g.picture.state, guided::PictureState::Shown(_)));
        let inventory_only = !picture && guided.is_none_or(|g| g.inventory_only);
        if !may_save(picture, inventory_only) {
            return;
        }
        w.errors.clear();
        w.error = None;
        let mut errors: Vec<(Field, SharedString)> = Vec::new();
        let mut device = tested.draft.clone();
        device.name = w.name.read(cx).text().trim().to_string();
        if let Some(e) = name_error(&device.name) {
            errors.push((Field::Name, e));
        }
        let new_site = match site_for_add(&self.sites, w, &mut errors, cx) {
            Some((id, site)) => {
                device.site_id = id;
                site
            }
            None => None,
        };
        if !errors.is_empty() {
            let focus = w.show_errors(errors, cx);
            window.focus(&focus);
            cx.notify();
            return;
        }
        let credential = tested.credential.clone();
        let probe = tested.probe.clone();
        w.saving = Some(generation);
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut device = device;
                    app.add_device(
                        new_site.as_ref(),
                        &mut device,
                        credential.as_ref(),
                        &probe,
                        inventory_only,
                    )
                    .map(|channels| (device, channels))
                })
                .await;
            let _ = this.update_in(cx, |root, window, cx| {
                root.finish_add(session, generation, result, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_add(
        &mut self,
        session: u64,
        generation: u64,
        result: VmsResult<(Device, Vec<Channel>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if session != self.session_gen {
            return;
        }
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        if w.saving != Some(generation) {
            return;
        }
        // Guided: only the channel whose picture showed opens.
        let opens: Option<Option<u32>> = w.guided.as_deref().filter(|g| g.guides()).map(|g| {
            matches!(g.picture.state, guided::PictureState::Shown(_))
                .then_some(g.picture.channel)
                .flatten()
        });
        // Without that picture, cameras whose live video check failed don't start on their own.
        let (place, warnings, tried) = match &w.test {
            TestState::Passed(tested) => (
                w.show_on_grid && (opens.is_some() || !live_check_failed(tested.probe.rtsp)),
                tested.probe.warnings.clone(),
                tested.draft.clone(),
            ),
            _ => (false, Vec::new(), w.base.clone()),
        };
        let import = result.as_ref().ok().and_then(|_| w.import.take());
        match result {
            Ok((device, channels)) => {
                // Saved: the test is the device's now, not one to discard on close.
                w.test = TestState::Idle;
                let channels_to_open: Vec<Channel> = match opens {
                    Some(index) => channels
                        .iter()
                        .filter(|c| Some(c.index) == index)
                        .cloned()
                        .collect(),
                    None => channels.clone(),
                };
                self.close_dialog(window, cx);
                self.reload();
                self.last_site = Some(device.site_id.clone());
                let health = if warnings.is_empty() {
                    DeviceHealth::Ok
                } else {
                    DeviceHealth::Warn(warnings)
                };
                self.device_health.insert(device.id.clone(), health);
                if place && !channels_to_open.is_empty() {
                    self.place_new_cameras(&channels_to_open, window, cx);
                }
                self.set_status(
                    format!("Added {}: {}", device.name, cameras_text(channels.len())),
                    false,
                );
                // The next device of the SmartPSS file.
                if let Some(import) = import.filter(|i| !i.rest.is_empty()) {
                    self.open_smartpss_device(import.index, import.total, import.rest, window, cx);
                }
            }
            Err(e) => {
                w.saving = None;
                let new_site = w.site_choice == Some(SiteChoice::New);
                let what = "Couldn't add the device";
                match save_error(&e, new_site, false, what, &tried) {
                    // Review has no password field: such an error goes under the form.
                    SaveError::Field(Field::Pass, text) => w.error = Some((what.into(), text)),
                    SaveError::Field(field, text) => {
                        let focus = w.show_errors(vec![(field, text)], cx);
                        window.focus(&focus);
                    }
                    SaveError::Form(title, help) => w.error = Some((title, help)),
                }
            }
        }
        cx.notify();
    }

    /// Puts a new device's cameras on screen: into the free tiles, or instead of the current
    /// view when they don't fit (its first 9). Selects the first one and saves the view.
    pub fn place_new_cameras(
        &mut self,
        channels: &[Channel],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids: Vec<ChannelId> = channels
            .iter()
            .filter(|c| c.enabled)
            .map(|c| c.id.clone())
            .collect();
        let Some(placed) = placement(&self.tile_slots(), &ids) else {
            return;
        };
        let first = placed.first_tile();
        match placed {
            Placement::Fill(tiles) => {
                let opens: Vec<(usize, Channel)> = tiles
                    .iter()
                    .filter_map(|(tile, id)| Some((*tile, self.find_channel(id)?)))
                    .collect();
                self.open_live_tiles(opens, window, cx);
                self.persist_view();
            }
            Placement::Replace { grid, slots } => self.apply_slots(grid, &slots, window, cx),
        }
        if let Some(first) = first {
            self.close_recordings(window, cx);
            self.selected = first;
            self.rec.clear_results();
        }
        cx.notify();
    }

    /// "Save changes" (Edit): an unchanged connection saves at once with the saved
    /// password, and a device whose saved password is held back for a lock is then checked
    /// again (see [`held_for_lock`]); changed values are tested first.
    fn save_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.secrets_ok {
            return;
        }
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        if w.mode != WizardMode::Edit || w.saving.is_some() || w.blocked || w.running() {
            return;
        }
        w.normalize(cx);
        let values = match w.check(&self.devices, cx) {
            Ok(values) => values,
            Err(focus) => {
                window.focus(&focus);
                cx.notify();
                return;
            }
        };
        let user_changed = values.user != w.saved_user.trim();
        match edit_save(
            &w.base,
            &values.draft,
            &values.user,
            user_changed,
            &values.pass,
        ) {
            Err(e) => {
                let field = if e == EditError::UsernameRequired {
                    Field::User
                } else {
                    Field::Pass
                };
                let text = edit_error_text(e, w.base.vendor);
                let focus = w.show_errors(vec![(field, text.into())], cx);
                window.focus(&focus);
                cx.notify();
            }
            Ok(EditSave::WithoutTest) => {
                let id = &w.base.id;
                let after = AfterSave {
                    health: None,
                    tiles: TileRestart::Keep,
                    // A lock ends with time: saving tries the saved password again.
                    check: held_for_lock(
                        self.device_health.get(id),
                        self.refusals.held(id).map(|(p, _)| p),
                    ),
                };
                self.update_now(
                    values.draft,
                    CredentialChange::Keep,
                    None,
                    after,
                    window,
                    cx,
                );
            }
            Ok(EditSave::TestFirst(credential)) => {
                let tried = Snapshot {
                    draft: values.draft,
                    credential: Some(credential),
                    rtsp_path: None,
                };
                self.start_test(tried, window, cx);
            }
        }
    }

    /// The new values passed their test (Edit): save them with what the device answered.
    fn save_tested_edit(
        &mut self,
        tried: Snapshot,
        probe: ProbeResult,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tiles = if live_check_failed(probe.rtsp) {
            TileRestart::Stop {
                rtsp: probe.rtsp,
                user: tried.credential.as_ref().map(|c| c.username.clone()),
            }
        } else {
            TileRestart::Restart
        };
        let change = match tried.credential {
            Some(credential) => CredentialChange::Replace(credential),
            None => CredentialChange::Keep,
        };
        let health = if probe.warnings.is_empty() {
            DeviceHealth::Ok
        } else {
            DeviceHealth::Warn(probe.warnings.clone())
        };
        let after = AfterSave {
            health: Some(health),
            tiles,
            check: false,
        };
        self.update_now(tried.draft, change, Some(probe), after, window, cx);
    }

    /// "Save anyway" (Edit): the device couldn't be reached; save the values that failed,
    /// without a probe.
    fn save_anyway(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.secrets_ok {
            return;
        }
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        if w.mode != WizardMode::Edit || w.saving.is_some() || w.running() {
            return;
        }
        let TestState::Failed(failure) = &w.test else {
            return;
        };
        let Some(tried) = failure
            .tried
            .as_deref()
            .filter(|_| can_save_anyway(&failure.problem))
            .cloned()
        else {
            return;
        };
        if w.current(cx).as_ref() != Some(&tried) {
            w.stale = true;
            cx.notify();
            return;
        }
        let health = DeviceHealth::Failed {
            problem: failure.problem.clone(),
            detail: failure.detail.clone().unwrap_or_default(),
        };
        let change = match tried.credential {
            Some(credential) => CredentialChange::Replace(credential),
            None => CredentialChange::Keep,
        };
        let after = AfterSave {
            health: Some(health),
            tiles: TileRestart::Restart,
            check: false,
        };
        self.update_now(tried.draft, change, None, after, window, cx);
    }

    /// Saves an edited device in the background.
    fn update_now(
        &mut self,
        draft: Device,
        change: CredentialChange,
        probe: Option<ProbeResult>,
        after: AfterSave,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let generation = self.next_gen();
        let session = self.session_gen;
        let app = self.app.clone();
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        let stored = w.base.clone();
        w.saving = Some(generation);
        w.error = None;
        w.stale = false;
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let channels = app.update_device(&draft, change, probe.as_ref())?;
                    rename_single_camera(&app, &stored, &draft, &channels);
                    Ok(draft)
                })
                .await;
            let _ = this.update_in(cx, |root, window, cx| {
                root.finish_edit(session, generation, after, result, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_edit(
        &mut self,
        session: u64,
        generation: u64,
        after: AfterSave,
        result: VmsResult<Device>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if session != self.session_gen {
            return;
        }
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        if w.saving != Some(generation) {
            return;
        }
        // The saved device as the dialog opened.
        let stored = w.base.clone();
        match result {
            Ok(saved) => {
                self.close_dialog(window, cx);
                self.reload();
                if let Some(health) = after.health {
                    // A check still running tried the old values: its result is dropped.
                    self.device_checks.remove(&stored.id);
                    self.device_health.insert(stored.id.clone(), health);
                    // The values were tested and the password replaced: vms-application lets
                    // video and searches sign in at the old and the new address again.
                    if !saved.vendor.uses_serial() {
                        self.refusals
                            .lift_address(&self.devices, &stored.host, stored.rtsp_port);
                        self.refusals
                            .lift_address(&self.devices, &saved.host, saved.rtsp_port);
                    }
                    self.refusals.lift(&stored.id);
                }
                match after.tiles {
                    TileRestart::Keep => self.refresh_tile_names(),
                    TileRestart::Restart => self.restart_device_tiles(&stored.id, window, cx),
                    TileRestart::Stop { rtsp, user } => {
                        let stop = |t: &Tile| {
                            !reopens_after_edit(rtsp, t.showed_video_as(user.as_deref()))
                        };
                        self.reopen_device_tiles(&stored.id, Some(&stop), None, window, cx)
                    }
                }
                self.set_status(format!("Saved {}", saved.name), false);
                if after.check {
                    self.probe(stored.id.clone(), window, cx);
                }
            }
            Err(e) => {
                w.saving = None;
                match save_error(&e, false, true, "Couldn't save the device", &stored) {
                    SaveError::Field(field, text) => {
                        let focus = w.show_errors(vec![(field, text)], cx);
                        window.focus(&focus);
                    }
                    SaveError::Form(title, help) => w.error = Some((title, help)),
                }
            }
        }
        cx.notify();
    }

    /// Tiles keep their cameras; their labels follow renamed cameras.
    pub fn refresh_tile_names(&mut self) {
        for i in 0..self.tiles.len() {
            let Some((id, _)) = self.tiles[i].channel.clone() else {
                continue;
            };
            if let Some(ch) = self.find_channel(&id) {
                self.tiles[i].channel = Some((id, ch.name));
            }
        }
    }

    /// Gives every tile showing one of `device`'s cameras fresh stream details after its
    /// connection changed: live tiles reopen, playback tiles reopen at the same time range
    /// (live when that fails). The streams are looked up off the UI thread.
    pub fn restart_device_tiles(
        &mut self,
        device: &DeviceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reopen_device_tiles(device, None, None, window, cx);
    }

    /// Reopens the tiles of `device` that a connection check of it allows (see
    /// [`reopen_after_check`]): those whose video was refused its saved password or found
    /// Basic sign-in, once vms-application let the password go out again, and those an edit
    /// stopped because its live video check failed, once this check's didn't. Tiles stopped
    /// during a playback open live video. Other tiles keep playing.
    pub fn reopen_checked_tiles(
        &mut self,
        device: &DeviceId,
        reopen: Reopen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if reopen != Reopen::default() {
            self.reopen_device_tiles(device, None, Some(reopen), window, cx);
        }
    }

    /// [`Root::restart_device_tiles`], for only the tiles `only` allows when given. The tiles
    /// `stop` picks stop instead and show [`LIVE_CHECK_FAILED`], so a password the live video
    /// check found refused isn't sent again by each tile.
    fn reopen_device_tiles(
        &mut self,
        device: &DeviceId,
        stop: Option<&dyn Fn(&Tile) -> bool>,
        only: Option<Reopen>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut live = Vec::new();
        let mut resume = Vec::new();
        for i in 0..self.tiles.len() {
            if only.is_some_and(|reopen| !self.tiles[i].reopens(reopen)) {
                continue;
            }
            let Some(ch) = self.tiles[i]
                .channel
                .as_ref()
                .and_then(|(id, _)| self.find_channel(id))
            else {
                continue;
            };
            if &ch.device_id != device {
                continue;
            }
            if stop.is_some_and(|stop| stop(&self.tiles[i])) {
                self.tiles[i].stop(window);
                self.tiles[i].channel = Some((ch.id.clone(), ch.name.clone()));
                self.tiles[i].note = Some(LIVE_CHECK_FAILED.to_string());
                continue;
            }
            match self.tiles[i].playback {
                Some(range) => resume.push(self.wait_for_playback(i, ch.id, Want::Resume(range))),
                None => live.push((i, ch)),
            }
        }
        self.run_lookups(resume, window, cx);
        self.open_live_tiles(live, window, cx);
        cx.notify();
    }

    fn remove_device(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let session = self.session_gen;
        let app = self.app.clone();
        let Some(Dialog::RemoveDevice(d)) = &mut self.dialog else {
            return;
        };
        if d.removing.is_some() {
            return;
        }
        d.removing = Some(generation);
        d.error = None;
        let id = d.id.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { app.delete_device(&id) })
                .await;
            let _ = this.update_in(cx, |root, window, cx| {
                root.finish_remove(session, generation, result, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_remove(
        &mut self,
        session: u64,
        generation: u64,
        result: VmsResult<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if session != self.session_gen {
            return;
        }
        let Some(Dialog::RemoveDevice(d)) = &mut self.dialog else {
            return;
        };
        if d.removing != Some(generation) {
            return;
        }
        match result {
            Ok(()) => {
                let (id, name) = (d.id.clone(), d.name.clone());
                self.close_dialog(window, cx);
                self.forget_device(&id, window);
                self.reload();
                self.persist_view();
                self.set_status(format!("Removed {name}"), false);
            }
            Err(e) => {
                d.removing = None;
                d.error = Some(message(&e).into());
            }
        }
        cx.notify();
    }

    /// Drops what the window holds of a removed device: its tiles, a camera editor on one
    /// of its cameras, recording results of its cameras, its row selection and health.
    fn forget_device(&mut self, id: &DeviceId, window: &mut Window) {
        let gone: Vec<ChannelId> = self
            .channels
            .get(id)
            .map(|cameras| cameras.iter().map(|c| c.id.clone()).collect())
            .unwrap_or_default();
        for (i, tile) in self.tiles.iter_mut().enumerate() {
            if tile
                .channel
                .as_ref()
                .is_some_and(|(channel, _)| gone.contains(channel))
            {
                tile.clear(window);
                if self.audio_tile == Some(i) {
                    self.audio_tile = None;
                }
                if self.ptz_tile == Some(i) {
                    self.ptz_tile = None;
                }
                if self.maximized_tile == Some(i) {
                    self.maximized_tile = None;
                }
            }
        }
        self.alarms.rows.retain(|r| !gone.contains(&r.channel));
        self.alarms
            .toasts
            .retain(|(r, _)| !gone.contains(&r.channel));
        self.alarms.down.retain(|(did, ..)| did != id);
        self.events.rows.retain(|r| !gone.contains(&r.channel));
        if self.tiles[self.selected].channel.is_none() {
            self.show_recordings = false;
        }
        if self
            .editor
            .as_ref()
            .is_some_and(|e| &e.channel.device_id == id)
        {
            self.editor = None;
        }
        if self.rec.channel.as_ref().is_some_and(|c| gone.contains(c)) {
            // A running export finishes on its own; only the results go.
            self.rec = RecState {
                hours: self.rec.hours,
                day: self.rec.day,
                month: self.rec.month,
                clip_secs: self.rec.clip_secs,
                export_cancel: self.rec.export_cancel.take(),
                ..RecState::default()
            };
        }
        if self.selected_row == Some(SidebarRow::Device(id.clone())) {
            self.selected_row = None;
        }
        self.device_health.remove(id);
        self.device_checks.remove(id);
        self.refusals.lift(id);
    }

    /// The wizard's current step (or the Edit form).
    pub fn device_wizard_frame(&self, w: &DeviceWizard, cx: &mut Context<Self>) -> DialogFrame {
        let guided = w.guided.as_deref();
        match (w.mode, w.step, guided) {
            (WizardMode::Add, Step::Method, _) => self.method_frame(cx),
            (WizardMode::Add, Step::Account, _) => self.account_frame(w, cx),
            (WizardMode::Add, Step::AccountSite, _) => self.account_site_frame(w, cx),
            (WizardMode::Add, Step::Find, Some(g)) => self.find_frame(g, cx),
            (WizardMode::Add, Step::Label, Some(g)) => self.label_frame(w, g, cx),
            (WizardMode::Add, Step::Destinations, Some(g)) => self.destinations_frame(g, cx),
            (WizardMode::Add, Step::Bulk, Some(g)) => match g.bulk.as_ref() {
                Some(bulk) => self.bulk_frame(w, bulk, cx),
                None => self.destinations_frame(g, cx),
            },
            (
                WizardMode::Add,
                Step::Find | Step::Label | Step::Destinations | Step::Bulk | Step::Brand,
                _,
            ) => self.brand_frame(w, cx),
            (WizardMode::Add, Step::Connect, _) => self.connect_frame(w, cx),
            (WizardMode::Add, Step::Review, _) => match &w.test {
                TestState::Passed(tested) => self.review_frame(w, tested, cx),
                _ => self.connect_frame(w, cx),
            },
            (WizardMode::Edit, _, _) => self.edit_frame(w, cx),
        }
    }

    fn brand_frame(&self, w: &DeviceWizard, cx: &mut Context<Self>) -> DialogFrame {
        let (marks, at) = w.marks(Step::Brand);
        let brands = div()
            .w_full()
            .grid()
            .grid_cols(2)
            .gap(px(10.))
            .children(BRANDS.map(|(vendor, what)| {
                let tag = format!("wizard-brand-card-{}", vendor.as_str());
                brand_card(
                    SharedString::from(format!("wizard-brand-{}", vendor.as_str())),
                    vendor,
                    what,
                )
                .debug_selector(move || tag.clone())
                .on_click(
                    cx.listener(move |this, _, window, cx| this.choose_brand(vendor, window, cx)),
                )
            }));
        DialogFrame::new("Add device")
            .width(560.)
            .steps(marks, at)
            .body_id(("wizard-body", 0usize))
            .when_some(self.secrets_notice(), |f, n| f.child(n))
            .child(brands)
            .child(self.render_found_devices(cx))
            .child(
                div()
                    .pt(px(12.))
                    .border_t_1()
                    .border_color(hairline())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(heading("Coming from SmartPSS?"))
                            .child(hint(
                                "Adds the devices of the file SmartPSS exports. You type each password",
                            )),
                    )
                    .child(
                        button("import-smartpss", "Import file…")
                            .debug_selector(|| "smartpss-import-btn".into())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose_smartpss_file(window, cx)
                            })),
                    ),
            )
            .when(w.guided.is_some(), |f| {
                f.footer_left(
                    button("wizard-back", "Back").on_click(
                        cx.listener(|this, _, window, cx| this.wizard_back(window, cx)),
                    ),
                )
            })
            .footer_right(cancel_button(false, cx))
    }

    fn connect_frame(&self, w: &DeviceWizard, cx: &mut Context<Self>) -> DialogFrame {
        let vendor = w.base.vendor;
        let copy = connect_copy(vendor);
        let primary_button = if w.running() {
            primary_busy("wizard-primary", "Connecting…")
        } else if w.blocked
            || (!self.secrets_ok
                && (vendor != Vendor::GenericRtsp || !w.pass.read(cx).text().is_empty()))
        {
            primary_disabled("wizard-primary", "Connect")
        } else {
            primary("wizard-primary", "Connect")
                .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx)))
        };
        let (marks, at) = w.marks(Step::Connect);
        let guided = w.guided.as_deref().filter(|g| g.guides());
        // The cloud forms by serial number stay in Advanced setup; Dahua's P2P one only while
        // the brand offers it.
        let by_serial = match vendor {
            _ if guided.is_some() => None,
            Vendor::Hikvision => Some(Vendor::HikConnect),
            Vendor::Dahua => Some(Vendor::DahuaEasy4ip).filter(|v| self.offers_p2p(*v)),
            Vendor::Ezviz => Some(Vendor::EzvizCloud),
            _ => None,
        };
        DialogFrame::new(copy.title)
            .width(480.)
            .steps(marks, at)
            .body_id(("wizard-body", 1usize))
            .when_some(self.secrets_notice(), |f, n| f.child(n))
            .when_some(self.import_notice(w, cx), |f, n| f.child(n))
            .child(vendor_identity_bar(
                vendor,
                if vendor.uses_p2p() {
                    "P2P · serial"
                } else if vendor.uses_serial() {
                    "Cloud · serial"
                } else {
                    "Local network"
                },
            ))
            .when_some(guided, |f, g| f.child(self.guided_connect_header(w, g, cx)))
            .when_some(by_serial, |f, cloud| {
                f.child(
                    button("wizard-by-serial", "Connect by serial number").on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.choose_brand(cloud, window, cx)
                        }),
                    ),
                )
            })
            .when_some(copy.help, |f, help| {
                f.child(div().text_color(rgb(colors().text_2)).child(help))
            })
            .when(vendor == Vendor::Ezviz, |f| f.child(ezviz_steps()))
            .child(self.connection_fields(w, cx))
            .when_some(self.certificate_controls(w, cx), |f, controls| {
                f.child(controls)
            })
            .when_some(self.wizard_status(w, cx), |f, s| f.child(s))
            .when_some(
                guided.and_then(|_| self.guided_test_line(w, cx)),
                |f, line| f.child(line),
            )
            .when_some(footnote(vendor), |f, n| f.child(n))
            .footer_left(
                button("wizard-back", "Back")
                    .on_click(cx.listener(|this, _, window, cx| this.wizard_back(window, cx))),
            )
            .footer_right(cancel_button(false, cx))
            .footer_right(primary_button)
    }

    fn review_frame(
        &self,
        w: &DeviceWizard,
        tested: &Tested,
        cx: &mut Context<Self>,
    ) -> DialogFrame {
        let busy = w.saving.is_some();
        let probe = &tested.probe;
        let vendor = tested.draft.vendor;
        let names: Vec<String> = probe.channels.iter().map(|c| c.name.clone()).collect();
        let (shown, more) = camera_list(&names);
        let cameras = probe.channels.len();
        let forced_off = live_check_failed(probe.rtsp);
        let replaces = replaces_view(&self.tile_slots(), cameras);
        let address = if vendor.uses_serial() {
            vendor.label().to_string()
        } else {
            format!("{}:{}", tested.draft.host, tested.draft.http_port)
        };
        let meta_line = match found_meta(probe.serial.as_deref(), probe.firmware.as_deref()) {
            Some(rest) => format!("{address} · {rest}"),
            None => address,
        };
        let found = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .p(px(12.))
            .rounded(px(RADIUS_L))
            .bg(rgb(colors().raised))
            .border_1()
            .border_color(hairline())
            .when_some(brand_logo(vendor, BrandLogoSize::Inline), |d, logo| {
                d.child(div().pb(px(4.)).flex().items_center().child(logo))
            })
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(found_title(probe.model.as_deref(), vendor)),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(colors().text_2))
                    .child(found_summary(probe.kind, cameras)),
            )
            .child(meta(meta_line));
        let (marks, at) = w.marks(Step::Review);
        let guiding = w.guided.as_deref().filter(|g| g.guides());
        let may_add = guiding.is_none_or(|g| {
            may_save(
                matches!(g.picture.state, guided::PictureState::Shown(_)),
                g.inventory_only,
            )
        });
        let mut frame = DialogFrame::new("Add device")
            .width(480.)
            .steps(marks, at)
            .body_id(("wizard-body", 2usize))
            .when_some(self.secrets_notice(), |f, n| f.child(n))
            .child(found)
            .when(guiding.is_none(), |frame| {
                frame.child(meta(
                    "Classic setup saves the device without a video preview.",
                ))
            });
        for warning in &probe.warnings {
            let (title, body) = split_warning(warning);
            frame = frame.child(notice(
                NoticeKind::Warn,
                title.to_string(),
                body.to_string(),
            ));
        }
        let new_site = w.site_choice == Some(SiteChoice::New);
        let err = |field: Field| w.errors.get(&field);
        let show = if forced_off {
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    checkbox("wizard-show", "Show the cameras on screen", false)
                        .opacity(0.5)
                        .cursor_default(),
                )
                .child(hint(
                    "Live video didn't pass the check, so the cameras stay off screen",
                ))
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    checkbox("wizard-show", "Show the cameras on screen", w.show_on_grid)
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_show_on_grid(cx))),
                )
                .when(replaces && w.show_on_grid, |d| {
                    d.child(hint("Replaces the cameras on screen now"))
                })
        };
        let camera_names = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(label("Cameras"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(shown.iter().map(|name| {
                        div()
                            .clip_line()
                            .text_size(px(13.))
                            .text_color(rgb(colors().text_2))
                            .child(name.clone())
                    })),
            )
            .when_some(more, |d, more| d.child(hint(more)));
        frame
            .when(vendor == Vendor::Ezviz, |f| {
                f.child(notice(
                    NoticeKind::Info,
                    "Live view only",
                    "Recordings on the camera's memory card can't be played here",
                ))
            })
            .when(cameras == 0, |f| {
                f.child(notice(
                    NoticeKind::Info,
                    "This recorder has no cameras yet",
                    "Add them on the recorder, then use Check connection",
                ))
            })
            .child(form_field("Device name", &w.name, err(Field::Name)))
            .child(self.site_picker(w, true, cx))
            .when(new_site, |f| {
                f.child(
                    form_field("Site name", &w.site_name, err(Field::SiteName))
                        .child(hint("Where the device is, such as a shop or an office")),
                )
                .child(
                    form_field("Time zone", &w.site_tz, err(Field::SiteTz)).when(
                        !w.tz_prefilled,
                        |d| {
                            d.child(hint(
                                "For example Asia/Jakarta (WIB), Asia/Makassar (WITA) or \
                                 Asia/Jayapura (WIT)",
                            ))
                        },
                    ),
                )
                .child(form_field(
                    "Latitude (optional)",
                    &w.site_latitude,
                    err(Field::SiteLatitude),
                ))
                .child(form_field(
                    "Longitude (optional)",
                    &w.site_longitude,
                    err(Field::SiteLongitude),
                ))
            })
            .when_some(guiding, |f, g| {
                f.child(self.picture_section(w, g, tested, cx))
            })
            .when(cameras > 0 && guiding.is_none(), |f| {
                f.child(camera_names).child(show)
            })
            .when_some(w.error.clone(), |f, (title, help)| {
                f.child(notice(NoticeKind::Error, title, help))
            })
            .footer_left(
                button("wizard-back", "Back")
                    .when(busy, |b| b.opacity(0.5).cursor_default())
                    .on_click(cx.listener(|this, _, window, cx| this.wizard_back(window, cx))),
            )
            .footer_right(cancel_button(busy, cx))
            .footer_right(if busy {
                primary_busy("wizard-primary", "Adding…")
            } else if (!self.secrets_ok && tested.credential.is_some()) || !may_add {
                primary_disabled("wizard-primary", "Add device")
            } else {
                primary("wizard-primary", "Add device")
                    .on_click(cx.listener(|this, _, window, cx| this.save_add(window, cx)))
            })
    }

    fn edit_frame(&self, w: &DeviceWizard, cx: &mut Context<Self>) -> DialogFrame {
        let busy = w.saving.is_some();
        let vendor = w.base.vendor;
        let kind_tag = match w.base.kind {
            DeviceKind::Unknown => "Device",
            kind => kind.label(),
        };
        let save_anyway = !busy
            && !w.running()
            && matches!(&w.test, TestState::Failed(f)
                if can_save_anyway(&f.problem)
                    && f.tried.as_deref().is_some_and(|t| w.current(cx).as_ref() == Some(t)));
        let primary_button = if busy {
            primary_busy("wizard-primary", "Saving…")
        } else if w.running() {
            primary_busy("wizard-primary", "Connecting…")
        } else if w.blocked || !self.secrets_ok {
            primary_disabled("wizard-primary", "Save changes")
        } else {
            primary("wizard-primary", "Save changes")
                .on_click(cx.listener(|this, _, window, cx| this.save_edit(window, cx)))
        };
        DialogFrame::new(format!("Edit {}", w.base.name))
            .width(600.)
            .body_id("wizard-edit")
            .when_some(self.secrets_notice(), |f, n| f.child(n))
            .child(vendor_identity_bar(vendor, kind_tag))
            .child(self.connection_fields(w, cx))
            .when_some(self.certificate_controls(w, cx), |f, controls| {
                f.child(controls)
            })
            .child(form_field(
                "Device name",
                &w.name,
                w.errors.get(&Field::Name),
            ))
            .child(self.site_picker(w, false, cx))
            .when_some(self.wizard_status(w, cx), |f, s| f.child(s))
            .when_some(footnote(vendor), |f, n| f.child(n))
            .when_some(self.render_restart_result(w), |f, n| f.child(n))
            .footer_left(self.render_restart(w, cx))
            .footer_right(cancel_button(busy, cx))
            .when(save_anyway, |f| {
                f.footer_right(
                    button("wizard-save-anyway", "Save anyway")
                        .on_click(cx.listener(|this, _, window, cx| this.save_anyway(window, cx))),
                )
            })
            .footer_right(primary_button)
    }

    /// Address, username, password and Advanced (ports, HTTPS).
    fn connection_fields(&self, w: &DeviceWizard, cx: &mut Context<Self>) -> Div {
        let vendor = w.base.vendor;
        let ezviz = vendor == Vendor::Ezviz;
        let copy = connect_copy(vendor);
        let err = |field: Field| w.errors.get(&field);
        if vendor == Vendor::GenericRtsp {
            return div()
                .flex()
                .flex_col()
                .gap(px(16.))
                .child(form_field("RTSP stream URL", &w.host, err(Field::Host)))
                .child(form_field("Username (optional)", &w.user, err(Field::User)))
                .child(
                    form_field(copy.password_label, &w.pass, err(Field::Pass))
                        .child(hint(copy.password_hint)),
                );
        }
        if vendor.uses_account() {
            return div()
                .flex()
                .flex_col()
                .gap(px(16.))
                .child(hint(format!(
                    "Video comes through the linked account. Serial number {}.",
                    w.base.host
                )))
                .child(
                    form_field(copy.password_label, &w.pass, err(Field::Pass))
                        .child(hint(copy.password_hint)),
                );
        }
        if vendor.uses_serial() {
            return div()
                .flex()
                .flex_col()
                .gap(px(16.))
                .child(
                    form_field("Serial number (SN)", &w.host, err(Field::Host)).child(
                        button(
                            "wizard-label-photo",
                            if w.photo_scan.is_some() {
                                "Reading label…"
                            } else {
                                "Scan QR from photo…"
                            },
                        )
                        .when(
                            w.photo_scan.is_none() && !w.running() && w.saving.is_none(),
                            |b| {
                                b.on_click(cx.listener(|root, _, window, cx| {
                                    root.choose_label_photo(window, cx)
                                }))
                            },
                        ),
                    ),
                )
                .when(w.asks_username(cx), |d| {
                    d.child(form_field(
                        if vendor.uses_p2p() {
                            "Username"
                        } else {
                            "Regional API domain"
                        },
                        &w.user,
                        err(Field::User),
                    ))
                })
                .child(
                    form_field(copy.password_label, &w.pass, err(Field::Pass))
                        .child(hint(copy.password_hint)),
                );
        }
        let web_text = w.http_port.read(cx).text();
        let ports = div()
            .flex()
            .gap(px(12.))
            .when(!ezviz, |d| {
                d.child(
                    form_field(
                        if vendor == Vendor::Onvif {
                            "ONVIF web port"
                        } else {
                            "Web port (HTTP)"
                        },
                        &w.http_port,
                        err(Field::WebPort),
                    )
                    .flex_1()
                    .min_w_0()
                    .when_some(sdk_port_warning(vendor, &web_text), |d, warning| {
                        d.child(field_warning(warning))
                    }),
                )
            })
            .child(
                form_field("Video port (RTSP)", &w.rtsp_port, err(Field::VideoPort))
                    .flex_1()
                    .min_w_0(),
            );
        let advanced = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                disclosure("wizard-advanced", "Advanced", w.advanced_open)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_advanced(window, cx))),
            )
            .when(w.advanced_open, |d| {
                d.child(ports).when(!ezviz, |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                checkbox("wizard-https", "Use HTTPS", w.https)
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_https(cx))),
                            )
                            .child(hint(HTTPS_HINT)),
                    )
                })
            });
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(
                form_field(
                    if vendor == Vendor::Onvif {
                        "Hostname or IP address"
                    } else {
                        "IP address"
                    },
                    &w.host,
                    err(Field::Host),
                )
                .when_some(copy.address_hint, |d, h| d.child(hint(h))),
            )
            .when(!ezviz, |d| {
                d.child(form_field("Username", &w.user, err(Field::User)))
            })
            .child(
                form_field(copy.password_label, &w.pass, err(Field::Pass)).child(hint(
                    if w.blocked {
                        change_password_hint(vendor)
                    } else {
                        copy.password_hint
                    },
                )),
            )
            .child(advanced)
    }

    fn certificate_controls(&self, w: &DeviceWizard, cx: &mut Context<Self>) -> Option<Div> {
        if !w.https || w.ezviz() || w.base.vendor.uses_serial() {
            return None;
        }
        let panel = div().flex().flex_col().gap(px(8.));
        if w.certificate_check.is_some() {
            return Some(panel.child(hint("Checking HTTPS certificate…")));
        }
        let busy = w.running() || w.saving.is_some();
        let inspect = || button("certificate-inspect", "Inspect HTTPS certificate");
        let reset = || {
            button(
                "certificate-reset",
                "Reset pin for all devices at this address and port",
            )
        };
        let panel = match &w.certificate {
            Some(Certificate::Offered(pin)) => panel
                .child(notice(NoticeKind::Warn, "Untrusted HTTPS certificate", format!("SHA-256: {pin}")))
                .child(hint("Compare this fingerprint against the device using a trusted source before accepting."))
                .child(button("certificate-trust", "Trust this certificate").when(!busy, |b| {
                    b.on_click(cx.listener(|root, _, _, cx| root.change_certificate_pin(false, cx)))
                })),
            Some(Certificate::Pinned(pin)) => panel
                .child(notice(NoticeKind::Info, "Pinned HTTPS certificate", format!("SHA-256: {pin}")))
                .child(reset().when(!busy, |b| {
                    b.on_click(cx.listener(|root, _, _, cx| root.change_certificate_pin(true, cx)))
                })),
            Some(Certificate::SystemTrusted) => panel
                .child(hint("This HTTPS certificate is trusted by the system. No pin is needed.")),
            Some(Certificate::Changed { pinned, presented }) => panel
                .child(notice(NoticeKind::Warn, "The device's HTTPS certificate changed", "Verify the change on the device before resetting the saved pin."))
                .child(hint(format!("Pinned SHA-256: {pinned}")))
                .child(hint(format!("Presented SHA-256: {presented}")))
                .child(reset().when(!busy, |b| {
                    b.on_click(cx.listener(|root, _, _, cx| root.change_certificate_pin(true, cx)))
                })),
            None => panel,
        };
        Some(panel.when(
            !matches!(w.certificate, Some(Certificate::Offered(_))),
            |p| {
                p.child(inspect().when(!busy, |b| {
                    b.on_click(
                        cx.listener(|root, _, window, cx| root.inspect_certificate(window, cx)),
                    )
                }))
            },
        ))
    }

    fn inspect_certificate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let session = self.session_gen;
        let app = self.app.clone();
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        if w.running() || w.saving.is_some() || w.certificate_check.is_some() {
            return;
        }
        w.normalize(cx);
        let draft = match w.values(cx) {
            Ok(values) => values.draft,
            Err(errors) => {
                window.focus(&w.show_errors(errors, cx));
                cx.notify();
                return;
            }
        };
        let existing = (w.mode == WizardMode::Edit).then(|| w.base.id.clone());
        w.certificate_check = Some(generation);
        w.error = None;
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { app.inspect_device_certificate(&draft, existing.as_ref()) })
                .await;
            let _ = this.update_in(cx, |root, _, cx| {
                if root.session_gen != session {
                    return;
                }
                let Some(Dialog::Device(w)) = &mut root.dialog else {
                    return;
                };
                if w.certificate_check != Some(generation) {
                    return;
                }
                w.certificate_check = None;
                match result {
                    Ok(Some(pin)) => w.certificate = Some(Certificate::Pinned(pin)),
                    Ok(None) => w.certificate = Some(Certificate::SystemTrusted),
                    Err(VmsError::CertificateTrustRequired {
                        fingerprint,
                        reason,
                    }) => {
                        w.certificate = Some(Certificate::Offered(fingerprint));
                        w.error = Some((
                            "System certificate verification failed".into(),
                            reason.into(),
                        ));
                    }
                    Err(VmsError::CertificateUntrusted { fingerprint }) => {
                        w.certificate = Some(Certificate::Offered(fingerprint))
                    }
                    Err(VmsError::CertificateMismatch {
                        expected,
                        presented,
                    }) => {
                        w.certificate = Some(Certificate::Changed {
                            pinned: expected,
                            presented,
                        });
                    }
                    Err(e) => {
                        w.error = Some((
                            "Couldn't inspect HTTPS certificate".into(),
                            message(&e).into(),
                        ))
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn change_certificate_pin(&mut self, reset: bool, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let session = self.session_gen;
        let app = self.app.clone();
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        if w.running() || w.saving.is_some() || w.certificate_check.is_some() {
            return;
        }
        let Ok(values) = w.values(cx) else { return };
        let existing = (w.mode == WizardMode::Edit).then(|| w.base.id.clone());
        let pin = match (&w.certificate, reset) {
            (Some(Certificate::Pinned(_) | Certificate::Changed { .. }), true) => None,
            (Some(Certificate::Offered(pin)), false) => Some(pin.clone()),
            _ => return,
        };
        let draft = values.draft;
        w.certificate_check = Some(generation);
        w.error = None;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match pin {
                        Some(pin) => app
                            .trust_device_certificate(&draft, existing.as_ref(), &pin)
                            .map(|()| Some(Certificate::Pinned(pin))),
                        None => app
                            .reset_device_certificate(&draft, existing.as_ref())
                            .map(|()| None),
                    }
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.session_gen != session {
                    return;
                }
                let Some(Dialog::Device(w)) = &mut root.dialog else {
                    return;
                };
                if w.certificate_check != Some(generation) {
                    return;
                }
                w.certificate_check = None;
                match result {
                    Ok(certificate) => {
                        w.certificate = certificate;
                        w.test.clear_before(w.test_generation, generation);
                    }
                    Err(e) => {
                        w.error = Some((
                            "Couldn't update HTTPS certificate pin".into(),
                            message(&e).into(),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The site chips: existing sites, and "New site" when adding.
    fn site_picker(&self, w: &DeviceWizard, allow_new: bool, cx: &mut Context<Self>) -> Div {
        let chips = div()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .children(self.sites.iter().map(|site| {
                let choice = SiteChoice::Existing(site.id.clone());
                let on = w.site_choice.as_ref() == Some(&choice);
                chip(
                    SharedString::from(format!("wizard-site-{}", site.id)),
                    site.name.clone(),
                    on,
                )
                // A long name is cut short in the chip; the tooltip has all of it.
                .when(site.name.chars().count() > LONG_CHIP, |c| {
                    c.tooltip(tooltip(site.name.clone()))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.choose_site(choice.clone(), window, cx)
                }))
            }))
            .when(allow_new, |d| {
                d.child(
                    chip(
                        "wizard-site-new",
                        "New site",
                        w.site_choice == Some(SiteChoice::New),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.choose_site(SiteChoice::New, window, cx)
                    })),
                )
            });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(label("Site"))
            .child(chips)
            .when_some(w.errors.get(&Field::Site).cloned(), |d, e| {
                d.child(field_error(e))
            })
    }

    /// What the test and the last save say: "Connecting to …", the failure with its
    /// details and wrong-password count, changed values, warnings and save errors.
    fn wizard_status(&self, w: &DeviceWizard, cx: &App) -> Option<Div> {
        let mut items: Vec<AnyElement> = Vec::new();
        match &w.test {
            TestState::Running { tried, .. } => items.push(
                div()
                    .text_color(rgb(colors().text_2))
                    .child(format!("Connecting to {}…", tried.draft.host))
                    .into_any_element(),
            ),
            TestState::Failed(failure) => {
                items.push(self.failure_notice(w, failure, cx).into_any_element())
            }
            TestState::Idle | TestState::Passed(_) => {}
        }
        if w.stale {
            let text = if w.mode == WizardMode::Edit {
                "The values changed. Save again"
            } else {
                "The values changed. Connect again"
            };
            items.push(notice(NoticeKind::Warn, text, "").into_any_element());
        }
        for warning in &w.warnings {
            let (title, body) = split_warning(warning);
            items.push(
                notice(NoticeKind::Warn, title.to_string(), body.to_string()).into_any_element(),
            );
        }
        if let Some((title, help)) = w.error.clone() {
            items.push(notice(NoticeKind::Error, title, help).into_any_element());
        }
        (!items.is_empty()).then(|| div().flex().flex_col().gap(px(12.)).children(items))
    }

    /// The failure panel: title, help, the details line, then how many wrong passwords this
    /// computer sent and, from the second, that it may be locked out.
    fn failure_notice(&self, w: &DeviceWizard, failure: &Failure, cx: &App) -> Div {
        let vendor = w.base.vendor;
        let mut lines: Vec<AnyElement> = Vec::new();
        if !failure.help.is_empty() {
            lines.push(notice_text(failure.help.clone()).into_any_element());
        }
        let rejected = matches!(failure.problem, DeviceProblem::CredentialsRejected { .. });
        let tried_code = failure
            .tried
            .as_ref()
            .and_then(|t| t.credential.as_ref())
            .and_then(|c| lowercase_code_hint(vendor, c.password.expose()));
        if let Some(code_hint) = tried_code.filter(|_| rejected) {
            lines.push(notice_text(code_hint).into_any_element());
        }
        if let Some(detail) = &failure.detail {
            lines.push(meta(detail.clone()).into_any_element());
        }
        if refused_sign_in(&failure.problem) {
            let n = match &failure.tried {
                Some(t) => self.refusals.count(
                    &t.draft.host,
                    t.credential.as_ref().map_or("", |c| c.username.as_str()),
                ),
                None if vendor == Vendor::Ezviz => self.refusals.count(&w.base.host, EZVIZ_USER),
                None => self.refusals.count(&w.base.host, &w.user.read(cx).text()),
            };
            if n > 0 {
                lines.push(notice_text(wrong_password_line(vendor, n)).into_any_element());
                if n >= 2 && rejected {
                    lines.push(notice_text(lockout_line(vendor)).into_any_element());
                }
            }
        }
        notice_lines(NoticeKind::Error, failure.title.clone(), lines)
    }

    pub fn remove_device_frame(&self, d: &RemoveDevice, cx: &mut Context<Self>) -> DialogFrame {
        let busy = d.removing.is_some();
        DialogFrame::new(format!("Remove {}?", d.name))
            .width(400.)
            .child(
                div()
                    .text_color(rgb(colors().text_2))
                    .child(remove_body(d.cameras, d.has_password)),
            )
            .when_some(d.error.clone(), |f, e| {
                f.child(notice(NoticeKind::Error, "Couldn't remove the device", e))
            })
            .footer_right(cancel_button(busy, cx))
            .footer_right(if busy {
                danger_busy("device-remove", "Removing…")
            } else {
                danger("device-remove", "Remove device")
                    .on_click(cx.listener(|this, _, window, cx| this.remove_device(window, cx)))
            })
    }
}
