use chrono::{Duration, Utc};
use chrono_tz::Tz;
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{
    CapabilityKind, CapabilityStatus, ChannelId, Device, DeviceProblem, RecordingKind,
    RecordingSpan, TimeRange, Vendor, VmsError,
};

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::device_rules::{export_refusal, refused_sign_in, search_held_back, search_refusal};
use crate::problem_text::held_back_line;
use crate::root::Root;
use crate::theme::*;
use crate::tile::Want;

/// Export clip lengths offered in the panel (RTSP capture runs in real time).
const CLIP_SECS: [(i64, &str); 4] = [(30, "30s"), (60, "1m"), (300, "5m"), (900, "15m")];

/// Clip to export from `span`: `secs` long, starting at the marked time when it falls inside
/// the span (otherwise at the span start), clamped to the span end.
fn clip_range(
    span: TimeRange,
    mark: Option<chrono::DateTime<Utc>>,
    secs: i64,
) -> Option<TimeRange> {
    let start = mark
        .filter(|m| span.start <= *m && *m < span.end)
        .unwrap_or(span.start);
    TimeRange::new(start, (start + Duration::seconds(secs)).min(span.end)).ok()
}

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

/// Timeline colors. Continuous footage is the neutral base; events carry the color.
fn kind_color(k: RecordingKind) -> u32 {
    match k {
        RecordingKind::Continuous => 0x5b5b62,
        RecordingKind::Motion => colors().accent_ink,
        RecordingKind::Alarm => colors().danger,
        RecordingKind::Event => colors().warn,
        _ => colors().text_2,
    }
}

fn kind_label(k: RecordingKind) -> &'static str {
    match k {
        RecordingKind::Continuous => "Continuous",
        RecordingKind::Event => "Event",
        RecordingKind::Motion => "Motion",
        RecordingKind::Alarm => "Alarm",
        RecordingKind::Manual => "Manual",
        RecordingKind::Other => "Other",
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

    /// Whether recordings of the camera can be searched from here, as far as its device's
    /// capabilities tell. EZVIZ cameras keep them on the memory card or in the cloud, and
    /// plain RTSP devices have no search at all.
    fn can_search_recordings(&self, cid: &ChannelId) -> bool {
        let Some(ch) = self.find_channel(cid) else {
            return true;
        };
        let Some(dev) = self.devices.iter().find(|d| d.id == ch.device_id) else {
            return true;
        };
        let status = self
            .capabilities
            .get(&dev.id)
            .map_or(CapabilityStatus::Unknown, |c| {
                c.status(CapabilityKind::RecordingSearch, Some(ch.index))
            });
        match status {
            CapabilityStatus::Supported | CapabilityStatus::Partial => true,
            CapabilityStatus::Unsupported | CapabilityStatus::RequiresIntegration => false,
            CapabilityStatus::Unknown => !matches!(
                dev.vendor,
                Vendor::Ezviz
                    | Vendor::GenericRtsp
                    | Vendor::EzvizCloud
                    | Vendor::HikConnect
                    | Vendor::Imou
                    | Vendor::DahuaEasy4ip
            ),
        }
    }

    /// The line for a device whose saved password is held back after `problem`.
    fn held_back_text(&self, device: &Device, problem: &DeviceProblem) -> String {
        held_back_line(
            problem,
            device.vendor,
            &device.host,
            device.http_port,
            device.rtsp_port,
            self.perms.manage_device,
        )
    }

    /// A recording search or a clip export (`video`) of `device`, which its tiles signed in to
    /// as `user`, got `problem` with its saved password (`detail` is the error's redacted
    /// text). A refused password or a lock is held back, as vms-media and vms-application now
    /// do, and a wrong password that reached the device counts. A search asking for Basic is
    /// about the web API: video still signs in.
    fn hold_refused(
        &mut self,
        (device, user): (&Device, Option<String>),
        problem: &DeviceProblem,
        detail: &str,
        video: bool,
        attempts: u32,
        cx: &mut Context<Self>,
    ) {
        if (refused_sign_in(problem) || video)
            && self
                .refusals
                .saved_refused(&device.id, problem.clone(), detail, false)
            && attempts > 0
        {
            self.count_refused(device, user, attempts, cx);
        }
    }

    /// Searches the selected camera's recordings in the background. One search runs at a
    /// time; results of a search the panel no longer waits for (another camera, a sign-out)
    /// are dropped. Nothing is sent while the device's saved password is held back.
    fn search(&mut self, cx: &mut Context<Self>) {
        if self.rec.busy {
            return;
        }
        let Some((cid, _)) = self.tiles[self.selected].channel.clone() else {
            return self.set_status("Select a tile showing a camera first", true);
        };
        if let Some((device, problem)) = self.held_back(&cid)
            && search_held_back(&problem)
        {
            self.rec.note = Some(self.held_back_text(&device, &problem));
            return cx.notify();
        }
        let device = self.device_of(&cid).cloned();
        if let Some(ref d) = device
            && self.rec.in_flight_devices.contains(&d.id)
        {
            self.set_status(
                "A recording search for this device is already running",
                false,
            );
            return cx.notify();
        }
        let user = device.as_ref().and_then(|d| self.tile_user(&d.id));
        let now = Utc::now();
        let Ok(range) = TimeRange::new(now - Duration::hours(self.rec.hours), now) else {
            return;
        };
        let generation = self.next_gen();
        let session = self.session_gen;
        let mut in_flight_devices = std::mem::take(&mut self.rec.in_flight_devices);
        if let Some(ref d) = device {
            in_flight_devices.insert(d.id.clone());
        }
        self.rec = crate::root::RecState {
            hours: self.rec.hours,
            clip_secs: self.rec.clip_secs,
            export_cancel: self.rec.export_cancel.take(),
            in_flight_devices,
            range: Some(range),
            channel: Some(cid.clone()),
            busy: true,
            search: generation,
            ..Default::default()
        };
        let app = self.app.clone();
        cx.spawn(async move |this, cx| {
            let (res, attempts) = cx
                .background_executor()
                .spawn(async move { app.search_recordings_with_attempts(&cid, range) })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.session_gen == session
                    && let Some(ref d) = device
                {
                    root.rec.in_flight_devices.remove(&d.id);
                }
                let refused = match (&res, &device) {
                    (Err(e), Some(device)) => {
                        search_refusal(e).map(|problem| (device, problem, e.to_string()))
                    }
                    _ => None,
                };
                // Devices count wrong passwords per computer, across sign-outs.
                if let Some((device, problem, detail)) = &refused {
                    root.hold_refused((device, user), problem, detail, false, attempts, cx);
                }
                if root.session_gen != session {
                    return;
                }
                if let Some((device, problem, detail)) = &refused {
                    root.mark_refused(device, problem, detail);
                }
                if root.rec.search != generation {
                    return;
                }
                root.rec.busy = false;
                root.rec.search = 0;
                if let Some((device, problem, _)) = &refused {
                    root.rec.note = Some(root.held_back_text(device, problem));
                    return cx.notify();
                }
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
                self.set_status("No recording at or after that time", true);
                cx.notify();
            }
        }
    }

    /// Plays `range` on the selected tile. The stream is looked up off the UI thread; what
    /// the tile shows keeps playing until it is found.
    fn play(&mut self, range: TimeRange, window: &mut Window, cx: &mut Context<Self>) {
        let idx = self.selected;
        let Some((cid, _)) = self.tiles[idx].channel.clone() else {
            return;
        };
        if !self.results_match(&cid) {
            return;
        }
        let open = self.wait_for_playback(idx, cid, Want::Play(range));
        self.run_lookups(vec![open], window, cx);
    }

    fn back_to_live(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let idx = self.selected;
        let tile = &mut self.tiles[idx];
        let pending = matches!(tile.pending, Some((_, Want::Play(_) | Want::Resume(_))));
        let reopen_live = tile.playback.is_some() || (pending && tile.session.is_none());
        if pending {
            tile.pending = None;
        }
        if reopen_live
            && let Some(ch) = self.tiles[idx]
                .channel
                .as_ref()
                .and_then(|(id, _)| self.find_channel(id))
        {
            self.open_live(idx, &ch, window, cx);
        }
    }

    pub fn close_recordings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_recordings {
            self.show_recordings = false;
            self.back_to_live(window, cx);
            cx.notify();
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
        if let Some((device, problem)) = self.held_back(&cid) {
            let line = self.held_back_text(&device, &problem);
            self.set_status(format!("{}: {line}", device.name), true);
            return cx.notify();
        }
        let device = self.device_of(&cid).cloned();
        let user = device.as_ref().and_then(|d| self.tile_user(&d.id));
        if self.rec.export_cancel.is_some() {
            self.set_status("An export is already running. Cancel it or wait", true);
            return cx.notify();
        }
        let Some(range) = clip_range(span.range, self.rec.mark, self.rec.clip_secs) else {
            return;
        };
        let dir = crate::data_dir().join("exports");
        let app = self.app.clone();
        let session = self.session_gen;
        let cancel = Arc::new(AtomicBool::new(false));
        self.rec.export_cancel = Some(cancel.clone());
        self.set_status(
            format!(
                "Exporting {} s clip (takes about as long as the clip)…",
                range.duration().num_seconds()
            ),
            false,
        );
        cx.spawn(async move |this, cx| {
            let flag = cancel.clone();
            let res = cx
                .background_executor()
                .spawn(async move { app.export_recording(&cid, range, &dir, &flag) })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root
                    .rec
                    .export_cancel
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, &cancel))
                {
                    root.rec.export_cancel = None;
                }
                match res {
                    Ok(j) if j.state == vms_storage::ExportState::Completed => root.set_status(
                        format!(
                            "Exported {} (sha256 {})",
                            j.output_path.unwrap_or_default(),
                            j.sha256.unwrap_or_default()
                        ),
                        false,
                    ),
                    Ok(j) => {
                        let error = j.error.unwrap_or_default();
                        match export_refusal(&error).zip(device.as_ref()) {
                            // The device refused the saved password, or video asks for Basic.
                            Some((refusal, device)) => {
                                let problem = refusal.problem();
                                // Devices count wrong passwords per computer, across sign-outs.
                                root.hold_refused((device, user), &problem, &error, true, 1, cx);
                                if root.session_gen == session {
                                    root.mark_refused(device, &problem, &error);
                                    let line = root.held_back_text(device, &problem);
                                    root.set_status(format!("Export failed: {line}"), true);
                                }
                            }
                            None => root
                                .set_status(format!("Export {}: {error}", j.state.as_str()), true),
                        }
                    }
                    Err(e) => root.set_status(format!("Export failed: {e}"), true),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn render_export_cancel(&self, cx: &mut Context<Self>) -> Option<Div> {
        self.rec.export_cancel.as_ref().map(|cancel| {
            let cancel = cancel.clone();
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(hint("Exporting clip"))
                .child(
                    button("cancel-export", "Cancel")
                        .h(px(28.))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cancel.store(true, Ordering::SeqCst);
                            cx.notify();
                        })),
                )
        })
    }

    pub fn select_tile(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index != self.selected {
            self.close_recordings(window, cx);
        }
        let channel = self.tiles[index].channel.as_ref().map(|(id, _)| id);
        if self.rec.channel.as_ref() != channel {
            self.rec.clear_results();
        }
        self.selected = index;
        cx.notify();
    }

    pub fn open_recordings(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.select_tile(index, window, cx);
        self.show_recordings = self.tiles[index]
            .channel
            .as_ref()
            .is_some_and(|(id, _)| self.can_search_recordings(id));
    }

    /// The arrows move through searchable cameras in live grid order.
    fn render_recording_header(&self, cx: &mut Context<Self>) -> Div {
        let searchable = |tile: &crate::tile::Tile| {
            tile.channel
                .as_ref()
                .is_some_and(|(id, _)| self.can_search_recordings(id))
        };
        let previous = self.tiles[..self.selected].iter().rposition(searchable);
        let next = self.tiles[self.selected + 1..]
            .iter()
            .position(searchable)
            .map(|i| self.selected + 1 + i);
        let step = |id, path, tip, target: Option<usize>| {
            icon_button(id, path, tip)
                .when(target.is_none(), |d| d.opacity(0.4).cursor_default())
                .when_some(target, |d, i| {
                    d.on_click(
                        cx.listener(move |this, _, window, cx| this.open_recordings(i, window, cx)),
                    )
                })
        };
        div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(4.))
            .px(px(12.))
            .py(px(6.))
            .border_b_1()
            .border_color(hairline())
            .child(heading("Recordings"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .when(previous.is_some() || next.is_some(), |d| {
                        d.child(
                            segmented()
                                .child(step(
                                    "recording-prev-camera",
                                    crate::assets::ICON_CHEVRON_LEFT,
                                    "Previous camera with recordings",
                                    previous,
                                ))
                                .child(step(
                                    "recording-next-camera",
                                    crate::assets::ICON_CHEVRON_RIGHT,
                                    "Next camera with recordings",
                                    next,
                                )),
                        )
                    })
                    .child(
                        icon_label_button(
                            "close-recordings",
                            crate::assets::ICON_ARROW_LEFT,
                            "Back to live",
                        )
                        .on_click(
                            cx.listener(|this, _, window, cx| this.close_recordings(window, cx)),
                        ),
                    ),
            )
    }

    pub fn render_recordings(&self, compact: bool, cx: &mut Context<Self>) -> Option<Div> {
        if !self.show_recordings {
            return None;
        }
        let tile = &self.tiles[self.selected];
        let (cid, name) = tile.channel.clone()?;
        let content = div()
            .id("recordings-content")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(16.))
            .p(px(16.))
            .overflow_y_scroll();
        let searchable = self.can_search_recordings(&cid);
        // The device refused its saved password (or video found Basic sign-in): it isn't sent
        // until a connection check passes or it changes, and the panel says why.
        let held = self.held_back(&cid);
        let search_held = held.as_ref().is_some_and(|(_, p)| search_held_back(p));
        let held_line = held
            .as_ref()
            .map(|(device, problem)| self.held_back_text(device, problem))
            .filter(|line| self.rec.note.as_ref() != Some(line));
        let can_export = self.perms.export.contains(&cid) && held.is_none();
        let tz = self.site_tz(&cid);
        let fmt =
            |t: chrono::DateTime<Utc>| t.with_timezone(&tz).format("%m-%d %H:%M:%S").to_string();
        let hm = |t: chrono::DateTime<Utc>| t.with_timezone(&tz).format("%H:%M").to_string();
        let hms = |t: chrono::DateTime<Utc>| t.with_timezone(&tz).format("%H:%M:%S").to_string();
        let timeline =
            self.rec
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
                    let mark = self
                        .rec
                        .mark
                        .filter(|m| r.start <= *m && *m < r.end)
                        .map(|m| (m - r.start).num_milliseconds() as f32 / total);
                    let mut kinds: Vec<RecordingKind> = Vec::new();
                    for s in &self.rec.spans {
                        if !kinds.contains(&s.kind) {
                            kinds.push(s.kind);
                        }
                    }
                    let bar = div()
                        .h(px(32.))
                        .w_full()
                        .relative()
                        .overflow_hidden()
                        .rounded(px(6.))
                        .bg(rgb(colors().bg))
                        .border_1()
                        .border_color(hairline())
                        .children(self.rec.spans.iter().enumerate().map(|(i, s)| {
                            let left = (s.range.start - r.start).num_milliseconds() as f32 / total;
                            let width = (s.range.duration().num_milliseconds() as f32 / total)
                                .max(MIN_MARKER);
                            div()
                                .id(("span", i))
                                .absolute()
                                .top(px(6.))
                                .bottom(px(6.))
                                .left(relative(left))
                                .w(relative(width))
                                .rounded(px(2.))
                                .bg(rgb(kind_color(s.kind)))
                        }))
                        .when_some(mark, |d, m| {
                            d.child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(relative(m))
                                    .w(px(2.))
                                    .bg(rgb(colors().text)),
                            )
                        })
                        // Click anywhere to seek; gaps jump to the next recording.
                        .children(
                            vms_domain::timeline_segments(r, &painted, SEEK_SLICES)
                                .into_iter()
                                .enumerate()
                                .map(|(i, seg)| {
                                    let at = seek_target(&self.rec.spans, &painted, seg.start);
                                    let left =
                                        (seg.start - r.start).num_milliseconds() as f32 / total;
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
                                            // Adjacent slices share an edge; only one may act.
                                            cx.stop_propagation();
                                            this.seek(at, window, cx)
                                        }))
                                }),
                        );
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(bar)
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .child(meta(hm(r.start)))
                                .child(meta(hm(r.end))),
                        )
                        .child(div().flex().flex_wrap().gap(px(12.)).children(
                            kinds.into_iter().map(|k| {
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .text_size(px(12.))
                                    .text_color(rgb(colors().text_2))
                                    .child(
                                        div().size(px(8.)).rounded(px(2.)).bg(rgb(kind_color(k))),
                                    )
                                    .child(kind_label(k))
                            }),
                        ))
                });
        let content = content
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .truncate()
                            .text_color(rgb(colors().text_2))
                            .child(name),
                    )
                    .when(searchable, |d| d.child(hint(format!("Times in {tz}")))),
            )
            .when(!searchable, |d| {
                d.child(hint(
                    "Live view only. Recordings on this camera can't be played here",
                ))
            })
            .when(searchable, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(segmented().children([1i64, 6, 24].map(|h| {
                            toggle(("hours", h as usize), format!("{h}h"), self.rec.hours == h)
                                .h(px(26.))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.rec.hours = h;
                                    cx.notify();
                                }))
                        })))
                        .child(if self.rec.busy || search_held {
                            primary_disabled("search", "Search")
                        } else {
                            primary("search", "Search")
                                .on_click(cx.listener(|this, _, _, cx| this.search(cx)))
                        }),
                )
            })
            .when(self.rec.busy, |d| d.child(hint("Searching…")))
            .when_some(held_line.filter(|_| searchable), |d, line| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_size(px(12.))
                        .text_color(rgb(colors().warn))
                        .child(dot(colors().warn))
                        .child(line),
                )
            })
            .when_some(self.rec.note.clone(), |d, n| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_size(px(12.))
                        .text_color(rgb(colors().warn))
                        .child(dot(colors().warn))
                        .child(n),
                )
            })
            .when_some(timeline, |d, t| d.child(t))
            .when(!self.rec.spans.is_empty() && can_export, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(label("Clip length"))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(segmented().children(CLIP_SECS.map(|(secs, text)| {
                                    toggle(
                                        ("clip", secs as usize),
                                        text,
                                        self.rec.clip_secs == secs,
                                    )
                                    .h(px(26.))
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.rec.clip_secs = secs;
                                            cx.notify();
                                        },
                                    ))
                                })))
                                .child(meta(match self.rec.mark {
                                    Some(m) => format!("from {}", hms(m)),
                                    None => "from start".to_string(),
                                })),
                        ),
                )
            })
            .when(!self.rec.spans.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .pb(px(4.))
                                .child(label("Recordings found"))
                                .child(meta(self.rec.spans.len().to_string())),
                        )
                        .children(self.rec.spans.iter().enumerate().map(|(i, s)| {
                            let span = *s;
                            div()
                                .h(px(40.))
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .border_t_1()
                                .border_color(hairline())
                                .child(
                                    div()
                                        .size(px(8.))
                                        .rounded(px(2.))
                                        .bg(rgb(kind_color(s.kind))),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .font_family(MONO)
                                                .text_size(px(12.))
                                                .truncate()
                                                .child(format!(
                                                    "{} → {}",
                                                    fmt(s.range.start),
                                                    hms(s.range.end)
                                                )),
                                        )
                                        .child(hint(kind_label(s.kind))),
                                )
                                .child(
                                    icon_button(("play", i), crate::assets::ICON_PLAY, "Play")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.play(span.range, window, cx)
                                        })),
                                )
                                .when(can_export, |d| {
                                    d.child(
                                        icon_button(
                                            ("export", i),
                                            crate::assets::ICON_DOWNLOAD,
                                            "Export clip",
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.export(span, cx)
                                            }),
                                        ),
                                    )
                                })
                        })),
                )
            });
        Some(
            div()
                .when(compact, |d| d.w_full().h(relative(0.4)).border_t_1())
                .when(!compact, |d| d.w(px(320.)).h_full().border_l_1())
                .flex_none()
                .min_h_0()
                .flex()
                .flex_col()
                .bg(rgb(colors().card))
                .border_color(hairline())
                .child(self.render_recording_header(cx))
                .child(content),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::clip_range;
    use chrono::{TimeZone, Utc};
    use vms_domain::TimeRange;

    #[test]
    fn clip_starts_at_mark_inside_span_and_is_clamped() {
        let t = |m: i64| Utc.timestamp_opt(1_800_000_000 + m * 60, 0).unwrap();
        let span = TimeRange::new(t(0), t(10)).unwrap();
        let c = clip_range(span, Some(t(4)), 60).unwrap();
        assert_eq!((c.start, c.end), (t(4), t(5)));
        let c = clip_range(span, Some(t(9)), 300).unwrap();
        assert_eq!((c.start, c.end), (t(9), t(10)));
        let c = clip_range(span, Some(t(20)), 60).unwrap();
        assert_eq!((c.start, c.end), (t(0), t(1)));
        let c = clip_range(span, None, 30).unwrap();
        assert_eq!(c.start, t(0));
    }

    #[test]
    fn clear_results_keeps_in_flight_device_guards() {
        let mut rec = crate::root::RecState::new();
        let dev = vms_domain::DeviceId::new();
        rec.in_flight_devices.insert(dev.clone());
        rec.clear_results();
        assert!(rec.in_flight_devices.contains(&dev));
    }
}
