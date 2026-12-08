use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_application::{AppService, ProbeResult};
use vms_domain::{Channel, Device, DeviceId, DeviceProblem, GridSize, Vendor, VmsResult};
use vms_media::AuthRefusal;

use crate::device_rules::{BRANDS, CheckOutcome, check_outcome, reopen_after_check};
use crate::location_rules::SidebarTab;
use crate::problem_text::{error_line, problem_text};
use crate::root::{DeviceHealth, Page, Root, SidebarRow};
use crate::theme::*;

/// Widest the time zone next to a site's name gets before it is cut short.
const TZ_MAX_W: f32 = 112.;

/// Below this height the sidebar scrolls as a whole to make room for the camera list.
const SHORT_WINDOW_HEIGHT: f32 = 440.;
/// Below this width, stack the recording controls beneath the focused camera.
const RECORDINGS_COMPACT_WIDTH: f32 = 1080.;

/// Checks a device with its saved password. A wrong password also returns the username it
/// was refused for, to count it. Talks to the device and the password store: call it off the
/// UI thread.
pub fn probe_counting_refusal(
    app: &AppService,
    id: &DeviceId,
) -> (VmsResult<ProbeResult>, Option<String>) {
    let result = app.probe_device(id);
    let wrong = matches!(
        check_outcome(&result),
        CheckOutcome::Refused(DeviceProblem::CredentialsRejected { .. })
    );
    let user = if wrong {
        app.device_username(id).ok().flatten()
    } else {
        None
    };
    (result, user)
}

/// A sidebar row's background follows the navigation selection color.
fn row_bg(selected: bool) -> u32 {
    if selected {
        colors().selected
    } else {
        colors().bg_deep
    }
}

impl Root {
    /// Health counters for the cameras on screen (PRD dashboard). A dot only takes its color
    /// when the count is above zero, so a calm grid reads calm.
    fn render_health(&self) -> Div {
        use vms_domain::SessionState as S;
        let (mut live, mut playback, mut waiting, mut offline) = (0, 0, 0, 0);
        for t in self.tiles.iter().filter(|t| t.channel.is_some()) {
            match t.display_state() {
                S::Playing | S::Paused if t.playback.is_some() => playback += 1,
                S::Playing | S::Paused => live += 1,
                S::Offline { .. } => offline += 1,
                S::Idle => {}
                _ => waiting += 1,
            }
        }
        let stat = |n: usize, color: u32, what: &'static str| {
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(dot(if n > 0 { color } else { colors().raised }))
                .child(
                    div()
                        .font_family(MONO)
                        .text_color(rgb(if n > 0 { colors().text } else { colors().muted }))
                        .child(n.to_string()),
                )
                .child(div().text_color(rgb(colors().muted)).child(what))
        };
        div()
            .flex_none()
            .max_w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(16.))
            .text_size(px(12.))
            .child(stat(live, colors().ok, "live"))
            .when(playback > 0, |d| {
                d.child(stat(playback, colors().accent_ink, "playback"))
            })
            .when(waiting > 0, |d| {
                d.child(stat(waiting, colors().warn, "connecting"))
            })
            .when(offline > 0, |d| {
                d.child(stat(offline, colors().danger, "offline"))
            })
    }

    pub fn render_main(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.page {
            Page::Users if !self.perms.manage_users => {
                self.forget_new_password(cx);
                self.page = Page::Live;
            }
            Page::Audit if !self.perms.view_audit => self.page = Page::Live,
            _ => {}
        }
        let nav = |id, path, label, page| nav_tab(id, path, label, self.page == page);
        let header = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(12.))
            .gap_y(px(4.))
            .px(px(12.))
            .py(px(6.))
            .bg(rgb(colors().card))
            .border_b_1()
            .border_color(hairline())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(img(crate::assets::LOGO).size(px(24.)).flex_none())
                    .child("Unified VMS"),
            )
            .child(
                nav(
                    "nav-live",
                    crate::assets::ICON_VIDEO,
                    "Live view",
                    Page::Live,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    if this.page == Page::Users {
                        this.forget_new_password(cx);
                    }
                    this.close_recordings(window, cx);
                    this.page = Page::Live;
                    cx.notify();
                })),
            )
            .child(
                nav_tab(
                    "nav-events",
                    crate::assets::ICON_BELL,
                    if self.alarms.unseen > 0 {
                        format!("Events ({})", self.alarms.unseen)
                    } else {
                        "Events".to_string()
                    },
                    self.page == Page::Events,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    if this.page == Page::Users {
                        this.forget_new_password(cx);
                    }
                    this.close_recordings(window, cx);
                    this.page = Page::Events;
                    this.alarms.unseen = 0;
                    cx.notify();
                })),
            )
            .when(self.perms.manage_users, |d| {
                d.child(
                    nav("nav-users", crate::assets::ICON_USERS, "Users", Page::Users).on_click(
                        cx.listener(|this, _, _, cx| {
                            if this.page != Page::Users {
                                this.open_users(cx);
                                cx.notify();
                            }
                        }),
                    ),
                )
            })
            .when(self.perms.view_audit, |d| {
                d.child(
                    nav(
                        "nav-audit",
                        crate::assets::ICON_AUDIT,
                        "Audit log",
                        Page::Audit,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.open_audit(cx))),
                )
            })
            .child(div().flex_1())
            .children(self.render_export_cancel(cx))
            .child(self.render_theme_toggle(cx));
        let content = match self.page {
            Page::Live => self.render_live(window, cx).into_any_element(),
            Page::Users | Page::Audit | Page::Events => div()
                .id(("admin-page", usize::from(self.page == Page::Audit)))
                .size_full()
                .overflow_y_scroll()
                .p(px(20.))
                .bg(rgb(colors().card))
                .child(div().max_w(px(900.)).mx_auto().child(match self.page {
                    Page::Users => self.render_users(cx),
                    Page::Events => self.render_events(cx),
                    _ => self.render_audit(),
                }))
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(div().flex_1().min_h_0().overflow_hidden().child(content))
    }

    fn render_live(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cameras = self.has_cameras();
        let compact = window.viewport_size().width < px(RECORDINGS_COMPACT_WIDTH);
        if let Some(recordings) = self.render_recordings(compact, cx) {
            // The recording dock sits under the video, as wide as the window.
            return div()
                .size_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .flex()
                        .child(self.render_tile(self.selected, &[], false, cx)),
                )
                .child(recordings);
        }
        let grid_icon = |g: GridSize| match g {
            GridSize::One => (crate::assets::ICON_GRID_1, "1×1 (1 camera)"),
            GridSize::Four => (crate::assets::ICON_GRID_4, "2×2 (4 cameras)"),
            GridSize::Nine => (crate::assets::ICON_GRID_9, "3×3 (9 cameras)"),
            GridSize::Sixteen => (crate::assets::ICON_GRID_16, "4×4 (16 cameras)"),
        };
        let top = div()
            .flex_none()
            .px(px(12.))
            .py(px(6.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(16.))
            .gap_y(px(8.))
            .bg(rgb(colors().card))
            .border_b_1()
            .border_color(hairline())
            .child(self.render_health())
            .child(div().flex_1())
            .child(segmented().flex_none().children(GridSize::ALL.map(|g| {
                let (path, tip) = grid_icon(g);
                let on = self.grid == g;
                div()
                    .id(("grid", g.cells()))
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(RADIUS))
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(colors().hover)))
                    .when(!on, |d| d.hover(|s| s.bg(rgb(colors().hover))))
                    .tooltip(tooltip(tip))
                    .child(icon(path).text_color(rgb(if on {
                        colors().text
                    } else {
                        colors().muted
                    })))
                    .on_click(cx.listener(move |this, _, window, cx| this.set_grid(g, window, cx)))
            })));
        let center = if self.devices.is_empty() {
            self.render_empty(cx).into_any_element()
        } else {
            self.render_grid(cx).into_any_element()
        };
        div()
            .size_full()
            .flex()
            .child(self.render_sidebar(window.viewport_size().height < px(SHORT_WINDOW_HEIGHT), cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .border_l_1()
                    .border_color(hairline())
                    .bg(rgb(colors().card))
                    .overflow_hidden()
                    .when(cameras, |d| d.child(top))
                    .child(div().flex_1().min_h_0().flex().child(center)),
            )
    }

    fn open_audit(&mut self, cx: &mut Context<Self>) {
        match self.app.audit_events(300) {
            Ok(events) => {
                if self.page == Page::Users {
                    self.forget_new_password(cx);
                }
                self.audit = events;
                self.page = Page::Audit;
            }
            Err(e) => self.set_status(e.to_string(), true),
        }
        cx.notify();
    }

    /// The grid area while there are no devices: the welcome card for administrators,
    /// a note for everyone else.
    fn render_empty(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let admin = self.perms.manage_device;
        let content = if admin {
            div()
                .w(px(480.))
                .flex()
                .flex_col()
                .gap(px(20.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_size(px(18.))
                                .font_weight(FontWeight::MEDIUM)
                                .child("Add your first recorder or camera"),
                        )
                        .child(hint("Choose your camera or recorder brand")),
                )
                .children(self.secrets_notice())
                .child(div().flex().flex_col().gap(px(8.)).children(BRANDS.map(
                    |(vendor, what)| {
                        brand_card(
                            SharedString::from(format!("brand-{}", vendor.as_str())),
                            vendor.label(),
                            what,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.open_add_device(Some(vendor), window, cx)
                            },
                        ))
                    },
                )))
                .child(div().flex().child(
                    text_button("import-setup", "Import a setup file").on_click(
                        cx.listener(|this, _, window, cx| this.open_import_setup(window, cx)),
                    ),
                ))
        } else {
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(15.))
                        .font_weight(FontWeight::MEDIUM)
                        .child("No cameras yet"),
                )
                .child(hint("Ask an administrator to give you access to cameras"))
        };
        div()
            .id("empty")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .p(px(32.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .bg(rgb(colors().card))
            .child(content)
    }

    /// Selects a sidebar row so its actions stay visible; selecting it again clears it.
    fn select_row(&mut self, row: SidebarRow, cx: &mut Context<Self>) {
        self.selected_row = if self.selected_row.as_ref() == Some(&row) {
            None
        } else {
            Some(row)
        };
        cx.notify();
    }

    /// The buttons of a row's actions, on the row's own background.
    fn row_actions(bg: u32) -> Div {
        div()
            .h_full()
            .flex()
            .items_center()
            .gap(px(2.))
            .rounded_r(px(RADIUS))
            .bg(rgb(bg))
    }

    /// `actions` over the right end of a row, `right` from its edge: always shown on the
    /// selected row, else only while the row is hovered. They take no room of their own, so
    /// the name and the second line keep the whole width while the actions are hidden; a
    /// short fade leads into them. `bg` is the row's background while they show.
    fn action_overlay(
        group: SharedString,
        selected: bool,
        bg: u32,
        right: f32,
        actions: Div,
    ) -> Div {
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .right(px(right))
            .flex()
            .when(!selected, |d| {
                d.invisible().group_hover(group, |s| s.visible())
            })
            .child(div().w(px(16.)).h_full().bg(linear_gradient(
                90.,
                linear_color_stop(rgba(bg << 8), 0.),
                linear_color_stop(rgb(bg), 1.),
            )))
            .child(actions)
    }

    /// Status dot of a device's last connection check, for administrators. A red or amber
    /// dot opens Edit connection with what the check found.
    fn health_dot(&self, dev: &Device, cx: &mut Context<Self>) -> AnyElement {
        let id = SharedString::from(format!("health-{}", dev.id));
        let did = dev.id.clone();
        let open_edit = cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            this.open_edit_device(&did, false, window, cx)
        });
        match self.device_health.get(&dev.id) {
            Some(DeviceHealth::Checking) => div()
                .flex_none()
                .size(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .child(icon(crate::assets::ICON_LOADER))
                .into_any_element(),
            Some(DeviceHealth::Ok) => status_dot(id, colors().ok)
                .tooltip(tooltip("Connected"))
                .into_any_element(),
            Some(DeviceHealth::Warn(_)) => status_dot(id, colors().warn)
                .cursor_pointer()
                .tooltip(tooltip("Connected. Live video may not work"))
                .on_click(open_edit)
                .into_any_element(),
            Some(DeviceHealth::Failed { problem, .. }) => {
                let (title, _) =
                    problem_text(problem, dev.vendor, &dev.host, dev.http_port, dev.rtsp_port);
                status_dot(id, colors().danger)
                    .cursor_pointer()
                    .tooltip(tooltip(title))
                    .on_click(open_edit)
                    .into_any_element()
            }
            None => status_dot(id, colors().muted)
                .tooltip(tooltip("Not checked"))
                .into_any_element(),
        }
    }

    /// Whether a device needs its password entered: none is saved, or the saved one is gone.
    fn needs_password(&self, dev: &Device) -> bool {
        dev.vendor != Vendor::GenericRtsp
            && (dev.credential_ref.is_none()
                || matches!(
                    self.device_health.get(&dev.id),
                    Some(DeviceHealth::Failed {
                        problem: DeviceProblem::PasswordMissing,
                        ..
                    })
                ))
    }

    fn render_sidebar(&self, short_window: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let admin = self.perms.manage_device;
        let cameras = self.has_cameras();
        let q = self.search.read(cx).text().trim().to_lowercase();
        let hit = |s: &str| q.is_empty() || s.to_lowercase().contains(&q);
        let on_screen: Vec<_> = self
            .tiles
            .iter()
            .filter_map(|t| t.channel.as_ref().map(|(id, _)| id.clone()))
            .collect();
        let mut list = div().flex().flex_col().gap(px(2.));
        let mut any = false;
        for site in &self.sites {
            let site_hit = hit(&site.name);
            let site_devices = self.devices.iter().filter(|d| d.site_id == site.id).count();
            let shown: Vec<(&Device, Vec<&Channel>)> = self
                .devices
                .iter()
                .filter(|d| d.site_id == site.id)
                .map(|d| {
                    let all = self.channels.get(&d.id).map(Vec::as_slice).unwrap_or(&[]);
                    let dev_hit = site_hit || hit(&d.name);
                    (d, all.iter().filter(|c| dev_hit || hit(&c.name)).collect())
                })
                .filter(|(d, chans): &(&Device, Vec<&Channel>)| {
                    site_hit || hit(&d.name) || !chans.is_empty()
                })
                .collect();
            if !q.is_empty() && shown.is_empty() {
                continue;
            }
            let first = !any;
            any = true;
            let site_row = SidebarRow::Site(site.id.clone());
            let selected = self.selected_row.as_ref() == Some(&site_row);
            let group = SharedString::from(format!("site-{}", site.id));
            let (edit, remove) = (site.clone(), site.clone());
            // Site: a section label, closer to its own devices than to the site above.
            list = list.child(
                div()
                    .id(group.clone())
                    .group(group.clone())
                    .relative()
                    .h(px(28.))
                    .mt(px(if first { 0. } else { 16. }))
                    .px(px(8.))
                    .pr(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(RADIUS))
                    .when(selected, |d| d.bg(rgb(colors().selected)))
                    .child(icon(crate::assets::ICON_SITE))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors().text_2))
                            .child(site.name.clone()),
                    )
                    // A long zone gives way to the site's name.
                    .child(
                        hint(site.timezone.clone())
                            .flex_shrink()
                            .min_w_0()
                            .max_w(px(TZ_MAX_W))
                            .truncate(),
                    )
                    .when(admin, |d| {
                        d.cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select_row(site_row.clone(), cx)
                            }))
                            .child(Self::action_overlay(
                                group.clone(),
                                selected,
                                row_bg(selected),
                                2.,
                                Self::row_actions(row_bg(selected))
                                    .child(
                                        icon_button(
                                            SharedString::from(format!("site-edit-{}", site.id)),
                                            crate::assets::ICON_SETTINGS,
                                            "Edit site",
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.open_edit_site(edit.clone(), window, cx)
                                            }),
                                        ),
                                    )
                                    .when(site_devices == 0, |d| {
                                        d.child(
                                            icon_button(
                                                SharedString::from(format!(
                                                    "site-remove-{}",
                                                    site.id
                                                )),
                                                crate::assets::ICON_TRASH,
                                                "Remove site",
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    cx.stop_propagation();
                                                    this.open_remove_site(
                                                        remove.clone(),
                                                        window,
                                                        cx,
                                                    )
                                                }),
                                            ),
                                        )
                                    }),
                            ))
                    }),
            );
            for (dev, chans) in shown {
                let total_ch = self.channels.get(&dev.id).map_or(0, Vec::len);
                let collapsed = q.is_empty() && self.collapsed_devices.contains(&dev.id);
                list = list.child(self.render_device_row(dev, admin, collapsed, total_ch, cx));
                if collapsed {
                    continue;
                }
                for ch in chans {
                    let c = ch.clone();
                    let e = ch.clone();
                    let shown_now = on_screen.contains(&ch.id);
                    let group = SharedString::from(format!("ch-{}", ch.id));
                    list = list.child(
                        row(group.clone())
                            .group(group.clone())
                            .relative()
                            .pl(px(32.))
                            .pr(px(2.))
                            .child(
                                icon(crate::assets::ICON_VIDEO).text_color(rgb(if shown_now {
                                    colors().accent_ink
                                } else {
                                    colors().muted
                                })),
                            )
                            // A set width (the row's 208 less its padding, icon and gap), so a
                            // long name ends in an ellipsis.
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(150.))
                                    .truncate()
                                    .text_color(rgb(if shown_now {
                                        colors().text
                                    } else {
                                        colors().text_2
                                    }))
                                    .child(ch.name.clone()),
                            )
                            // The pencil shows while the row is hovered, on the hover surface.
                            .when(admin, |d| {
                                d.child(Self::action_overlay(
                                    group,
                                    false,
                                    colors().raised,
                                    2.,
                                    Self::row_actions(colors().raised).child(
                                        icon_button(
                                            SharedString::from(format!("edit-{}", ch.id)),
                                            crate::assets::ICON_PENCIL,
                                            "Edit camera",
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.open_editor(e.clone(), cx)
                                            }),
                                        ),
                                    ),
                                ))
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.assign_channel(&c, window, cx)
                            })),
                    );
                }
            }
        }
        if !q.is_empty() && !any {
            list = list.child(div().px(px(8.)).child(hint("No cameras match")));
        } else if self.devices.is_empty() {
            list = list.child(
                div()
                    .px(px(8.))
                    .pt(px(if any { 8. } else { 0. }))
                    .child(hint(if admin {
                        "No devices yet"
                    } else {
                        "No cameras yet"
                    })),
            );
        }
        div()
            .id("sidebar")
            .w(px(224.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(colors().bg_deep))
            .when(short_window, |d| d.overflow_y_scroll())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .p(px(16.))
                    .pb(px(12.))
                    .border_t_1()
                    .border_color(hairline())
                    .child(
                        div()
                            .h(px(28.))
                            .flex()
                            .items_center()
                            .child(heading("Cameras")),
                    )
                    .when(cameras, |d| d.child(self.search.clone()))
                    .when(cameras, |d| {
                        let loc_label = if self.groups.is_empty() {
                            "Locations".to_string()
                        } else {
                            format!("Locations ({})", self.groups.len())
                        };
                        d.child(
                            segmented()
                                .w_full()
                                .child(
                                    toggle(
                                        "side-tab-devices",
                                        "Devices",
                                        self.sidebar_tab == SidebarTab::Devices,
                                    )
                                    .flex_1()
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.sidebar_tab = SidebarTab::Devices;
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    toggle(
                                        "side-tab-locations",
                                        loc_label,
                                        self.sidebar_tab == SidebarTab::Locations,
                                    )
                                    .flex_1()
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.sidebar_tab = SidebarTab::Locations;
                                            cx.notify();
                                        },
                                    )),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .id("tree")
                    .when(short_window, |d| d.flex_none())
                    .when(!short_window, |d| d.flex_1().min_h_0().overflow_y_scroll())
                    .px(px(8.))
                    .pb(px(16.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .when_some(self.render_editor(cx), |d, e| d.child(e))
                    .map(|d| {
                        if cameras && self.sidebar_tab == SidebarTab::Locations {
                            d.child(self.render_locations_sidebar(&q, cx))
                        } else {
                            d.child(list)
                        }
                    }),
            )
            .when(admin, |d| {
                d.child(
                    div()
                        .flex_none()
                        .p(px(12.))
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .border_t_1()
                        .border_color(hairline())
                        .child(
                            icon_label_button("add-device", crate::assets::ICON_PLUS, "Add device")
                                .w_full()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_add_device(None, window, cx)
                                })),
                        )
                        .child(
                            nav_item("setup-file", crate::assets::ICON_SETUP, "Setup file", false)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_setup_chooser(window, cx)
                                })),
                        ),
                )
            })
            .when_some(self.app.current_user(), |d, user| {
                d.child(
                    div()
                        .flex_none()
                        .m(px(12.))
                        .mt_0()
                        .p(px(12.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .rounded(px(RADIUS_L))
                        .border_1()
                        .border_color(hairline())
                        .bg(rgb(colors().card))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(div().truncate().child(user.display_name))
                                .child(hint(user.role.label())),
                        )
                        .child(
                            icon_button("logout", crate::assets::ICON_LOG_OUT, "Sign out")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.logout(window, cx)),
                                ),
                        ),
                )
            })
    }

    fn render_device_row(
        &self,
        dev: &Device,
        admin: bool,
        collapsed: bool,
        camera_count: usize,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let dev_row = SidebarRow::Device(dev.id.clone());
        let selected = self.selected_row.as_ref() == Some(&dev_row);
        let group = SharedString::from(format!("dev-{}", dev.id));
        // Generic RTSP devices have no connection form: only Remove (and the camera pencil).
        let generic = dev.vendor == Vendor::GenericRtsp;
        let action = |what: &str| SharedString::from(format!("{what}-{}", dev.id));
        let (check, edit, remove, password, collapse_id) = (
            dev.id.clone(),
            dev.id.clone(),
            dev.id.clone(),
            dev.id.clone(),
            dev.id.clone(),
        );
        let second_line = if admin && self.needs_password(dev) {
            div()
                .id(action("password"))
                .truncate()
                .text_size(px(12.))
                .line_height(px(16.))
                .text_color(rgb(colors().warn))
                .cursor_pointer()
                .hover(|s| s.underline())
                .child("No password · Enter password")
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.open_edit_device(&password, true, window, cx)
                }))
                .into_any_element()
        } else {
            let suffix = if collapsed && camera_count > 0 {
                format!(
                    " · {camera_count} {}",
                    if camera_count == 1 { "cam" } else { "cams" }
                )
            } else {
                String::new()
            };
            hint(format!(
                "{} · {}{}",
                dev.vendor.label(),
                dev.kind.label(),
                suffix
            ))
            .truncate()
            .into_any_element()
        };
        div()
            .id(group.clone())
            .group(group.clone())
            .relative()
            .h(px(40.))
            .px(px(4.))
            .pr(px(2.))
            .flex()
            .items_center()
            .gap(px(4.))
            .rounded(px(RADIUS))
            .when(selected, |d| d.bg(rgb(colors().selected)))
            .child(
                icon_button(
                    action("collapse"),
                    if collapsed {
                        crate::assets::ICON_CHEVRON_RIGHT
                    } else {
                        crate::assets::ICON_CHEVRON_DOWN
                    },
                    if collapsed {
                        "Expand cameras"
                    } else {
                        "Collapse cameras"
                    },
                )
                .size(px(24.))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    if !this.collapsed_devices.remove(&collapse_id) {
                        this.collapsed_devices.insert(collapse_id.clone());
                    }
                    cx.notify();
                })),
            )
            .child(icon(crate::assets::ICON_DEVICE))
            // A set width, so long names end in an ellipsis (see `one_line`): the row's 202
            // less the chevron, the icon, the gaps and, where it shows, the status dot.
            .child(
                div()
                    .flex_none()
                    .w(px(if admin && !generic { 134. } else { 154. }))
                    .flex()
                    .flex_col()
                    .child(one_line(dev.name.clone()))
                    .child(second_line),
            )
            .when(admin, |d| {
                d.cursor_pointer()
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.select_row(dev_row.clone(), cx)),
                    )
                    .child(Self::action_overlay(
                        group,
                        selected,
                        row_bg(selected),
                        // Left of the status dot (16 and the gap of 8), which stays visible.
                        if generic { 2. } else { 26. },
                        Self::row_actions(row_bg(selected))
                            .when(!generic, |d| {
                                d.child(
                                    icon_button(
                                        action("check"),
                                        crate::assets::ICON_PROBE,
                                        "Check connection",
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.check_connection(&check, window, cx)
                                        },
                                    )),
                                )
                                .child(
                                    icon_button(
                                        action("edit"),
                                        crate::assets::ICON_SETTINGS,
                                        "Edit connection",
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.open_edit_device(&edit, false, window, cx)
                                        },
                                    )),
                                )
                            })
                            .child(
                                icon_button(
                                    action("remove"),
                                    crate::assets::ICON_TRASH,
                                    "Remove device",
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.open_remove_device(&remove, window, cx)
                                    },
                                )),
                            ),
                    ))
                    .when(!generic, |d| d.child(self.health_dot(dev, cx)))
            })
    }

    /// Checks the device's connection with its saved password and refreshes its cameras
    /// (administrators). A refused password is counted for the lockout lines and held back
    /// from video, searches and exports; a check that passes lets it go out again and reopens
    /// the device's refused tiles, and the tiles an edit's failed live video check stopped
    /// when this check's passed. Saving new connection values or removing the device
    /// meanwhile drops the result.
    pub fn probe(&mut self, id: DeviceId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dev) = self.devices.iter().find(|d| d.id == id).cloned() else {
            return;
        };
        // One check per device at a time: a second click doesn't send the password again.
        if self.device_health.get(&id) == Some(&DeviceHealth::Checking) {
            return;
        }
        let generation = self.next_gen();
        self.device_checks.insert(id.clone(), generation);
        self.device_health
            .insert(id.clone(), DeviceHealth::Checking);
        self.set_status(format!("Checking {}…", dev.name), false);
        let app = self.app.clone();
        let session = self.session_gen;
        cx.spawn_in(window, async move |this, cx| {
            let (res, refused_user) = cx
                .background_executor()
                .spawn(async move { probe_counting_refusal(&app, &id) })
                .await;
            let _ = this.update_in(cx, |root, window, cx| {
                let signed_out = root.session_gen != session;
                let current = signed_out || root.device_checks.get(&dev.id) == Some(&generation);
                // Devices count wrong passwords per computer, across sign-outs, and a refused
                // password stays held back while the app runs.
                root.note_check(&dev, &res, refused_user.as_deref(), current);
                if signed_out {
                    return;
                }
                if !current {
                    // The values it tried were replaced or the device is gone; the cameras
                    // it may have refreshed still show.
                    root.reload();
                    cx.notify();
                    return;
                }
                root.device_checks.remove(&dev.id);
                let reopen = reopen_after_check(&res);
                match res {
                    Ok(r) => {
                        let health = if r.warnings.is_empty() {
                            DeviceHealth::Ok
                        } else {
                            DeviceHealth::Warn(r.warnings.clone())
                        };
                        root.device_health.insert(dev.id.clone(), health);
                        let model = r.model.unwrap_or_else(|| dev.vendor.label().to_string());
                        root.set_status(
                            format!(
                                "{}: {model}, {} camera{}",
                                dev.name,
                                r.channels.len(),
                                if r.channels.len() == 1 { "" } else { "s" }
                            ),
                            false,
                        );
                    }
                    Err(e) => {
                        let what =
                            error_line(&e, dev.vendor, &dev.host, dev.http_port, dev.rtsp_port);
                        root.device_health.insert(
                            dev.id.clone(),
                            DeviceHealth::Failed {
                                problem: e.device_problem(),
                                detail: e.to_string(),
                            },
                        );
                        root.set_status(format!("{}: {what}", dev.name), true);
                    }
                }
                root.reload();
                root.reopen_checked_tiles(&dev.id, reopen, window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// What a connection check of `device` (as it was when the check started) with its saved
    /// password means for the lockout lines and the password held back (see
    /// [`crate::device_rules::Refusals`]). A check always sends the password, so a wrong one
    /// counts, under `refused_user` when it's known. While the device still has the values
    /// the check tried (`current`), a refusal holds the password back and a check that passed
    /// lifts that.
    pub fn note_check(
        &mut self,
        device: &Device,
        result: &VmsResult<ProbeResult>,
        refused_user: Option<&str>,
        current: bool,
    ) -> CheckOutcome {
        let outcome = check_outcome(result);
        match &outcome {
            CheckOutcome::Refused(problem) => {
                let detail = match result {
                    Err(e) => e.to_string(),
                    Ok(_) => AuthRefusal::Rejected.detail().to_string(),
                };
                let wrong = matches!(problem, DeviceProblem::CredentialsRejected { .. });
                if wrong && let Some(user) = refused_user {
                    self.refusals.sent(&device.host, user);
                }
                if current {
                    self.refusals
                        .saved_refused(&device.id, problem.clone(), &detail, true);
                }
            }
            CheckOutcome::Lifted if current => {
                // vms-application lifted every refusal at the device's video address.
                self.refusals.lift(&device.id);
                if !device.vendor.uses_serial() {
                    self.refusals
                        .lift_address(&self.devices, &device.host, device.rtsp_port);
                }
            }
            CheckOutcome::Lifted | CheckOutcome::Unchanged => {}
        }
        outcome
    }
}
