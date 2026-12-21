//! Alarms as they happen: one thread per recorder keeps its alarm stream open, and a new
//! alarm shows as a banner over the window and in the list on the Events page.
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_application::{AlarmWatch, alarms_supported};
use vms_domain::{AlarmKind, Channel, ChannelId, DeviceId, TimeRange};

use crate::location_rules::{ActiveView, locate_member};
use crate::root::{Page, Root};
use crate::theme::*;

/// Alarms kept in the list.
const MAX_ALARMS: usize = 100;
/// Maximum stacked non-blocking alarm toasts over the top-right corner.
const MAX_TOASTS: usize = 3;
/// How long an alarm toast remains visible before expiring.
const TOAST_TIME: Duration = Duration::from_secs(12);
/// A device repeats a lasting alarm; repeats this close together are one alarm.
const SAME_ALARM_S: i64 = 60;
/// How long a recorder that couldn't be watched is left alone before the next try.
const RETRY: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq)]
pub struct AlarmRow {
    pub channel: ChannelId,
    pub camera: String,
    pub device: String,
    pub kind: AlarmKind,
    pub first: DateTime<Utc>,
    /// When the device last repeated it.
    pub last: DateTime<Utc>,
    pub notified: bool,
}

enum Msg {
    Watch(DeviceId, AlarmWatch),
    Down(DeviceId, String),
    GatewayAlarm(crate::gateway::Alarm),
}

/// The alarm watch of the signed-in user. Dropping it stops its threads.
pub struct LiveAlarms {
    stop: Option<Arc<AtomicBool>>,
    rx: Option<Receiver<Msg>>,
    /// Newest first.
    pub rows: VecDeque<AlarmRow>,
    /// Alarms that came in while the Events page wasn't open.
    pub unseen: usize,
    pub toasts: VecDeque<(AlarmRow, Instant)>,
    /// Recorders that can't be watched right now, by name, and why.
    pub down: Vec<(DeviceId, String, String)>,
    /// Recorders being watched.
    pub watched: usize,
    pub watched_ids: Vec<DeviceId>,
}

impl LiveAlarms {
    pub fn new() -> Self {
        Self {
            stop: None,
            rx: None,
            rows: VecDeque::new(),
            unseen: 0,
            toasts: VecDeque::new(),
            down: Vec::new(),
            watched: 0,
            watched_ids: Vec::new(),
        }
    }

    pub fn on(&self) -> bool {
        self.stop.is_some()
    }

    pub(crate) fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
        self.rx = None;
        self.down.clear();
        self.watched = 0;
        self.watched_ids.clear();
        self.toasts.clear();
    }
}

/// Inserts or refreshes a toast in a bounded newest-first stack (`max` entries).
pub fn push_alarm_toast(
    toasts: &mut VecDeque<(AlarmRow, Instant)>,
    row: AlarmRow,
    until: Instant,
    max: usize,
) {
    toasts.retain(|(existing, _)| !(existing.channel == row.channel && existing.kind == row.kind));
    toasts.push_front((row, until));
    toasts.truncate(max);
}

impl Drop for LiveAlarms {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Groups repeats less than a minute apart and returns whether to notify for the group.
pub fn note_alarm(rows: &mut VecDeque<AlarmRow>, new: AlarmRow, max: usize) -> bool {
    if let Some(same) = rows.iter_mut().find(|r| {
        r.channel == new.channel
            && r.kind == new.kind
            && (new.first - r.last).num_seconds() < SAME_ALARM_S
    }) {
        same.last = same.last.max(new.first);
        let notify = new.notified && !same.notified;
        same.notified |= new.notified;
        return notify;
    }
    let notify = new.notified;
    rows.push_front(new);
    rows.truncate(max);
    notify
}

/// Watches one recorder until `stop`: a watch that fails is tried again after [`RETRY`].
/// A password the recorder refused isn't sent again by those tries.
fn watch_device(
    app: crate::backend::Backend,
    id: DeviceId,
    stop: Arc<AtomicBool>,
    tx: Sender<Msg>,
) {
    while !stop.load(Ordering::Relaxed) {
        let result = app.watch_alarms(&id, &stop, |w| {
            let _ = tx.send(Msg::Watch(id.clone(), w));
        });
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if let Err(e) = result
            && tx.send(Msg::Down(id.clone(), e.to_string())).is_err()
        {
            return;
        }
        let until = Instant::now() + RETRY;
        while Instant::now() < until {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

fn watch_gateway(
    gateway: Arc<crate::gateway::Gateway>,
    devices: Vec<DeviceId>,
    stop: Arc<AtomicBool>,
    tx: Sender<Msg>,
) {
    let Ok(_watch) = gateway.alarm_watch.lock() else {
        return;
    };
    if stop.load(Ordering::Relaxed) {
        return;
    }
    let mut seen = HashSet::new();
    let mut enabled = false;
    while !stop.load(Ordering::Relaxed) {
        match gateway.alarms((!enabled).then_some(true)) {
            Ok(status) => {
                for id in &devices {
                    if status
                        .supported_devices
                        .iter()
                        .any(|d| &d.id == id && d.connected)
                    {
                        let _ = tx.send(Msg::Watch(id.clone(), AlarmWatch::Connected));
                    } else {
                        let _ = tx.send(Msg::Down(
                            id.clone(),
                            "Gateway is not connected to this recorder's alarm stream.".into(),
                        ));
                    }
                }
                enabled = status.watching;
                let mut current = HashSet::new();
                for event in status.events.into_iter().rev() {
                    if !seen.contains(&event) {
                        let _ = tx.send(Msg::GatewayAlarm(event.clone()));
                    }
                    current.insert(event);
                }
                seen = current;
            }
            Err(error) => {
                for id in &devices {
                    let _ = tx.send(Msg::Down(id.clone(), error.to_string()));
                }
                enabled = false;
            }
        }
        for _ in 0..10 {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    let _ = gateway.alarms(Some(false));
}

impl Root {
    fn start_alarm_watchers(&mut self, devices: Vec<DeviceId>) {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        self.alarms.watched = devices.len();
        self.alarms.watched_ids = devices.clone();
        if let Some(gateway) = self.app.remote().cloned() {
            let (stop, tx) = (stop.clone(), tx.clone());
            let spawned = std::thread::Builder::new()
                .name("gateway-alarms".into())
                .spawn(move || watch_gateway(gateway, devices, stop, tx));
            if spawned.is_err() {
                self.alarms.watched = 0;
            }
        } else {
            for id in devices {
                let (app, stop, tx) = (self.app.clone(), stop.clone(), tx.clone());
                let spawned = std::thread::Builder::new()
                    .name("alarm-watch".into())
                    .spawn(move || watch_device(app, id, stop, tx));
                if spawned.is_err() {
                    self.alarms.watched = self.alarms.watched.saturating_sub(1);
                }
            }
        }
        self.alarms.stop = Some(stop);
        self.alarms.rx = Some(rx);
    }

    /// Reconciles active alarm rows, toasts, down notices, and watcher threads after `reload()`.
    pub fn sync_alarm_watchers(&mut self) {
        let channels = &self.channels;
        let devices = &self.devices;
        let find_names = |cid: &ChannelId| -> Option<(String, String)> {
            let ch = channels.values().flatten().find(|c| &c.id == cid)?;
            let dev = devices
                .iter()
                .find(|d| d.id == ch.device_id)
                .map(|d| d.name.clone())
                .unwrap_or_default();
            Some((ch.name.clone(), dev))
        };
        self.alarms.rows.retain_mut(|r| {
            let Some((cam, dev)) = find_names(&r.channel) else {
                return false;
            };
            r.camera = cam;
            r.device = dev;
            true
        });
        self.alarms.toasts.retain_mut(|(r, _)| {
            let Some((cam, dev)) = find_names(&r.channel) else {
                return false;
            };
            r.camera = cam;
            r.device = dev;
            true
        });
        self.alarms.down.retain_mut(|(id, name, _)| {
            if let Some(d) = devices
                .iter()
                .find(|d| &d.id == id && alarms_supported(d.vendor))
            {
                *name = d.name.clone();
                true
            } else {
                false
            }
        });
        if !self.alarms.on() {
            return;
        }
        let eligible: Vec<DeviceId> = self
            .devices
            .iter()
            .filter(|d| self.alarm_device(d))
            .map(|d| d.id.clone())
            .collect();
        if eligible.is_empty() {
            self.alarms.stop();
        } else if eligible != self.alarms.watched_ids {
            let toasts = std::mem::take(&mut self.alarms.toasts);
            self.alarms.stop();
            self.alarms.toasts = toasts;
            self.start_alarm_watchers(eligible);
        }
    }

    /// Starts or stops watching every Hikvision and Dahua recorder for alarms.
    pub fn toggle_alarms(&mut self, cx: &mut Context<Self>) {
        if self.alarms.on() {
            self.alarms.stop();
            return cx.notify();
        }
        let devices: Vec<DeviceId> = self
            .devices
            .iter()
            .filter(|d| self.alarm_device(d))
            .map(|d| d.id.clone())
            .collect();
        if devices.is_empty() {
            self.set_status("No Hikvision or Dahua device available to watch", true);
            return cx.notify();
        }
        self.start_alarm_watchers(devices);
        cx.notify();
    }

    fn alarm_device(&self, device: &vms_domain::Device) -> bool {
        alarms_supported(device.vendor)
            && (self.app.remote().is_none()
                || self.channels.get(&device.id).is_some_and(|channels| {
                    channels.iter().any(|channel| {
                        self.app
                            .can_on_channel(&channel.id, vms_domain::Action::ViewLive)
                    })
                }))
    }

    /// Takes in what the watching threads reported and retires expired alarm toasts.
    /// Runs from the frame timer.
    pub fn drain_alarms(&mut self, cx: &mut Context<Self>) {
        let now_inst = Instant::now();
        let before = self.alarms.toasts.len();
        self.alarms.toasts.retain(|(_, until)| now_inst < *until);
        let mut changed = self.alarms.toasts.len() != before;
        let msgs: Vec<Msg> = match &self.alarms.rx {
            Some(rx) => rx.try_iter().take(200).collect(),
            None => Vec::new(),
        };
        for msg in msgs {
            changed = true;
            match msg {
                Msg::GatewayAlarm(event) => {
                    let Some(channel) = event.channel_id else {
                        continue;
                    };
                    let Some(kind) = AlarmKind::ALL
                        .into_iter()
                        .find(|kind| kind.label() == event.kind)
                    else {
                        continue;
                    };
                    self.push_alarm(channel, kind, event.received_at, event.notify);
                }
                Msg::Watch(device, AlarmWatch::Connected) => {
                    self.alarms.down.retain(|(id, ..)| *id != device);
                }
                Msg::Watch(_, AlarmWatch::Disconnected) => {}
                Msg::Watch(_, AlarmWatch::Alarm(channel, kind, at, notify)) => {
                    self.push_alarm(channel, kind, at, notify);
                }
                Msg::Down(device, why) => {
                    let name = self
                        .devices
                        .iter()
                        .find(|d| d.id == device)
                        .map(|d| d.name.clone())
                        .unwrap_or_default();
                    self.alarms.down.retain(|(id, ..)| *id != device);
                    self.alarms.down.push((device, name, why));
                }
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn push_alarm(&mut self, channel: ChannelId, kind: AlarmKind, at: DateTime<Utc>, notify: bool) {
        let Some(ch) = self.find_channel(&channel) else {
            return;
        };
        let device = self
            .devices
            .iter()
            .find(|d| d.id == ch.device_id)
            .map(|d| d.name.clone())
            .unwrap_or_default();
        let row = AlarmRow {
            channel,
            camera: ch.name,
            device,
            kind,
            first: at,
            last: at,
            notified: notify,
        };
        if note_alarm(&mut self.alarms.rows, row.clone(), MAX_ALARMS) {
            if self.page != Page::Events {
                self.alarms.unseen += 1;
            }
            push_alarm_toast(
                &mut self.alarms.toasts,
                row,
                Instant::now() + TOAST_TIME,
                MAX_TOASTS,
            );
        }
    }

    fn show_alarm_camera(
        &mut self,
        ch: &Channel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.switch_page(Page::Live, window, cx);
        let find_tile = |root: &Self| {
            root.tiles
                .iter()
                .position(|t| t.channel.as_ref().is_some_and(|(id, _)| *id == ch.id))
        };
        if let Some(index) = find_tile(self) {
            return Some(index);
        }
        if let ActiveView::Group { id, page, .. } = &self.active_view
            && let Some(group) = self.groups.iter().find(|g| &g.id == id)
            && let Some((target_page, _)) = locate_member(&group.members, &ch.id, self.grid)
        {
            if target_page != *page {
                self.set_group_page(target_page, window, cx);
            }
            return find_tile(self);
        }
        if self.active_view != ActiveView::Free {
            self.open_free_view(window, cx);
        }
        if let Some(index) = find_tile(self) {
            return Some(index);
        }
        self.assign_channel(ch, window, cx);
        find_tile(self)
    }

    /// Shows the camera of an alarm in the live view.
    pub(crate) fn view_alarm(
        &mut self,
        channel: &ChannelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.alarms.toasts.retain(|(r, _)| &r.channel != channel);
        let Some(ch) = self.find_channel(channel) else {
            self.set_status("That camera isn't in the list any more", true);
            return cx.notify();
        };
        let previous_page = self.page;
        let previous_view = self.active_view.clone();
        let index = self.show_alarm_camera(&ch, window, cx);
        if self.page != previous_page || self.active_view != previous_view {
            self.tour = None;
        }
        if let Some(index) = index {
            self.select_tile(index, window, cx);
        }
        cx.notify();
    }

    /// Jumps directly into under-wall playback 30 seconds either side of the alarm.
    pub fn play_alarm_pre_roll(
        &mut self,
        row: &AlarmRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.perms.view_recording.contains(&row.channel)
            || !self.can_search_recordings(&row.channel)
        {
            return;
        }
        self.alarms
            .toasts
            .retain(|(r, _)| !(r.channel == row.channel && r.kind == row.kind));
        let Some(ch) = self.find_channel(&row.channel) else {
            self.set_status("That camera isn't in the list any more", true);
            return cx.notify();
        };
        let Some(idx) = self.show_alarm_camera(&ch, window, cx) else {
            return cx.notify();
        };
        let start = row.first - ChronoDuration::seconds(30);
        let end = row.first + ChronoDuration::seconds(30);
        let Ok(range) = TimeRange::new(start, end) else {
            return cx.notify();
        };
        self.open_recordings(idx, window, cx);
        self.rec.clear_results();
        self.rec.channel = Some(ch.id.clone());
        self.rec.range = Some(range);
        self.rec.hidden_kinds.clear();
        self.play(range, window, cx);
        cx.notify();
    }

    fn alarm_time(&self, row: &AlarmRow) -> String {
        row.first
            .with_timezone(&self.site_tz(&row.channel))
            .format("%H:%M:%S")
            .to_string()
    }

    /// Stacked non-blocking alarm toasts (max 3) over the top-right corner of the workspace.
    pub fn render_alarm_toasts(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.alarms.toasts.is_empty() {
            return None;
        }
        Some(
            div()
                .absolute()
                .top(px(56.))
                .right(px(12.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .children(self.alarms.toasts.iter().enumerate().map(|(i, (row, _))| {
                    let row_play = row.clone();
                    let ch_view = row.channel.clone();
                    let ch_dismiss = row.channel.clone();
                    let kind_dismiss = row.kind;
                    div()
                        .id(("alarm-toast", i))
                        .occlude()
                        .w(px(340.))
                        .overflow_hidden()
                        .p(px(12.))
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .bg(rgb(colors().raised))
                        .border_1()
                        .border_color(rgb(colors().danger))
                        .shadow_lg()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    icon(crate::assets::ICON_BELL)
                                        .size(px(15.))
                                        .text_color(rgb(colors().danger)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(one_line(format!(
                                            "{} · {}",
                                            row.kind.label(),
                                            row.camera
                                        ))),
                                )
                                .child(meta(self.alarm_time(row)).flex_none())
                                .child(
                                    icon_button(
                                        ("alarm-dismiss", i),
                                        crate::assets::ICON_X,
                                        "Dismiss alarm",
                                    )
                                    .size(px(22.))
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.alarms.toasts.retain(|(r, _)| {
                                                !(r.channel == ch_dismiss && r.kind == kind_dismiss)
                                            });
                                            cx.notify();
                                        },
                                    )),
                                ),
                        )
                        .when(!row.device.is_empty(), |d| {
                            d.child(hint(row.device.clone()).truncate_at(314.))
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(primary(("alarm-view", i), "View live").h(px(26.)).on_click(
                                    cx.listener(move |this, _, window, cx| {
                                        this.view_alarm(&ch_view, window, cx)
                                    }),
                                ))
                                .when(
                                    self.perms.view_recording.contains(&row.channel)
                                        && self.can_search_recordings(&row.channel),
                                    |d| {
                                        d.child(
                                            icon_label_button(
                                                ("alarm-preroll", i),
                                                crate::assets::ICON_HISTORY,
                                                "Play ±30s",
                                            )
                                            .h(px(26.))
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    this.play_alarm_pre_roll(&row_play, window, cx)
                                                }),
                                            ),
                                        )
                                    },
                                ),
                        )
                })),
        )
    }

    /// The live alarms part of the Events page.
    pub fn render_live_alarms(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.alarms;
        let on = state.on();
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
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
                            .child(heading("Live alarms"))
                            .child(hint(if on {
                                format!(
                                    "Watching {} {}. A new alarm pops up in the corner of this window",
                                    state.watched,
                                    if state.watched == 1 {
                                        "device"
                                    } else {
                                        "devices"
                                    }
                                )
                            } else {
                                "Get told the moment a Hikvision or Dahua device on the local network reports motion or an alarm"
                                    .to_string()
                            })),
                    )
                    .child(
                        if on {
                            button("alarms-toggle", "Stop watching")
                        } else {
                            primary("alarms-toggle", "Watch for alarms")
                        }
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_alarms(cx))),
                    ),
            )
            .children(state.down.iter().map(|(_, name, why)| {
                notice(
                    NoticeKind::Warn,
                    format!("{name} can't be watched right now"),
                    format!("{why}. It is tried again every minute"),
                )
            }))
            .when(on && state.rows.is_empty(), |d| {
                d.child(meta("No alarm since watching started"))
            })
            .when(!state.rows.is_empty(), |d| {
                d.child(div().flex().flex_col().children(
                    state.rows.iter().enumerate().map(|(i, row)| {
                        let channel = row.channel.clone();
                        div()
                            .id(("alarm", i))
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
                                this.view_alarm(&channel, window, cx)
                            }))
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(8.))
                                    .rounded(px(RADIUS_S))
                                    .bg(rgb(colors().danger)),
                            )
                            .child(
                                div()
                                    .w(px(104.))
                                    .flex_none()
                                    .text_size(px(12.))
                                    .text_color(rgb(colors().text_2))
                                    .child(row.kind.label()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .font_family(MONO)
                                    .text_size(px(12.))
                                    .child(self.alarm_time(row)),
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
                            .child(meta("View live").flex_none())
                    }),
                ))
            })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{AlarmRow, note_alarm};
    use chrono::{TimeZone, Utc};
    use std::collections::VecDeque;
    use vms_domain::{AlarmKind, ChannelId};

    fn row(channel: &ChannelId, kind: AlarmKind, second: i64) -> AlarmRow {
        let at = Utc.timestamp_opt(1_800_000_000 + second, 0).unwrap();
        AlarmRow {
            channel: channel.clone(),
            camera: "Gate".into(),
            device: "NVR".into(),
            kind,
            first: at,
            last: at,
            notified: true,
        }
    }

    #[test]
    fn a_lasting_alarm_is_one_row_and_a_later_one_is_new() {
        let (a, b) = (ChannelId::new(), ChannelId::new());
        let mut rows = VecDeque::new();
        assert!(note_alarm(&mut rows, row(&a, AlarmKind::Motion, 0), 10));
        // Repeated every few seconds for two minutes: still the same alarm.
        for s in (5..120).step_by(5) {
            assert!(!note_alarm(&mut rows, row(&a, AlarmKind::Motion, s), 10));
        }
        assert_eq!(rows.len(), 1);
        // Another kind, another camera, and the same after a quiet minute are new.
        assert!(note_alarm(&mut rows, row(&a, AlarmKind::Tamper, 120), 10));
        assert!(note_alarm(&mut rows, row(&b, AlarmKind::Motion, 121), 10));
        assert!(note_alarm(&mut rows, row(&a, AlarmKind::Motion, 200), 10));
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].first, row(&a, AlarmKind::Motion, 200).first);
    }

    #[test]
    fn the_list_keeps_the_newest() {
        let mut rows = VecDeque::new();
        for i in 0..5 {
            let id = ChannelId::new();
            note_alarm(&mut rows, row(&id, AlarmKind::Motion, i), 3);
        }
        assert_eq!(rows.len(), 3);
        assert!(rows[0].first > rows[2].first);
    }

    #[test]
    fn a_muted_group_notifies_on_its_first_allowed_occurrence() {
        let channel = ChannelId::new();
        let mut rows = VecDeque::new();
        let mut muted = row(&channel, AlarmKind::Motion, 0);
        muted.notified = false;
        assert!(!note_alarm(&mut rows, muted, 10));
        assert!(note_alarm(
            &mut rows,
            row(&channel, AlarmKind::Motion, 5),
            10
        ));
        assert!(!note_alarm(
            &mut rows,
            row(&channel, AlarmKind::Motion, 10),
            10
        ));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].first, row(&channel, AlarmKind::Motion, 0).first);
    }

    #[test]
    fn toast_stack_caps_at_three_and_dedups_camera_kind() {
        let mut toasts = VecDeque::new();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(12);
        let c1 = ChannelId::new();
        let c2 = ChannelId::new();
        let c3 = ChannelId::new();
        let c4 = ChannelId::new();
        super::push_alarm_toast(&mut toasts, row(&c1, AlarmKind::Motion, 1), until, 3);
        super::push_alarm_toast(&mut toasts, row(&c2, AlarmKind::Motion, 2), until, 3);
        super::push_alarm_toast(&mut toasts, row(&c1, AlarmKind::Motion, 3), until, 3);
        assert_eq!(toasts.len(), 2);
        assert_eq!(toasts[0].0.channel, c1);
        super::push_alarm_toast(&mut toasts, row(&c3, AlarmKind::AlarmInput, 4), until, 3);
        super::push_alarm_toast(&mut toasts, row(&c4, AlarmKind::Tamper, 5), until, 3);
        assert_eq!(toasts.len(), 3);
        assert_eq!(toasts[0].0.channel, c4);
    }
}
