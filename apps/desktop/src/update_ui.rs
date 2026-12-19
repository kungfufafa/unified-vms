//! In-app update state, background tasks, and the Software update dialog.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::assets::ICON_CHECK;
use crate::dialog::{Dialog, DialogFrame};
use crate::root::Root;
use crate::theme::*;
use crate::updater::{
    self, CheckOutcome, CurrentVersion, InstallTarget, ReleaseInfo, STAGE_INSTALLING,
    STAGE_VERIFYING, TargetPlatform, UpdateConfig, UpdateError, UpdateProgress, format_bytes,
};

#[derive(Clone, Debug)]
pub enum UpdateStatus {
    Idle,
    Checking,
    UpToDate {
        checked_at: String,
    },
    Available(ReleaseInfo),
    Downloading {
        release: ReleaseInfo,
        downloaded: u64,
        total: u64,
    },
    Verifying {
        release: ReleaseInfo,
    },
    Installing {
        release: ReleaseInfo,
    },
    DownloadedManual {
        release: ReleaseInfo,
        path: PathBuf,
    },
    Failed {
        message: String,
        release: Option<ReleaseInfo>,
        manual_url: Option<String>,
    },
}

pub struct UpdateManager {
    pub current: CurrentVersion,
    pub target: Option<InstallTarget>,
    pub config: UpdateConfig,
    pub status: UpdateStatus,
    pub progress: Option<Arc<UpdateProgress>>,
    pub task_gen: u64,
}

impl UpdateManager {
    pub fn new() -> Self {
        let current = CurrentVersion::detect();
        let mut config = UpdateConfig::from_env(&current);
        if cfg!(test) {
            config.disabled = true;
        }
        Self {
            current,
            target: None,
            config,
            status: UpdateStatus::Idle,
            progress: None,
            task_gen: 0,
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self.status,
            UpdateStatus::Verifying { .. } | UpdateStatus::Installing { .. }
        )
    }

    pub fn is_downloading(&self) -> bool {
        matches!(self.status, UpdateStatus::Downloading { .. })
    }
}

enum InstallFinish {
    RestartReady,
    ManualReady(PathBuf),
}

impl Root {
    /// Detects the install target, cleans stale staging folders, and optionally runs a silent
    /// background check after a short startup delay. Never performs I/O on the UI thread.
    pub fn start_startup_update_check(&mut self, cx: &mut Context<Self>) {
        let current = self.update.current.clone();
        let config = self.update.config.clone();
        let task_gen = self.update.task_gen;
        let updates_dir = crate::data_dir().join("updates");
        cx.spawn(async move |this, cx| {
            let target = cx
                .background_executor()
                .spawn(async move {
                    updater::cleanup_stale_staging(&updates_dir);
                    updater::detect_install_target()
                })
                .await;
            let check_target = target.clone();
            let _ = this.update(cx, |root, _| {
                root.update.target = Some(target);
            });
            if config.disabled {
                return;
            }
            cx.background_executor().timer(Duration::from_secs(3)).await;
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    updater::check_for_update_for_target(
                        &current,
                        TargetPlatform::current(),
                        Some(&check_target),
                        &config,
                    )
                })
                .await;
            if let Ok(CheckOutcome::Available(rel)) = outcome {
                let _ = this.update(cx, |root, cx| {
                    if root.update.task_gen == task_gen
                        && matches!(root.update.status, UpdateStatus::Idle)
                    {
                        root.update.status = UpdateStatus::Available(*rel);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub fn open_update_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != crate::root::Screen::Main || !self.perms.manage_device {
            return;
        }
        self.open_dialog(Dialog::Update, window, cx);
        if matches!(self.update.status, UpdateStatus::Idle) && !self.update.config.disabled {
            self.check_for_updates(cx);
        }
    }

    pub fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        if self.update.is_busy()
            || self.update.is_downloading()
            || matches!(self.update.status, UpdateStatus::Checking)
        {
            return;
        }
        self.update.task_gen += 1;
        let task_gen = self.update.task_gen;
        self.update.status = UpdateStatus::Checking;
        let current = self.update.current.clone();
        let config = self.update.config.clone();
        let existing_target = self.update.target.clone();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let (target, outcome) = cx
                .background_executor()
                .spawn(async move {
                    let detected = if existing_target.is_none() {
                        Some(updater::detect_install_target())
                    } else {
                        None
                    };
                    let effective = existing_target.as_ref().or(detected.as_ref());
                    let outcome = updater::check_for_update_for_target(
                        &current,
                        TargetPlatform::current(),
                        effective,
                        &config,
                    );
                    (detected, outcome)
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                if let Some(t) = target {
                    root.update.target = Some(t);
                }
                if root.update.task_gen != task_gen {
                    return;
                }
                root.update.status = match outcome {
                    Ok(CheckOutcome::UpToDate) => UpdateStatus::UpToDate {
                        checked_at: chrono::Local::now().format("%H:%M").to_string(),
                    },
                    Ok(CheckOutcome::Available(rel)) => UpdateStatus::Available(*rel),
                    Err(e) => UpdateStatus::Failed {
                        message: e.to_string(),
                        release: None,
                        manual_url: None,
                    },
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub fn start_update_install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != crate::root::Screen::Main || !self.perms.manage_device {
            return;
        }
        let rel = match &self.update.status {
            UpdateStatus::Available(r) => r.clone(),
            UpdateStatus::Failed {
                release: Some(r), ..
            } => r.clone(),
            _ => return,
        };
        let Some(asset) = rel.asset.clone() else {
            return;
        };
        let existing_target = self.update.target.clone();
        let manual_known = existing_target
            .as_ref()
            .is_some_and(|t| !t.can_auto_update());
        if !manual_known && self.rec.export_cancel.is_some() {
            self.set_status(
                "Wait for the running clip export to finish before updating",
                true,
            );
            cx.notify();
            return;
        }

        self.update.task_gen += 1;
        let task_gen = self.update.task_gen;
        let progress = Arc::new(UpdateProgress::new(asset.size));
        self.update.progress = Some(progress.clone());
        self.update.status = UpdateStatus::Downloading {
            release: rel.clone(),
            downloaded: 0,
            total: asset.size,
        };
        cx.notify();

        let progress_poll = progress.clone();
        let rel_poll = rel.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let keep_going = this
                    .update(cx, |root, cx| {
                        if root.update.task_gen != task_gen || root.update.progress.is_none() {
                            return false;
                        }
                        let stage = progress_poll.stage.load(Ordering::Relaxed);
                        let downloaded = progress_poll.downloaded.load(Ordering::Relaxed);
                        let total = progress_poll.total.load(Ordering::Relaxed);
                        root.update.status = match stage {
                            STAGE_VERIFYING => UpdateStatus::Verifying {
                                release: rel_poll.clone(),
                            },
                            STAGE_INSTALLING => UpdateStatus::Installing {
                                release: rel_poll.clone(),
                            },
                            _ => UpdateStatus::Downloading {
                                release: rel_poll.clone(),
                                downloaded,
                                total,
                            },
                        };
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();

        let config = self.update.config.clone();
        let data_dir = crate::data_dir();
        let rel_work = rel.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (resolved_target, result) = cx
                .background_executor()
                .spawn(async move {
                    let target = existing_target.unwrap_or_else(updater::detect_install_target);
                    let res = if !target.can_auto_update() {
                        updater::download_for_manual_install(
                            &rel_work, &data_dir, &config, &progress,
                        )
                        .map(InstallFinish::ManualReady)
                    } else {
                        updater::prepare_and_launch_update(
                            &rel_work, &target, &data_dir, &config, &progress,
                        )
                        .map(|()| InstallFinish::RestartReady)
                    };
                    (target, res)
                })
                .await;

            let _ = this.update_in(cx, |root, window, cx| {
                root.update.target = Some(resolved_target);
                if root.update.task_gen != task_gen {
                    return;
                }
                root.update.progress = None;
                match result {
                    Ok(InstallFinish::RestartReady) => {
                        if root.screen != crate::root::Screen::Main
                            || !root.perms.manage_device
                            || root.rec.export_cancel.is_some()
                        {
                            root.update.status = UpdateStatus::Available(rel);
                            root.set_status(
                                "Update deferred until an administrator without an active export applies it",
                                true,
                            );
                            cx.notify();
                            return;
                        }
                        root.prepare_window_close(window, cx);
                        crate::telemetry::flush();
                        cx.quit();
                    }
                    Ok(InstallFinish::ManualReady(path)) => {
                        root.update.status = UpdateStatus::DownloadedManual { release: rel, path };
                        cx.notify();
                    }
                    Err(UpdateError::Cancelled) => {
                        root.update.status = UpdateStatus::Available(rel);
                        cx.notify();
                    }
                    Err(e) => {
                        let url = rel.html_url.clone();
                        let cached_release = if matches!(
                            e,
                            UpdateError::VerificationFailed(_)
                                | UpdateError::ChecksumMismatch
                                | UpdateError::MissingChecksum
                        ) {
                            None
                        } else {
                            Some(rel)
                        };
                        root.update.status = UpdateStatus::Failed {
                            message: e.to_string(),
                            release: cached_release,
                            manual_url: Some(url),
                        };
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn cancel_update_download(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &self.update.progress {
            p.cancel.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    pub fn update_dialog_frame(&self, cx: &mut Context<Self>) -> DialogFrame {
        let mut frame = DialogFrame::new("Software update")
            .width(480.)
            .body_id("update-dialog-body")
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(px(RADIUS))
                    .bg(rgb(colors().bg_deep))
                    .border_1()
                    .border_color(hairline())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(rgb(colors().text_2))
                            .child("Installed version"),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(MONO)
                            .text_size(px(12.))
                            .text_color(rgb(colors().text))
                            .child(self.update.current.display.clone()),
                    ),
            );

        match &self.update.status {
            UpdateStatus::Idle => {
                let info = if self.update.config.disabled {
                    notice(
                        NoticeKind::Info,
                        "Automatic checks are disabled",
                        "VMS_UPDATE_DISABLE=1 is set. Click Check for updates to check manually.",
                    )
                } else {
                    notice(
                        NoticeKind::Info,
                        "Check for a newer release",
                        "Checks GitHub Releases and verifies packages with SHA-256",
                    )
                };
                frame = frame
                    .child(info)
                    .footer_right(button("update-close", "Close").on_click(
                        cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
                    ))
                    .footer_right(
                        primary("update-check", "Check for updates")
                            .on_click(cx.listener(|this, _, _, cx| this.check_for_updates(cx))),
                    );
            }
            UpdateStatus::Checking => {
                frame = frame
                    .child(notice(
                        NoticeKind::Info,
                        "Checking for updates…",
                        "Contacting GitHub Releases",
                    ))
                    .footer_right(button("update-close", "Close").on_click(
                        cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
                    ))
                    .footer_right(primary_busy("update-checking", "Checking…"));
            }
            UpdateStatus::UpToDate { checked_at } => {
                frame = frame
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .p(px(12.))
                            .rounded(px(RADIUS_L))
                            .bg(rgb(colors().raised))
                            .border_1()
                            .border_color(hairline())
                            .child(icon(ICON_CHECK).text_color(rgb(colors().ok)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(div().font_weight(FontWeight::MEDIUM).child(format!(
                                        "Unified VMS {} is up to date",
                                        self.update.current.display
                                    )))
                                    .child(hint(format!("Checked at {checked_at}"))),
                            ),
                    )
                    .footer_right(
                        button("update-recheck", "Check again")
                            .on_click(cx.listener(|this, _, _, cx| this.check_for_updates(cx))),
                    )
                    .footer_right(primary("update-close", "Close").on_click(
                        cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
                    ));
            }
            UpdateStatus::Available(rel) => {
                let size_text = rel
                    .asset
                    .as_ref()
                    .map(|a| format_bytes(a.size))
                    .unwrap_or_else(|| "Manual download".to_string());
                let auto = self
                    .update
                    .target
                    .as_ref()
                    .is_none_or(InstallTarget::can_auto_update);
                let export_running = auto && self.rec.export_cancel.is_some();
                let gh_url = rel.html_url.clone();

                frame = frame
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(15.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(format!("Version {} is available", rel.tag)),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .font_family(MONO)
                                            .text_size(px(12.))
                                            .text_color(rgb(colors().text_2))
                                            .child(size_text),
                                    ),
                            )
                            .child(hint(
                                "Your cameras, locations, layouts, and passwords stay intact",
                            )),
                    )
                    .child(
                        div()
                            .id("update-notes")
                            .max_h(px(200.))
                            .overflow_y_scroll()
                            .p(px(12.))
                            .rounded(px(RADIUS))
                            .bg(rgb(colors().bg_deep))
                            .border_1()
                            .border_color(hairline())
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(rgb(colors().text_2))
                            .child(rel.notes.clone()),
                    )
                    .when(export_running, |f| {
                        f.child(notice(
                            NoticeKind::Warn,
                            "A clip export is running",
                            "Wait for it to finish or cancel it before restarting",
                        ))
                    })
                    .when_some(
                        match &self.update.target {
                            Some(InstallTarget::ManualOnly(reason)) => Some(reason.explanation()),
                            _ => None,
                        },
                        |f, msg| f.child(notice(NoticeKind::Info, "Manual install required", msg)),
                    )
                    .when(rel.asset.is_none(), |f| {
                        f.child(notice(
                            NoticeKind::Warn,
                            "No verified package for this system",
                            "Download this release manually from GitHub",
                        ))
                    })
                    .footer_left(
                        button("update-github", "Open on GitHub")
                            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&gh_url))),
                    )
                    .footer_right(button("update-later", "Later").on_click(
                        cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
                    ));

                if rel.asset.is_none() {
                    let gh_url2 = rel.html_url.clone();
                    frame = frame.footer_right(
                        primary("update-open-gh", "Open on GitHub")
                            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&gh_url2))),
                    );
                } else if export_running {
                    frame =
                        frame.footer_right(primary_disabled("update-install", "Update & Restart"));
                } else {
                    let label = if auto {
                        "Update & Restart"
                    } else {
                        "Download installer"
                    };
                    frame = frame.footer_right(primary("update-install", label).on_click(
                        cx.listener(|this, _, window, cx| this.start_update_install(window, cx)),
                    ));
                }
            }
            UpdateStatus::Downloading {
                release,
                downloaded,
                total,
            } => {
                let pct = if *total > 0 {
                    ((*downloaded as f64 / *total as f64) * 100.0).clamp(0.0, 100.0) as u32
                } else {
                    0
                };
                let ratio = if *total > 0 {
                    (*downloaded as f32 / *total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let fig = if *total > 0 {
                    format!(
                        "{} / {} ({pct}%)",
                        format_bytes(*downloaded),
                        format_bytes(*total)
                    )
                } else {
                    format_bytes(*downloaded)
                };
                frame = frame
                    .child(
                        div()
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
                                            .min_w_0()
                                            .child(format!("Downloading {}…", release.tag)),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .font_family(MONO)
                                            .text_size(px(12.))
                                            .text_color(rgb(colors().text_2))
                                            .child(fig),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(6.))
                                    .bg(rgb(colors().raised))
                                    .overflow_hidden()
                                    .child(
                                        div().h_full().w(relative(ratio)).bg(rgb(colors().accent)),
                                    ),
                            )
                            .child(hint("SHA-256 checksum will be verified before installing")),
                    )
                    .footer_right(
                        button("update-cancel-dl", "Cancel").on_click(
                            cx.listener(|this, _, _, cx| this.cancel_update_download(cx)),
                        ),
                    );
            }
            UpdateStatus::Verifying { release } => {
                frame = frame
                    .child(notice(
                        NoticeKind::Info,
                        format!("Verifying {}…", release.tag),
                        "Checking SHA-256 checksum and code signature",
                    ))
                    .footer_right(primary_busy("update-verifying", "Verifying…"));
            }
            UpdateStatus::Installing { release } => {
                frame = frame
                    .child(notice(
                        NoticeKind::Info,
                        format!("Installing {}…", release.tag),
                        "Unified VMS will close and reopen automatically",
                    ))
                    .footer_right(primary_busy("update-installing", "Restarting…"));
            }
            UpdateStatus::DownloadedManual { release, path } => {
                let open_path = path.clone();
                let reveal_path = path.clone();
                let direct_open = updater::is_direct_installer_package(path);
                let open_label = if direct_open {
                    "Open installer"
                } else {
                    "Open folder"
                };
                frame = frame
                    .child(notice_lines(
                        NoticeKind::Info,
                        format!("{} downloaded and verified (SHA-256 verified)", release.tag),
                        vec![
                            notice_text("Saved to:").into_any_element(),
                            div()
                                .font_family(MONO)
                                .text_size(px(11.))
                                .text_color(rgb(colors().text))
                                .child(path.display().to_string())
                                .into_any_element(),
                        ],
                    ))
                    .footer_left(
                        button("update-reveal", "Reveal in folder")
                            .on_click(cx.listener(move |_, _, _, cx| cx.reveal_path(&reveal_path))),
                    )
                    .footer_right(button("update-close", "Close").on_click(
                        cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
                    ))
                    .footer_right(primary("update-open-installer", open_label).on_click(
                        cx.listener(move |_, _, _, cx| {
                            if direct_open {
                                cx.open_with_system(&open_path);
                            } else {
                                cx.reveal_path(&open_path);
                            }
                        }),
                    ));
            }
            UpdateStatus::Failed {
                message,
                release,
                manual_url,
            } => {
                frame = frame.child(notice(NoticeKind::Error, "Update failed", message.clone()));
                if let Some(url) = manual_url.clone() {
                    frame = frame.footer_left(
                        button("update-fail-gh", "Open on GitHub")
                            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url))),
                    );
                }
                let has_release = release.as_ref().and_then(|r| r.asset.as_ref()).is_some();
                if has_release {
                    frame =
                        frame
                            .footer_left(button("update-recheck-fail", "Check again").on_click(
                                cx.listener(|this, _, _, cx| this.check_for_updates(cx)),
                            ));
                }
                let auto = self
                    .update
                    .target
                    .as_ref()
                    .is_none_or(InstallTarget::can_auto_update);
                let export_running = auto && has_release && self.rec.export_cancel.is_some();
                frame = frame
                    .when(export_running, |f| {
                        f.child(notice(
                            NoticeKind::Warn,
                            "A clip export is running",
                            "Wait for it to finish or cancel it before retrying the update",
                        ))
                    })
                    .footer_right(button("update-close", "Close").on_click(
                        cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
                    ))
                    .footer_right(if export_running {
                        primary_disabled("update-retry", "Try again")
                    } else {
                        primary("update-retry", "Try again").on_click(cx.listener(
                            move |this, _, window, cx| {
                                if has_release {
                                    this.start_update_install(window, cx);
                                } else {
                                    this.check_for_updates(cx);
                                }
                            },
                        ))
                    });
            }
        }

        frame
    }
}
