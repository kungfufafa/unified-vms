//! Audit trail page (`07.2`): category/search/outcome filters, SHA-256 chain verifier,
//! entry hash inspector, and CSV export.
use std::path::Path;

use chrono::{DateTime, Utc};
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_storage::AuditEvent;

use crate::root::{Root, input};
use crate::theme::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AuditCategory {
    #[default]
    All,
    SignIn,
    Device,
    Video,
    Users,
}

impl AuditCategory {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::SignIn,
        Self::Device,
        Self::Video,
        Self::Users,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::SignIn => "Sign-ins",
            Self::Device => "Devices",
            Self::Video => "Video",
            Self::Users => "Users",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ChainStatus {
    #[default]
    Unchecked,
    Verifying,
    Verified(usize),
    Broken(String),
}

pub struct AuditState {
    pub search: Entity<crate::text_input::TextInput>,
    pub category: AuditCategory,
    pub failed_only: bool,
    pub local_time: bool,
    pub selected_seq: Option<i64>,
    pub chain: ChainStatus,
}

impl AuditState {
    pub fn new(cx: &mut Context<Root>) -> Self {
        let search = input(cx, "Filter by person, device, action…", false, "");
        cx.observe(&search, |_, _, cx| cx.notify()).detach();
        Self {
            search,
            category: AuditCategory::All,
            failed_only: false,
            local_time: true,
            selected_seq: None,
            chain: ChainStatus::Unchecked,
        }
    }
}

/// Maps internal audit action identifiers into high-level filter categories.
pub fn audit_matches_category(action: &str, category: AuditCategory) -> bool {
    match category {
        AuditCategory::All => true,
        AuditCategory::SignIn => action.starts_with("auth.") || action == "user.bootstrap",
        AuditCategory::Device => {
            action.starts_with("device.")
                || action.starts_with("site.")
                || action.starts_with("channel.")
                || action.starts_with("setup.")
        }
        AuditCategory::Video => {
            action.contains("live")
                || action.contains("playback")
                || action.contains("recording")
                || action.contains("export")
                || action.contains("snapshot")
                || action.contains("ptz")
                || action.contains("talk")
        }
        AuditCategory::Users => {
            action.starts_with("user.")
                || action.starts_with("audit.")
                || action.contains("permission")
        }
    }
}

/// Wraps and quotes a CSV cell value safely per RFC 4180.
pub fn csv_escape(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

/// Serializes audit entries (with stored SHA-256 hash) into a UTF-8 CSV document.
pub fn format_audit_csv(rows: &[&AuditEvent]) -> String {
    let mut out = String::from("seq,timestamp_utc,username,action,target,outcome,detail,hash\n");
    for e in rows {
        let user = e.username.as_deref().unwrap_or("system");
        let line = [
            e.seq.to_string(),
            e.at.to_rfc3339(),
            csv_escape(user),
            csv_escape(&e.action),
            csv_escape(&e.target),
            csv_escape(&e.outcome),
            csv_escape(&e.detail),
            csv_escape(&e.hash),
        ]
        .join(",");
        out.push_str(&line);
        out.push('\n');
    }
    out
}

fn format_timestamp(at: DateTime<Utc>, local: bool) -> String {
    if local {
        at.with_timezone(&chrono::Local)
            .format("%d %b %H:%M:%S")
            .to_string()
    } else {
        at.format("%d %b %H:%M:%S UTC").to_string()
    }
}

impl Root {
    /// Verifies the full SQLite SHA-256 audit hash chain off the UI thread.
    pub fn verify_audit_chain_async(&mut self, cx: &mut Context<Self>) {
        if matches!(self.audit_ui.chain, ChainStatus::Verifying) {
            return;
        }
        self.audit_ui.chain = ChainStatus::Verifying;
        let app = self.app.clone();
        let session = self.session_gen;
        cx.spawn(async move |this, cx| {
            let (result, events) = cx
                .background_executor()
                .spawn(async move {
                    let res = app.verify_audit_chain();
                    let events = app.audit_events(300).ok();
                    (res, events)
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.session_gen != session {
                    return;
                }
                if let Some(events) = events {
                    root.audit = events;
                }
                match result {
                    Ok(n) => {
                        let total = root
                            .audit
                            .first()
                            .map_or(n, |e| usize::try_from(e.seq).unwrap_or(n).max(n));
                        root.audit_ui.chain = ChainStatus::Verified(total);
                        root.set_status(format!("Audit chain verified ({total} entries)"), false);
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        root.audit_ui.chain = ChainStatus::Broken(msg.clone());
                        root.set_status(msg, true);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn filtered_audit_rows(&self, cx: &Context<Self>) -> Vec<&AuditEvent> {
        let q = self.audit_ui.search.read(cx).text().trim().to_lowercase();
        let cat = self.audit_ui.category;
        let failed_only = self.audit_ui.failed_only;
        self.audit
            .iter()
            .filter(|e| audit_matches_category(&e.action, cat))
            .filter(|e| !failed_only || (e.outcome != "ok" && e.outcome != "success"))
            .filter(|e| {
                q.is_empty()
                    || e.action.to_lowercase().contains(&q)
                    || e.target.to_lowercase().contains(&q)
                    || e.username
                        .as_deref()
                        .unwrap_or("system")
                        .to_lowercase()
                        .contains(&q)
                    || e.detail.to_lowercase().contains(&q)
            })
            .collect()
    }

    /// Exports the currently filtered audit rows to a CSV file in the exports folder.
    pub fn export_audit_csv(&mut self, cx: &mut Context<Self>) {
        let rows = self.filtered_audit_rows(cx);
        let row_count = rows.len();
        let csv = format_audit_csv(&rows);
        let dir = crate::recording::export_dir(&crate::data_dir());
        let name = format!("audit-{}.csv", Utc::now().format("%Y%m%d-%H%M%S"));
        let path = dir.join(&name);
        let session = self.session_gen;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { write_csv_file(&dir, &path, &csv) })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.session_gen != session {
                    return;
                }
                match res {
                    Ok(()) => {
                        root.set_status(
                            format!("Exported {row_count} audit rows to {name}"),
                            false,
                        );
                    }
                    Err(e) => root.set_status(format!("Couldn't export CSV: {e}"), true),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn render_audit_page(&self, cx: &mut Context<Self>) -> Div {
        let rows = self.filtered_audit_rows(cx);
        let selected = self
            .audit_ui
            .selected_seq
            .and_then(|seq| rows.iter().find(|e| e.seq == seq).copied())
            .or_else(|| rows.first().copied());
        let local_time = self.audit_ui.local_time;
        let chain_banner = match &self.audit_ui.chain {
            ChainStatus::Unchecked => div()
                .flex_1()
                .min_w_0()
                .child(notice(
                    NoticeKind::Info,
                    "SHA-256 chain not verified this session",
                    "Each row hashes the entry before it. Click Verify chain to recompute every link.",
                )),
            ChainStatus::Verifying => div()
                .flex_1()
                .min_w_0()
                .child(notice(
                    NoticeKind::Info,
                    "Verifying SHA-256 audit chain…",
                    "Recomputing cryptographic links across every stored event.",
                )),
            ChainStatus::Verified(n) => div()
                .flex_1()
                .min_w_0()
                .p(px(12.))
                .bg(rgba((colors().ok << 8) | 0x1a))
                .border_1()
                .border_color(rgba((colors().ok << 8) | 0x55))
                .flex()
                .items_center()
                .gap(px(10.))
                .child(icon(crate::assets::ICON_SHIELD_CHECK).text_color(rgb(colors().ok)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors().ok))
                                .child(format!("Chain verified · {n} entries · SHA-256")),
                        )
                        .child(hint(
                            "Every stored entry matches its chained hash with zero tampering detected.",
                        )),
                ),
            ChainStatus::Broken(err) => div()
                .flex_1()
                .min_w_0()
                .child(notice(NoticeKind::Error, "Audit chain check failed", err.clone())),
        };

        let toolbar = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .child(
                segmented().children(AuditCategory::ALL.into_iter().map(|cat| {
                    toggle(
                        ("audit-cat", cat as usize),
                        cat.label(),
                        self.audit_ui.category == cat,
                    )
                    .h(px(26.))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.audit_ui.category = cat;
                        cx.notify();
                    }))
                })),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(260.))
                    .child(self.audit_ui.search.clone()),
            )
            .child(div().flex_1())
            .child(
                checkbox(
                    "audit-failed-only",
                    "Failed only",
                    self.audit_ui.failed_only,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.audit_ui.failed_only = !this.audit_ui.failed_only;
                    cx.notify();
                })),
            )
            .child(
                segmented().children([(true, "Local"), (false, "UTC")].into_iter().map(
                    |(loc, lbl)| {
                        toggle(("audit-tz", usize::from(loc)), lbl, local_time == loc)
                            .h(px(26.))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.audit_ui.local_time = loc;
                                cx.notify();
                            }))
                    },
                )),
            );

        let table = div()
            .flex_1()
            .min_w_0()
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
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .bg(rgb(colors().raised))
                    .border_b_1()
                    .border_color(hairline())
                    .child(div().w(px(124.)).flex_none().child(section_label("WHEN")))
                    .child(div().w(px(110.)).flex_none().child(section_label("WHO")))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(120.))
                            .child(section_label("ACTION")),
                    )
                    .child(div().w(px(140.)).flex_none().child(section_label("TARGET")))
                    .child(div().w(px(84.)).flex_none().child(section_label("HASH"))),
            )
            .child(
                div()
                    .id("audit-rows")
                    .debug_selector(|| "audit-rows".into())
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows.iter().map(|e| {
                        let seq = e.seq;
                        let is_sel = selected.is_some_and(|s| s.seq == seq);
                        let ok = e.outcome == "ok" || e.outcome == "success";
                        let short_hash: String = e.hash.chars().take(8).collect();
                        div()
                            .id(("audit-row", seq as usize))
                            .min_h(px(38.))
                            .px(px(12.))
                            .py(px(6.))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .border_b_1()
                            .border_color(hairline())
                            .cursor_pointer()
                            .when(is_sel, |d| d.bg(rgb(colors().selected)))
                            .when(!is_sel, |d| d.hover(|s| s.bg(rgb(colors().hover))))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.audit_ui.selected_seq = Some(seq);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .w(px(124.))
                                    .flex_none()
                                    .font_family(MONO)
                                    .text_size(px(11.))
                                    .text_color(rgb(colors().text_2))
                                    .child(format_timestamp(e.at, local_time)),
                            )
                            .child(
                                div()
                                    .truncate_at(110.)
                                    .text_size(px(12.))
                                    .child(e.username.clone().unwrap_or_else(|| "system".into())),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(120.))
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .when(!ok, |d| d.child(dot(colors().danger)))
                                    .child(
                                        div()
                                            .flex_1()
                                            .clip_line()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(if ok {
                                                colors().text
                                            } else {
                                                colors().danger
                                            }))
                                            .child(e.action.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .truncate_at(140.)
                                    .text_size(px(12.))
                                    .text_color(rgb(colors().text_2))
                                    .child(if e.target.is_empty() {
                                        "–".to_string()
                                    } else {
                                        e.target.clone()
                                    }),
                            )
                            .child(
                                div()
                                    .w(px(84.))
                                    .flex_none()
                                    .font_family(MONO)
                                    .text_size(px(11.))
                                    .text_color(rgb(colors().muted))
                                    .child(format!("{short_hash}…")),
                            )
                    }))
                    .when(rows.is_empty(), |d| {
                        d.child(
                            div()
                                .p(px(20.))
                                .child(hint("No audit events match the current filter")),
                        )
                    }),
            );

        let detail = div()
            .id("audit-detail")
            .debug_selector(|| "audit-detail".into())
            .w(px(348.))
            .flex_none()
            .min_h_0()
            .overflow_hidden()
            .overflow_y_scroll()
            .bg(rgb(colors().card))
            .border_1()
            .border_color(hairline())
            .flex()
            .flex_col()
            .map(|d| match selected {
                Some(e) => {
                    let ok = e.outcome == "ok" || e.outcome == "success";
                    d.child(
                        div()
                            .flex_none()
                            .px(px(14.))
                            .py(px(10.))
                            .border_b_1()
                            .border_color(hairline())
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(heading(e.action.clone()).flex_1().clip_line())
                            .child(status_pill(
                                e.outcome.clone(),
                                if ok { colors().ok } else { colors().danger },
                                true,
                            )),
                    )
                    .child(
                        div()
                            .flex_none()
                            .p(px(14.))
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(kv_row("Entry #", format!("#{}", e.seq)))
                            .child(kv_row("Timestamp", format_timestamp(e.at, local_time)))
                            .child(kv_row(
                                "Actor",
                                e.username.clone().unwrap_or_else(|| "system".into()),
                            ))
                            .child(kv_row(
                                "Target",
                                if e.target.is_empty() {
                                    "–".into()
                                } else {
                                    e.target.clone()
                                },
                            ))
                            .when(!e.detail.is_empty(), |c| {
                                c.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.))
                                        .child(section_label("DETAIL"))
                                        .child(
                                            div()
                                                .overflow_hidden()
                                                .p(px(8.))
                                                .bg(rgb(colors().bg))
                                                .border_1()
                                                .border_color(hairline())
                                                .font_family(MONO)
                                                .text_size(px(11.))
                                                .text_color(rgb(colors().text_2))
                                                .child(e.detail.clone()),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(section_label("SHA-256 ENTRY HASH"))
                                    .child(
                                        div()
                                            .overflow_hidden()
                                            .p(px(8.))
                                            .bg(rgb(colors().bg))
                                            .border_1()
                                            .border_color(hairline())
                                            .font_family(MONO)
                                            .text_size(px(11.))
                                            .text_color(rgb(colors().text_2))
                                            .child(e.hash.clone()),
                                    ),
                            )
                            .child(hint(
                                "Passwords and tokens are never logged. Every row hashes the entry before it.",
                            )),
                    )
                }
                None => d.child(
                    div()
                        .flex_none()
                        .p(px(16.))
                        .child(hint("Select an audit event to inspect its hash")),
                ),
            });

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .gap(px(12.))
                    .child(chain_banner)
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_col()
                            .justify_center()
                            .gap(px(6.))
                            .child(if matches!(self.audit_ui.chain, ChainStatus::Verifying) {
                                primary_busy("audit-verify", "Verifying…")
                            } else {
                                icon_label_button(
                                    "audit-verify",
                                    crate::assets::ICON_SHIELD_CHECK,
                                    "Verify chain",
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.verify_audit_chain_async(cx)),
                                )
                            })
                            .child(
                                icon_label_button(
                                    "audit-export-csv",
                                    crate::assets::ICON_CSV,
                                    "Export CSV",
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.export_audit_csv(cx))),
                            ),
                    ),
            )
            .child(toolbar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .gap(px(12.))
                    .child(table)
                    .child(detail),
            )
    }
}

fn kv_row(k: &'static str, v: String) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .text_size(px(12.))
        .child(
            div()
                .w(px(84.))
                .flex_none()
                .text_color(rgb(colors().muted))
                .child(k),
        )
        .child(
            div()
                .truncate_at(222.)
                .text_right()
                .font_family(MONO)
                .text_color(rgb(colors().text))
                .child(v),
        )
}

fn write_csv_file(dir: &Path, path: &Path, contents: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(path, contents)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{AuditCategory, audit_matches_category, csv_escape, format_audit_csv};
    use chrono::TimeZone;
    use vms_domain::AuditId;
    use vms_storage::AuditEvent;

    #[test]
    fn categories_and_csv_escaping_handle_special_characters() {
        assert!(audit_matches_category("auth.login", AuditCategory::SignIn));
        assert!(audit_matches_category("device.save", AuditCategory::Device));
        assert!(audit_matches_category("user.update", AuditCategory::Users));
        assert!(audit_matches_category("audit.verify", AuditCategory::Users));
        assert!(!audit_matches_category("auth.login", AuditCategory::Device));

        assert_eq!(csv_escape("plain"), "plain");
        assert_eq!(csv_escape("a, \"b\""), "\"a, \"\"b\"\"\"");

        let ev = AuditEvent {
            seq: 1,
            id: AuditId::new(),
            at: chrono::Utc.with_ymd_and_hms(2026, 12, 18, 7, 0, 0).unwrap(),
            user_id: None,
            username: Some("dimas.p".into()),
            action: "device.save".into(),
            target: "NVR, \"Gudang\"".into(),
            outcome: "success".into(),
            detail: "ok".into(),
            hash: "abc123".into(),
        };
        let csv = format_audit_csv(&[&ev]);
        assert!(csv.contains("dimas.p,device.save,\"NVR, \"\"Gudang\"\"\",success,ok,abc123"));
    }
}
