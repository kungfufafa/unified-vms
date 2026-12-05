use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_application::AppService;
use vms_domain::{
    CameraGroup, Channel, Device, DeviceId, GridSize, RecordingSpan, SavedLayout, SessionState,
    Site, TimeRange, Vendor,
};
use vms_storage::AuditEvent;

use crate::organize::ChannelEditor;
use crate::text_input::TextInput;
use crate::theme::*;
use crate::tile::Tile;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Login,
    Main,
}

pub struct DeviceForm {
    pub open: bool,
    pub vendor: Vendor,
    pub https: bool,
    pub site_name: Entity<TextInput>,
    pub site_tz: Entity<TextInput>,
    pub name: Entity<TextInput>,
    pub host: Entity<TextInput>,
    pub http_port: Entity<TextInput>,
    pub rtsp_port: Entity<TextInput>,
    pub user: Entity<TextInput>,
    pub pass: Entity<TextInput>,
}

#[derive(Default)]
pub struct RecState {
    pub hours: i64,
    pub spans: Vec<RecordingSpan>,
    pub range: Option<TimeRange>,
    pub busy: bool,
    pub note: Option<String>,
    /// Channel the current results belong to.
    pub channel: Option<vms_domain::ChannelId>,
    /// Clip start marked by the last timeline seek / play.
    pub mark: Option<chrono::DateTime<chrono::Utc>>,
    pub clip_secs: i64,
    /// Cancel flag of the running export, if any.
    pub export_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl RecState {
    pub fn new() -> Self {
        Self {
            hours: 6,
            clip_secs: 60,
            ..Self::default()
        }
    }
}

pub struct Root {
    pub app: Arc<AppService>,
    pub screen: Screen,
    pub bootstrap: bool,
    pub status: Option<(SharedString, bool)>,
    pub login_user: Entity<TextInput>,
    pub login_pass: Entity<TextInput>,
    pub login_display: Entity<TextInput>,
    pub sites: Vec<Site>,
    pub devices: Vec<Device>,
    pub channels: HashMap<DeviceId, Vec<Channel>>,
    pub grid: GridSize,
    pub tiles: Vec<Tile>,
    pub selected: usize,
    pub form: DeviceForm,
    pub rec: RecState,
    pub show_audit: bool,
    pub show_users: bool,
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
}

fn input(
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
    pub fn new(app: Arc<AppService>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let bootstrap = app.needs_bootstrap().unwrap_or(false);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                let alive = this
                    .update(cx, |root, cx| {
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
        let form = DeviceForm {
            open: false,
            vendor: Vendor::Hikvision,
            https: false,
            site_name: input(cx, "e.g. Jakarta HQ", false, ""),
            site_tz: input(cx, "Asia/Jakarta", false, "Asia/Jakarta"),
            name: input(cx, "e.g. NVR Lobby", false, ""),
            host: input(cx, "192.168.1.64", false, ""),
            http_port: input(cx, "80", false, "80"),
            rtsp_port: input(cx, "554", false, "554"),
            user: input(cx, "username", false, ""),
            pass: input(cx, "password", true, ""),
        };
        let search = input(cx, "Search cameras", false, "");
        cx.observe(&search, |_, _, cx| cx.notify()).detach();
        Self {
            screen: Screen::Login,
            bootstrap,
            status: None,
            login_user: input(cx, "username", false, ""),
            login_pass: input(cx, "password", true, ""),
            login_display: input(cx, "display name", false, ""),
            sites: Vec::new(),
            devices: Vec::new(),
            channels: HashMap::new(),
            grid: GridSize::Four,
            tiles: (0..GridSize::Four.cells())
                .map(|_| Tile::default())
                .collect(),
            selected: 0,
            form,
            rec: RecState::new(),
            show_audit: false,
            show_users: false,
            admin: crate::users::UserAdmin {
                users: Vec::new(),
                edit: None,
                new_name: input(cx, "username", false, ""),
                new_display: input(cx, "display name", false, ""),
                new_pass: input(cx, "password", true, ""),
                new_role: vms_domain::Role::Operator,
            },
            audit: Vec::new(),
            groups: Vec::new(),
            layouts: Vec::new(),
            search,
            group_name: input(cx, "new group name", false, ""),
            layout_name: input(cx, "layout name", false, ""),
            layout_shared: false,
            editor: None,
            pending_restore: false,
            app,
        }
    }

    pub fn set_status(&mut self, msg: impl Into<SharedString>, error: bool) {
        let msg = msg.into();
        if error {
            tracing::warn!("{msg}");
        }
        self.status = Some((msg, error));
    }

    pub fn reload(&mut self) {
        let result = (|| {
            let sites = self.app.sites()?;
            let devices = self.app.devices(None)?;
            let mut channels = HashMap::new();
            for d in &devices {
                channels.insert(d.id.clone(), self.app.channels(&d.id)?);
            }
            Ok::<_, vms_domain::VmsError>((sites, devices, channels))
        })();
        match result {
            Ok((s, d, c)) => {
                self.sites = s;
                self.devices = d;
                self.channels = c;
                self.reload_organize();
            }
            Err(e) => self.set_status(format!("Failed to load catalog: {e}"), true),
        }
    }

    fn render_status(&self) -> impl IntoElement {
        let (msg, err) = self
            .status
            .clone()
            .unwrap_or_else(|| ("Ready".into(), false));
        div()
            .h(px(26.))
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .bg(rgb(PANEL))
            .border_t_1()
            .border_color(rgb(BORDER))
            .text_xs()
            .child(
                div()
                    .text_color(rgb(if err { DANGER } else { MUTED }))
                    .child(msg),
            )
            .child(
                div()
                    .text_color(rgb(MUTED))
                    .child(format!("secrets: {}", self.app.secret_backend())),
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
            self.set_status("Session ended: account disabled or removed", true);
        }
        if self.pending_restore && self.screen == Screen::Main {
            self.pending_restore = false;
            self.restore_last_view(window, cx);
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .font_family("Segoe UI")
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .when(self.screen == Screen::Login, |d| {
                        d.child(self.render_login(cx))
                    })
                    .when(self.screen == Screen::Main, |d| {
                        d.child(self.render_main(cx))
                    }),
            )
            .child(self.render_status())
    }
}
