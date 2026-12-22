//! Fleet & Devices Hub (`Page::Fleet`, `05.1`) and non-modal Attention Drawer (`03.4`).
use std::collections::HashMap;

use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{CapabilityKind, CapabilityStatus, Device, DeviceId, SiteId, Vendor};

use crate::problem_text::problem_text;
use crate::root::{DeviceHealth, Root, input};
use crate::theme::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HealthFilter {
    #[default]
    All,
    Attention,
    Healthy,
}

pub struct FleetState {
    pub search: Entity<crate::text_input::TextInput>,
    pub health: HealthFilter,
    pub site: Option<SiteId>,
}

impl FleetState {
    pub fn new(cx: &mut Context<Root>) -> Self {
        let search = input(cx, "Filter devices, hosts, models…", false, "");
        cx.observe(&search, |_, _, cx| cx.notify()).detach();
        Self {
            search,
            health: HealthFilter::All,
            site: None,
        }
    }
}

/// Returns whether a device needs operator or administrator attention right now.
pub fn is_device_issue(missing_password: bool, health: Option<&DeviceHealth>, held: bool) -> bool {
    missing_password
        || held
        || matches!(
            health,
            Some(DeviceHealth::Failed { .. } | DeviceHealth::Warn(_))
        )
}

/// Formats bounded fleet pulse copy for the consolidated workspace topbar.
pub fn format_pulse_summary(
    cams: usize,
    ok_devs: usize,
    total_devs: usize,
    issues: usize,
) -> String {
    let cam_lbl = if cams == 1 { "cam" } else { "cams" };
    if issues > 0 {
        format!("{cams} {cam_lbl} · {ok_devs}/{total_devs} OK · {issues} attention")
    } else {
        format!("{cams} {cam_lbl} · {ok_devs}/{total_devs} OK")
    }
}

fn format_gateway_pulse(cams: usize, devices: usize, issues: usize) -> String {
    let cam_lbl = if cams == 1 { "cam" } else { "cams" };
    let dev_lbl = if devices == 1 { "device" } else { "devices" };
    let summary = format!("{cams} {cam_lbl} · {devices} {dev_lbl}");
    if issues > 0 {
        format!("{summary} · {issues} attention")
    } else {
        summary
    }
}

/// Selects devices eligible for a batch connection check, skipping generic RTSP, active
/// checks, and devices whose current state requires editing credentials instead of re-probing.
/// Locked devices remain eligible so recovery after lockout expiry can be verified.
pub fn batch_check_targets(
    devices: &[Device],
    health: &HashMap<DeviceId, DeviceHealth>,
    held: &dyn Fn(&DeviceId) -> Option<(vms_domain::DeviceProblem, String)>,
) -> (Vec<DeviceId>, usize) {
    let mut ready = Vec::new();
    let mut skipped_held = 0;
    for d in devices {
        if d.vendor == Vendor::GenericRtsp
            || matches!(health.get(&d.id), Some(DeviceHealth::Checking))
        {
            continue;
        }
        let missing = d.credential_ref.is_none()
            || matches!(
                health.get(&d.id),
                Some(DeviceHealth::Failed {
                    problem: vms_domain::DeviceProblem::PasswordMissing,
                    ..
                })
            );
        let held_entry = held(&d.id);
        if !matches!(
            crate::device_rules::check_action(missing, health.get(&d.id), held_entry.as_ref()),
            crate::device_rules::CheckAction::Check
        ) {
            skipped_held += 1;
            continue;
        }
        ready.push(d.id.clone());
    }
    (ready, skipped_held)
}

impl Root {
    pub(crate) fn fleet_pulse(&self) -> (String, u32, usize) {
        let (cams, ok, total, issues) = self.fleet_counts();
        let remote = self.app.remote().is_some();
        let text = if remote {
            format_gateway_pulse(cams, total, issues)
        } else {
            format_pulse_summary(cams, ok, total, issues)
        };
        let color = if issues > 0 {
            colors().danger
        } else if !remote && total > 0 && ok == total {
            colors().ok
        } else if !remote && ok > 0 {
            colors().warn
        } else {
            colors().muted
        };
        (text, color, issues)
    }

    /// Returns `(total_cameras, ok_devices, total_devices, issue_devices)` for the user's scope.
    pub fn fleet_counts(&self) -> (usize, usize, usize, usize) {
        let cams: usize = self.channels.values().map(Vec::len).sum();
        let total = self.devices.len();
        let mut issues = 0;
        let mut ok = 0;
        for d in &self.devices {
            let missing = self.device_needs_password(d);
            let h = self.device_health.get(&d.id);
            let held = self.refusals.held(&d.id).is_some();
            if is_device_issue(missing, h, held) {
                issues += 1;
            } else if matches!(h, Some(DeviceHealth::Ok)) {
                ok += 1;
            }
        }
        (cams, ok, total, issues)
    }

    pub fn device_needs_password(&self, dev: &Device) -> bool {
        dev.vendor != Vendor::GenericRtsp
            && ((self.app.remote().is_none() && dev.credential_ref.is_none())
                || matches!(
                    self.device_health.get(&dev.id),
                    Some(DeviceHealth::Failed {
                        problem: vms_domain::DeviceProblem::PasswordMissing,
                        ..
                    })
                ))
    }

    /// Runs connection checks across eligible devices while respecting lockout shields.
    pub fn check_all_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.app.can_connect_devices() {
            return;
        }
        let (targets, skipped) = batch_check_targets(&self.devices, &self.device_health, &|id| {
            self.refusals.held(id).cloned()
        });
        let count = targets.len();
        for id in targets {
            self.probe(id, window, cx);
        }
        if count == 0 && skipped > 0 {
            self.set_status(
                format!("Skipped {skipped} held/locked device(s) — fix credentials via Edit"),
                false,
            );
        } else if skipped > 0 {
            self.set_status(
                format!("Checking {count} devices (skipped {skipped} locked/held)"),
                false,
            );
        }
        cx.notify();
    }

    fn device_status_summary(&self, dev: &Device) -> (u32, String) {
        if dev.vendor == Vendor::GenericRtsp {
            return (colors().muted, "RTSP catalog".to_string());
        }
        if self.device_needs_password(dev) {
            return (colors().warn, "Password required".to_string());
        }
        match self.device_health.get(&dev.id) {
            Some(DeviceHealth::Checking) => (colors().accent_ink, "Checking…".to_string()),
            Some(DeviceHealth::Ok) => (colors().ok, "Connected · OK".to_string()),
            Some(DeviceHealth::Warn(_)) => (colors().warn, "Connected · warnings".to_string()),
            Some(DeviceHealth::Failed { problem, .. }) => {
                let (title, _) =
                    problem_text(problem, dev.vendor, &dev.host, dev.http_port, dev.rtsp_port);
                (colors().danger, title)
            }
            None => (colors().muted, "Not checked yet".to_string()),
        }
    }

    pub fn render_fleet_page(&self, cx: &mut Context<Self>) -> Div {
        let (cams, ok, total, issues) = self.fleet_counts();
        let q = self.fleet_ui.search.read(cx).text().trim().to_lowercase();
        let admin = self.perms.manage_device;

        let kpi = |label_txt: &'static str, value: String, color: u32| {
            div()
                .flex_1()
                .min_w(px(140.))
                .p(px(14.))
                .bg(rgb(colors().card))
                .border_1()
                .border_color(hairline())
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(section_label(label_txt))
                .child(
                    div()
                        .font_family(MONO)
                        .text_size(px(22.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(color))
                        .child(value),
                )
        };

        let toolbar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .flex_none()
                    .w(px(280.))
                    .child(self.fleet_ui.search.clone()),
            )
            .child(
                segmented().children(
                    [
                        (HealthFilter::All, format!("All ({total})")),
                        (
                            HealthFilter::Attention,
                            format!("Needs attention ({issues})"),
                        ),
                        (HealthFilter::Healthy, format!("OK ({ok})")),
                    ]
                    .into_iter()
                    .map(|(mode, lbl)| {
                        toggle(
                            ("fleet-health", mode as usize),
                            lbl,
                            self.fleet_ui.health == mode,
                        )
                        .h(px(26.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.fleet_ui.health = mode;
                            cx.notify();
                        }))
                    }),
                ),
            )
            .child(div().flex_1())
            .when(self.app.can_connect_devices(), |d| {
                d.child(
                    icon_label_button("fleet-check-all", crate::assets::ICON_PROBE, "Check all")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.check_all_devices(window, cx)),
                        ),
                )
                .child(
                    icon_label_button(
                        "fleet-import-uvms",
                        crate::assets::ICON_HARD_DRIVE,
                        "Setup file",
                    )
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_setup_chooser(window, cx)),
                    ),
                )
                .child(primary("fleet-add-dev", "+ Add device").on_click(
                    cx.listener(|this, _, window, cx| this.open_add_device(None, window, cx)),
                ))
            });

        let mut table = div()
            .flex_1()
            .min_h_0()
            .bg(rgb(colors().card))
            .border_1()
            .border_color(hairline())
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .flex_none()
                    .h(px(32.))
                    .px(px(14.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .bg(rgb(colors().raised))
                    .border_b_1()
                    .border_color(hairline())
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(140.))
                            .child(section_label("DEVICE")),
                    )
                    .child(
                        div()
                            .w(px(128.))
                            .flex_none()
                            .child(section_label("INTEGRATION")),
                    )
                    .child(
                        div()
                            .w(px(136.))
                            .flex_none()
                            .child(section_label("HOST / SERIAL")),
                    )
                    .child(div().w(px(64.)).flex_none().child(section_label("CAMS")))
                    .child(
                        div()
                            .w(px(172.))
                            .flex_none()
                            .child(section_label("CAPABILITIES")),
                    )
                    .child(div().w(px(180.)).flex_none().child(section_label("HEALTH")))
                    .child(
                        div()
                            .w(px(164.))
                            .flex_none()
                            .child(section_label("ACTIONS")),
                    ),
            );

        let mut body = div()
            .id("fleet-rows")
            .debug_selector(|| "fleet-rows".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        let mut shown_any = false;
        for site in &self.sites {
            if self.fleet_ui.site.as_ref().is_some_and(|s| *s != site.id) {
                continue;
            }
            let devs: Vec<&Device> = self
                .devices
                .iter()
                .filter(|d| d.site_id == site.id)
                .filter(|d| {
                    let missing = self.device_needs_password(d);
                    let h = self.device_health.get(&d.id);
                    let held = self.refusals.held(&d.id).is_some();
                    let issue = is_device_issue(missing, h, held);
                    match self.fleet_ui.health {
                        HealthFilter::All => true,
                        HealthFilter::Attention => issue,
                        HealthFilter::Healthy => {
                            !missing && !held && matches!(h, Some(DeviceHealth::Ok))
                        }
                    }
                })
                .filter(|d| {
                    q.is_empty()
                        || d.name.to_lowercase().contains(&q)
                        || d.host.to_lowercase().contains(&q)
                        || d.vendor.label().to_lowercase().contains(&q)
                        || site.name.to_lowercase().contains(&q)
                })
                .collect();
            if devs.is_empty() {
                continue;
            }
            shown_any = true;
            body = body.child(
                div()
                    .h(px(30.))
                    .px(px(14.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .bg(rgb(colors().bg))
                    .border_b_1()
                    .border_color(hairline())
                    .child(heading(site.name.clone()))
                    .child(meta(format!(
                        "{} device{}",
                        devs.len(),
                        if devs.len() == 1 { "" } else { "s" }
                    ))),
            );
            for dev in devs {
                let did = dev.id.clone();
                let did_check = did.clone();
                let did_edit = did.clone();
                let did_remove = did.clone();
                let ch_count = self.channels.get(&dev.id).map_or(0, Vec::len);
                let (st_col, st_txt) = self.device_status_summary(dev);
                let caps = self.capabilities.get(&dev.id);
                let has_cap = |kind: CapabilityKind| {
                    caps.is_some_and(|c| {
                        matches!(
                            c.status(kind, None),
                            CapabilityStatus::Supported | CapabilityStatus::Partial
                        )
                    })
                };
                let cap_chip = |lbl: &'static str, ok: bool| {
                    div()
                        .px(px(5.))
                        .py(px(1.))
                        .border_1()
                        .border_color(hairline())
                        .text_size(px(10.))
                        .font_family(MONO)
                        .when(!ok, |d| d.opacity(0.4))
                        .text_color(rgb(if ok { colors().text_2 } else { colors().muted }))
                        .child(lbl)
                };
                let generic = dev.vendor == Vendor::GenericRtsp;
                let model_sub = dev
                    .model
                    .as_deref()
                    .unwrap_or_else(|| dev.vendor.label())
                    .to_string();
                body = body.child(
                    div()
                        .id((
                            "fleet-dev",
                            self.devices.iter().position(|x| x.id == did).unwrap_or(0),
                        ))
                        .min_h(px(46.))
                        .px(px(14.))
                        .py(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .border_b_1()
                        .border_color(hairline())
                        .hover(|s| s.bg(rgb(colors().hover)))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(140.))
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .clip_line()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(dev.name.clone()),
                                )
                                .child(hint(model_sub).clip_line()),
                        )
                        .child(
                            if let Some(logo) = brand_logo(dev.vendor, BrandLogoSize::Compact) {
                                let sub = if dev.vendor.uses_p2p() {
                                    format!("P2P · {}", dev.kind.label())
                                } else if dev.vendor.uses_account() {
                                    format!("Account · {}", dev.kind.label())
                                } else if dev.vendor.uses_serial() {
                                    format!("Cloud · {}", dev.kind.label())
                                } else {
                                    dev.kind.label().to_string()
                                };
                                div()
                                    .w(px(128.))
                                    .flex_none()
                                    .overflow_hidden()
                                    .flex()
                                    .flex_col()
                                    .justify_center()
                                    .gap(px(3.))
                                    .child(logo)
                                    .child(
                                        div()
                                            .truncate_at(128.)
                                            .font_family(MONO)
                                            .text_size(px(10.5))
                                            .text_color(rgb(colors().muted))
                                            .child(sub),
                                    )
                            } else {
                                div()
                                    .truncate_at(128.)
                                    .text_size(px(12.))
                                    .text_color(rgb(colors().text_2))
                                    .child(format!("{} {}", dev.vendor.label(), dev.kind.label()))
                            },
                        )
                        .child(
                            div()
                                .truncate_at(136.)
                                .font_family(MONO)
                                .text_size(px(12.))
                                .text_color(rgb(colors().text_2))
                                .child(dev.host.clone()),
                        )
                        .child(
                            div()
                                .w(px(64.))
                                .flex_none()
                                .font_family(MONO)
                                .text_size(px(12.))
                                .child(ch_count.to_string()),
                        )
                        .child(
                            div()
                                .w(px(172.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(3.))
                                .child(cap_chip("Rec", has_cap(CapabilityKind::RecordingSearch)))
                                .child(cap_chip("PTZ", has_cap(CapabilityKind::Ptz)))
                                .child(cap_chip(
                                    "Talk",
                                    !dev.https && vms_application::talk_supported(dev.vendor),
                                ))
                                .child(cap_chip(
                                    "Alarms",
                                    vms_application::alarms_supported(dev.vendor),
                                )),
                        )
                        .child(
                            div()
                                .w(px(180.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(dot(st_col))
                                .child(
                                    div()
                                        .truncate_at(166.)
                                        .text_size(px(12.))
                                        .text_color(rgb(st_col))
                                        .child(st_txt),
                                ),
                        )
                        .child(
                            div()
                                .w(px(164.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .when(admin && !generic, |d| {
                                    d.child(
                                        button(
                                            (
                                                "fleet-chk",
                                                self.devices
                                                    .iter()
                                                    .position(|x| x.id == did_check)
                                                    .unwrap_or(0),
                                            ),
                                            "Check",
                                        )
                                        .h(px(26.))
                                        .px(px(8.))
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.check_connection(&did_check, window, cx)
                                            }),
                                        ),
                                    )
                                    .child(
                                        button(
                                            (
                                                "fleet-ed",
                                                self.devices
                                                    .iter()
                                                    .position(|x| x.id == did_edit)
                                                    .unwrap_or(0),
                                            ),
                                            "Edit",
                                        )
                                        .h(px(26.))
                                        .px(px(8.))
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.open_edit_device(&did_edit, false, window, cx)
                                            }),
                                        ),
                                    )
                                })
                                .when(admin, |d| {
                                    d.child(
                                        icon_button(
                                            (
                                                "fleet-rm",
                                                self.devices
                                                    .iter()
                                                    .position(|x| x.id == did_remove)
                                                    .unwrap_or(0),
                                            ),
                                            crate::assets::ICON_TRASH,
                                            "Remove device",
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.open_remove_device(&did_remove, window, cx)
                                            }),
                                        ),
                                    )
                                }),
                        ),
                );
            }
        }
        if !shown_any {
            body = body.child(div().p(px(24.)).child(hint("No devices match this filter")));
        }
        table = table.child(body);

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(12.))
                    .child(kpi("DEVICES", total.to_string(), colors().text))
                    .child(kpi("CAMERAS", cams.to_string(), colors().text))
                    .child(kpi("ONLINE / CHECKED", ok.to_string(), colors().ok))
                    .child(kpi(
                        "NEEDS ATTENTION",
                        issues.to_string(),
                        if issues > 0 {
                            colors().warn
                        } else {
                            colors().ok
                        },
                    )),
            )
            .child(toolbar)
            .child(table)
    }

    /// Non-modal right-hand Attention Drawer (`03.4`) keeping working cameras live on screen.
    pub fn render_attention_drawer(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if !self.attention_open {
            return None;
        }
        let issues: Vec<&Device> = self
            .devices
            .iter()
            .filter(|d| {
                is_device_issue(
                    self.device_needs_password(d),
                    self.device_health.get(&d.id),
                    self.refusals.held(&d.id).is_some(),
                )
            })
            .collect();
        let admin = self.perms.manage_device;
        Some(
            div()
                .id("attention-drawer")
                .debug_selector(|| "attention-drawer".into())
                .occlude()
                .absolute()
                .top_0()
                .right_0()
                .bottom_0()
                .w(px(396.))
                .overflow_hidden()
                .bg(rgb(colors().bg))
                .border_l_1()
                .border_color(hairline())
                .shadow_lg()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_none()
                        .h(px(46.))
                        .px(px(14.))
                        .border_b_1()
                        .border_color(hairline())
                        .bg(rgb(colors().card))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    icon(crate::assets::ICON_SHIELD_ALERT)
                                        .text_color(rgb(colors().warn)),
                                )
                                .child(heading(format!("Attention ({})", issues.len()))),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .when(admin && !issues.is_empty(), |d| {
                                    d.child(
                                        button("attn-check-all", "Check all").h(px(26.)).on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.check_all_devices(window, cx)
                                            }),
                                        ),
                                    )
                                })
                                .child(
                                    icon_button(
                                        "attn-close",
                                        crate::assets::ICON_X,
                                        "Close attention drawer",
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.attention_open = false;
                                            cx.notify();
                                        },
                                    )),
                                ),
                        ),
                )
                .child(
                    div()
                        .id("attn-list")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p(px(12.))
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .when(issues.is_empty(), |d| {
                            d.child(notice(
                                NoticeKind::Info,
                                "All devices look healthy",
                                "No device reported an error or missing password this session.",
                            ))
                        })
                        .children(issues.into_iter().map(|dev| {
                            let (col, msg) = self.device_status_summary(dev);
                            let did_check = dev.id.clone();
                            let did_edit = dev.id.clone();
                            let needs_pw = self.device_needs_password(dev);
                            div()
                                .flex_none()
                                .p(px(12.))
                                .bg(rgb(colors().card))
                                .border_1()
                                .border_color(hairline())
                                .border_l_2()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .flex_1()
                                                .clip_line()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(dev.name.clone()),
                                        )
                                        .child(
                                            meta(dev.host.clone())
                                                .flex_none()
                                                .max_w(px(150.))
                                                .clip_line(),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(dot(col))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_size(px(12.))
                                                .text_color(rgb(colors().text_2))
                                                .child(msg),
                                        ),
                                )
                                .when(admin && dev.vendor != Vendor::GenericRtsp, |d| {
                                    d.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .child(
                                                primary(
                                                    (
                                                        "attn-edit",
                                                        self.devices
                                                            .iter()
                                                            .position(|x| x.id == did_edit)
                                                            .unwrap_or(0),
                                                    ),
                                                    if needs_pw {
                                                        "Enter password"
                                                    } else {
                                                        "Edit connection"
                                                    },
                                                )
                                                .h(px(26.))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.open_edit_device(
                                                            &did_edit, needs_pw, window, cx,
                                                        )
                                                    },
                                                )),
                                            )
                                            .child(
                                                button(
                                                    (
                                                        "attn-chk",
                                                        self.devices
                                                            .iter()
                                                            .position(|x| x.id == did_check)
                                                            .unwrap_or(0),
                                                    ),
                                                    "Check",
                                                )
                                                .h(px(26.))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.check_connection(
                                                            &did_check, window, cx,
                                                        )
                                                    },
                                                )),
                                            ),
                                    )
                                })
                        })),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{batch_check_targets, format_pulse_summary, is_device_issue};
    use crate::root::DeviceHealth;
    use std::collections::HashMap;
    use vms_domain::{Device, SiteId, Vendor};

    fn fake_device(vendor: Vendor) -> Device {
        let mut d = Device::new(SiteId::new(), "Cam", vendor, "192.168.1.50");
        d.credential_ref = Some(vms_domain::CredentialRef::from_raw("ref"));
        d
    }

    #[test]
    fn fleet_helpers_skip_held_and_generic_devices() {
        use vms_domain::DeviceProblem;

        assert_eq!(
            format_pulse_summary(62, 5, 10, 5),
            "62 cams · 5/10 OK · 5 attention"
        );
        assert_eq!(format_pulse_summary(1, 1, 1, 0), "1 cam · 1/1 OK");
        assert!(is_device_issue(true, None, false));
        assert!(!is_device_issue(false, Some(&DeviceHealth::Ok), false));

        let d_refused = fake_device(Vendor::Hikvision);
        let d_checking = fake_device(Vendor::Dahua);
        let d_generic = fake_device(Vendor::GenericRtsp);
        let d_locked = fake_device(Vendor::Hikvision);
        let mut d_missing = fake_device(Vendor::Hikvision);
        d_missing.credential_ref = None;

        let mut health = HashMap::new();
        health.insert(d_checking.id.clone(), DeviceHealth::Checking);
        health.insert(
            d_locked.id.clone(),
            DeviceHealth::Failed {
                problem: DeviceProblem::Locked {
                    unlock_in_s: Some(60),
                },
                detail: "Locked for 60s".into(),
            },
        );
        let (targets, skipped) = batch_check_targets(
            &[
                d_refused.clone(),
                d_checking,
                d_generic,
                d_locked.clone(),
                d_missing,
            ],
            &health,
            &|id| {
                if *id == d_refused.id {
                    Some((
                        DeviceProblem::CredentialsRejected { tries_left: None },
                        "Wrong password".into(),
                    ))
                } else if *id == d_locked.id {
                    Some((
                        DeviceProblem::Locked {
                            unlock_in_s: Some(60),
                        },
                        "Locked".into(),
                    ))
                } else {
                    None
                }
            },
        );
        assert_eq!(targets, vec![d_locked.id]);
        assert_eq!(skipped, 2);
    }
}
