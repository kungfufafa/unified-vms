//! "Shop console" (docs/SITE_LINK.md): the owner saves the hub address, its fingerprint, the
//! owner token and, optionally, the address shops dial, and the app opens as the read-only
//! console for their shops at its next launch. Leaving the console forgets them, and the next
//! launch opens this computer's own cameras.

use std::net::SocketAddr;

use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{Role, VmsError};

use crate::backend::Backend;
use crate::dialog::{Dialog, DialogFrame, checked_field};
use crate::problem_text::{message, sentence};
use crate::root::{Root, Screen, input};
use crate::site_link_config::{
    SiteLinkConfig, agent_addr, hub_pin, leave_console, load_owner, save_console,
};
use crate::text_input::{Edited, TextInput};
use crate::theme::*;

const HUB_HELP: &str = "Enter the hub as address:port, e.g. 203.0.113.7:7443";

pub struct SiteLinkSetup {
    pub hub: Entity<TextInput>,
    pub fingerprint: Entity<TextInput>,
    pub token: Entity<TextInput>,
    pub agent: Entity<TextInput>,
    /// An owner token is saved, so an empty token field keeps it.
    pub token_saved: bool,
    /// A hub or an owner token is saved, so there is a console to leave.
    pub configured: bool,
    pub stage: Stage,
    pub hub_error: Option<SharedString>,
    pub fingerprint_error: Option<SharedString>,
    pub token_error: Option<SharedString>,
    pub agent_error: Option<SharedString>,
    pub error: Option<SharedString>,
    _edits: [Subscription; 4],
}

pub enum Stage {
    Editing,
    /// The task saves the hub and the token.
    Saving(u64),
    /// "Leave the console?" waits for a click.
    ConfirmLeave,
    /// The task forgets the hub, the shops and the token.
    Leaving(u64),
    /// The next launch opens the console.
    Saved,
    /// The next launch opens this computer's own cameras.
    Left,
}

impl SiteLinkSetup {
    pub fn busy(&self) -> bool {
        matches!(self.stage, Stage::Saving(_) | Stage::Leaving(_))
    }

    pub fn focus_order(&self, cx: &App) -> Vec<FocusHandle> {
        match self.stage {
            Stage::Editing | Stage::Saving(_) => {
                vec![
                    self.hub.focus_handle(cx),
                    self.fingerprint.focus_handle(cx),
                    self.token.focus_handle(cx),
                    self.agent.focus_handle(cx),
                ]
            }
            Stage::ConfirmLeave | Stage::Leaving(_) | Stage::Saved | Stage::Left => Vec::new(),
        }
    }
}

impl Root {
    /// Whether the shop console settings open: in the console, on a fresh install, or for
    /// this computer's System owner.
    pub fn site_link_allowed(&self) -> bool {
        match &self.app {
            Backend::Remote(_) => false,
            Backend::Fleet(_) => true,
            Backend::Local(_) if self.screen == Screen::Main => self
                .app
                .current_user()
                .is_some_and(|u| u.role == Role::SystemOwner),
            Backend::Local(_) => self.bootstrap,
        }
    }

    pub fn open_site_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.site_link_allowed() {
            return;
        }
        let saved = SiteLinkConfig::load(&self.data_dir);
        let token_saved = load_owner(self.secrets.as_ref()).is_some();
        let hub = saved
            .as_ref()
            .map(|c| c.hub.to_string())
            .unwrap_or_default();
        let hub = input(cx, "address:port", false, &hub);
        let fingerprint = saved
            .as_ref()
            .and_then(|c| c.fingerprint.as_deref())
            .unwrap_or_default();
        let fingerprint = input(cx, "64 hexadecimal characters", false, fingerprint);
        let token = input(cx, "Set on the hub", true, "");
        let agent = saved
            .as_ref()
            .and_then(|c| c.agent)
            .map(|agent| agent.to_string())
            .unwrap_or_default();
        let agent = input(cx, "address:port", false, &agent);
        let edits = [
            cx.subscribe(&hub, |root, _, _: &Edited, cx| {
                if let Some(d) = root.site_link_dialog() {
                    d.hub_error = None;
                    d.error = None;
                    cx.notify();
                }
            }),
            cx.subscribe(&fingerprint, |root, _, _: &Edited, cx| {
                if let Some(d) = root.site_link_dialog() {
                    d.fingerprint_error = None;
                    d.error = None;
                    cx.notify();
                }
            }),
            cx.subscribe(&token, |root, _, _: &Edited, cx| {
                if let Some(d) = root.site_link_dialog() {
                    d.token_error = None;
                    d.error = None;
                    cx.notify();
                }
            }),
            cx.subscribe(&agent, |root, _, _: &Edited, cx| {
                if let Some(d) = root.site_link_dialog() {
                    d.agent_error = None;
                    d.error = None;
                    cx.notify();
                }
            }),
        ];
        let dialog = SiteLinkSetup {
            hub,
            fingerprint,
            token,
            agent,
            token_saved,
            configured: saved.is_some() || token_saved,
            stage: Stage::Editing,
            hub_error: None,
            fingerprint_error: None,
            token_error: None,
            agent_error: None,
            error: None,
            _edits: edits,
        };
        self.open_dialog(Dialog::SiteLink(Box::new(dialog)), window, cx);
    }

    fn site_link_dialog(&mut self) -> Option<&mut SiteLinkSetup> {
        match &mut self.dialog {
            Some(Dialog::SiteLink(d)) => Some(d),
            _ => None,
        }
    }

    fn site_link_task(&mut self, task: u64) -> Option<&mut SiteLinkSetup> {
        self.site_link_dialog()
            .filter(|d| matches!(d.stage, Stage::Saving(t) | Stage::Leaving(t) if t == task))
    }

    fn site_link_stage(&mut self, stage: Stage, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(d) = self.site_link_dialog() {
            d.stage = stage;
            d.error = None;
        }
        self.refocus_dialog(window, cx);
        cx.notify();
    }

    /// Checks the hub address, that a remote hub has its fingerprint, that a token is saved
    /// or typed, and the shop connection address when one is typed, then saves them.
    pub fn save_site_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.site_link_dialog() else {
            return;
        };
        if !matches!(d.stage, Stage::Editing) {
            return;
        }
        d.hub_error = None;
        d.fingerprint_error = None;
        d.token_error = None;
        d.agent_error = None;
        d.error = None;
        let Ok(hub) = d.hub.read(cx).text().trim().parse::<SocketAddr>() else {
            d.hub_error = Some(HUB_HELP.into());
            window.focus(&d.hub.focus_handle(cx));
            cx.notify();
            return;
        };
        let fingerprint = d.fingerprint.read(cx).text().trim().to_string();
        let fingerprint = (!fingerprint.is_empty()).then_some(fingerprint);
        if let Err(error) = hub_pin(hub, fingerprint.as_deref()) {
            d.fingerprint_error = Some(message(&error).into());
            window.focus(&d.fingerprint.focus_handle(cx));
            cx.notify();
            return;
        }
        let token = d.token.read(cx).text().trim().to_string();
        if token.is_empty() && !d.token_saved {
            d.token_error = Some("Enter the owner token set on the hub".into());
            window.focus(&d.token.focus_handle(cx));
            cx.notify();
            return;
        }
        let agent = d.agent.read(cx).text().trim().to_string();
        if let Err(error) = agent_addr(Some(&agent)) {
            d.agent_error = Some(message(&error).into());
            window.focus(&d.agent.focus_handle(cx));
            cx.notify();
            return;
        }
        let task = self.next_gen();
        if let Some(d) = self.site_link_dialog() {
            d.stage = Stage::Saving(task);
        }
        cx.notify();
        let (dir, store) = (self.data_dir.clone(), self.secrets.clone());
        cx.spawn_in(window, async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move {
                    let owner = (!token.is_empty()).then_some(token.as_str());
                    save_console(
                        &dir,
                        store.as_ref(),
                        hub,
                        fingerprint.as_deref(),
                        Some(&agent),
                        owner,
                    )
                })
                .await;
            let _ = this.update_in(cx, |root, window, cx| {
                let Some(d) = root.site_link_task(task) else {
                    return;
                };
                let field = match saved {
                    Ok(()) => {
                        d.stage = Stage::Saved;
                        None
                    }
                    Err(VmsError::Validation(error)) => {
                        d.stage = Stage::Editing;
                        d.token_error = Some(sentence(&error).into());
                        Some(d.token.focus_handle(cx))
                    }
                    Err(error) => {
                        d.stage = Stage::Editing;
                        d.error = Some(message(&error).into());
                        None
                    }
                };
                match field {
                    Some(field) => window.focus(&field),
                    None => root.refocus_dialog(window, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn leave_site_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self
            .site_link_dialog()
            .is_some_and(|d| matches!(d.stage, Stage::ConfirmLeave))
        {
            return;
        }
        let task = self.next_gen();
        self.site_link_stage(Stage::Leaving(task), window, cx);
        let (dir, store) = (self.data_dir.clone(), self.secrets.clone());
        cx.spawn_in(window, async move |this, cx| {
            let left = cx
                .background_executor()
                .spawn(async move { leave_console(&dir, store.as_ref()) })
                .await;
            let _ = this.update_in(cx, |root, window, cx| {
                let Some(d) = root.site_link_task(task) else {
                    return;
                };
                match left {
                    Ok(()) => d.stage = Stage::Left,
                    Err(error) => {
                        d.stage = Stage::ConfirmLeave;
                        d.error = Some(message(&error).into());
                    }
                }
                root.refocus_dialog(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn site_link_frame(&self, d: &SiteLinkSetup, cx: &mut Context<Self>) -> DialogFrame {
        let busy = d.busy();
        match d.stage {
            Stage::Editing | Stage::Saving(_) => {
                let save = if busy {
                    primary_busy("site-link-save", "Saving…")
                } else {
                    primary("site-link-save", "Save").on_click(
                        cx.listener(|this, _, window, cx| this.save_site_link(window, cx)),
                    )
                };
                let cancel = button("site-link-cancel", "Cancel")
                    .when(busy, |b| b.opacity(0.5).cursor_default())
                    .when(!busy, |b| {
                        b.on_click(
                            cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
                        )
                    });
                DialogFrame::new("Shop console")
                    .child(hint(
                        "View your shops from this computer, read-only. Enter your hub's address, its fingerprint and the owner token set on the hub.",
                    ))
                    .child(checked_field(
                        "Hub address",
                        &d.hub,
                        d.hub_error.as_ref(),
                        None,
                    ))
                    .child(checked_field(
                        "Hub fingerprint",
                        &d.fingerprint,
                        d.fingerprint_error.as_ref(),
                        Some("From the hub when it starts (fingerprint=…). Leave empty only for a hub on this computer."),
                    ))
                    .child(checked_field(
                        "Owner token",
                        &d.token,
                        d.token_error.as_ref(),
                        Some(if d.token_saved {
                            "Saved. Leave empty to keep it."
                        } else {
                            "Not set"
                        }),
                    ))
                    .child(checked_field(
                        "Shop connection address",
                        &d.agent,
                        d.agent_error.as_ref(),
                        Some("Optional. The hub's agent port that shops reach, e.g. 203.0.113.7:7700. With it and the fingerprint, Add shop shows one code a shop scans to connect."),
                    ))
                    .when_some(d.error.clone(), |f, e| {
                        f.child(notice(NoticeKind::Error, "Couldn't save the console", e))
                    })
                    .when(d.configured && !busy, |f| {
                        f.footer_left(
                            button("site-link-leave", "Leave the console…")
                                .debug_selector(|| "site-link-leave".into())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.site_link_stage(Stage::ConfirmLeave, window, cx)
                                })),
                        )
                    })
                    .footer_right(cancel)
                    .footer_right(save)
            }
            Stage::ConfirmLeave | Stage::Leaving(_) => {
                let leave = if busy {
                    danger_busy("site-link-leave-confirm", "Leaving…")
                } else {
                    danger("site-link-leave-confirm", "Leave the console")
                        .debug_selector(|| "site-link-leave-confirm".into())
                        .on_click(
                            cx.listener(|this, _, window, cx| this.leave_site_link(window, cx)),
                        )
                };
                let back = button("site-link-back", "Back")
                    .when(busy, |b| b.opacity(0.5).cursor_default())
                    .when(!busy, |b| {
                        b.on_click(cx.listener(|this, _, window, cx| {
                            this.site_link_stage(Stage::Editing, window, cx)
                        }))
                    });
                DialogFrame::new("Leave the shop console?")
                    .child(notice(
                        NoticeKind::Warn,
                        "The hub address, owner token and shop list are removed from this computer",
                        "Your shops keep running. To view them here again, set up the console and add each shop again.",
                    ))
                    .when_some(d.error.clone(), |f, e| {
                        f.child(notice(NoticeKind::Error, "Couldn't leave the console", e))
                    })
                    .footer_left(back)
                    .footer_right(leave)
            }
            Stage::Saved | Stage::Left => {
                let fleet = self.app.fleet().is_some();
                let (title, body) = match (&d.stage, fleet) {
                    (Stage::Saved, false) => (
                        "Shop console saved",
                        "Restart the app to open your shop console.",
                    ),
                    (Stage::Saved, true) => {
                        ("Saved", "Reopen the app for the change to take effect.")
                    }
                    (_, true) => (
                        "You left the shop console",
                        "Reopen the app for the change to take effect.",
                    ),
                    (_, false) => ("Shop console removed", ""),
                };
                DialogFrame::new("Shop console")
                    .child(
                        notice(NoticeKind::Info, title, body)
                            .debug_selector(|| "site-link-reopen".into()),
                    )
                    .footer_right(
                        primary("site-link-done", "Done").on_click(
                            cx.listener(|this, _, window, cx| this.close_dialog(window, cx)),
                        ),
                    )
            }
        }
    }
}
