use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_application::ProbeResult;
use vms_domain::{Channel, Device, DeviceId, DeviceProblem, GridSize, Vendor, VmsResult};
use vms_media::AuthRefusal;
use vms_sitelink::LinkState;

use crate::device_rules::{BRANDS, CheckOutcome, check_outcome, reopen_after_check};
use crate::location_rules::DrawerTab;
use crate::problem_text::{error_line, problem_text};
use crate::root::{DeviceHealth, Page, Root, SidebarRow};
use crate::site_fleet::Fleet;
use crate::theme::*;

/// Width of the collapsible workspace drawer. The rows inside are 16 px narrower (list padding).
const SIDEBAR_W: f32 = 272.;

/// Below this height the drawer scrolls as a whole to make room for the camera list.
const SHORT_WINDOW_HEIGHT: f32 = 440.;

/// Checks a device with its saved password. A wrong password also returns the username it
/// was refused for, to count it. Talks to the device and the password store: call it off the
/// UI thread.
pub fn probe_counting_refusal(
    app: &crate::backend::Backend,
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
    pub fn render_main(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.page {
            Page::Users if !self.perms.manage_users => {
                self.forget_new_password(cx);
                self.page = Page::Live;
            }
            Page::Audit if !self.perms.view_audit => self.page = Page::Live,
            _ => {}
        }

        let (pulse_text, pulse_dot, issues) = self.fleet_pulse();

        let rail_btn = |id: &'static str,
                        path: &'static str,
                        tip: &'static str,
                        active: bool,
                        badge: Option<(u32, Option<String>)>| {
            div()
                .id(id)
                .flex_none()
                .relative()
                .size(px(38.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(active, |d| {
                    d.bg(rgb(colors().selected))
                        .border_1()
                        .border_color(hairline())
                })
                .when(!active, |d| d.hover(|s| s.bg(rgb(colors().raised))))
                .tooltip(tooltip(tip))
                .when(active, |d| {
                    d.child(
                        div()
                            .absolute()
                            .left_0()
                            .top(px(6.))
                            .bottom(px(6.))
                            .w(px(2.))
                            .bg(rgb(colors().accent_ink)),
                    )
                })
                .child(icon(path).size(px(17.)).text_color(rgb(if active {
                    colors().accent_ink
                } else {
                    colors().text_2
                })))
                .when_some(badge, |d, (col, count_txt)| {
                    d.child(
                        div()
                            .absolute()
                            .top(px(4.))
                            .right(px(4.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .map(|b| match count_txt {
                                Some(t) => b
                                    .h(px(14.))
                                    .px(px(3.))
                                    .bg(rgb(col))
                                    .font_family(MONO)
                                    .text_size(px(9.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(ON_ACCENT))
                                    .child(t),
                                None => b.size(px(7.)).bg(rgb(col)),
                            }),
                    )
                })
        };

        let left_rail =
            div()
                .id("left-rail")
                .debug_selector(|| "left-rail".into())
                .w(px(52.))
                .flex_none()
                .h_full()
                .bg(rgb(colors().bg_deep))
                .border_r_1()
                .border_color(hairline())
                .flex()
                .flex_col()
                .items_center()
                .pb(px(10.))
                .gap(px(6.))
                .child(
                    div()
                        .id("rail-logo")
                        .flex_none()
                        .w_full()
                        .h(px(48.))
                        .mb(px(4.))
                        .border_b_1()
                        .border_color(hairline())
                        .flex()
                        .items_center()
                        .justify_center()
                        .tooltip(tooltip("Unified VMS"))
                        .child(img(crate::assets::LOGO).size(px(24.)).flex_none()),
                )
                .child(
                    rail_btn(
                        "rail-live",
                        crate::assets::ICON_VIDEO,
                        "Live wall",
                        self.page == Page::Live,
                        None,
                    )
                    .on_click(
                        cx.listener(|this, _, window, cx| this.switch_page(Page::Live, window, cx)),
                    ),
                )
                .child(
                    rail_btn(
                        "rail-events",
                        crate::assets::ICON_BELL,
                        "Events & alarms",
                        self.page == Page::Events,
                        (self.alarms.unseen > 0).then(|| {
                            let txt = if self.alarms.unseen > 9 {
                                "9+".into()
                            } else {
                                self.alarms.unseen.to_string()
                            };
                            (DESTRUCTIVE_BG, Some(txt))
                        }),
                    )
                    .on_click(
                        cx.listener(|this, _, window, cx| {
                            this.switch_page(Page::Events, window, cx)
                        }),
                    ),
                )
                .when(self.app.can_connect_devices(), |d| {
                    d.child(
                        rail_btn(
                            "rail-fleet",
                            crate::assets::ICON_ACTIVITY,
                            "Fleet & devices",
                            self.page == Page::Fleet,
                            (issues > 0).then_some((colors().warn, None)),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.switch_page(Page::Fleet, window, cx)
                        })),
                    )
                })
                .when(self.perms.manage_users, |d| {
                    d.child(
                        rail_btn(
                            "rail-users",
                            crate::assets::ICON_USERS,
                            "Users & permissions",
                            self.page == Page::Users,
                            None,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.switch_page(Page::Users, window, cx)
                        })),
                    )
                })
                .when(self.perms.view_audit, |d| {
                    d.child(
                        rail_btn(
                            "rail-audit",
                            crate::assets::ICON_AUDIT,
                            "Audit log & chain",
                            self.page == Page::Audit,
                            None,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.switch_page(Page::Audit, window, cx)
                        })),
                    )
                })
                .child(div().flex_1())
                .child(
                    rail_btn(
                        "rail-shortcuts",
                        crate::assets::ICON_KEYBOARD,
                        "Keyboard shortcuts (?)",
                        false,
                        None,
                    )
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_shortcuts_dialog(window, cx)),
                    ),
                )
                .child(
                    rail_btn(
                        "rail-settings",
                        crate::assets::ICON_SETTINGS,
                        "System settings & .uvms",
                        self.page == Page::Settings,
                        (!self.secrets_ok).then_some((colors().warn, None)),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.switch_page(Page::Settings, window, cx)
                    })),
                );

        let grid_icon = |g: GridSize| match g {
            GridSize::One => (crate::assets::ICON_GRID_1, "1×1 (1 camera)"),
            GridSize::Four => (crate::assets::ICON_GRID_4, "2×2 (4 cameras)"),
            GridSize::Nine => (crate::assets::ICON_GRID_9, "3×3 (9 cameras)"),
            GridSize::Sixteen => (crate::assets::ICON_GRID_16, "4×4 (16 cameras)"),
        };

        let left_topbar = if self.page == Page::Live {
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    icon_button(
                        "toggle-drawer",
                        if self.drawer_open {
                            crate::assets::ICON_PANEL_LEFT_CLOSE
                        } else {
                            crate::assets::ICON_PANEL_LEFT_OPEN
                        },
                        if self.drawer_open {
                            "Hide camera drawer"
                        } else {
                            "Show camera drawer"
                        },
                    )
                    .size(px(30.))
                    .bg(rgb(colors().bg_deep))
                    .border_1()
                    .border_color(hairline())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.drawer_open = !this.drawer_open;
                        cx.notify();
                    })),
                )
                .child(vrule())
                .child(self.render_topbar_views(cx))
        } else {
            let (title, sub) = match self.page {
                Page::Events => (
                    "Events & Live Alarms",
                    "Motion and alarm clips across sites",
                ),
                Page::Fleet => (
                    "Fleet & Devices",
                    "Recorder health, locks, and batch diagnostics",
                ),
                Page::Users => (
                    "Users & Site Permissions",
                    "Workstation roster, role ceilings, and grants",
                ),
                Page::Audit => ("Audit Trail", "Tamper-evident SHA-256 log and CSV export"),
                Page::Settings => (
                    "System Settings",
                    "Setup backups, updates, password vault, and session",
                ),
                Page::Live => unreachable!(),
            };
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors().text))
                        .child(title),
                )
                .child(vrule())
                .child(hint(sub).flex_1().clip_line())
        };

        let alarms_on = self.alarms.on();
        let account_btn = self.app.current_user().map(|u| {
            let initials = crate::users::user_initials(&u.display_name);
            let is_owner = u.role == vms_domain::Role::SystemOwner;
            div()
                .id("topbar-account")
                .flex_none()
                .cursor_pointer()
                .tooltip(tooltip(format!("{} ({})", u.display_name, u.role.label())))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.palette.open = false;
                    this.account_menu_open = !this.account_menu_open;
                    cx.notify();
                }))
                .child(avatar_box(initials, 30., is_owner))
        });

        let topbar = div()
            .id("topbar")
            .debug_selector(|| "topbar".into())
            .flex_none()
            .h(px(48.))
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(8.))
            .bg(rgb(colors().card))
            .border_b_1()
            .border_color(hairline())
            .child(left_topbar)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .children(self.render_export_cancel(cx))
                    .when(!self.secrets_ok, |d| {
                        d.child(
                            div()
                                .id("topbar-keyring")
                                .h(px(28.))
                                .px(px(8.))
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .bg(rgba((colors().warn << 8) | 0x1e))
                                .border_1()
                                .border_color(rgba((colors().warn << 8) | 0x55))
                                .text_size(px(11.5))
                                .text_color(rgb(colors().warn))
                                .cursor_pointer()
                                .tooltip(tooltip("Password vault unavailable — open Settings"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.switch_page(Page::Settings, window, cx)
                                }))
                                .child(
                                    icon(crate::assets::ICON_SHIELD_ALERT)
                                        .size(px(13.))
                                        .text_color(rgb(colors().warn)),
                                )
                                .child("Vault unavailable"),
                        )
                    })
                    .child(
                        div()
                            .id("topbar-pulse")
                            .h(px(28.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .bg(rgb(if self.page == Page::Live && self.attention_open {
                                colors().selected
                            } else {
                                colors().bg_deep
                            }))
                            .border_1()
                            .border_color(if issues > 0 {
                                rgba((colors().warn << 8) | 0x66)
                            } else {
                                hairline()
                            })
                            .font_family(MONO)
                            .text_size(px(11.5))
                            .text_color(rgb(colors().text_2))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(colors().hover)))
                            .tooltip(tooltip(if self.page == Page::Live {
                                "Toggle Attention drawer"
                            } else {
                                "Open Fleet & devices"
                            }))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.page == Page::Live {
                                    this.attention_open = !this.attention_open;
                                    cx.notify();
                                } else if this.app.can_connect_devices() {
                                    this.switch_page(Page::Fleet, window, cx);
                                } else {
                                    this.switch_page(Page::Live, window, cx);
                                    this.attention_open = true;
                                    cx.notify();
                                }
                            }))
                            .child(dot(pulse_dot))
                            .child(pulse_text),
                    )
                    .child(
                        div()
                            .id("topbar-alarms")
                            .h(px(28.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .bg(rgb(colors().bg_deep))
                            .border_1()
                            .border_color(if self.alarms.unseen > 0 {
                                rgba((colors().danger << 8) | 0x66)
                            } else {
                                hairline()
                            })
                            .text_size(px(11.5))
                            .text_color(rgb(if self.alarms.unseen > 0 {
                                colors().danger
                            } else {
                                colors().text_2
                            }))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(colors().hover)))
                            .tooltip(tooltip("Open live alarms & events"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.switch_page(Page::Events, window, cx)
                            }))
                            .child(
                                icon(if alarms_on {
                                    crate::assets::ICON_BELL
                                } else {
                                    crate::assets::ICON_BELL_OFF
                                })
                                .size(px(13.))
                                .text_color(rgb(
                                    if self.alarms.unseen > 0 {
                                        colors().danger
                                    } else {
                                        colors().muted
                                    },
                                )),
                            )
                            .child(if self.alarms.unseen > 0 {
                                format!("{} Alarms", self.alarms.unseen)
                            } else {
                                "Alarms".to_string()
                            }),
                    )
                    .when(self.page == Page::Live && !self.devices.is_empty(), |d| {
                        d.child(segmented().flex_none().children(GridSize::ALL.map(|g| {
                            let (path, tip) = grid_icon(g);
                            let on = self.grid == g && self.maximized_tile.is_none();
                            div()
                                .id(("grid", g.cells()))
                                .size(px(26.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .when(on, |b| b.bg(rgb(colors().selected)))
                                .when(!on, |b| b.hover(|s| s.bg(rgb(colors().hover))))
                                .tooltip(tooltip(tip))
                                .child(icon(path).text_color(rgb(if on {
                                    colors().accent_ink
                                } else {
                                    colors().muted
                                })))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.maximized_tile = None;
                                    this.set_grid(g, window, cx);
                                }))
                        })))
                        .child(
                            icon_button(
                                "toggle-inspector",
                                crate::assets::ICON_PANEL_RIGHT,
                                "Toggle Camera Inspector",
                            )
                            .size(px(30.))
                            .bg(rgb(if self.inspector_open {
                                colors().selected
                            } else {
                                colors().bg_deep
                            }))
                            .border_1()
                            .border_color(hairline())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.inspector_open = !this.inspector_open;
                                cx.notify();
                            })),
                        )
                    })
                    .child(
                        div()
                            .id("topbar-palette")
                            .h(px(30.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .bg(rgb(colors().bg_deep))
                            .border_1()
                            .border_color(hairline())
                            .font_family(MONO)
                            .text_size(px(11.5))
                            .text_color(rgb(colors().text_2))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(colors().hover)))
                            .tooltip(tooltip("Quick jump (⌘K / Ctrl+K)"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_palette(window, cx)),
                            )
                            .child(icon(crate::assets::ICON_COMMAND).size(px(13.)))
                            .child("⌘K"),
                    )
                    .child(self.render_theme_toggle(cx))
                    .children(account_btn),
            );

        let content = match self.page {
            Page::Live => self.render_live(window, cx).into_any_element(),
            Page::Fleet | Page::Audit => {
                let (id_tag, max_w, inner) = match self.page {
                    Page::Fleet => ("page-fleet", 1240., self.render_fleet_page(cx)),
                    Page::Audit => ("page-audit", 1240., self.render_audit_page(cx)),
                    _ => unreachable!(),
                };
                div()
                    .id(id_tag)
                    .debug_selector(move || id_tag.into())
                    .size_full()
                    .overflow_hidden()
                    .p(px(20.))
                    .bg(rgb(colors().bg))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .w_full()
                            .max_w(px(max_w))
                            .mx_auto()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .child(inner),
                    )
                    .into_any_element()
            }
            Page::Events | Page::Users | Page::Settings => {
                let (id_tag, max_w, inner) = match self.page {
                    Page::Events => ("page-events", 1160., self.render_events(cx)),
                    Page::Users => ("page-users", 1240., self.render_users(cx)),
                    Page::Settings => ("page-settings", 1160., self.render_settings_page(cx)),
                    _ => unreachable!(),
                };
                div()
                    .id(id_tag)
                    .debug_selector(move || id_tag.into())
                    .size_full()
                    .overflow_y_scroll()
                    .p(px(20.))
                    .bg(rgb(colors().bg))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .w_full()
                            .max_w(px(max_w))
                            .mx_auto()
                            .flex_none()
                            .flex()
                            .flex_col()
                            .child(inner),
                    )
                    .into_any_element()
            }
        };

        div()
            .w_full()
            .flex_1()
            .min_h_0()
            .flex()
            .child(left_rail)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(topbar)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .child(content),
                    ),
            )
    }

    fn render_live(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let short_window = window.viewport_size().height < px(SHORT_WINDOW_HEIGHT);
        let center_w = window.viewport_size().width
            - px(52.)
            - if self.drawer_open {
                px(SIDEBAR_W)
            } else {
                px(0.)
            }
            - if self.inspector_open && !self.devices.is_empty() {
                px(300.)
            } else {
                px(0.)
            };
        let compact = center_w < px(920.);
        let center_wall = if self.devices.is_empty() {
            self.render_empty(cx).into_any_element()
        } else {
            self.render_grid(cx).into_any_element()
        };

        div()
            .relative()
            .size_full()
            .flex()
            .when(self.drawer_open, |d| {
                d.child(self.render_sidebar(short_window, cx))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .bg(rgb(VIDEO_WALL))
                    .overflow_hidden()
                    .child(div().flex_1().min_h_0().flex().child(center_wall))
                    .when_some(self.render_recordings(compact, cx), |d, dock| d.child(dock)),
            )
            .when(self.inspector_open && !self.devices.is_empty(), |d| {
                d.child(self.render_inspector(window, cx))
            })
            .children(self.render_attention_drawer(cx))
    }

    /// The grid area while there are no devices: role-aware onboarding for admins, clear notice
    /// for operators/supervisors.
    fn render_empty(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let admin = self.app.can_connect_devices();
        let content = if admin {
            div()
                .w(px(600.))
                .max_w_full()
                .p(px(28.))
                .bg(rgb(colors().card))
                .border_1()
                .border_color(hairline())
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
                                .text_size(px(20.))
                                .line_height(px(26.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors().text))
                                .child("Connect your first recorder or camera"),
                        )
                        .child(hint("Choose a brand below or scan your local network.")),
                )
                .children(self.secrets_notice())
                .child(
                    div()
                        .w_full()
                        .grid()
                        .grid_cols(2)
                        .gap(px(10.))
                        .children(BRANDS.map(|(vendor, what)| {
                            let tag = format!("empty-brand-{}", vendor.as_str());
                            brand_card(
                                SharedString::from(format!("brand-{}", vendor.as_str())),
                                vendor,
                                what,
                            )
                            .debug_selector(move || tag.clone())
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.open_add_device(Some(vendor), window, cx)
                                },
                            ))
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            icon_primary(
                                "empty-scan-lan",
                                crate::assets::ICON_SEARCH,
                                "Scan local network",
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.open_find_devices(window, cx)
                                }),
                            ),
                        )
                        .child(
                            icon_label_button(
                                "import-setup",
                                crate::assets::ICON_HARD_DRIVE,
                                "Import .uvms",
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.open_import_setup(window, cx)
                                }),
                            ),
                        ),
                )
        } else {
            let card = div()
                .w(px(460.))
                .max_w_full()
                .p(px(24.))
                .bg(rgb(colors().card))
                .border_1()
                .border_color(hairline())
                .flex()
                .flex_col()
                .gap(px(10.));
            let title = |text: &'static str| {
                div()
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(colors().text))
                    .child(text)
            };
            if self
                .app
                .fleet()
                .is_some_and(|fleet| fleet.shops().is_empty())
            {
                card.child(title("Add your first shop"))
                    .child(hint(
                        "Give the shop a name to get a one-time code, then enter it in the shop's Site Link helper. Its cameras appear here.",
                    ))
                    .child(
                        div().flex().child(
                            icon_primary("first-shop", crate::assets::ICON_PLUS, "Add shop")
                                .debug_selector(|| "first-shop".into())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_add_shop(window, cx)
                                })),
                        ),
                    )
            } else {
                let role_lbl = self
                    .app
                    .current_user()
                    .map(|u| format!("{} · {}", u.display_name, u.role.label()))
                    .unwrap_or_else(|| "Operator session".into());
                card.child(
                    div()
                        .flex()
                        .child(status_pill(role_lbl, colors().accent_ink, false)),
                )
                .child(
                    title("No cameras assigned to your account")
                        .debug_selector(|| "no-cameras-assigned".into()),
                )
                .child(hint(
                    "Ask a System owner or Administrator to grant site access under Users & permissions.",
                ))
            }
        };
        div()
            .id("empty")
            .debug_selector(|| "live-empty".into())
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .p(px(32.))
            .flex()
            .flex_col()
            .items_center()
            .bg(rgb(colors().bg))
            .child(content.flex_none().my_auto())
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
    pub(crate) fn row_actions(bg: u32) -> Div {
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
    pub(crate) fn action_overlay(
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
            None => status_dot(id, colors().border)
                .tooltip(tooltip("Not checked"))
                .into_any_element(),
        }
    }

    /// Each shop of the fleet, with a dot for whether it answers.
    fn render_shops(fleet: &Fleet) -> Div {
        let shops = fleet.shops();
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(div().px(px(8.)).pb(px(4.)).child(section_label("SHOPS")))
            .when(shops.is_empty(), |d| {
                d.child(div().px(px(8.)).child(hint("No shops yet")))
            })
            .children(shops.into_iter().enumerate().map(|(i, (shop, state))| {
                let (color, state) = match state {
                    LinkState::Online => (colors().ok, "Online"),
                    LinkState::Offline => (colors().danger, "Offline"),
                    LinkState::Pending => (colors().warn, "Waiting to pair"),
                };
                let tag = format!("shop-{i}");
                div()
                    .debug_selector(move || tag)
                    .flex_none()
                    .h(px(24.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        status_dot(SharedString::from(format!("shop-dot-{}", shop.site)), color)
                            .tooltip(tooltip(state)),
                    )
                    .child(
                        div()
                            .truncate_at(SIDEBAR_W - 46.)
                            .text_size(px(12.))
                            .text_color(rgb(colors().text_2))
                            .child(shop.name),
                    )
            }))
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
        let mut list = div().flex_none().flex().flex_col().gap(px(2.));
        let mut any = false;
        for site in &self.sites {
            let site_hit = hit(&site.name);
            let site_devices = self.devices.iter().filter(|d| d.site_id == site.id).count();
            let shown: Vec<(&Device, Vec<&Channel>)> = self
                .devices
                .iter()
                .filter(|d| d.site_id == site.id)
                .filter(|d| {
                    let is_issue = crate::fleet::is_device_issue(
                        self.device_needs_password(d),
                        self.device_health.get(&d.id),
                        self.refusals.held(&d.id).is_some(),
                    );
                    match self.drawer_tab {
                        DrawerTab::Issues => is_issue,
                        DrawerTab::Healthy => {
                            matches!(self.device_health.get(&d.id), Some(DeviceHealth::Ok))
                        }
                        DrawerTab::Sites | DrawerTab::Views => true,
                    }
                })
                .map(|d| {
                    let all = self.channels.get(&d.id).map(Vec::as_slice).unwrap_or(&[]);
                    let dev_hit = site_hit || hit(&d.name);
                    (d, all.iter().filter(|c| dev_hit || hit(&c.name)).collect())
                })
                .filter(|(d, chans): &(&Device, Vec<&Channel>)| {
                    site_hit || hit(&d.name) || !chans.is_empty()
                })
                .collect();
            if (!q.is_empty() || self.drawer_tab != DrawerTab::Sites) && shown.is_empty() {
                continue;
            }
            let first = !any;
            any = true;
            let site_row = SidebarRow::Site(site.id.clone());
            let selected = self.selected_row.as_ref() == Some(&site_row);
            let group = SharedString::from(format!("site-{}", site.id));
            let (edit, remove) = (site.clone(), site.clone());
            list = list.child(
                div()
                    .id(group.clone())
                    .flex_none()
                    .group(group.clone())
                    .relative()
                    .h(px(24.))
                    .mt(px(if first { 0. } else { 12. }))
                    .px(px(8.))
                    .pr(px(2.))
                    .flex()
                    .items_center()
                    .rounded(px(RADIUS))
                    .when(selected, |d| d.bg(rgb(colors().selected)))
                    .tooltip(tooltip(format!("{} · {}", site.name, site.timezone)))
                    .child(
                        div()
                            .truncate_at(SIDEBAR_W - 26.)
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors().muted))
                            .child(site.name.clone()),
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
                            .child(
                                div()
                                    .truncate_at(SIDEBAR_W - 16. - 34. - 24. - 4.)
                                    .text_color(rgb(if shown_now {
                                        colors().text
                                    } else {
                                        colors().text_2
                                    }))
                                    .child(ch.name.clone()),
                            )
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
        } else if !any {
            list = list.child(
                div()
                    .px(px(8.))
                    .pt(px(4.))
                    .child(hint(match self.drawer_tab {
                        DrawerTab::Issues => "No devices need attention right now",
                        DrawerTab::Healthy => "No verified healthy devices yet",
                        _ => "No items",
                    })),
            );
        }

        let tab_btn = |id: &'static str, tab: DrawerTab, label: SharedString| {
            toggle(id, label, self.drawer_tab == tab)
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .px(px(2.))
                .h(px(26.))
                .text_size(px(10.5))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.drawer_tab = tab;
                    cx.notify();
                }))
        };
        let (_, _, _, issues) = self.fleet_counts();
        let issues_label: SharedString = if issues > 0 {
            format!("Issues·{issues}").into()
        } else {
            "Issues".into()
        };

        div()
            .id("sidebar")
            .debug_selector(|| "sidebar".into())
            .w(px(SIDEBAR_W))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(colors().bg_deep))
            .border_r_1()
            .border_color(hairline())
            .when(short_window, |d| d.overflow_y_scroll())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .p(px(12.))
                    .border_b_1()
                    .border_color(hairline())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(section_label("CAMERA DRAWER"))
                            .when(self.app.can_connect_devices(), |d| {
                                d.child(
                                    icon_button(
                                        "drawer-add-top",
                                        crate::assets::ICON_PLUS,
                                        "Add device",
                                    )
                                    .size(px(24.))
                                    .on_click(cx.listener(
                                        |this, _, window, cx| {
                                            this.open_add_device(None, window, cx)
                                        },
                                    )),
                                )
                            }),
                    )
                    .when(cameras, |d| d.child(self.search.clone()))
                    .child(
                        segmented()
                            .w_full()
                            .child(tab_btn("side-tab-sites", DrawerTab::Sites, "Sites".into()))
                            .child(tab_btn("side-tab-issues", DrawerTab::Issues, issues_label))
                            .child(tab_btn(
                                "side-tab-healthy",
                                DrawerTab::Healthy,
                                "Healthy".into(),
                            ))
                            .child(tab_btn(
                                "side-tab-views",
                                DrawerTab::Views,
                                if self.groups.is_empty() {
                                    "Views".into()
                                } else {
                                    format!("Views·{}", self.groups.len()).into()
                                },
                            )),
                    ),
            )
            .child(
                div()
                    .id("tree")
                    .when(short_window, |d| d.flex_none())
                    .when(!short_window, |d| d.flex_1().min_h_0().overflow_y_scroll())
                    .px(px(8.))
                    .py(px(10.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .when_some(self.render_editor(cx), |d, e| d.child(e))
                    .when_some(self.app.fleet(), |d, fleet| {
                        d.child(Self::render_shops(fleet))
                    })
                    .map(|d| {
                        if self.drawer_tab == DrawerTab::Views {
                            d.child(self.render_locations_sidebar(&q, cx))
                        } else {
                            d.child(list)
                        }
                    }),
            )
            .when(self.app.can_connect_devices(), |d| {
                d.child(
                    div()
                        .flex_none()
                        .p(px(10.))
                        .border_t_1()
                        .border_color(hairline())
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            icon_label_button("add-device", crate::assets::ICON_PLUS, "Add device")
                                .flex_1()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_add_device(None, window, cx)
                                })),
                        )
                        .child(
                            icon_button(
                                "setup-file",
                                crate::assets::ICON_SETUP,
                                "Setup file: export or import .uvms",
                            )
                            .bg(rgb(colors().raised))
                            .border_1()
                            .border_color(hairline())
                            .on_click(cx.listener(
                                |this, _, window, cx| this.open_setup_chooser(window, cx),
                            )),
                        ),
                )
            })
            .when(self.app.fleet().is_some(), |d| {
                d.child(
                    div()
                        .flex_none()
                        .p(px(10.))
                        .border_t_1()
                        .border_color(hairline())
                        .flex()
                        .child(
                            icon_label_button("add-shop", crate::assets::ICON_PLUS, "Add shop")
                                .debug_selector(|| "add-shop".into())
                                .flex_1()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_add_shop(window, cx)
                                })),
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
        let generic = dev.vendor == Vendor::GenericRtsp;
        let action = |what: &str| SharedString::from(format!("{what}-{}", dev.id));
        let (check, edit, remove, password, collapse_id) = (
            dev.id.clone(),
            dev.id.clone(),
            dev.id.clone(),
            dev.id.clone(),
            dev.id.clone(),
        );
        let name_w = SIDEBAR_W - 16. - 6. - 28. - if admin && !generic { 24. } else { 4. };
        let second_line = if admin && self.device_needs_password(dev) {
            div()
                .id(action("password"))
                .truncate_at(name_w)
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
            let suffix = match camera_count {
                0 => String::new(),
                1 => " · 1 camera".to_string(),
                n => format!(" · {n} cameras"),
            };
            hint(format!(
                "{} {}{}",
                dev.vendor.label(),
                dev.kind.label(),
                suffix
            ))
            .truncate_at(name_w)
            .into_any_element()
        };
        div()
            .id(group.clone())
            .flex_none()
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
            // Each line has a set width of its own, so a long name ends in an ellipsis: a
            // line measured before its column has a width is cut down to the ellipsis alone.
            .child(
                div()
                    .flex_none()
                    .w(px(name_w))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate_at(name_w)
                            .font_weight(FontWeight::MEDIUM)
                            .child(dev.name.clone()),
                    )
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
