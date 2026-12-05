use chrono::{Duration, Utc};
use chrono_tz::Tz;
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{ChannelId, RecordingKind, RecordingSpan, TimeRange, VmsError};

use crate::root::Root;
use crate::theme::*;

/// Timeline click resolution (1 h range → 18 s steps).
const SEEK_SLICES: u32 = 200;

/// Minimum painted marker width (fraction of the timeline) so short clips stay clickable.
const MIN_MARKER: f32 = 0.004;

/// Playback range for a click at `at`: real footage plays from `at`; the painted tail of a
/// short marker plays that whole recording; gaps fall through to `seek_range`.
fn seek_target(
    spans: &[RecordingSpan],
    painted: &[RecordingSpan],
    at: chrono::DateTime<Utc>,
) -> Option<TimeRange> {
    if spans
        .iter()
        .any(|s| s.range.start <= at && at < s.range.end)
    {
        return vms_domain::seek_range(spans, at);
    }
    spans
        .iter()
        .zip(painted)
        // Later markers are painted on top.
        .rev()
        .find(|(_, p)| p.range.start <= at && at < p.range.end)
        .map(|(s, _)| s.range)
        .or_else(|| vms_domain::seek_range(spans, at))
}

fn kind_color(k: RecordingKind) -> u32 {
    match k {
        RecordingKind::Continuous => ACCENT,
        RecordingKind::Motion => WARN,
        RecordingKind::Alarm => DANGER,
        _ => OK,
    }
}

impl Root {
    fn site_tz(&self, cid: &ChannelId) -> Tz {
        let ch = self.find_channel(cid);
        let dev = ch.and_then(|c| self.devices.iter().find(|d| d.id == c.device_id).cloned());
        let tz = dev.and_then(|d| {
            d.timezone.clone().or_else(|| {
                self.sites
                    .iter()
                    .find(|s| s.id == d.site_id)
                    .map(|s| s.timezone.clone())
            })
        });
        tz.and_then(|t| t.parse().ok()).unwrap_or(Tz::UTC)
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let Some((cid, _)) = self.tiles[self.selected].channel.clone() else {
            return self.set_status("Select a tile showing a camera first", true);
        };
        let now = Utc::now();
        let Ok(range) = TimeRange::new(now - Duration::hours(self.rec.hours), now) else {
            return;
        };
        self.rec = crate::root::RecState {
            hours: self.rec.hours,
            range: Some(range),
            channel: Some(cid.clone()),
            busy: true,
            ..Default::default()
        };
        let app = self.app.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { app.search_recordings(&cid, range) })
                .await;
            let _ = this.update(cx, |root, cx| {
                root.rec.busy = false;
                match res {
                    Ok(spans) => {
                        root.rec.note = spans
                            .is_empty()
                            .then(|| "No recordings in this range.".to_string());
                        root.rec.spans = spans;
                    }
                    Err(VmsError::UnsupportedCapability { capability, reason }) => {
                        root.rec.note = Some(format!(
                            "{} not supported for this camera: {reason}",
                            capability.label()
                        ));
                    }
                    Err(e) => root.rec.note = Some(format!("Search failed: {e}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn seek(&mut self, target: Option<TimeRange>, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            Some(range) => self.play(range, window, cx),
            None => {
                self.set_status("No recording at or after that time.", true);
                cx.notify();
            }
        }
    }

    fn play(&mut self, range: TimeRange, window: &mut Window, cx: &mut Context<Self>) {
        let idx = self.selected;
        let Some(ch) = self.tiles[idx].channel.clone() else {
            return;
        };
        if !self.results_match(&ch.0) {
            return;
        }
        match self.app.playback_stream(&ch.0, range) {
            Ok(d) => {
                let cfg = self.live_config();
                self.tiles[idx].start(ch, d, cfg, window);
            }
            Err(e) => self.set_status(e.to_string(), true),
        }
        cx.notify();
    }

    fn back_to_live(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let idx = self.selected;
        if let Some(ch) = self.tiles[idx]
            .channel
            .clone()
            .and_then(|(id, _)| self.find_channel(&id))
        {
            self.open_live(idx, &ch, window, cx);
        }
    }

    fn results_match(&mut self, cid: &vms_domain::ChannelId) -> bool {
        let ok = self.rec.channel.as_ref() == Some(cid);
        if !ok {
            self.set_status(
                "These results belong to another camera; search again.",
                true,
            );
        }
        ok
    }

    fn export(&mut self, span: RecordingSpan, cx: &mut Context<Self>) {
        let Some((cid, _)) = self.tiles[self.selected].channel.clone() else {
            return;
        };
        if !self.results_match(&cid) {
            return;
        }
        let dir = crate::data_dir().join("exports");
        let app = self.app.clone();
        self.set_status("Exporting…", false);
        cx.spawn(async move |this, cx| {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let res = cx
                .background_executor()
                .spawn(async move { app.export_recording(&cid, span.range, &dir, &cancel) })
                .await;
            let _ = this.update(cx, |root, cx| {
                match res {
                    Ok(j) if j.state == vms_storage::ExportState::Completed => root.set_status(
                        format!(
                            "Exported {} (sha256 {})",
                            j.output_path.unwrap_or_default(),
                            j.sha256.unwrap_or_default()
                        ),
                        false,
                    ),
                    Ok(j) => root.set_status(
                        format!(
                            "Export {}: {}",
                            j.state.as_str(),
                            j.error.unwrap_or_default()
                        ),
                        true,
                    ),
                    Err(e) => root.set_status(format!("Export failed: {e}"), true),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn render_right(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = div()
            .id("right")
            .w(px(340.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .bg(rgb(PANEL))
            .border_l_1()
            .border_color(rgb(BORDER))
            .overflow_y_scroll();
        if self.show_users {
            return panel.child(self.render_users(cx));
        }
        if self.show_audit {
            return panel.child(heading("AUDIT LOG (newest first)")).children(
                self.audit.iter().map(|e| {
                    div()
                        .text_xs()
                        .border_b_1()
                        .border_color(rgb(BORDER))
                        .py_1()
                        .child(format!(
                            "{}  {}  {}  {}  [{}]",
                            e.at.format("%Y-%m-%d %H:%M:%S"),
                            e.username.clone().unwrap_or_else(|| "-".into()),
                            e.action,
                            e.target,
                            e.outcome
                        ))
                }),
            );
        }
        let tile = &self.tiles[self.selected];
        let Some((cid, name)) = tile.channel.clone() else {
            return panel.child(heading("RECORDINGS")).child(
                div()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("Select a tile showing a camera."),
            );
        };
        let tz = self.site_tz(&cid);
        let fmt =
            |t: chrono::DateTime<Utc>| t.with_timezone(&tz).format("%m-%d %H:%M:%S").to_string();
        let timeline = self
            .rec
            .range
            .filter(|_| !self.rec.spans.is_empty())
            .map(|r| {
                let total = r.duration().num_milliseconds().max(1) as f32;
                let min_len = Duration::milliseconds((total * MIN_MARKER) as i64);
                let painted: Vec<RecordingSpan> = self
                    .rec
                    .spans
                    .iter()
                    .map(|s| RecordingSpan {
                        range: TimeRange::new(
                            s.range.start,
                            s.range.end.max(s.range.start + min_len),
                        )
                        .unwrap_or(s.range),
                        ..*s
                    })
                    .collect();
                div()
                    .h(px(28.))
                    .w_full()
                    .relative()
                    .bg(rgb(0x0b0d10))
                    .rounded_sm()
                    .children(self.rec.spans.iter().enumerate().map(|(i, s)| {
                        let left = (s.range.start - r.start).num_milliseconds() as f32 / total;
                        let width =
                            (s.range.duration().num_milliseconds() as f32 / total).max(MIN_MARKER);
                        div()
                            .id(("span", i))
                            .absolute()
                            .top_0()
                            .h_full()
                            .left(relative(left))
                            .w(relative(width))
                            .bg(rgb(kind_color(s.kind)))
                    }))
                    // Click anywhere to seek; gaps jump to the next recording.
                    .children(
                        vms_domain::timeline_segments(r, &painted, SEEK_SLICES)
                            .into_iter()
                            .enumerate()
                            .map(|(i, seg)| {
                                let at = seek_target(&self.rec.spans, &painted, seg.start);
                                let left = (seg.start - r.start).num_milliseconds() as f32 / total;
                                let width = seg.duration().num_milliseconds() as f32 / total;
                                div()
                                    .id(("seek", i))
                                    .absolute()
                                    .top_0()
                                    .h_full()
                                    .left(relative(left))
                                    .w(relative(width))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.seek(at, window, cx)
                                    }))
                            }),
                    )
            });
        panel
            .child(heading("RECORDINGS"))
            .child(div().text_sm().child(format!("{name}  ·  times in {tz}")))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .children([1i64, 6, 24].map(|h| {
                        toggle(("hours", h as usize), format!("{h}h"), self.rec.hours == h)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.rec.hours = h;
                                cx.notify();
                            }))
                    }))
                    .child(
                        primary("search", "Search")
                            .on_click(cx.listener(|this, _, _, cx| this.search(cx))),
                    ),
            )
            .when(self.rec.busy, |d| {
                d.child(div().text_sm().text_color(rgb(MUTED)).child("Searching…"))
            })
            .when_some(self.rec.note.clone(), |d, n| {
                d.child(div().text_sm().text_color(rgb(WARN)).child(n))
            })
            .when_some(timeline, |d, t| d.child(t))
            .when(tile.playback.is_some(), |d| {
                d.child(
                    button("live", "Back to live")
                        .on_click(cx.listener(|this, _, window, cx| this.back_to_live(window, cx))),
                )
            })
            .children(self.rec.spans.iter().enumerate().map(|(i, s)| {
                let span = *s;
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .child(format!(
                        "{} → {}  {:?}",
                        fmt(s.range.start),
                        fmt(s.range.end),
                        s.kind
                    ))
                    .child(button(("play", i), "Play").on_click(
                        cx.listener(move |this, _, window, cx| this.play(span.range, window, cx)),
                    ))
                    .child(
                        button(("export", i), "Export")
                            .on_click(cx.listener(move |this, _, _, cx| this.export(span, cx))),
                    )
            }))
    }
}
