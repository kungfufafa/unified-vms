use chrono::{DateTime, Duration, Utc};
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{
    Action, AlarmCursor, AlarmFilter, AlarmId, AlarmKind, AlarmSeverity, NotificationMute,
    NotificationRules, NotificationTarget, NotificationWindow, StoredAlarm, VmsError, VmsResult,
};

use crate::alarms::AlarmRow;
use crate::root::{Root, input};
use crate::text_input::TextInput;
use crate::theme::*;

const PAGE_SIZE: usize = 50;

pub struct HistoryState {
    hours: Option<i64>,
    filter: AlarmFilter,
    rows: Vec<StoredAlarm>,
    next: Option<AlarmCursor>,
    busy: bool,
    error: Option<String>,
    site_picker: bool,
    camera_picker: bool,
    rules: Option<NotificationTarget>,
    rules_busy: bool,
    schedule: Entity<TextInput>,
    mutes: Entity<TextInput>,
}

impl HistoryState {
    pub fn new(cx: &mut Context<Root>) -> Self {
        Self {
            hours: Some(24),
            filter: AlarmFilter::default(),
            rows: Vec::new(),
            next: None,
            busy: false,
            error: None,
            site_picker: false,
            camera_picker: false,
            rules: None,
            rules_busy: false,
            schedule: input(cx, "0 09:00-17:00; 1 09:00-17:00", false, ""),
            mutes: input(cx, "2027-01-01T00:00:00Z / 2027-01-02T00:00:00Z", false, ""),
        }
    }
}

fn parse_rules(schedule: &str, mutes: &str) -> VmsResult<NotificationRules> {
    fn minute(value: &str) -> Option<u16> {
        let (hour, min) = value.trim().split_once(':')?;
        let (hour, min) = (hour.parse::<u16>().ok()?, min.parse::<u16>().ok()?);
        (min < 60 && (hour < 24 || (hour == 24 && min == 0))).then(|| hour * 60 + min)
    }
    fn window(value: &str) -> Option<NotificationWindow> {
        let (day, range) = value.trim().split_once(' ')?;
        let (start, end) = range.split_once('-')?;
        Some(NotificationWindow {
            weekday: day.parse().ok()?,
            start_minute: minute(start)?,
            end_minute: minute(end)?,
        })
    }
    fn utc(value: &str) -> VmsResult<DateTime<Utc>> {
        value.trim().parse().map_err(|_| {
            VmsError::Validation(
                "Use RFC 3339 mute times, for example 2027-01-01T00:00:00Z.".into(),
            )
        })
    }
    let schedule = schedule
        .split(';')
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            window(s).ok_or_else(|| {
                VmsError::Validation(
                    "Use weekday and HH:MM-HH:MM, for example 0 09:00-17:00.".into(),
                )
            })
        })
        .collect::<VmsResult<_>>()?;
    let mutes = mutes
        .split(';')
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            let (from, until) = s.split_once('/').unwrap_or((s, ""));
            Ok(NotificationMute {
                from: utc(from)?,
                until: (!until.trim().is_empty()).then(|| utc(until)).transpose()?,
            })
        })
        .collect::<VmsResult<_>>()?;
    let rules = NotificationRules { schedule, mutes };
    rules.validate()?;
    Ok(rules)
}

fn format_schedule(rule: &NotificationWindow) -> String {
    let clock = |minute: u16| format!("{:02}:{:02}", minute / 60, minute % 60);
    format!(
        "{} {}-{}",
        rule.weekday,
        clock(rule.start_minute),
        clock(rule.end_minute)
    )
}

impl Root {
    pub(crate) fn load_alarm_history(&mut self, more: bool, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let state = &mut self.events.history;
        let cursor = if more {
            let Some(cursor) = state.next.clone() else {
                return;
            };
            Some(cursor)
        } else {
            state.filter.from = state.hours.map(|hours| Utc::now() - Duration::hours(hours));
            state.next = None;
            state.rows.clear();
            None
        };
        state.busy = true;
        state.error = None;
        let filter = state.filter.clone();
        let app = self.app.clone();
        let session = self.session_gen;
        self.events.history_generation = generation;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { app.alarm_history(&filter, cursor.as_ref(), PAGE_SIZE) })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.session_gen != session || root.events.history_generation != generation {
                    return;
                }
                let state = &mut root.events.history;
                state.busy = false;
                match result {
                    Ok(page) => {
                        state.rows.extend(page.events);
                        state.next = page.next;
                    }
                    Err(e) => state.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn acknowledge_history_alarm(&mut self, id: AlarmId, cx: &mut Context<Self>) {
        let app = self.app.clone();
        let session = self.session_gen;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { app.acknowledge_alarm(&id) })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.session_gen != session {
                    return;
                }
                match result {
                    Ok(_) => root.load_alarm_history(false, cx),
                    Err(e) => root.set_status(e.to_string(), true),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_notification_rules(&mut self, target: NotificationTarget, cx: &mut Context<Self>) {
        let app = self.app.clone();
        let session = self.session_gen;
        let state = &mut self.events.history;
        state.rules = None;
        state.rules_busy = true;
        cx.spawn(async move |this, cx| {
            let read_target = target.clone();
            let result = cx
                .background_executor()
                .spawn(async move { app.notification_rules(&read_target) })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.session_gen != session {
                    return;
                }
                let state = &mut root.events.history;
                state.rules_busy = false;
                match result {
                    Ok(rules) => {
                        let schedule = rules
                            .schedule
                            .iter()
                            .map(format_schedule)
                            .collect::<Vec<_>>()
                            .join("; ");
                        let mutes = rules
                            .mutes
                            .iter()
                            .map(|mute| match mute.until {
                                Some(end) => {
                                    format!("{} / {}", mute.from.to_rfc3339(), end.to_rfc3339())
                                }
                                None => mute.from.to_rfc3339(),
                            })
                            .collect::<Vec<_>>()
                            .join("; ");
                        state
                            .schedule
                            .update(cx, |input, cx| input.set_text(schedule, cx));
                        state
                            .mutes
                            .update(cx, |input, cx| input.set_text(mutes, cx));
                        state.rules = Some(target);
                    }
                    Err(e) => root.set_status(e.to_string(), true),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn save_notification_rules(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.events.history;
        let Some(target) = state.rules.clone() else {
            return;
        };
        let rules = match parse_rules(
            &state.schedule.read(cx).text(),
            &state.mutes.read(cx).text(),
        ) {
            Ok(rules) => rules,
            Err(e) => {
                self.set_status(e.to_string(), true);
                return cx.notify();
            }
        };
        state.rules_busy = true;
        let app = self.app.clone();
        let session = self.session_gen;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { app.set_notification_rules(&target, &rules) })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.session_gen != session {
                    return;
                }
                root.events.history.rules_busy = false;
                match result {
                    Ok(()) => {
                        root.events.history.rules = None;
                        root.set_status("Alarm notification rules saved", false);
                    }
                    Err(e) => root.set_status(e.to_string(), true),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn render_alarm_history(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.events.history;
        let site_name = self
            .sites
            .iter()
            .find(|s| Some(&s.id) == state.filter.site_id.as_ref())
            .map(|s| s.name.as_str())
            .unwrap_or("All sites");
        let camera = state
            .filter
            .channel_id
            .as_ref()
            .and_then(|id| self.find_channel(id));
        let camera_name = camera
            .as_ref()
            .map(|c| c.name.as_str())
            .unwrap_or("All cameras");
        let target = camera
            .as_ref()
            .map(|c| NotificationTarget::Channel(c.id.clone()))
            .or_else(|| state.filter.site_id.clone().map(NotificationTarget::Site));
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().h(px(1.)).my(px(8.)).bg(hairline()))
            .child(heading("Alarm history"))
            .child(hint(
                "Saved recorder alarms, including ones that did not send a notification.",
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        segmented().children(
                            [
                                (Some(1), "Last hour"),
                                (Some(24), "Last 24h"),
                                (Some(168), "Last 7 days"),
                                (None, "All time"),
                            ]
                            .into_iter()
                            .enumerate()
                            .map(|(i, (hours, label))| {
                                toggle(("alarm-hours", i), label, state.hours == hours).on_click(
                                    cx.listener(move |root, _, _, cx| {
                                        root.events.history.hours = hours;
                                        root.load_alarm_history(false, cx);
                                    }),
                                )
                            }),
                        ),
                    )
                    .child(
                        segmented().children(
                            [
                                (None, "All statuses"),
                                (Some(false), "Unacknowledged"),
                                (Some(true), "Acknowledged"),
                            ]
                            .into_iter()
                            .enumerate()
                            .map(|(i, (ack, label))| {
                                toggle(
                                    ("alarm-ack-filter", i),
                                    label,
                                    state.filter.acknowledged == ack,
                                )
                                .on_click(cx.listener(
                                    move |root, _, _, cx| {
                                        root.events.history.filter.acknowledged = ack;
                                        root.load_alarm_history(false, cx);
                                    },
                                ))
                            }),
                        ),
                    )
                    .child(button("alarm-history-refresh", "Refresh").on_click(
                        cx.listener(|root, _, _, cx| root.load_alarm_history(false, cx)),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        button("alarm-site-picker", format!("Site: {site_name}")).on_click(
                            cx.listener(|root, _, _, cx| {
                                root.events.history.site_picker = !root.events.history.site_picker;
                                root.events.history.camera_picker = false;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        button("alarm-camera-picker", format!("Camera: {camera_name}")).on_click(
                            cx.listener(|root, _, _, cx| {
                                root.events.history.camera_picker =
                                    !root.events.history.camera_picker;
                                root.events.history.site_picker = false;
                                cx.notify();
                            }),
                        ),
                    )
                    .when_some(
                        target.filter(|_| self.app.can_connect_devices() && !state.rules_busy),
                        |d, target| {
                            d.child(button("alarm-edit-rules", "Notification rules").on_click(
                                cx.listener(move |root, _, _, cx| {
                                    root.open_notification_rules(target.clone(), cx);
                                }),
                            ))
                        },
                    ),
            )
            .when(state.site_picker, |d| {
                d.child(
                    div().flex().flex_wrap().gap(px(6.)).children(
                        std::iter::once((None, "All sites".into()))
                            .chain(
                                self.sites
                                    .iter()
                                    .map(|s| (Some(s.id.clone()), s.name.clone())),
                            )
                            .enumerate()
                            .map(|(i, (id, label))| {
                                chip(("alarm-site", i), label, state.filter.site_id == id).on_click(
                                    cx.listener(move |root, _, _, cx| {
                                        let state = &mut root.events.history;
                                        state.filter.site_id = id.clone();
                                        state.filter.channel_id = None;
                                        state.site_picker = false;
                                        root.load_alarm_history(false, cx);
                                    }),
                                )
                            }),
                    ),
                )
            })
            .when(state.camera_picker, |d| {
                d.child(
                    div().flex().flex_wrap().gap(px(6.)).children(
                        std::iter::once((None, "All cameras".into()))
                            .chain(
                                self.channels_in_sidebar_order()
                                    .into_iter()
                                    .filter(|c| {
                                        self.app.can_on_channel(&c.id, Action::ViewLive)
                                            && state.filter.site_id.as_ref().is_none_or(|site| {
                                                self.devices.iter().any(|d| {
                                                    d.id == c.device_id && &d.site_id == site
                                                })
                                            })
                                    })
                                    .map(|c| (Some(c.id), c.name)),
                            )
                            .enumerate()
                            .map(|(i, (id, label))| {
                                chip(("alarm-camera", i), label, state.filter.channel_id == id)
                                    .on_click(cx.listener(move |root, _, _, cx| {
                                        root.events.history.filter.channel_id = id.clone();
                                        root.events.history.camera_picker = false;
                                        root.load_alarm_history(false, cx);
                                    }))
                            }),
                    ),
                )
            })
            .when_some(state.rules.as_ref(), |d, target| {
                d.child(self.render_notification_rules(target, cx))
            })
            .child(
                div().flex().flex_wrap().gap(px(6.)).children(
                    std::iter::once((None, "All kinds"))
                        .chain(AlarmKind::ALL.into_iter().map(|k| (Some(k), k.label())))
                        .enumerate()
                        .map(|(i, (kind, label))| {
                            chip(("alarm-history-kind", i), label, state.filter.kind == kind)
                                .on_click(cx.listener(move |root, _, _, cx| {
                                    root.events.history.filter.kind = kind;
                                    root.load_alarm_history(false, cx);
                                }))
                        }),
                ),
            )
            .when_some(state.error.as_ref(), |d, error| {
                d.child(notice(
                    NoticeKind::Warn,
                    "Could not load alarm history",
                    error.clone(),
                ))
            })
            .when(state.busy, |d| d.child(meta("Loading alarm history…")))
            .when(
                !state.busy && state.rows.is_empty() && state.error.is_none(),
                |d| d.child(meta("No alarms match these filters.")),
            )
            .children(
                state
                    .rows
                    .iter()
                    .enumerate()
                    .map(|(i, alarm)| self.render_history_row(i, alarm, cx)),
            )
            .when(state.next.is_some() && !state.busy, |d| {
                d.child(
                    button("alarm-history-more", "Load older alarms")
                        .on_click(cx.listener(|root, _, _, cx| root.load_alarm_history(true, cx))),
                )
            })
    }

    fn render_notification_rules(
        &self,
        target: &NotificationTarget,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.events.history;
        let name = match target {
            NotificationTarget::Site(id) => self
                .sites
                .iter()
                .find(|s| &s.id == id)
                .map(|s| s.name.clone()),
            NotificationTarget::Channel(id) => self.find_channel(id).map(|c| c.name),
        }
        .unwrap_or_default();
        div().flex().flex_col().gap(px(6.))
            .child(heading(format!("Notification rules · {name}")))
            .child(hint("Weekly allow windows in site time: Monday = 0, Sunday = 6. Separate entries with semicolons; blank allows all hours. Overnight windows are allowed."))
            .child(state.schedule.clone())
            .child(hint("Mute intervals in RFC 3339: start / end. Omit end to mute indefinitely. Separate entries with semicolons; blank removes all mutes."))
            .child(state.mutes.clone())
            .child(hint("Both site and camera schedules must allow delivery. Either mute suppresses desktop alerts and Web Push, not history."))
            .when(!state.rules_busy, |d| d.child(div().flex().gap(px(8.))
                .child(primary("alarm-save-rules", "Save rules").on_click(cx.listener(|root, _, _, cx| root.save_notification_rules(cx))))
                .child(button("alarm-cancel-rules", "Cancel").on_click(cx.listener(|root, _, _, cx| {
                    root.events.history.rules = None;
                    cx.notify();
                })))))
    }

    fn render_history_row(&self, i: usize, alarm: &StoredAlarm, cx: &mut Context<Self>) -> Div {
        let row = AlarmRow {
            channel: alarm.channel_id.clone(),
            camera: alarm.camera.clone(),
            device: alarm.device.clone(),
            kind: alarm.kind,
            first: alarm.first_at,
            last: alarm.last_at,
            notified: false,
        };
        let time = alarm.first_at.format("%Y-%m-%d %H:%M:%S UTC");
        let channel = alarm.channel_id.clone();
        let id = alarm.id.clone();
        let view_live = self.find_channel(&channel).is_some();
        let can_play = view_live && self.can_search_recordings(&channel);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .py(px(6.))
            .border_b_1()
            .border_color(hairline())
            .child(
                div()
                    .flex_1()
                    .min_w(px(180.))
                    .flex()
                    .flex_col()
                    .child(one_line(format!(
                        "{} · {}",
                        alarm.camera,
                        alarm.kind.label()
                    )))
                    .child(meta(format!(
                        "{} · {time} · {}",
                        alarm.device,
                        if alarm.severity == AlarmSeverity::High {
                            "High"
                        } else {
                            "Info"
                        }
                    ))),
            )
            .when(view_live, |d| {
                d.child(
                    button(("alarm-history-live", i), "View live").on_click(cx.listener(
                        move |root, _, window, cx| {
                            root.view_alarm(&channel, window, cx);
                        },
                    )),
                )
            })
            .when(can_play, |d| {
                d.child(
                    button(("alarm-history-play", i), "Play ±30s").on_click(cx.listener(
                        move |root, _, window, cx| {
                            root.play_alarm_pre_roll(&row, window, cx);
                        },
                    )),
                )
            })
            .when_some(alarm.acknowledgment.as_ref(), |d, ack| {
                d.child(meta(format!(
                    "Acknowledged by {} · {}",
                    ack.username,
                    ack.at.format("%Y-%m-%d %H:%M:%S UTC")
                )))
            })
            .when(alarm.acknowledgment.is_none(), |d| {
                d.child(
                    button(("alarm-history-ack", i), "Acknowledge").on_click(cx.listener(
                        move |root, _, _, cx| root.acknowledge_history_alarm(id.clone(), cx),
                    )),
                )
            })
    }
}
