//! The events page: motion, alarm and event recordings of every camera in one list, newest
//! first. It asks each recorder for its recordings, the same search the recordings panel
//! runs, so it works for every brand whose recordings can be searched here.
use chrono::{DateTime, Duration, Utc};
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{ChannelId, DeviceId, RecordingKind, RecordingSpan, SiteId, TimeRange};

use crate::device_rules::search_refusal;
use crate::recording::{kind_color, kind_label};
use crate::root::{Page, Root};
use crate::theme::*;

/// Rows kept and shown; a busy site can report thousands of motion clips a day.
const MAX_ROWS: usize = 500;

#[derive(Clone)]
pub struct EventRow {
    pub channel: ChannelId,
    pub camera: String,
    pub device: String,
    pub span: RecordingSpan,
}

pub struct EventsState {
    pub history: crate::alarm_history::HistoryState,
    pub history_generation: u64,
    /// How far back the search looks.
    pub hours: i64,
    pub rows: Vec<EventRow>,
    /// More rows were found than [`MAX_ROWS`].
    pub more: bool,
    /// Cameras searched so far and to search in all, while a search runs.
    pub progress: Option<(usize, usize)>,
    /// The search the page waits for (a [`Root::next_gen`] number).
    pub search: u64,
    /// Cameras whose recorder didn't answer the search.
    pub failed: Vec<String>,
    pub searched: bool,
    pub site: Option<SiteId>,
    pub kind: Option<RecordingKind>,
}

impl EventsState {
    pub fn new(cx: &mut Context<Root>) -> Self {
        Self {
            history: crate::alarm_history::HistoryState::new(cx),
            history_generation: 0,
            hours: 6,
            rows: Vec::new(),
            more: false,
            progress: None,
            search: 0,
            failed: Vec::new(),
            searched: false,
            site: None,
            kind: None,
        }
    }
}

/// Whether a recording counts as an event: something set it off, unlike continuous or
/// manual recording.
pub fn is_event(kind: RecordingKind) -> bool {
    matches!(
        kind,
        RecordingKind::Motion | RecordingKind::Alarm | RecordingKind::Event
    )
}

/// Adds the events among `spans` to `rows`, keeps them newest first and at most `max`.
/// Returns whether rows were dropped.
pub fn merge_events(
    rows: &mut Vec<EventRow>,
    channel: &ChannelId,
    camera: &str,
    device: &str,
    spans: &[RecordingSpan],
    max: usize,
) -> bool {
    rows.extend(spans.iter().filter(|s| is_event(s.kind)).map(|s| EventRow {
        channel: channel.clone(),
        camera: camera.to_string(),
        device: device.to_string(),
        span: *s,
    }));
    rows.sort_by_key(|r| std::cmp::Reverse(r.span.range.start));
    let dropped = rows.len() > max;
    rows.truncate(max);
    dropped
}

/// "12s", "3m 05s" or "1h 02m".
fn duration_text(d: Duration) -> String {
    let secs = d.num_seconds().max(0);
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, secs % 3600 / 60),
    }
}

impl Root {
    /// Searches every camera whose recordings can be searched, one after the other, for
    /// events of the last hours. A recorder that fails once isn't asked for its other
    /// cameras, and one whose saved password is held back isn't asked at all.
    pub fn search_events(&mut self, cx: &mut Context<Self>) {
        let cameras: Vec<_> = self
            .channels_in_sidebar_order()
            .into_iter()
            .filter(|c| {
                self.perms.view_recording.contains(&c.id)
                    && self.can_search_recordings(&c.id)
                    && self.held_back(&c.id).is_none()
            })
            .filter_map(|c| {
                let device = self.devices.iter().find(|d| d.id == c.device_id)?.clone();
                if self
                    .events
                    .site
                    .as_ref()
                    .is_some_and(|s| *s != device.site_id)
                {
                    return None;
                }
                Some((c, device))
            })
            .collect();
        let now = Utc::now();
        let Ok(range) = TimeRange::new(now - Duration::hours(self.events.hours), now) else {
            return;
        };
        let generation = self.next_gen();
        let session = self.session_gen;
        self.events.rows.clear();
        self.events.failed.clear();
        self.events.more = false;
        self.events.searched = true;
        self.events.search = generation;
        self.events.progress = Some((0, cameras.len()));
        let app = self.app.clone();
        cx.spawn(async move |this, cx| {
            let mut failed_devices: Vec<DeviceId> = Vec::new();
            let total = cameras.len();
            for (done, (channel, device)) in cameras.into_iter().enumerate() {
                let current = this
                    .read_with(cx, |root, _| {
                        root.session_gen == session && root.events.search == generation
                    })
                    .unwrap_or(false);
                if !current {
                    return;
                }
                let skip = failed_devices.contains(&device.id);
                let found = if skip {
                    None
                } else {
                    let (app, cid) = (app.clone(), channel.id.clone());
                    Some(
                        cx.background_executor()
                            .spawn(async move { app.search_recordings_with_attempts(&cid, range) })
                            .await,
                    )
                };
                let device_wide_err = match &found {
                    Some((Err(e), _)) => {
                        !matches!(
                            e,
                            vms_domain::VmsError::PermissionDenied { .. }
                                | vms_domain::VmsError::UnsupportedCapability { .. }
                        ) && e.device_problem() != vms_domain::DeviceProblem::AccessDenied
                    }
                    _ => false,
                };
                if device_wide_err {
                    failed_devices.push(device.id.clone());
                }
                let applied = this.update(cx, |root, cx| {
                    if let Some((Err(e), attempts)) = &found
                        && let Some(problem) = search_refusal(e)
                    {
                        // Devices count wrong passwords per computer: the same bookkeeping
                        // as a search from the recordings panel.
                        let user = root.tile_user(&device.id);
                        let detail = e.to_string();
                        root.hold_refused((&device, user), &problem, &detail, false, *attempts, cx);
                        if root.session_gen == session {
                            root.mark_refused(&device, &problem, &detail);
                        }
                    }
                    if root.session_gen != session || root.events.search != generation {
                        return;
                    }
                    match &found {
                        Some((Ok(spans), _)) => {
                            let dropped = merge_events(
                                &mut root.events.rows,
                                &channel.id,
                                &channel.name,
                                &device.name,
                                spans,
                                MAX_ROWS,
                            );
                            root.events.more |= dropped;
                        }
                        _ => root.events.failed.push(channel.name.clone()),
                    }
                    root.events.progress = Some((done + 1, total));
                    cx.notify();
                });
                if applied.is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |root, cx| {
                if root.session_gen == session && root.events.search == generation {
                    root.events.progress = None;
                    root.events.search = 0;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub fn cancel_events_search(&mut self, cx: &mut Context<Self>) {
        self.events.search = self.next_gen();
        self.events.progress = None;
        cx.notify();
    }

    /// Shows the camera of `row` in the live view and plays the event there, with the
    /// recordings panel open on it.
    pub(crate) fn play_event(
        &mut self,
        row: &EventRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.perms.view_recording.contains(&row.channel)
            || !self.can_search_recordings(&row.channel)
        {
            return;
        }
        let Some(ch) = self.find_channel(&row.channel) else {
            self.set_status("That camera isn't in the list any more", true);
            return cx.notify();
        };
        self.switch_page(Page::Live, window, cx);
        let shows = |root: &Self| {
            root.tiles
                .iter()
                .position(|t| t.channel.as_ref().is_some_and(|(id, _)| *id == ch.id))
        };
        if shows(self).is_none() {
            self.assign_channel(&ch, window, cx);
        }
        // A locked view said why the camera can't be added.
        let Some(idx) = shows(self) else {
            return cx.notify();
        };
        self.open_recordings(idx, window, cx);
        self.rec.clear_results();
        self.rec.channel = Some(ch.id.clone());
        self.rec.range = Some(row.span.range);
        self.rec.spans = vec![row.span];
        self.rec.hidden_kinds.clear();
        self.play(row.span.range, window, cx);
        cx.notify();
    }

    pub fn render_events(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.events;
        let busy = state.progress.is_some();
        let time = |row: &EventRow, t: DateTime<Utc>| {
            t.with_timezone(&self.site_tz(&row.channel))
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        };
        let shown_rows: Vec<&EventRow> = state
            .rows
            .iter()
            .filter(|r| state.kind.is_none_or(|k| r.span.kind == k))
            .filter(|r| {
                state.site.as_ref().is_none_or(|sid| {
                    self.device_of(&r.channel)
                        .is_some_and(|d| d.site_id == *sid)
                })
            })
            .collect();
        let summary = match state.progress {
            Some((done, total)) => Some(format!("Searching… {done}/{total} cameras")),
            None if !state.searched => None,
            None if shown_rows.is_empty() => Some("No events match this filter".to_string()),
            None if state.more => Some(format!("Newest {} events", shown_rows.len())),
            None => Some(format!(
                "{} {}",
                shown_rows.len(),
                if shown_rows.len() == 1 {
                    "event"
                } else {
                    "events"
                }
            )),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(self.render_live_alarms(cx))
            .child(self.render_alarm_history(cx))
            .child(div().h(px(1.)).my(px(8.)).bg(hairline()))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(220.))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(heading("Recorded events"))
                            .child(hint(
                                "Motion and alarm recordings from every camera, newest first",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(segmented().children([1i64, 6, 24].map(|h| {
                                toggle(
                                    ("event-hours", h as usize),
                                    format!("Last {h}h"),
                                    state.hours == h,
                                )
                                .h(px(26.))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.events.hours = h;
                                    this.search_events(cx);
                                }))
                            })))
                            .when(!busy, |d| {
                                d.child(
                                    primary("events-search", "Search")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.search_events(cx)
                                        })),
                                )
                            })
                            .when(busy, |d| {
                                d.child(primary_busy("events-search", "Searching…")).child(
                                    button("events-cancel", "Cancel").on_click(cx.listener(
                                        |this, _, _, cx| this.cancel_events_search(cx),
                                    )),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.))
                    .child(segmented().children(
                        [
                            (None, "All kinds"),
                            (Some(RecordingKind::Motion), "Motion"),
                            (Some(RecordingKind::Alarm), "Alarm"),
                            (Some(RecordingKind::Event), "Event"),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(i, (k, lbl))| {
                            toggle(("event-kind", i), lbl, state.kind == k)
                                .h(px(26.))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.events.kind = k;
                                    cx.notify();
                                }))
                        }),
                    ))
                    .when(!self.sites.is_empty(), |d| {
                        d.child(vrule())
                            .child(chip("ev-site-all", "All sites", state.site.is_none()).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.events.site = None;
                                    if this.events.searched || this.events.progress.is_some() {
                                        this.search_events(cx);
                                    } else {
                                        cx.notify();
                                    }
                                }),
                            ))
                            .children(self.sites.iter().enumerate().map(|(i, s)| {
                                let sid = s.id.clone();
                                let on = state.site.as_ref() == Some(&sid);
                                chip(("ev-site", i), s.name.clone(), on).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.events.site = Some(sid.clone());
                                        if this.events.searched || this.events.progress.is_some() {
                                            this.search_events(cx);
                                        } else {
                                            cx.notify();
                                        }
                                    },
                                ))
                            }))
                    }),
            )
            .when_some(summary, |d, s| d.child(meta(s)))
            .when(!state.searched, |d| {
                d.child(hint(
                    "Press Search or pick a time window to query recorders for motion and alarm clips",
                ))
            })
            .when(!state.failed.is_empty(), |d| {
                d.child(notice(
                    NoticeKind::Warn,
                    format!(
                        "{} {} couldn't be searched",
                        state.failed.len(),
                        if state.failed.len() == 1 {
                            "camera"
                        } else {
                            "cameras"
                        }
                    ),
                    state.failed.join(", "),
                ))
            })
            .child(
                div()
                    .id("events-list")
                    .debug_selector(|| "events-list".into())
                    .flex()
                    .flex_col()
                    .children(shown_rows.into_iter().enumerate().map(|(i, row)| {
                        let play = row.clone();
                        div()
                            .id(("event", i))
                            .h(px(44.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .border_b_1()
                            .border_color(hairline())
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(colors().hover)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.play_event(&play, window, cx)
                            }))
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(8.))
                                    .rounded(px(RADIUS_S))
                                    .bg(rgb(kind_color(row.span.kind))),
                            )
                            .child(
                                div()
                                    .w(px(72.))
                                    .flex_none()
                                    .text_size(px(12.))
                                    .text_color(rgb(colors().text_2))
                                    .child(kind_label(row.span.kind)),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .font_family(MONO)
                                    .text_size(px(12.))
                                    .child(time(row, row.span.range.start)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .flex()
                                    .flex_col()
                                    .child(one_line(row.camera.clone()))
                                    .child(hint(row.device.clone()).clip_line()),
                            )
                            .child(meta(duration_text(row.span.range.duration())).flex_none())
                            .child(icon(crate::assets::ICON_PLAY))
                    })),
            )
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{duration_text, is_event, merge_events};
    use chrono::{Duration, TimeZone, Utc};
    use vms_domain::{ChannelId, RecordingKind, RecordingSpan, TimeRange};

    fn span(minute: i64, kind: RecordingKind) -> RecordingSpan {
        let start = Utc.timestamp_opt(1_800_000_000 + minute * 60, 0).unwrap();
        RecordingSpan {
            range: TimeRange::new(start, start + Duration::seconds(30)).unwrap(),
            kind,
        }
    }

    #[test]
    fn only_triggered_recordings_are_events_newest_first_and_capped() {
        assert!(is_event(RecordingKind::Motion));
        assert!(!is_event(RecordingKind::Continuous));
        assert!(!is_event(RecordingKind::Manual));
        let mut rows = Vec::new();
        let (a, b) = (ChannelId::new(), ChannelId::new());
        let first = [
            span(1, RecordingKind::Motion),
            span(2, RecordingKind::Continuous),
            span(5, RecordingKind::Alarm),
        ];
        assert!(!merge_events(&mut rows, &a, "Gate", "NVR", &first, 3));
        let second = [
            span(3, RecordingKind::Event),
            span(9, RecordingKind::Motion),
        ];
        assert!(merge_events(&mut rows, &b, "Dock", "DVR", &second, 3));
        let cameras: Vec<&str> = rows.iter().map(|r| r.camera.as_str()).collect();
        assert_eq!(cameras, ["Dock", "Gate", "Dock"]);
    }

    #[test]
    fn durations_read_in_the_largest_unit() {
        assert_eq!(duration_text(Duration::seconds(12)), "12s");
        assert_eq!(duration_text(Duration::seconds(185)), "3m 05s");
        assert_eq!(duration_text(Duration::seconds(3725)), "1h 02m");
    }
}
