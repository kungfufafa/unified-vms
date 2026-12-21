use chrono::{DateTime, Duration, NaiveDateTime, Utc};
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
const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

struct ScheduleInput {
    weekday: u8,
    start: Entity<TextInput>,
    end: Entity<TextInput>,
}

struct MuteInput {
    from: Entity<TextInput>,
    until: Entity<TextInput>,
}

pub struct HistoryState {
    hours: Option<i64>,
    filter: AlarmFilter,
    rows: Vec<StoredAlarm>,
    next: Option<AlarmCursor>,
    unacknowledged: Option<u64>,
    busy: bool,
    error: Option<String>,
    site_picker: bool,
    camera_picker: bool,
    rules: Option<NotificationTarget>,
    rules_busy: bool,
    schedule: Vec<ScheduleInput>,
    mutes: Vec<MuteInput>,
}

impl HistoryState {
    pub fn new(_cx: &mut Context<Root>) -> Self {
        Self {
            hours: Some(24),
            filter: AlarmFilter::default(),
            rows: Vec::new(),
            next: None,
            unacknowledged: None,
            busy: false,
            error: None,
            site_picker: false,
            camera_picker: false,
            rules: None,
            rules_busy: false,
            schedule: Vec::new(),
            mutes: Vec::new(),
        }
    }
}

fn minute(value: &str) -> VmsResult<u16> {
    let parsed = value.trim().split_once(':').and_then(|(hour, min)| {
        let (hour, min) = (hour.parse::<u16>().ok()?, min.parse::<u16>().ok()?);
        (min < 60 && (hour < 24 || (hour == 24 && min == 0))).then(|| hour * 60 + min)
    });
    parsed.ok_or_else(|| VmsError::Validation("Enter a schedule time as HH:MM.".into()))
}

const MUTE_FORMAT: &str = "%Y-%m-%d %H:%M:%S%.f";

fn mute_time(value: &str) -> VmsResult<DateTime<Utc>> {
    [MUTE_FORMAT, "%Y-%m-%d %H:%M"]
        .into_iter()
        .find_map(|format| NaiveDateTime::parse_from_str(value.trim(), format).ok())
        .map(|at| at.and_utc())
        .ok_or_else(|| VmsError::Validation("Enter mute time as YYYY-MM-DD HH:MM (UTC).".into()))
}

fn site_time(at: DateTime<Utc>, timezone: Option<&str>) -> String {
    let timezone = timezone
        .and_then(|name| vms_domain::parse_timezone(name).ok())
        .unwrap_or(chrono_tz::UTC);
    at.with_timezone(&timezone)
        .format("%Y-%m-%d %H:%M:%S %Z (%:z)")
        .to_string()
}

impl ScheduleInput {
    fn new(window: NotificationWindow, cx: &mut Context<Root>) -> Self {
        let clock = |minute: u16| format!("{:02}:{:02}", minute / 60, minute % 60);
        Self {
            weekday: window.weekday,
            start: input(cx, "HH:MM", false, &clock(window.start_minute)),
            end: input(cx, "HH:MM", false, &clock(window.end_minute)),
        }
    }
}

impl MuteInput {
    fn new(mute: NotificationMute, cx: &mut Context<Root>) -> Self {
        let format = |at: DateTime<Utc>| at.format(MUTE_FORMAT).to_string();
        Self {
            from: input(cx, "YYYY-MM-DD HH:MM", false, &format(mute.from)),
            until: input(
                cx,
                "No end (indefinite)",
                false,
                &mute.until.map(format).unwrap_or_default(),
            ),
        }
    }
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
            state.unacknowledged = None;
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
                        state.unacknowledged = Some(page.unacknowledged);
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
                        state.schedule = rules
                            .schedule
                            .into_iter()
                            .map(|item| ScheduleInput::new(item, cx))
                            .collect();
                        state.mutes = rules
                            .mutes
                            .into_iter()
                            .map(|item| MuteInput::new(item, cx))
                            .collect();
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
        let rules = match (|| {
            let rules = NotificationRules {
                schedule: state
                    .schedule
                    .iter()
                    .map(|item| {
                        Ok(NotificationWindow {
                            weekday: item.weekday,
                            start_minute: minute(&item.start.read(cx).text())?,
                            end_minute: minute(&item.end.read(cx).text())?,
                        })
                    })
                    .collect::<VmsResult<_>>()?,
                mutes: state
                    .mutes
                    .iter()
                    .map(|item| {
                        let end = item.until.read(cx).text();
                        Ok(NotificationMute {
                            from: mute_time(&item.from.read(cx).text())?,
                            until: (!end.trim().is_empty())
                                .then(|| mute_time(&end))
                                .transpose()?,
                        })
                    })
                    .collect::<VmsResult<_>>()?,
            };
            rules.validate()?;
            Ok::<_, VmsError>(rules)
        })() {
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
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(heading("Alarm history"))
                    .when_some(state.unacknowledged, |d, count| {
                        d.child(
                            button("alarm-history-backlog", format!("{count} unacknowledged"))
                                .on_click(cx.listener(|root, _, _, cx| {
                                    root.events.history.filter.acknowledged = Some(false);
                                    root.load_alarm_history(false, cx);
                                })),
                        )
                    }),
            )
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
            .child(hint("Weekly schedule (site time). No windows allows all hours. An earlier end continues overnight; use 24:00 for end of day."))
            .children(state.schedule.iter().enumerate().map(|(i, item)| {
                div().flex().flex_col().gap(px(4.))
                    .child(div().flex().flex_wrap().gap(px(4.)).children(
                        WEEKDAYS.into_iter().enumerate().map(|(day, label)| {
                            chip(("alarm-rule-day", i * WEEKDAYS.len() + day), label, item.weekday as usize == day)
                                .on_click(cx.listener(move |root, _, _, cx| {
                                    if let Some(item) = root.events.history.schedule.get_mut(i) {
                                        item.weekday = day as u8;
                                    }
                                    cx.notify();
                                }))
                        }),
                    ))
                    .child(div().flex().flex_wrap().items_center().gap(px(8.))
                        .child(div().w(px(95.)).child(meta("Start (HH:MM)")).child(item.start.clone()))
                        .child(div().w(px(95.)).child(meta("End (HH:MM)")).child(item.end.clone()))
                        .child(button(("alarm-rule-drop-window", i), "Remove window").on_click(cx.listener(move |root, _, _, cx| {
                            root.events.history.schedule.remove(i);
                            cx.notify();
                        }))))
            }))
            .when(state.schedule.len() < 100, |d| d.child(button("alarm-rule-add-window", "Add window").on_click(cx.listener(|root, _, _, cx| {
                root.events.history.schedule.push(ScheduleInput::new(NotificationWindow {
                    weekday: 0, start_minute: 540, end_minute: 1020,
                }, cx));
                cx.notify();
            }))))
            .child(hint("Mute intervals (UTC). Enter YYYY-MM-DD HH:MM; leave the end blank to mute indefinitely."))
            .children(state.mutes.iter().enumerate().map(|(i, item)| {
                div().flex().flex_wrap().items_center().gap(px(8.))
                    .child(div().w(px(225.)).child(meta("Mute from")).child(item.from.clone()))
                    .child(div().w(px(225.)).child(meta("Mute until (optional)")).child(item.until.clone()))
                    .child(button(("alarm-rule-drop-mute", i), "Remove mute").on_click(cx.listener(move |root, _, _, cx| {
                        root.events.history.mutes.remove(i);
                        cx.notify();
                    })))
            }))
            .when(state.mutes.len() < 100, |d| d.child(button("alarm-rule-add-mute", "Add mute").on_click(cx.listener(|root, _, _, cx| {
                root.events.history.mutes.push(MuteInput::new(NotificationMute {
                    from: Utc::now(), until: None,
                }, cx));
                cx.notify();
            }))))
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
        let timezone = self
            .sites
            .iter()
            .find(|site| site.id == alarm.site_id)
            .map(|site| site.timezone.as_str());
        let time = site_time(alarm.first_at, timezone);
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
                    site_time(ack.at, timezone)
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

#[cfg(test)]
mod tests {
    use super::{MUTE_FORMAT, minute, mute_time, site_time};

    #[test]
    fn history_uses_site_time_with_zone_and_offset() {
        let at = mute_time("2026-12-20 23:59").unwrap();
        assert_eq!(
            site_time(at, Some("Asia/Jakarta")),
            "2026-12-21 06:59:00 WIB (+07:00)"
        );
        assert_eq!(site_time(at, None), "2026-12-20 23:59:00 UTC (+00:00)");
    }

    #[test]
    fn individual_rule_fields_preserve_midnight_and_mute_precision() {
        assert_eq!(minute("24:00").unwrap(), 1440);
        assert!(minute("24:01").is_err());
        let at = mute_time("2026-12-20 23:59:01.23456789").unwrap();
        assert_eq!(mute_time(&at.format(MUTE_FORMAT).to_string()).unwrap(), at);
        assert!(mute_time("2026-02-31 23:59").is_err());
    }
}
