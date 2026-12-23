//! System Settings Hub (`Page::Settings`, `07.3`) and Top-Right Account Popover Menu (`03.8`).
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{DeviceHealthSettings, VmsError};

use crate::root::{Page, Root, SECRETS_TITLE, input, secrets_help};
use crate::setup_transfer::{start_folder, write_atomically};
use crate::text_input::TextInput;
use crate::theme::*;
use crate::update_ui::UpdateStatus;

const VENDOR_INTEGRATIONS: [(&str, bool); 9] = [
    ("Hikvision Local", true),
    ("Hik-Connect Cloud", true),
    ("Dahua Local", true),
    ("Dahua P2P", true),
    ("EZVIZ Local", true),
    ("EZVIZ Cloud", true),
    ("Imou P2P", true),
    ("Generic RTSP", true),
    ("ONVIF Profile S / G", true),
];

const HEALTH_FIELDS: [&str; 3] = [
    "Offline threshold (seconds)",
    "Check interval (seconds)",
    "Alert cooldown (seconds)",
];

#[derive(Default)]
pub struct HealthForm {
    values: Option<[Entity<TextInput>; 3]>,
    enabled: bool,
    busy: bool,
    saved: bool,
    error: Option<String>,
    generation: u64,
}

impl Root {
    /// Clean 2-column System Settings workspace reached via the left-rail Settings gear or Account menu.
    pub fn render_settings_page(&self, cx: &mut Context<Self>) -> Div {
        let standalone = self.app.remote().is_none();
        let admin = self.perms.manage_device;
        let export_diagnostics = self.app.can_connect_devices();
        let export_running = self.rec.export_cancel.is_some();
        let scard = |icon_path: &'static str, title: &'static str, sub: &'static str, body: Div| {
            card()
                .flex_1()
                .min_w(px(420.))
                .gap(px(0.))
                .p(px(0.))
                .child(
                    div()
                        .px(px(14.))
                        .py(px(12.))
                        .border_b_1()
                        .border_color(hairline())
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(icon(icon_path).text_color(rgb(colors().accent_ink)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(1.))
                                .child(heading(title))
                                .child(hint(sub)),
                        ),
                )
                .child(div().p(px(14.)).flex().flex_col().gap(px(10.)).child(body))
        };

        let uvms_card = scard(
            crate::assets::ICON_HARD_DRIVE,
            "Setup file (.uvms)",
            "Encrypted AES-256-GCM workstation backup & migration",
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .pb(px(10.))
                        .border_b_1()
                        .border_color(hairline())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(heading("Export setup file"))
                                .child(hint(
                                    "Sites, devices, layouts + optional System-owner accounts",
                                )),
                        )
                        .child(
                            icon_label_button(
                                "set-uvms-export",
                                crate::assets::ICON_SETUP,
                                "Export…",
                            )
                            .when(!admin || self.devices.is_empty(), |b| {
                                b.opacity(0.5).cursor_default()
                            })
                            .when(
                                admin && !self.devices.is_empty(),
                                |b| {
                                    b.on_click(cx.listener(|this, _, window, cx| {
                                        this.open_export_setup(window, cx)
                                    }))
                                },
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(heading("Import setup file"))
                                .child(hint(
                                    "Dry-run collision preview + safe 64-host connection check",
                                )),
                        )
                        .child(
                            icon_label_button(
                                "set-uvms-import",
                                crate::assets::ICON_DOWNLOAD,
                                "Import…",
                            )
                            .when(!admin, |b| b.opacity(0.5).cursor_default())
                            .when(admin, |b| {
                                b.on_click(cx.listener(|this, _, window, cx| {
                                    this.open_import_setup(window, cx)
                                }))
                            }),
                        ),
                ),
        );

        let update_state_line = match &self.update.status {
            UpdateStatus::Available(rel) => {
                format!("Version {} available (SHA-256 verified release)", rel.tag)
            }
            UpdateStatus::Checking => "Checking GitHub releases…".into(),
            UpdateStatus::Downloading { .. } => "Downloading signed installer…".into(),
            UpdateStatus::Verifying { .. } => "Verifying SHA-256 checksum…".into(),
            UpdateStatus::DownloadedManual { release, .. } => {
                format!("{} downloaded and verified", release.tag)
            }
            UpdateStatus::UpToDate { .. } => {
                format!("Up to date ({})", self.update.current.display)
            }
            _ => format!("Current version: {}", self.update.current.display),
        };
        let update_card = scard(
            crate::assets::ICON_PROBE,
            "Software update",
            "Signed desktop releases & active MP4 export guard",
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(heading(update_state_line))
                                .child(hint("Checks SHA-256 digest before prompting to restart")),
                        )
                        .child(
                            button("set-open-update", "Check & manage…")
                                .when(!admin, |b| b.opacity(0.5).cursor_default())
                                .when(admin, |b| {
                                    b.on_click(cx.listener(|this, _, window, cx| {
                                        this.open_update_dialog(window, cx)
                                    }))
                                }),
                        ),
                )
                .when(export_running, |d| {
                    d.child(notice(
                        NoticeKind::Warn,
                        "Active MP4 export running",
                        "Restarts for software updates are guarded until the running export finishes or is cancelled.",
                    ))
                }),
        );

        let keyring_card = scard(
            crate::assets::ICON_KEY,
            "Device password vault",
            "Encrypted credential storage backend",
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .items_start()
                                .gap(px(4.))
                                .child(if !admin {
                                    status_pill("Managed by administrators", colors().muted, false)
                                } else {
                                    status_pill(
                                        if self.secrets_ok {
                                            "Password Vault Ready"
                                        } else {
                                            SECRETS_TITLE
                                        },
                                        if self.secrets_ok {
                                            colors().ok
                                        } else {
                                            colors().warn
                                        },
                                        true,
                                    )
                                })
                                .child(hint(format!("Backend: {}", self.app.secret_backend()))),
                        )
                        .when(admin, |d| {
                            d.child(button("set-recheck-keyring", "Verify vault").on_click(
                                cx.listener(|this, _, _, cx| this.check_secrets(true, cx)),
                            ))
                        }),
                )
                .when(!self.secrets_ok, |d| {
                    d.child(notice(NoticeKind::Warn, SECRETS_TITLE, secrets_help()))
                }),
        );

        let user = self.app.current_user();
        let is_owner = user
            .as_ref()
            .is_some_and(|u| u.role == vms_domain::Role::SystemOwner);
        let appearance_card = scard(
            crate::assets::ICON_SLIDERS,
            "Appearance & operator session",
            "Theme parity with #090908 dark video surface",
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(heading("Interface theme").flex_1().min_w_0())
                        .child(
                            segmented().children(
                                [
                                    (ThemeMode::Dark, "Dark · Carbon"),
                                    (ThemeMode::Light, "Light · Paper"),
                                ]
                                .into_iter()
                                .map(|(m, lbl)| {
                                    toggle(("set-theme", m as usize), lbl, mode() == m)
                                        .h(px(26.))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if mode() != m && toggle_mode().is_err() {
                                                this.set_status(
                                                    "Theme changed, could not persist",
                                                    true,
                                                );
                                            }
                                            cx.refresh_windows();
                                        }))
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(heading("Add device"))
                                .child(hint(
                                    "Classic starts with the brand list, as before. Saved \
                                     devices are the same either way",
                                )),
                        )
                        .child(segmented().children(
                            [(false, "Guided"), (true, "Classic")].into_iter().map(
                                |(classic, lbl)| {
                                    toggle(
                                        ("set-add-wizard", classic as usize),
                                        lbl,
                                        crate::device_wizard::classic_wizard() == classic,
                                    )
                                    .h(px(26.))
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            if crate::device_wizard::set_classic_wizard(classic)
                                                .is_err()
                                            {
                                                this.set_status(
                                                    "Add device changed, could not persist",
                                                    true,
                                                );
                                            }
                                            cx.notify();
                                        },
                                    ))
                                },
                            ),
                        )),
                )
                .child(
                    div()
                        .pt(px(10.))
                        .border_t_1()
                        .border_color(hairline())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(heading(
                                    user.as_ref()
                                        .map(|u| format!("{} ({})", u.display_name, u.role.label()))
                                        .unwrap_or_else(|| "Active session".into()),
                                ))
                                .child(hint("12-hour workstation session token")),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    icon_label_button(
                                        "set-shortcuts",
                                        crate::assets::ICON_KEYBOARD,
                                        "Shortcuts",
                                    )
                                    .on_click(cx.listener(
                                        |this, _, window, cx| {
                                            this.open_shortcuts_dialog(window, cx)
                                        },
                                    )),
                                )
                                .child(
                                    icon_label_button(
                                        "set-signout",
                                        crate::assets::ICON_LOG_OUT,
                                        "Sign out",
                                    )
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.logout(window, cx)),
                                    ),
                                ),
                        ),
                ),
        );

        let integrations_card = scard(
            crate::assets::ICON_DEVICE,
            "Supported connection modes",
            "Local, cloud, ONVIF and RTSP connections",
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .children(VENDOR_INTEGRATIONS.into_iter().map(|(label_txt, active)| {
                    div()
                        .px(px(8.))
                        .py(px(4.))
                        .border_1()
                        .border_color(if active {
                            rgba((colors().accent << 8) | 0x66)
                        } else {
                            hairline()
                        })
                        .bg(if active {
                            rgba((colors().accent << 8) | 0x1a)
                        } else {
                            rgb(colors().bg)
                        })
                        .font_family(MONO)
                        .text_size(px(11.))
                        .when(!active, |d| d.opacity(0.5))
                        .text_color(rgb(if active {
                            colors().accent_ink
                        } else {
                            colors().muted
                        }))
                        .child(label_txt)
                })),
        );

        div()
            .max_w(px(1160.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(14.))
                    .when(standalone, |d| d.child(uvms_card))
                    .child(update_card),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(14.))
                    .when(standalone, |d| d.child(keyring_card))
                    .child(appearance_card),
            )
            .when(!standalone && admin, |d| {
                d.child(scard(
                    crate::assets::ICON_BELL,
                    "Device health alerts",
                    "Automatically alert when a local camera or recorder goes offline or recovers.",
                    self.render_health_form(cx),
                ))
            })
            .when(export_diagnostics, |d| {
                d.child(scard(
                    crate::assets::ICON_DOWNLOAD,
                    "Diagnostics",
                    "Sanitized logs, system information, and device counts for support",
                    div().flex().justify_end().child(
                        button("set-export-diagnostics", "Download diagnostics")
                            .when(self.picker_open, |b| b.opacity(0.5).cursor_default())
                            .when(!self.picker_open, |b| {
                                b.on_click(cx.listener(|this, _, window, cx| {
                                    this.save_diagnostics(window, cx)
                                }))
                            }),
                    ),
                ))
            })
            .when(standalone, |d| d.child(integrations_card))
            .when(standalone && is_owner, |d| {
                d.child(scard(
                    crate::assets::ICON_TRASH,
                    "Factory reset",
                    "Erase local accounts, camera catalog, and saved device passwords",
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.))
                                        .child(heading("Reset this computer"))
                                        .child(hint(
                                            "Returns to first-run setup. Exported MP4 clips in the exports folder are kept.",
                                        )),
                                )
                                .child(
                                    button("set-reset-workstation", "Reset this computer…")
                                        .when(export_running, |b| b.opacity(0.5).cursor_default())
                                        .when(!export_running, |b| {
                                            b.on_click(cx.listener(|this, _, window, cx| {
                                                this.open_reset_workstation(window, cx)
                                            }))
                                        }),
                                ),
                        )
                        .when(export_running, |d| {
                            d.child(notice(
                                NoticeKind::Warn,
                                "Active MP4 export running",
                                "Wait for the running export to finish or cancel it before resetting this computer.",
                            ))
                        }),
                ))
            })
    }

    fn render_health_form(&self, cx: &mut Context<Self>) -> Div {
        let form = &self.health_form;
        let mut body = div().flex().flex_col().gap(px(10.));
        if let Some(values) = &form.values {
            body = body
                .child(
                    checkbox(
                        "health-enabled",
                        "Enable device health alerts",
                        form.enabled,
                    )
                    .when(!form.busy, |b| {
                        b.on_click(cx.listener(|this, _, _, cx| {
                            this.health_form.enabled = !this.health_form.enabled;
                            this.health_form.saved = false;
                            cx.notify();
                        }))
                    }),
                )
                .children(
                    HEALTH_FIELDS
                        .into_iter()
                        .zip(values)
                        .map(|(label, value)| field(label, value.clone())),
                )
                .child(
                    div().flex().justify_end().child(
                        button("health-save", "Save settings")
                            .when(form.busy, |b| b.opacity(0.5).cursor_default())
                            .when(!form.busy, |b| {
                                b.on_click(cx.listener(|this, _, _, cx| {
                                    this.save_health_settings(cx);
                                }))
                            }),
                    ),
                );
        } else if form.busy {
            body = body.child(hint("Loading settings…"));
        } else if form.error.is_some() {
            body = body.child(
                button("health-retry", "Retry")
                    .on_click(cx.listener(|this, _, _, cx| this.load_health_settings(cx))),
            );
        }
        body.when_some(form.error.as_deref(), |d, error| {
            d.child(field_error(error.to_owned()))
        })
        .when(form.saved, |d| {
            d.child(hint("Device health settings saved."))
        })
    }

    pub fn load_health_settings(&mut self, cx: &mut Context<Self>) {
        let Some(gateway) = self
            .app
            .remote()
            .cloned()
            .filter(|_| self.perms.manage_device)
        else {
            self.health_form = HealthForm::default();
            return;
        };
        let generation = self.next_gen();
        self.health_form = HealthForm {
            busy: true,
            generation,
            ..HealthForm::default()
        };
        let session = self.session_gen;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { gateway.device_health_settings() })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.session_gen != session || root.health_form.generation != generation {
                    return;
                }
                root.health_form.busy = false;
                match result {
                    Ok(settings) => {
                        root.health_form.enabled = settings.enabled;
                        root.health_form.values = Some(
                            [
                                settings.offline_after_seconds,
                                settings.check_interval_seconds,
                                settings.cooldown_seconds,
                            ]
                            .map(|value| {
                                let field = input(cx, "", false, &value.to_string());
                                cx.observe(&field, |root, _, cx| {
                                    if root.health_form.saved {
                                        root.health_form.saved = false;
                                        cx.notify();
                                    }
                                })
                                .detach();
                                field
                            }),
                        );
                    }
                    Err(error) => root.health_form.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn save_health_settings(&mut self, cx: &mut Context<Self>) {
        let form = &mut self.health_form;
        let (Some(gateway), Some(values)) = (self.app.remote().cloned(), form.values.as_ref())
        else {
            return;
        };
        if form.busy || !self.perms.manage_device {
            return;
        }
        let [
            Ok(offline_after_seconds),
            Ok(check_interval_seconds),
            Ok(cooldown_seconds),
        ] = values
            .each_ref()
            .map(|input| input.read(cx).text().trim().parse())
        else {
            form.error = Some("Enter whole seconds for each timing setting.".into());
            cx.notify();
            return;
        };
        let settings = DeviceHealthSettings {
            enabled: form.enabled,
            offline_after_seconds,
            check_interval_seconds,
            cooldown_seconds,
        };
        if let Err(error) = settings.validate() {
            form.error = Some(error.to_string());
            cx.notify();
            return;
        }
        form.busy = true;
        form.error = None;
        form.saved = false;
        let (generation, session) = (form.generation, self.session_gen);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { gateway.save_device_health_settings(settings) })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.session_gen != session || root.health_form.generation != generation {
                    return;
                }
                root.health_form.busy = false;
                match result {
                    Ok(()) => {
                        root.health_form.saved =
                            root.health_form.values.as_ref().is_some_and(|values| {
                                let expected = [
                                    settings.offline_after_seconds,
                                    settings.check_interval_seconds,
                                    settings.cooldown_seconds,
                                ];
                                values.iter().zip(expected).all(|(input, expected)| {
                                    input.read(cx).text().trim().parse::<u32>() == Ok(expected)
                                })
                            })
                    }
                    Err(error) => root.health_form.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn save_diagnostics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker_open || !self.app.can_connect_devices() {
            return;
        }
        self.picker_open = true;
        let session = self.session_gen;
        cx.spawn_in(window, async move |this, cx| {
            let folder = cx
                .background_executor()
                .spawn(async { start_folder() })
                .await;
            let choice = match cx
                .update(|_, app| app.prompt_for_new_path(&folder, Some(vms_diagnostics::FILE_NAME)))
            {
                Ok(answer) => answer.await.ok(),
                Err(_) => None,
            };
            let backend = this
                .update_in(cx, |root, _, cx| {
                    if root.session_gen == session && matches!(choice, Some(Ok(Some(_)))) {
                        return Some(root.app.clone());
                    }
                    root.picker_open = false;
                    if root.session_gen == session && matches!(choice, Some(Err(_))) {
                        root.set_status("Could not open the diagnostics save dialog.", true);
                    }
                    cx.notify();
                    None
                })
                .ok()
                .flatten();
            let (Some(backend), Some(Ok(Some(path)))) = (backend, choice) else {
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async move {
                    let bytes = backend.export_diagnostics()?;
                    write_atomically(&path, &bytes).map_err(|_| {
                        VmsError::Storage("Could not save the diagnostics bundle.".into())
                    })
                })
                .await;
            let _ = this.update_in(cx, |root, _, cx| {
                root.picker_open = false;
                if root.session_gen == session {
                    match result {
                        Ok(()) => root.set_status("Diagnostics bundle saved.", false),
                        Err(error) => root.set_status(error.to_string(), true),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Top-right Account & System quick menu (`03.8`).
    pub fn render_account_menu(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if !self.account_menu_open {
            return None;
        }
        let user = self.app.current_user()?;
        let admin = self.perms.manage_device;
        let menu_item = |id: &'static str,
                         icon_path: &'static str,
                         label_txt: &'static str,
                         right_hint: &'static str| {
            row(id)
                .h(px(32.))
                .px(px(10.))
                .child(icon(icon_path))
                .child(div().flex_1().clip_line().child(label_txt))
                .when(!right_hint.is_empty(), |d| {
                    d.child(meta(right_hint).flex_none())
                })
        };
        Some(
            div()
                .id("account-menu-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .on_click(cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.account_menu_open = false;
                    cx.notify();
                }))
                .child(
                    div()
                        .id("account-menu-pop")
                        .debug_selector(|| "account-menu-pop".into())
                        .occlude()
                        .absolute()
                        .top(px(52.))
                        .right(px(12.))
                        .w(px(276.))
                        .bg(rgb(colors().card))
                        .border_1()
                        .border_color(hairline())
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .p(px(12.))
                                .border_b_1()
                                .border_color(hairline())
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .child(avatar_box(
                                    crate::users::user_initials(&user.display_name),
                                    30.,
                                    user.role == vms_domain::Role::SystemOwner,
                                ))
                                .child(
                                    div()
                                        .w(px(208.))
                                        .flex_none()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .debug_selector(|| "account-menu-name".into())
                                                .truncate_at(208.)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(user.display_name),
                                        )
                                        .child(
                                            hint(format!(
                                                "{} · {}",
                                                user.username,
                                                user.role.label()
                                            ))
                                            .debug_selector(|| "account-menu-role".into())
                                            .truncate_at(208.),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .p(px(6.))
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    menu_item(
                                        "acct-theme",
                                        if mode() == ThemeMode::Dark {
                                            crate::assets::ICON_SUN
                                        } else {
                                            crate::assets::ICON_MOON
                                        },
                                        "Switch Dark / Light",
                                        if mode() == ThemeMode::Dark {
                                            "Dark"
                                        } else {
                                            "Light"
                                        },
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.account_menu_open = false;
                                            if toggle_mode().is_err() {
                                                this.set_status(
                                                    "Theme changed, could not persist",
                                                    true,
                                                );
                                            }
                                            cx.refresh_windows();
                                        },
                                    )),
                                )
                                .child(
                                    menu_item(
                                        "acct-shortcuts",
                                        crate::assets::ICON_KEYBOARD,
                                        "Keyboard shortcuts",
                                        "?",
                                    )
                                    .on_click(cx.listener(
                                        |this, _, window, cx| {
                                            this.open_shortcuts_dialog(window, cx)
                                        },
                                    )),
                                )
                                .child(
                                    menu_item(
                                        "acct-settings",
                                        crate::assets::ICON_SETTINGS,
                                        "System settings & .uvms",
                                        "",
                                    )
                                    .on_click(cx.listener(
                                        |this, _, window, cx| {
                                            this.account_menu_open = false;
                                            this.switch_page(Page::Settings, window, cx);
                                        },
                                    )),
                                )
                                .when(self.site_link_allowed(), |d| {
                                    d.child(
                                        menu_item(
                                            "acct-console",
                                            crate::assets::ICON_GRID_4,
                                            "Shop console…",
                                            "",
                                        )
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.account_menu_open = false;
                                                this.open_site_link(window, cx);
                                            }),
                                        ),
                                    )
                                })
                                .when(admin, |d| {
                                    d.child(
                                        menu_item(
                                            "acct-setup",
                                            crate::assets::ICON_SETUP,
                                            "Export / import .uvms…",
                                            "",
                                        )
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.account_menu_open = false;
                                                this.open_setup_chooser(window, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        menu_item(
                                            "acct-update",
                                            crate::assets::ICON_PROBE,
                                            "Software update…",
                                            "",
                                        )
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.account_menu_open = false;
                                                this.open_update_dialog(window, cx);
                                            }),
                                        ),
                                    )
                                })
                                .child(div().h(px(1.)).my(px(4.)).bg(hairline()))
                                .child(
                                    menu_item(
                                        "acct-signout",
                                        crate::assets::ICON_LOG_OUT,
                                        "Sign out",
                                        "",
                                    )
                                    .on_click(cx.listener(
                                        |this, _, window, cx| {
                                            this.account_menu_open = false;
                                            this.logout(window, cx);
                                        },
                                    )),
                                ),
                        ),
                ),
        )
    }
}
