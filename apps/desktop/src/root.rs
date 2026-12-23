use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{
    Action, CameraGroup, CapabilitySet, Channel, ChannelId, Device, DeviceId, DeviceProblem,
    GridSize, GroupId, RecordingSpan, SavedLayout, SessionState, Site, SiteId, TimeRange,
};
use vms_storage::AuditEvent;

use crate::backend::Backend;
use crate::device_rules::Refusals;
use crate::dialog::Dialog;
use crate::location_rules::{ActiveView, DrawerTab};
use crate::login::LoginForm;
use crate::organize::ChannelEditor;
use crate::setup_transfer::SetupChecks;
use crate::text_input::TextInput;
use crate::theme::*;
use crate::tile::Tile;

fn workstation_timezone() -> Option<String> {
    fn read() -> Option<String> {
        iana_time_zone::get_timezone()
            .ok()
            .and_then(|tz| vms_application::normalize_timezone(&tz))
    }

    #[cfg(windows)]
    {
        // WinRT's Calendar factory can outlive its initializing thread. Cache
        // the site default so later windows never call through a stale factory.
        static ZONE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        ZONE.get_or_init(read).clone()
    }
    #[cfg(not(windows))]
    read()
}

#[cfg(all(windows, test))]
mod tests {
    use super::workstation_timezone;

    #[test]
    fn site_default_survives_the_first_window_thread() -> std::thread::Result<()> {
        let first = std::thread::spawn(workstation_timezone).join()?;
        let next = std::thread::spawn(workstation_timezone).join()?;
        assert_eq!(first, next);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Login,
    Main,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Live,
    Events,
    Fleet,
    Users,
    Audit,
    Settings,
}

/// A sidebar row that shows its actions without hover.
#[derive(Clone, PartialEq, Eq)]
pub enum SidebarRow {
    Site(SiteId),
    Device(DeviceId),
}

/// How the last connection check of a device went this session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceHealth {
    Checking,
    Ok,
    /// Connected, with warnings from the check (live video may not work).
    Warn(Vec<String>),
    /// The check failed: the problem and the error's redacted detail.
    Failed {
        problem: DeviceProblem,
        detail: String,
    },
}

#[derive(Default)]
pub struct RecState {
    pub hours: i64,
    /// The whole day to search, in the camera's time zone, in place of the last `hours`.
    pub day: Option<chrono::NaiveDate>,
    /// The month the day picker shows (year, month), when it isn't the picked day's.
    pub month: Option<(i32, u32)>,
    /// The calendar is open. It closes once a day is picked, so it doesn't push the
    /// timeline out of the dock.
    pub picking: bool,
    /// Another range was asked for while a search was running; it runs when that one ends.
    pub again: bool,
    pub spans: Vec<RecordingSpan>,
    pub range: Option<TimeRange>,
    pub busy: bool,
    /// The search the panel waits for (a [`Root::next_gen`] number), 0 when none. Results
    /// of any other search are dropped.
    pub search: u64,
    pub note: Option<String>,
    /// Channel the current results belong to.
    pub channel: Option<vms_domain::ChannelId>,
    /// Clip start marked by the last timeline seek / play.
    pub mark: Option<chrono::DateTime<chrono::Utc>>,
    /// Where the recording on the selected tile is now, counted on from `mark` by
    /// [`Root::tick_playback`], and when it was last counted.
    pub position: Option<chrono::DateTime<chrono::Utc>>,
    pub ticked: Option<std::time::Instant>,
    /// Pictures along the timeline: the time each stands for and, once fetched, a frame of
    /// the recording there. Loaded one after another by the task numbered `thumbs_gen`.
    pub thumbs: Vec<(
        chrono::DateTime<chrono::Utc>,
        Option<Arc<gpui::RenderImage>>,
    )>,
    pub thumbs_gen: u64,
    /// Pictures no longer shown, until the frame timer frees them (that needs the window).
    pub stale_thumbs: Vec<Arc<gpui::RenderImage>>,
    pub clip_secs: i64,
    /// Kinds of recording left out of the timeline and the list.
    pub hidden_kinds: Vec<vms_domain::RecordingKind>,
    /// Cancel flag of the running export, if any.
    pub export_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Devices that currently have a recording search running in the background.
    pub in_flight_devices: HashSet<DeviceId>,
}

impl RecState {
    pub fn new() -> Self {
        Self {
            hours: 6,
            clip_secs: 60,
            ..Self::default()
        }
    }

    /// Drops the results and the search still running, for a tile that now shows another
    /// camera. The panel's settings, running export and in-flight device guards stay.
    pub fn clear_results(&mut self) {
        self.spans.clear();
        self.note = None;
        self.busy = false;
        self.again = false;
        self.search = 0;
        self.channel = None;
        self.range = None;
        self.mark = None;
        self.position = None;
        self.ticked = None;
        self.picking = false;
        self.drop_thumbs();
    }

    /// Takes the timeline pictures down and stops the task loading them.
    pub fn drop_thumbs(&mut self) {
        self.thumbs_gen = 0;
        let old = std::mem::take(&mut self.thumbs);
        self.stale_thumbs
            .extend(old.into_iter().filter_map(|(_, image)| image));
    }
}

/// What the signed-in user may do, for showing controls. Read at every reload (sign-in
/// included), so rendering never queries the database; actions still check on their own.
#[derive(Default)]
pub struct Perms {
    pub manage_device: bool,
    pub manage_users: bool,
    pub view_audit: bool,
    /// Cameras whose recordings the user may search or play.
    pub view_recording: HashSet<ChannelId>,
    /// Cameras whose recordings the user may export.
    pub export: HashSet<ChannelId>,
    /// Cameras the user may take snapshots on.
    pub snapshot: HashSet<ChannelId>,
    /// Cameras the user may move (PTZ).
    pub ptz: HashSet<ChannelId>,
}

pub struct Root {
    pub app: Backend,
    /// Where this computer keeps its data, the Site Link shops included.
    pub data_dir: PathBuf,
    /// This computer's password store, where the shop console keeps its owner token.
    pub secrets: Arc<dyn vms_security::SecretStore>,
    pub screen: Screen,
    /// No account exists yet: the sign-in card creates the first administrator.
    pub bootstrap: bool,
    pub status: Option<(SharedString, bool)>,
    pub login: LoginForm,
    pub sites: Vec<Site>,
    pub devices: Vec<Device>,
    pub channels: HashMap<DeviceId, Vec<Channel>>,
    /// What each device can do, read with the catalog.
    pub capabilities: HashMap<DeviceId, CapabilitySet>,
    /// Connection checks run this session (administrators only).
    pub device_health: HashMap<DeviceId, DeviceHealth>,
    /// The running connection check of each device (a [`Root::next_gen`] number). Saving
    /// new connection values or removing the device drops it, so its result is ignored.
    pub device_checks: HashMap<DeviceId, u64>,
    /// Permission flags for the controls, read at reload.
    pub perms: Perms,
    pub grid: GridSize,
    pub tiles: Vec<Tile>,
    pub selected: usize,
    pub active_view: ActiveView,
    /// Remembers the ad-hoc Free grid while viewing a Location or Saved Layout tab.
    pub free_view: Option<(GridSize, Vec<Option<ChannelId>>)>,
    pub drawer_open: bool,
    pub drawer_tab: DrawerTab,
    pub inspector_open: bool,
    pub attention_open: bool,
    pub maximized_tile: Option<usize>,
    pub account_menu_open: bool,
    pub collapsed_devices: HashSet<DeviceId>,
    pub collapsed_groups: HashSet<GroupId>,
    pub selected_row: Option<SidebarRow>,
    pub rec: RecState,
    pub page: Page,
    pub health_form: crate::settings_ui::HealthForm,
    pub show_recordings: bool,
    pub admin: crate::users::UserAdmin,
    pub audit: Vec<AuditEvent>,
    pub groups: Vec<CameraGroup>,
    pub layouts: Vec<SavedLayout>,
    pub search: Entity<TextInput>,
    pub group_name: Entity<TextInput>,
    pub layout_name: Entity<TextInput>,
    pub layout_shared: bool,
    pub editor: Option<ChannelEditor>,
    /// Restore the user's last view on the next frame (needs a `Window`).
    pub pending_restore: bool,
    /// The open dialog, drawn over everything else.
    pub dialog: Option<Dialog>,
    /// Focus of the main workspace container so `⌘K`, `?`, and `Esc` dispatch reliably.
    pub workspace_focus: FocusHandle,
    /// Focus of the dialog card itself, for dialogs (or steps) without fields.
    pub dialog_focus: FocusHandle,
    /// Where focus was before the dialog opened; restored when it closes.
    pub dialog_prev_focus: Option<FocusHandle>,
    /// False when this computer's password store failed its check after an administrator
    /// signed in: device passwords can't be saved or read.
    pub secrets_ok: bool,
    /// Bumped at every sign-in attempt and sign-out. Background tasks capture it and drop
    /// their result when it changed.
    pub session_gen: u64,
    /// Wrong passwords sent from this computer while the app runs, and the devices whose
    /// saved password vms-media holds back after a refusal. Kept across sign-outs: devices
    /// count wrong passwords per computer, and the hold lasts while the app runs.
    pub refusals: Refusals,
    /// The site a device was last added to this session; Review preselects it.
    pub last_site: Option<SiteId>,
    /// Source of [`Root::next_gen`].
    pub task_gen: u64,
    /// This computer's time zone (IANA name), read in the background at start. A new
    /// site's time zone starts with it.
    pub local_tz: Option<String>,
    /// The connection checks started after an import. They outlive the dialog; dropping
    /// them (at sign-out) stops them.
    pub setup_checks: Option<SetupChecks>,
    /// A native file panel is open. macOS panels don't block the window, so no second one
    /// opens until it closes (it can outlive its dialog and the session).
    pub picker_open: bool,
    /// When the running tour shows the location's next page; `None` while no tour runs.
    pub tour: Option<std::time::Instant>,
    /// The events page: motion and alarm recordings found across cameras.
    pub events: crate::events::EventsState,
    pub alarms: crate::alarms::LiveAlarms,
    /// Devices found by the last search of the local network (Add device).
    pub found: crate::device_tools::FoundDevices,
    /// Several tiles play the same time together; the grid stays on screen.
    pub sync_playback: bool,
    /// The tile whose sound plays; one at a time.
    pub audio_tile: Option<usize>,
    /// The camera being talked to, and the flag that ends the talk.
    pub talk: Option<(vms_domain::ChannelId, Arc<std::sync::atomic::AtomicBool>)>,
    /// The tile whose PTZ pad is open.
    pub ptz_tile: Option<usize>,
    pub palette: crate::palette::PaletteState,
    pub fleet_ui: crate::fleet::FleetState,
    pub audit_ui: crate::audit_ui::AuditState,
    /// True once window teardown has started so repeated close events are idempotent.
    pub closing: bool,
    pub update: crate::update_ui::UpdateManager,
}

/// Title of the notice shown while this computer's password store can't be used.
pub const SECRETS_TITLE: &str = "This computer can't save device passwords";

/// What to do about it.
pub fn secrets_help() -> &'static str {
    "Device passwords can't be saved or read. Check permissions on the Unified VMS data folder."
}

/// A text input owned by `Root`, optionally prefilled.
pub fn input(
    cx: &mut Context<Root>,
    placeholder: &str,
    masked: bool,
    initial: &str,
) -> Entity<TextInput> {
    let (placeholder, initial) = (placeholder.to_string(), initial.to_string());
    cx.new(move |cx| {
        let mut t = TextInput::new(cx, placeholder, masked);
        if !initial.is_empty() {
            t.set_text(initial, cx);
        }
        t
    })
}

impl Root {
    pub fn new(
        app: impl Into<Backend>,
        data_dir: PathBuf,
        secrets: Arc<dyn vms_security::SecretStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let app = app.into();
        let bootstrap = app.needs_bootstrap().unwrap_or(false);
        if let Some(gateway) = app.remote().cloned() {
            cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(5)).await;
                    let Ok(active) = this.update_in(cx, |root, _, _| {
                        root.screen == Screen::Main && !root.closing
                    }) else {
                        break;
                    };
                    if !active {
                        continue;
                    }
                    let client = gateway.clone();
                    let result = cx
                        .background_executor()
                        .spawn(async move { client.refresh() })
                        .await;
                    if this
                        .update_in(cx, |root, _, cx| {
                            if root.screen == Screen::Main {
                                if matches!(result, Ok(true)) {
                                    root.reload();
                                }
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        if let Some(fleet) = app.fleet().cloned() {
            cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(5)).await;
                    let Ok(active) = this.update_in(cx, |root, _, _| {
                        root.screen == Screen::Main && !root.closing
                    }) else {
                        break;
                    };
                    if !active {
                        continue;
                    }
                    let fleet = fleet.clone();
                    cx.background_executor()
                        .spawn(async move {
                            for (shop, _) in fleet.shops() {
                                fleet.refresh(&shop.site);
                            }
                        })
                        .await;
                    if this
                        .update_in(cx, |root, _, cx| {
                            if root.screen == Screen::Main {
                                root.reload();
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        // The frame timer: repaints while video changes, reopens tiles whose sub stream
        // wasn't found (stream lookups never start from a render), and marks devices whose
        // saved password video was refused.
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                let alive = this
                    .update_in(cx, |root, window, cx| {
                        root.retry_sub_streams_on_main(window, cx);
                        root.tick_playback(cx);
                        for image in root.rec.stale_thumbs.drain(..) {
                            let _ = window.drop_image(image);
                        }
                        root.run_tour(window, cx);
                        root.drain_alarms(cx);
                        root.end_orphan_talk(cx);
                        root.note_refusals();
                        let dirty = root.tiles.iter().any(|t| {
                            t.has_new_frame()
                                || (t.session.is_some() && t.state() != SessionState::Playing)
                        });
                        if dirty {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
        // Reading the zone can touch files (/etc/localtime): not on the UI thread.
        cx.spawn(async move |this, cx| {
            let zone = cx
                .background_executor()
                .spawn(async { workstation_timezone() })
                .await;
            let _ = this.update(cx, |root, _| root.local_tz = zone);
        })
        .detach();
        let search = input(cx, "Search cameras", false, "");
        cx.observe(&search, |_, _, cx| cx.notify()).detach();
        let login = LoginForm::new(cx);
        let weak_root = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            if let Some(root) = weak_root.upgrade() {
                root.update(cx, |root, cx| {
                    root.prepare_window_close(window, cx);
                });
            } else {
                crate::telemetry::begin_shutdown();
            }
            if cfg!(all(target_os = "windows", not(test))) {
                // Avoid DefWindowProcW(WM_CLOSE) destroying the HWND before GPUI drops
                // WindowsWindow (which calls RevokeDragDrop and DestroyWindow asynchronously).
                window.remove_window();
                return false;
            }
            true
        });
        let mut root = Self {
            screen: Screen::Login,
            bootstrap,
            status: None,
            login,
            sites: Vec::new(),
            devices: Vec::new(),
            channels: HashMap::new(),
            capabilities: HashMap::new(),
            device_health: HashMap::new(),
            device_checks: HashMap::new(),
            perms: Perms::default(),
            grid: GridSize::Four,
            tiles: (0..GridSize::Four.cells())
                .map(|_| Tile::default())
                .collect(),
            selected: 0,
            active_view: ActiveView::Free,
            free_view: None,
            drawer_open: true,
            drawer_tab: DrawerTab::Sites,
            inspector_open: false,
            attention_open: false,
            maximized_tile: None,
            account_menu_open: false,
            collapsed_devices: HashSet::new(),
            collapsed_groups: HashSet::new(),
            selected_row: None,
            rec: RecState::new(),
            page: Page::Live,
            health_form: crate::settings_ui::HealthForm::default(),
            show_recordings: false,
            admin: crate::users::UserAdmin::new(cx),
            audit: Vec::new(),
            groups: Vec::new(),
            layouts: Vec::new(),
            search,
            group_name: input(cx, "new group name", false, ""),
            layout_name: input(cx, "layout name", false, ""),
            layout_shared: false,
            editor: None,
            pending_restore: false,
            dialog: None,
            workspace_focus: cx.focus_handle(),
            dialog_focus: cx.focus_handle(),
            dialog_prev_focus: None,
            secrets_ok: true,
            session_gen: 0,
            refusals: Refusals::default(),
            last_site: None,
            task_gen: 0,
            local_tz: None,
            setup_checks: None,
            picker_open: false,
            tour: None,
            ptz_tile: None,
            audio_tile: None,
            talk: None,
            sync_playback: false,
            found: crate::device_tools::FoundDevices::default(),
            events: crate::events::EventsState::new(cx),
            alarms: crate::alarms::LiveAlarms::new(),
            palette: crate::palette::PaletteState::new(cx),
            fleet_ui: crate::fleet::FleetState::new(cx),
            audit_ui: crate::audit_ui::AuditState::new(cx),
            update: crate::update_ui::UpdateManager::new(),
            closing: false,
            app,
            data_dir,
            secrets,
        };
        if let Some(owner) = root.app.fleet().and(root.app.current_user()) {
            root.show_main(&owner, window, cx);
        } else {
            root.apply_remembered_login(true, window, cx);
        }
        root.start_startup_update_check(cx);
        root
    }

    /// Stops media pipelines, cancels background work, clears secrets, and suppresses benign
    /// GPUI Windows close logs before the native window is torn down.
    pub fn prepare_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.closing = true;
        if let Some(gateway) = self.app.remote() {
            self.alarms.stop();
            gateway.logout_before_close();
        }
        crate::telemetry::begin_shutdown();
        self.session_gen += 1;
        self.update.task_gen += 1;
        for t in &mut self.tiles {
            t.clear(window);
        }
        for image in self.rec.stale_thumbs.drain(..) {
            let _ = window.drop_image(image);
        }
        self.stop_talk();
        if let Some(c) = self.rec.export_cancel.take() {
            c.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        if let Some(p) = self.update.progress.take() {
            p.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.setup_checks = None;
        if let Some(dialog) = self.dialog.take() {
            dialog.forget_secrets(cx);
        }
    }

    /// A new generation number for a background task of a dialog (a connection test, a
    /// save, a removal). The task's result counts only while the dialog still waits for
    /// that number.
    pub fn next_gen(&mut self) -> u64 {
        self.task_gen += 1;
        self.task_gen
    }

    /// Shows `msg` in the status bar. The text never goes to telemetry: it can name sites,
    /// devices and addresses, so an error only logs a fixed code locally.
    pub fn set_status(&mut self, msg: impl Into<SharedString>, error: bool) {
        if error {
            crate::telemetry::status_error();
        }
        self.status = Some((msg.into(), error));
    }

    pub fn reload(&mut self) {
        match self.app.catalog() {
            Ok(catalog) => {
                self.sites = catalog.sites;
                self.devices = catalog.devices;
                self.channels = catalog.channels;
                self.capabilities = catalog.capabilities;
                self.device_health
                    .retain(|id, _| self.devices.iter().any(|d| &d.id == id));
                self.device_checks
                    .retain(|id, _| self.devices.iter().any(|d| &d.id == id));
                self.collapsed_devices
                    .retain(|id| self.devices.iter().any(|d| &d.id == id));
                // A password held back since before a sign-out still is: its row says so, and
                // Check connection opens Edit connection instead of sending a refused one
                // again (a lock is checked again).
                for d in &self.devices {
                    if let Some((problem, detail)) = self.refusals.held(&d.id) {
                        self.device_health.entry(d.id.clone()).or_insert_with(|| {
                            DeviceHealth::Failed {
                                problem: problem.clone(),
                                detail: detail.clone(),
                            }
                        });
                    }
                }
                self.reload_organize();
                if self
                    .events
                    .site
                    .as_ref()
                    .is_some_and(|sid| !self.sites.iter().any(|s| &s.id == sid))
                {
                    self.events.site = None;
                }
                if self
                    .fleet_ui
                    .site
                    .as_ref()
                    .is_some_and(|sid| !self.sites.iter().any(|s| &s.id == sid))
                {
                    self.fleet_ui.site = None;
                }
            }
            Err(e) => self.set_status(format!("Failed to load catalog: {e}"), true),
        }
        self.refresh_perms();
        self.sync_alarm_watchers();
        if self.page == Page::Audit
            && self.perms.view_audit
            && let Ok(events) = self.app.audit_events(300)
        {
            let prev_seq = self.audit.first().map(|e| e.seq);
            let next_seq = events.first().map(|e| e.seq);
            self.audit = events;
            if prev_seq != next_seq {
                self.audit_ui.chain = crate::audit_ui::ChainStatus::Unchecked;
            }
        }
    }

    /// Reads the permission flags the controls depend on (see [`Perms`]).
    pub fn refresh_perms(&mut self) {
        let app = &self.app;
        self.perms = Perms {
            manage_device: app.can(Action::ManageDevice),
            manage_users: app.can(Action::ManageUsers),
            view_audit: app.can(Action::ViewAudit),
            view_recording: self
                .channels
                .values()
                .flatten()
                .filter(|c| app.can_on_channel(&c.id, Action::ViewRecording))
                .map(|c| c.id.clone())
                .collect(),
            export: self
                .channels
                .values()
                .flatten()
                .filter(|c| app.can_on_channel(&c.id, Action::Export))
                .map(|c| c.id.clone())
                .collect(),
            snapshot: self
                .channels
                .values()
                .flatten()
                .filter(|c| app.can_on_channel(&c.id, Action::Snapshot))
                .map(|c| c.id.clone())
                .collect(),
            ptz: self
                .channels
                .values()
                .flatten()
                .filter(|c| app.can_on_channel(&c.id, Action::Ptz))
                .map(|c| c.id.clone())
                .collect(),
        };
    }

    /// Whether any camera is visible to the signed-in user.
    pub fn has_cameras(&self) -> bool {
        self.channels.values().any(|c| !c.is_empty())
    }

    /// Every visible camera in sidebar order: by site, then device, then channel.
    pub fn channels_in_sidebar_order(&self) -> Vec<Channel> {
        self.sites
            .iter()
            .flat_map(|s| self.devices.iter().filter(move |d| d.site_id == s.id))
            .flat_map(|d| self.channels.get(&d.id).into_iter().flatten())
            .cloned()
            .collect()
    }

    pub fn device_of(&self, channel: &vms_domain::ChannelId) -> Option<&Device> {
        let ch = self
            .channels
            .values()
            .flatten()
            .find(|c| &c.id == channel)?;
        self.devices.iter().find(|d| d.id == ch.device_id)
    }

    /// Checks this computer's password vault off the UI thread. Runs after an administrator signs
    /// in or explicitly re-checks in Settings.
    pub fn check_secrets(&mut self, verbose: bool, cx: &mut Context<Self>) {
        if !self.app.can_connect_devices() {
            return;
        }
        let app = self.app.clone();
        let session = self.session_gen;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { app.secrets_ok() })
                .await;
            if let Err(e) = &result {
                tracing::warn!(error = %e, "the password store failed its check");
            }
            let _ = this.update(cx, |root, cx| {
                if root.session_gen == session {
                    root.secrets_ok = result.is_ok();
                    if verbose {
                        if root.secrets_ok {
                            root.set_status("Password vault verified", false);
                        } else {
                            root.set_status(SECRETS_TITLE, true);
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The notice shown wherever device passwords are entered while the password store
    /// can't be used.
    pub fn secrets_notice(&self) -> Option<Div> {
        (!self.secrets_ok).then(|| notice(NoticeKind::Warn, SECRETS_TITLE, secrets_help()))
    }

    pub fn render_theme_toggle(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (path, tip) = match mode() {
            ThemeMode::Light => (crate::assets::ICON_MOON, "Switch to dark theme"),
            ThemeMode::Dark => (crate::assets::ICON_SUN, "Switch to light theme"),
        };
        icon_button("theme-toggle", path, tip)
            .size(px(32.))
            .bg(rgb(colors().card))
            .border_1()
            .border_color(hairline())
            .on_click(cx.listener(|this, _, _, cx| {
                if let Err(e) = toggle_mode() {
                    tracing::warn!(error = %e, "cannot save theme preference");
                    this.set_status("Theme changed, but the preference could not be saved", true);
                }
                cx.refresh_windows();
            }))
    }

    /// Clears active transient live tools (PTZ pad, tile audio, tour, two-way talk, digital zoom).
    pub fn reset_live_tools(&mut self) {
        self.ptz_tile = None;
        self.audio_tile = None;
        self.tour = None;
        self.stop_talk();
        for t in &mut self.tiles {
            t.zoom = 1;
            t.pan = (0.5, 0.5);
        }
    }

    /// Switches workspace pages consistently, enforcing RBAC and cleaning up live/page transients.
    pub fn switch_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if (page == Page::Users && !self.perms.manage_users)
            || (page == Page::Audit && !self.perms.view_audit)
            || (page == Page::Fleet && !self.app.can_connect_devices())
        {
            return;
        }
        self.account_menu_open = false;
        self.palette.open = false;
        if self.page == Page::Users && page != Page::Users {
            self.forget_new_password(cx);
        }
        if self.page == Page::Live && page != Page::Live {
            self.mute_active_audio(window, cx);
            if self.sync_playback {
                self.all_back_to_live(window, cx);
            }
            self.reset_live_tools();
            self.maximized_tile = None;
            self.attention_open = false;
            self.close_recordings(window, cx);
        }
        match page {
            Page::Users => self.open_users(cx),
            Page::Audit => match self.app.audit_events(300) {
                Ok(events) => {
                    self.audit = events;
                    self.page = Page::Audit;
                }
                Err(e) => {
                    self.set_status(e.to_string(), true);
                    return;
                }
            },
            Page::Events => {
                self.alarms.unseen = 0;
                self.page = Page::Events;
                self.load_alarm_history(false, cx);
            }
            Page::Settings => {
                if self.page != Page::Settings {
                    self.load_health_settings(cx);
                }
                self.page = Page::Settings;
            }
            _ => self.page = page,
        }
        cx.notify();
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (msg, err) = self
            .status
            .clone()
            .unwrap_or_else(|| ("Ready".into(), false));
        let can_manage_update = self.screen == Screen::Main && self.perms.manage_device;
        let version_btn = match &self.update.status {
            crate::update_ui::UpdateStatus::Available(rel)
            | crate::update_ui::UpdateStatus::DownloadedManual { release: rel, .. } => div()
                .id("status-update")
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(6.))
                .py(px(2.))
                .rounded(px(RADIUS_S))
                .bg(rgba((colors().accent << 8) | 0x24))
                .text_color(rgb(colors().accent_ink))
                .when(can_manage_update, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(rgba((colors().accent << 8) | 0x38)))
                        .tooltip(tooltip("Open software update"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_update_dialog(window, cx)),
                        )
                })
                .child(dot(colors().accent_ink))
                .child(format!("Update {} available", rel.tag))
                .into_any_element(),
            crate::update_ui::UpdateStatus::Downloading {
                downloaded, total, ..
            } => {
                let text = if *total > 0 {
                    let pct =
                        ((*downloaded as f64 / *total as f64) * 100.0).clamp(0.0, 100.0) as u32;
                    format!("Downloading update… {pct}%")
                } else {
                    "Downloading update…".to_string()
                };
                div()
                    .id("status-update")
                    .text_color(rgb(colors().accent_ink))
                    .when(can_manage_update, |d| {
                        d.cursor_pointer().on_click(
                            cx.listener(|this, _, window, cx| this.open_update_dialog(window, cx)),
                        )
                    })
                    .child(text)
                    .into_any_element()
            }
            crate::update_ui::UpdateStatus::Verifying { .. }
            | crate::update_ui::UpdateStatus::Installing { .. } => div()
                .id("status-update")
                .text_color(rgb(colors().accent_ink))
                .when(can_manage_update, |d| {
                    d.cursor_pointer().on_click(
                        cx.listener(|this, _, window, cx| this.open_update_dialog(window, cx)),
                    )
                })
                .child("Updating…")
                .into_any_element(),
            crate::update_ui::UpdateStatus::Checking => div()
                .id("status-update")
                .text_color(rgb(colors().text_2))
                .when(can_manage_update, |d| {
                    d.cursor_pointer().on_click(
                        cx.listener(|this, _, window, cx| this.open_update_dialog(window, cx)),
                    )
                })
                .child("Checking updates…")
                .into_any_element(),
            _ => div()
                .id("status-update")
                .font_family(MONO)
                .text_color(rgb(colors().muted))
                .when(can_manage_update, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.text_color(rgb(colors().text)))
                        .tooltip(tooltip("Check for updates"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_update_dialog(window, cx)),
                        )
                })
                .child(self.update.current.display.clone())
                .into_any_element(),
        };
        div()
            .flex_none()
            .h(px(28.))
            .px(px(16.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.))
            .bg(rgb(colors().bg_deep))
            .border_t_1()
            .border_color(hairline())
            .text_size(px(12.))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .overflow_hidden()
                    .text_color(rgb(if err {
                        colors().danger
                    } else {
                        colors().text_2
                    }))
                    .when(err, |d| d.child(dot(colors().danger)))
                    .child(div().clip_line().child(msg)),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_color(rgb(colors().muted))
                    // Where passwords are kept only matters when it fails.
                    .when(!self.secrets_ok, |d| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_color(rgb(colors().warn))
                                .child(dot(colors().warn))
                                .child("Passwords can't be saved"),
                        )
                        .child(div().w(px(1.)).h(px(12.)).bg(hairline()))
                    })
                    .child(version_btn),
            )
    }
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for t in &mut self.tiles {
            t.refresh(window);
        }
        if self.screen == Screen::Main && self.app.current_user().is_none() {
            self.logout(window, cx);
            self.login.notice = Some("Your session ended. Sign in again.".into());
        }
        if self.pending_restore && self.screen == Screen::Main {
            self.pending_restore = false;
            self.restore_last_view(window, cx);
        }
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .when(self.screen == Screen::Main, |d| {
                d.track_focus(&self.workspace_focus)
                    .key_context("Workspace")
                    .on_action(
                        cx.listener(|this, _: &crate::palette::OpenPalette, window, cx| {
                            this.open_palette(window, cx)
                        }),
                    )
                    .on_action(
                        cx.listener(|this, _: &crate::palette::CloseOverlay, window, cx| {
                            this.handle_escape(window, cx)
                        }),
                    )
                    .on_action(cx.listener(
                        |this, _: &crate::palette::OpenShortcuts, window, cx| {
                            this.open_shortcuts_dialog(window, cx)
                        },
                    ))
            })
            .bg(rgb(colors().bg))
            .text_color(rgb(colors().text))
            .text_size(px(13.))
            .font_family(FONT)
            .child(
                div()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .when(self.screen == Screen::Login, |d| {
                        d.child(self.render_login(window, cx))
                    })
                    .when(self.screen == Screen::Main, |d| {
                        d.child(self.render_main(window, cx))
                    }),
            )
            .child(self.render_status(cx))
            .when(self.screen == Screen::Main, |d| {
                d.children(self.render_alarm_toasts(cx))
                    .children(self.render_account_menu(cx))
                    .children(self.render_palette(cx))
            })
            .children(self.render_dialog(cx))
    }
}
