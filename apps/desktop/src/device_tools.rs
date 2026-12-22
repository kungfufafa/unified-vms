//! Device tools for administrators: finding devices on the local network while adding one,
//! and restarting a saved device.
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::Vendor;
use vms_vendors::discovery::Discovered;

use crate::device_wizard::DeviceWizard;
use crate::dialog::Dialog;
use crate::root::Root;
use crate::theme::*;

/// How long a search of the network collects answers.
const SEARCH_WAIT: Duration = Duration::from_secs(3);

#[derive(Default)]
pub struct FoundDevices {
    /// The search that runs (a [`Root::next_gen`] number).
    pub searching: Option<u64>,
    pub searched: bool,
    pub list: Vec<Discovered>,
    pub error: Option<SharedString>,
}

/// Where "Restart device" stands in the Edit form.
#[derive(Clone, PartialEq, Eq)]
pub enum Restart {
    Idle,
    /// Asked once; the next press restarts.
    Confirm,
    Running(u64),
    Done,
    Failed(String),
}

/// A tool of the Edit form that acts on the device itself.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Restart,
    Clock,
}

/// Brands whose devices can be restarted, and their clock set, from here.
pub fn can_restart(vendor: Vendor) -> bool {
    matches!(
        vendor,
        Vendor::Hikvision | Vendor::Dahua | Vendor::DahuaEasy4ip | Vendor::Imou
    )
}

/// The second line of a found device: its model and brand, as far as it told.
fn found_line(found: &Discovered) -> String {
    match (&found.model, found.vendor) {
        (Some(model), Some(vendor)) => format!("{} · {model}", vendor.label()),
        (Some(model), None) => model.clone(),
        (None, Some(vendor)) => vendor.label().to_string(),
        (None, None) => "Brand not recognized".to_string(),
    }
}

impl Root {
    /// Searches the local network for devices. Nothing is sent to them but the question
    /// who is there: no username, no password.
    pub fn find_devices(&mut self, cx: &mut Context<Self>) {
        if self.found.searching.is_some() {
            return;
        }
        let generation = self.next_gen();
        let session = self.session_gen;
        self.found.searching = Some(generation);
        self.found.error = None;
        let app = self.app.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { app.discover_devices(SEARCH_WAIT) })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.session_gen != session || root.found.searching != Some(generation) {
                    return;
                }
                root.found.searching = None;
                root.found.searched = true;
                match result {
                    Ok(list) => root.found.list = list,
                    Err(e) => {
                        root.found.list.clear();
                        root.found.error = Some(e.to_string().into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Goes on to Connect with the brand and address of a found device.
    fn pick_found(&mut self, found: &Discovered, window: &mut Window, cx: &mut Context<Self>) {
        let Some(vendor) = found.vendor else {
            return;
        };
        self.choose_brand(vendor, window, cx);
        if let Some(Dialog::Device(w)) = &mut self.dialog {
            let address = found.address.clone();
            w.host.update(cx, |t, cx| t.set_text(address, cx));
        }
        cx.notify();
    }

    /// "Find on this network" under the brands of Add device.
    pub fn render_found_devices(&self, cx: &mut Context<Self>) -> Div {
        let found = &self.found;
        let busy = found.searching.is_some();
        let known: Vec<String> = self.devices.iter().map(|d| d.host.clone()).collect();
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pt(px(12.))
            .border_t_1()
            .border_color(hairline())
            .child(
                div()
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
                            .child(heading("Find on this network"))
                            .child(hint(
                                "Lists recorders and cameras that answer, without signing in",
                            )),
                    )
                    .child(if busy {
                        primary_busy("find-devices", "Searching…")
                            .debug_selector(|| "find-devices-btn".into())
                    } else {
                        button(
                            "find-devices",
                            if found.searched {
                                "Search again"
                            } else {
                                "Search"
                            },
                        )
                        .debug_selector(|| "find-devices-btn".into())
                        .on_click(cx.listener(|this, _, _, cx| this.find_devices(cx)))
                    }),
            )
            .when_some(found.error.clone(), |d, e| {
                d.child(notice(
                    NoticeKind::Warn,
                    "The network couldn't be searched",
                    e,
                ))
            })
            .when(
                found.searched && !busy && found.error.is_none() && found.list.is_empty(),
                |d| {
                    d.child(hint(
                        "No device answered. Pick the brand above and type the address; \
                         devices on another network segment don't answer a search",
                    ))
                },
            )
            .children(found.list.iter().enumerate().map(|(i, dev)| {
                let pick = dev.clone();
                let added = known.contains(&dev.address);
                let usable = dev.vendor.is_some() && !added;
                div()
                    .id(("found", i))
                    .h(px(44.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .rounded(px(RADIUS_L))
                    .border_1()
                    .border_color(hairline())
                    .bg(rgb(colors().raised))
                    .when(usable, |d| {
                        d.cursor_pointer()
                            .hover(|s| s.bg(rgb(colors().hover)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.pick_found(&pick, window, cx)
                            }))
                    })
                    .when_some(
                        dev.vendor
                            .and_then(|v| brand_logo(v, BrandLogoSize::Compact)),
                        |row, logo| {
                            row.child(
                                div()
                                    .flex_none()
                                    .w(px(86.))
                                    .flex()
                                    .items_center()
                                    .child(logo),
                            )
                        },
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .clip_line()
                                    .font_family(MONO)
                                    .text_size(px(12.))
                                    .child(dev.address.clone()),
                            )
                            .child(hint(found_line(dev)).clip_line()),
                    )
                    .child(if added {
                        meta("Already added").flex_none().into_any_element()
                    } else if dev.vendor.is_some() {
                        icon(crate::assets::ICON_CHEVRON_RIGHT).into_any_element()
                    } else {
                        meta("Pick the brand above").flex_none().into_any_element()
                    })
            }))
    }

    fn tool_state(w: &mut DeviceWizard, tool: Tool) -> &mut Restart {
        match tool {
            Tool::Restart => &mut w.restart,
            Tool::Clock => &mut w.clock,
        }
    }

    /// Runs `tool` on the device of the open Edit form, after it was confirmed.
    fn run_tool(&mut self, tool: Tool, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let id = w.base.id.clone();
        *Self::tool_state(w, tool) = Restart::Running(generation);
        let session = self.session_gen;
        let app = self.app.clone();
        cx.spawn(async move |this, cx| {
            let did = id.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    match tool {
                        Tool::Restart => app.reboot_device(&did),
                        Tool::Clock => app.set_device_clock(&did),
                    }
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.session_gen != session {
                    return;
                }
                if tool == Tool::Clock && result.is_ok() {
                    // The connection check that follows changed what is saved.
                    root.reload();
                }
                if let Some(Dialog::Device(w)) = &mut root.dialog
                    && w.base.id == id
                    && *Self::tool_state(w, tool) == Restart::Running(generation)
                {
                    *Self::tool_state(w, tool) = match &result {
                        Ok(()) => Restart::Done,
                        Err(e) => Restart::Failed(e.to_string()),
                    };
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn set_tool(&mut self, tool: Tool, state: Restart, cx: &mut Context<Self>) {
        if let Some(Dialog::Device(w)) = &mut self.dialog {
            // One question at a time.
            if state == Restart::Confirm {
                for other in [Tool::Restart, Tool::Clock] {
                    let slot = Self::tool_state(w, other);
                    if *slot == Restart::Confirm {
                        *slot = Restart::Idle;
                    }
                }
            }
            *Self::tool_state(w, tool) = state;
            cx.notify();
        }
    }

    /// "Restart device" and "Set clock" in the footer of the Edit form: one press asks,
    /// the next acts.
    pub fn render_restart(&self, w: &DeviceWizard, cx: &mut Context<Self>) -> Div {
        let row = div().flex_none().flex().items_center().gap(px(8.));
        if !can_restart(w.base.vendor) {
            return row;
        }
        let asking = [(Tool::Restart, &w.restart), (Tool::Clock, &w.clock)]
            .into_iter()
            .find(|(_, state)| **state == Restart::Confirm)
            .map(|(tool, _)| tool);
        if let Some(tool) = asking {
            return row
                .child(
                    danger(
                        "device-tool-confirm",
                        match tool {
                            Tool::Restart => "Restart now",
                            Tool::Clock => "Set clock now",
                        },
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.run_tool(tool, cx))),
                )
                .child(text_button("device-tool-cancel", "Cancel").on_click(
                    cx.listener(move |this, _, _, cx| this.set_tool(tool, Restart::Idle, cx)),
                ));
        }
        let control = |tool: Tool, state: &Restart| {
            let (id, idle, running) = match tool {
                Tool::Restart => ("device-restart", "Restart device", "Restarting…"),
                Tool::Clock => ("device-clock", "Set clock", "Setting…"),
            };
            match state {
                Restart::Running(_) => danger_busy(id, running),
                _ => button(id, idle).on_click(
                    cx.listener(move |this, _, _, cx| this.set_tool(tool, Restart::Confirm, cx)),
                ),
            }
        };
        row.child(control(Tool::Restart, &w.restart))
            .child(control(Tool::Clock, &w.clock))
    }

    /// What the device tools have to say above the footer.
    pub fn render_restart_result(&self, w: &DeviceWizard) -> Option<Div> {
        let clock_first = matches!(
            w.clock,
            Restart::Confirm | Restart::Done | Restart::Failed(_)
        ) && !matches!(w.restart, Restart::Confirm);
        if clock_first {
            return match &w.clock {
                Restart::Confirm => Some(notice(
                    NoticeKind::Warn,
                    "Set this device's clock to this computer's time?",
                    "On Hikvision the clock is then set by hand: a recorder that followed a time server (NTP) stops following it until that is switched on again in the recorder",
                )),
                Restart::Done => Some(notice(
                    NoticeKind::Info,
                    "The clock is set",
                    "The connection was checked again, so recording times use the new clock",
                )),
                Restart::Failed(why) => Some(notice(
                    NoticeKind::Error,
                    "The clock wasn't set",
                    why.clone(),
                )),
                _ => None,
            };
        }
        match &w.restart {
            Restart::Confirm => Some(notice(
                NoticeKind::Warn,
                "Restart this device?",
                "It is away for a minute or two. Its cameras go offline and nothing is recorded meanwhile",
            )),
            Restart::Done => Some(notice(
                NoticeKind::Info,
                "The device is restarting",
                "Its cameras come back by themselves in a minute or two",
            )),
            Restart::Failed(why) => Some(notice(
                NoticeKind::Error,
                "The device didn't restart",
                why.clone(),
            )),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{can_restart, found_line};
    use vms_domain::Vendor;
    use vms_vendors::discovery::Discovered;

    #[test]
    fn found_devices_read_brand_then_model() {
        let dev = |model: Option<&str>, vendor| Discovered {
            serial: None,
            address: "192.168.1.64".into(),
            model: model.map(str::to_string),
            vendor,
        };
        assert_eq!(
            found_line(&dev(Some("DS-7608NI"), Some(Vendor::Hikvision))),
            "Hikvision · DS-7608NI"
        );
        assert_eq!(found_line(&dev(Some("IPC"), None)), "IPC");
        assert_eq!(found_line(&dev(None, None)), "Brand not recognized");
    }

    #[test]
    fn only_brands_with_a_local_web_api_restart() {
        assert!(can_restart(Vendor::Dahua));
        assert!(!can_restart(Vendor::Ezviz));
        assert!(!can_restart(Vendor::GenericRtsp));
    }
}
