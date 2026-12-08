//! Alarms as they happen: one thread per recorder keeps its alarm stream open, and a new
//! alarm shows as a banner over the window and in the list on the Events page.
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_application::{AlarmWatch, alarms_supported};
use vms_domain::{AlarmKind, ChannelId, DeviceId};

use crate::root::{Page, Root};
use crate::theme::*;

/// Alarms kept in the list.
const MAX_ALARMS: usize = 100;
/// How long the banner of a new alarm stays.
const BANNER_TIME: Duration = Duration::from_secs(12);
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
}

enum Msg {
    Watch(DeviceId, AlarmWatch),
    Down(DeviceId, String),
}

/// The alarm watch of the signed-in user. Dropping it stops its threads.
pub struct LiveAlarms {
    stop: Option<Arc<AtomicBool>>,
    rx: Option<Receiver<Msg>>,
    /// Newest first.
    pub rows: VecDeque<AlarmRow>,
    /// Alarms that came in while the Events page wasn't open.
    pub unseen: usize,
    banner: Option<(AlarmRow, Instant)>,
    /// Recorders that can't be watched right now, by name, and why.
    pub down: Vec<(DeviceId, String, String)>,
    /// Recorders being watched.
    pub watched: usize,
}

impl LiveAlarms {
    pub fn new() -> Self {
        Self {
            stop: None,
            rx: None,
            rows: VecDeque::new(),
            unseen: 0,
            banner: None,
            down: Vec::new(),
            watched: 0,
        }
    }

    pub fn on(&self) -> bool {
        self.stop.is_some()
    }

    fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
        self.rx = None;
        self.down.clear();
        self.watched = 0;
        self.banner = None;
    }
}

impl Drop for LiveAlarms {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Puts `new` into `rows`, newest first and at most `max`. An alarm of the same kind on
/// the same camera that was last seen less than a minute before is the same alarm going
/// on: its row is kept and `false` returned.
pub fn note_alarm(rows: &mut VecDeque<AlarmRow>, new: AlarmRow, max: usize) -> bool {
    if let Some(same) = rows.iter_mut().find(|r| {
        r.channel == new.channel
            && r.kind == new.kind
            && (new.first - r.last).num_seconds() < SAME_ALARM_S
    }) {
        same.last = same.last.max(new.first);
        return false;
    }
    rows.push_front(new);
    rows.truncate(max);
    true
}

/// Watches one recorder until `stop`: a watch that fails is tried again after [`RETRY`].
/// A password the recorder refused isn't sent again by those tries.
fn watch_device(
    app: Arc<vms_application::AppService>,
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

impl Root {
    /// Starts or stops watching every Hikvision and Dahua recorder for alarms.
    pub fn toggle_alarms(&mut self, cx: &mut Context<Self>) {
        if self.alarms.on() {
            self.alarms.stop();
            return cx.notify();
        }
        let devices: Vec<DeviceId> = self
            .devices
            .iter()
            .filter(|d| alarms_supported(d.vendor))
            .map(|d| d.id.clone())
            .collect();
        if devices.is_empty() {
            self.set_status(
                "No Hikvision or Dahua device on the local network to watch",
                true,
            );
            return cx.notify();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        self.alarms.watched = devices.len();
        for id in devices {
            let (app, stop, tx) = (self.app.clone(), stop.clone(), tx.clone());
            let spawned = std::thread::Builder::new()
                .name("alarm-watch".into())
                .spawn(move || watch_device(app, id, stop, tx));
            if spawned.is_err() {
                self.alarms.watched -= 1;
            }
        }
        self.alarms.stop = Some(stop);
        self.alarms.rx = Some(rx);
        cx.notify();
    }

    /// Takes in what the watching threads reported and ends a banner whose time is up.
    /// Runs from the frame timer.
    pub fn drain_alarms(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        if self
            .alarms
            .banner
            .as_ref()
            .is_some_and(|(_, until)| Instant::now() >= *until)
        {
            self.alarms.banner = None;
            changed = true;
        }
        let msgs: Vec<Msg> = match &self.alarms.rx {
            Some(rx) => rx.try_iter().take(200).collect(),
            None => Vec::new(),
        };
        for msg in msgs {
            changed = true;
            match msg {
                Msg::Watch(device, AlarmWatch::Connected) => {
                    self.alarms.down.retain(|(id, ..)| *id != device);
                }
                Msg::Watch(_, AlarmWatch::Alarm(channel, kind)) => {
                    let Some(ch) = self.find_channel(&channel) else {
                        continue;
                    };
                    let device = self
                        .devices
                        .iter()
                        .find(|d| d.id == ch.device_id)
                        .map(|d| d.name.clone())
                        .unwrap_or_default();
                    let now = Utc::now();
                    let row = AlarmRow {
                        channel,
                        camera: ch.name.clone(),
                        device,
                        kind,
                        first: now,
                        last: now,
                    };
                    if note_alarm(&mut self.alarms.rows, row.clone(), MAX_ALARMS) {
                        if self.page != Page::Events {
                            self.alarms.unseen += 1;
                        }
                        self.alarms.banner = Some((row, Instant::now() + BANNER_TIME));
                    }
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

    /// Shows the camera of an alarm in the live view.
    fn view_alarm(&mut self, channel: &ChannelId, window: &mut Window, cx: &mut Context<Self>) {
        self.alarms.banner = None;
        let Some(ch) = self.find_channel(channel) else {
            self.set_status("That camera isn't in the list any more", true);
            return cx.notify();
        };
        self.close_recordings(window, cx);
        self.page = Page::Live;
        let shown = self
            .tiles
            .iter()
            .any(|t| t.channel.as_ref().is_some_and(|(id, _)| *id == ch.id));
        if !shown {
            self.assign_channel(&ch, window, cx);
        }
        cx.notify();
    }

    fn alarm_time(&self, row: &AlarmRow) -> String {
        row.first
            .with_timezone(&self.site_tz(&row.channel))
            .format("%H:%M:%S")
            .to_string()
    }

    /// The banner of the newest alarm, over the top right corner of the window.
    pub fn render_alarm_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (row, _) = self.alarms.banner.as_ref()?;
        let channel = row.channel.clone();
        Some(
            div().absolute().top(px(52.)).right(px(12.)).child(
                div()
                    .id("alarm-banner")
                    .occlude()
                    .w(px(320.))
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .bg(rgb(colors().raised))
                    .border_1()
                    .border_color(rgb(colors().danger))
                    .rounded(px(RADIUS))
                    .shadow_md()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(icon(crate::assets::ICON_BELL).text_color(rgb(colors().danger)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(one_line(format!(
                                        "{} · {}",
                                        row.kind.label(),
                                        row.camera
                                    ))),
                            )
                            .child(meta(self.alarm_time(row))),
                    )
                    .when(!row.device.is_empty(), |d| {
                        d.child(hint(row.device.clone()).truncate())
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(primary("alarm-view", "View camera").on_click(cx.listener(
                                move |this, _, window, cx| this.view_alarm(&channel, window, cx),
                            )))
                            .child(button("alarm-dismiss", "Dismiss").on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.alarms.banner = None;
                                    cx.notify();
                                },
                            ))),
                    ),
            ),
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
                                    .flex()
                                    .flex_col()
                                    .child(one_line(row.camera.clone()))
                                    .child(hint(row.device.clone()).truncate()),
                            )
                            .child(meta("View live"))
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
}
