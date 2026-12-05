use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{Channel, Device, DeviceId, GridSize, Site, Vendor};
use vms_security::DeviceCredential;

use crate::root::Root;
use crate::theme::*;

const VENDORS: [Vendor; 4] = [
    Vendor::Hikvision,
    Vendor::Dahua,
    Vendor::Ezviz,
    Vendor::GenericRtsp,
];

impl Root {
    /// Health counters for the cameras on screen (PRD dashboard).
    fn render_health(&self) -> Div {
        use vms_domain::SessionState as S;
        let (mut live, mut playback, mut waiting, mut offline) = (0, 0, 0, 0);
        for t in self.tiles.iter().filter(|t| t.channel.is_some()) {
            match t.state() {
                S::Playing | S::Paused if t.playback.is_some() => playback += 1,
                S::Playing | S::Paused => live += 1,
                S::Offline { .. } => offline += 1,
                S::Idle => {}
                _ => waiting += 1,
            }
        }
        div()
            .flex()
            .gap_2()
            .text_xs()
            .child(
                div()
                    .text_color(rgb(0x22c55e))
                    .child(format!("{live} live")),
            )
            .when(playback > 0, |d| {
                d.child(
                    div()
                        .text_color(rgb(0x60a5fa))
                        .child(format!("{playback} playback")),
                )
            })
            .child(
                div()
                    .text_color(rgb(0xeab308))
                    .child(format!("{waiting} connecting")),
            )
            .child(
                div()
                    .text_color(rgb(0xef4444))
                    .child(format!("{offline} offline")),
            )
    }

    pub fn render_main(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let user = self
            .app
            .current_user()
            .map(|u| format!("{} · {}", u.display_name, u.role.label()));
        let top = div()
            .h(px(40.))
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .child("Unified VMS"),
            )
            .child(div().flex_1())
            .child(self.render_health())
            .children(GridSize::ALL.map(|g| {
                toggle(
                    ("grid", g.cells()),
                    format!("{}", g.cells()),
                    self.grid == g,
                )
                .on_click(cx.listener(move |this, _, window, cx| this.set_grid(g, window, cx)))
            }))
            .child(
                toggle("users", "Users", self.show_users).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.toggle_users();
                        cx.notify();
                    },
                )),
            )
            .child(
                toggle("audit", "Audit", self.show_audit).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.show_audit = !this.show_audit;
                        if this.show_audit {
                            this.show_users = false;
                            match this.app.audit_events(300) {
                                Ok(a) => this.audit = a,
                                Err(e) => {
                                    this.show_audit = false;
                                    this.set_status(e.to_string(), true);
                                }
                            }
                        }
                        cx.notify();
                    },
                )),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(user.unwrap_or_default()),
            )
            .child(
                button("logout", "Sign out")
                    .on_click(cx.listener(|this, _, window, cx| this.logout(window, cx))),
            );
        div().size_full().flex().flex_col().child(top).child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(self.render_sidebar(cx))
                .child(self.render_grid(cx))
                .child(self.render_right(cx)),
        )
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let q = self.search.read(cx).text().trim().to_lowercase();
        let hit = |s: &str| q.is_empty() || s.to_lowercase().contains(&q);
        let mut list = div()
            .id("tree")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_1()
            .overflow_y_scroll();
        for site in &self.sites {
            let site_hit = hit(&site.name);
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
            list = list.child(
                div()
                    .mt_2()
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .child(format!("{}  ({})", site.name, site.timezone)),
            );
            for (dev, chans) in shown {
                let did = dev.id.clone();
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_xs().child(format!(
                            "{} · {} {}",
                            dev.name,
                            dev.vendor.label(),
                            dev.kind.label()
                        )))
                        .child(
                            button(SharedString::from(format!("probe-{}", dev.id)), "Probe")
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.probe(did.clone(), cx)),
                                ),
                        ),
                );
                for ch in chans {
                    let c = ch.clone();
                    let e = ch.clone();
                    let row = div()
                        .id(SharedString::from(format!("ch-{}", ch.id)))
                        .flex_1()
                        .pl_4()
                        .rounded_sm()
                        .text_sm()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(0x252a33)))
                        .child(format!("- {}", ch.name))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.assign_channel(&c, window, cx)
                        }));
                    list = list.child(div().flex().items_center().child(row).child(
                        button(SharedString::from(format!("edit-{}", ch.id)), "Edit").on_click(
                            cx.listener(move |this, _, _, cx| this.open_editor(e.clone(), cx)),
                        ),
                    ));
                }
            }
        }
        div()
            .w(px(300.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .bg(rgb(PANEL))
            .border_r_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(heading("LOCATIONS & CAMERAS"))
                    .child(
                        button("add-dev", if self.form.open { "Close" } else { "+ Device" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.form.open = !this.form.open;
                                cx.notify();
                            })),
                    ),
            )
            .child(self.search.clone())
            .when(self.form.open, |d| d.child(self.render_form(cx)))
            .when_some(self.render_editor(cx), |d, e| d.child(e))
            .child(list.child(self.render_organize(cx)))
            .child(
                button("demo", "Add simulator site")
                    .on_click(cx.listener(|this, _, _, cx| this.add_simulator(cx))),
            )
    }

    fn render_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let f = &self.form;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(rgb(BORDER))
            .child(field("Site name", f.site_name.clone()))
            .child(field("Site timezone (IANA)", f.site_tz.clone()))
            .child(div().flex().flex_wrap().gap_1().children(VENDORS.map(|v| {
                toggle(
                    SharedString::from(format!("v-{}", v.as_str())),
                    v.label(),
                    f.vendor == v,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.form.vendor = v;
                    cx.notify();
                }))
            })))
            .child(field("Device name", f.name.clone()))
            .child(field(
                "Host / IP (no scheme, no credentials)",
                f.host.clone(),
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(field("HTTP port", f.http_port.clone()).flex_1())
                    .child(field("RTSP port", f.rtsp_port.clone()).flex_1()),
            )
            .child(
                toggle("https", "HTTPS (verified TLS)", f.https).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.form.https = !this.form.https;
                        cx.notify();
                    },
                )),
            )
            .child(field("Username", f.user.clone()))
            .child(field(
                "Password (stored in OS credential vault)",
                f.pass.clone(),
            ))
            .child(
                primary("save-dev", "Save & probe")
                    .on_click(cx.listener(|this, _, _, cx| this.save_device_form(cx))),
            )
    }

    fn ensure_site(&mut self, name: &str, tz: &str) -> vms_domain::VmsResult<Site> {
        if let Some(s) = self
            .sites
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name.trim()))
        {
            return Ok(s.clone());
        }
        let site = Site::new(name, tz)?;
        self.app.save_site(&site)?;
        self.sites.push(site.clone());
        Ok(site)
    }

    fn save_device_form(&mut self, cx: &mut Context<Self>) {
        let t = |e: &Entity<crate::text_input::TextInput>| e.read(cx).text().trim().to_string();
        let (site_name, tz) = (t(&self.form.site_name), t(&self.form.site_tz));
        let (name, host) = (t(&self.form.name), t(&self.form.host));
        let (http, rtsp, user) = (
            t(&self.form.http_port),
            t(&self.form.rtsp_port),
            t(&self.form.user),
        );
        let pass = self.form.pass.read(cx).text();
        let result = (|| {
            let site = self.ensure_site(&site_name, &tz)?;
            let mut d = Device::new(site.id, name, self.form.vendor, host);
            let port = |s: &str| {
                s.parse::<u16>()
                    .map_err(|_| vms_domain::VmsError::Validation(format!("invalid port '{s}'")))
            };
            d.http_port = port(&http)?;
            d.rtsp_port = port(&rtsp)?;
            d.https = self.form.https;
            let cred =
                (!user.is_empty()).then(|| DeviceCredential::new(user.clone(), pass.clone()));
            self.app.save_device(&mut d, cred.as_ref())?;
            Ok::<_, vms_domain::VmsError>(d.id)
        })();
        self.form.pass.update(cx, |t, cx| t.set_text("", cx));
        match result {
            Ok(id) => {
                self.form.open = false;
                self.reload();
                self.probe(id, cx);
            }
            Err(e) => self.set_status(e.to_string(), true),
        }
        cx.notify();
    }

    pub fn probe(&mut self, id: DeviceId, cx: &mut Context<Self>) {
        self.set_status("Probing device…", false);
        let app = self.app.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { app.probe_device(&id) })
                .await;
            let _ = this.update(cx, |root, cx| {
                match res {
                    Ok(r) => {
                        let model = r.model.unwrap_or_else(|| "unknown".into());
                        root.set_status(
                            format!("Probe ok: {} channel(s), model {model}", r.channels.len()),
                            false,
                        )
                    }
                    Err(e) => root.set_status(format!("Probe failed: {e}"), true),
                }
                root.reload();
                cx.notify();
            });
        })
        .detach();
    }

    /// Register the local `vms-simulator` (rtsp://127.0.0.1:8554/chN/main|sub) as a generic RTSP recorder.
    fn add_simulator(&mut self, cx: &mut Context<Self>) {
        let result = (|| {
            let site = self.ensure_site("Simulator Lab", "Asia/Jakarta")?;
            // Re-running setup only adds what is missing.
            let existing: Vec<String> = self
                .app
                .devices(Some(&site.id))?
                .into_iter()
                .map(|d| d.name)
                .collect();
            let has = |name: &str| existing.iter().any(|n| n == name);
            let cred = match (
                std::env::var("VMS_SIM_USER"),
                std::env::var("VMS_SIM_PASSWORD"),
            ) {
                (Ok(u), Ok(p)) => Some(DeviceCredential::new(u, p)),
                _ => None,
            };
            if !has("vms-simulator") {
                let mut d = Device::new(
                    site.id.clone(),
                    "vms-simulator",
                    Vendor::GenericRtsp,
                    "127.0.0.1",
                );
                d.rtsp_port = 8554;
                self.app.save_device(&mut d, cred.as_ref())?;
                for i in 1..=4u32 {
                    let mut ch = Channel::new(d.id.clone(), i, format!("Sim Camera {i}"))?;
                    ch.live_path_override = Some(format!("/ch{i}/main"));
                    ch.sub_path_override = Some(format!("/ch{i}/sub"));
                    self.app.save_channel(&ch)?;
                }
            }
            if let Some(cred) = cred.as_ref().filter(|_| !has("vms-simulator NVR")) {
                // The simulator's mock ISAPI recorder needs Digest credentials.
                let mut nvr = Device::new(
                    site.id.clone(),
                    "vms-simulator NVR",
                    Vendor::Hikvision,
                    "127.0.0.1",
                );
                nvr.http_port = 8580;
                nvr.rtsp_port = 8554;
                self.app.save_device(&mut nvr, Some(cred))?;
            }
            Ok::<_, vms_domain::VmsError>(())
        })();
        match result {
            Ok(()) => self.set_status(
                "Simulator site added. Start `vms-simulator`, then probe \"vms-simulator NVR\" (if added) for recordings.",
                false,
            ),
            Err(e) => self.set_status(e.to_string(), true),
        }
        self.reload();
        cx.notify();
    }
}
