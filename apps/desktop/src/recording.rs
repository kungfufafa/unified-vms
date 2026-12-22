use chrono::{Datelike, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{
    CapabilityKind, CapabilityStatus, ChannelId, Device, DeviceProblem, RecordingKind,
    RecordingSpan, TimeRange, Vendor, VmsError,
};

use std::path::{Path, PathBuf};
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

/// Playback speeds offered in the panel.
const SPEEDS: [(f64, &str); 4] = [(0.5, "½×"), (1., "1×"), (2., "2×"), (4., "4×")];

/// How long "Step" lets a paused recording run.
const STEP_RUN: std::time::Duration = std::time::Duration::from_millis(250);

/// Pictures shown along the timeline.
const THUMBS: i32 = 8;
/// How long one picture may take to arrive before its place stays empty.
const THUMB_WAIT: std::time::Duration = std::time::Duration::from_secs(9);

enum GrabError {
    Aborted,
    Refused(vms_media::AuthRefusal, u32),
}

/// One frame of `channel`'s recording at `at`: the playback stream is opened there, small,
/// and closed at its first picture. `Ok(None)` when no picture came in time; `Err` when the
/// stream can't be asked for at all (no password, no permission, auth refusal), so the rest isn't tried.
fn grab_frame(
    app: &crate::backend::Backend,
    channel: &ChannelId,
    at: chrono::DateTime<Utc>,
    end: chrono::DateTime<Utc>,
) -> Result<Option<vms_media::Frame>, GrabError> {
    let range = TimeRange::new(at, (at + Duration::seconds(30)).min(end))
        .map_err(|_| GrabError::Aborted)?;
    let stream = app
        .preview_stream(channel, range)
        .map_err(|_| GrabError::Aborted)?;
    let session = vms_media::LiveSession::start(
        stream,
        vms_media::LiveConfig {
            max_width: 320,
            max_height: 180,
            max_fps: Some(5),
            end_on_eos: true,
            connect_timeout: THUMB_WAIT,
            ..Default::default()
        },
    );
    let deadline = std::time::Instant::now() + THUMB_WAIT;
    let frame = loop {
        if let Some(frame) = session.latest_frame() {
            break Some(frame);
        }
        let offline = matches!(session.state(), vms_domain::SessionState::Offline { .. });
        if offline || std::time::Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(60));
    };
    let refusal = session.refusal();
    let wrong_pw = session.stats().wrong_passwords;
    session.stop();
    if let Some(r) = refusal {
        return Err(GrabError::Refused(r, wrong_pw));
    }
    Ok(frame)
}

/// Time labels under the timeline, besides the first.
const TICKS: i32 = 4;

/// Jumps offered while a recording plays, in seconds.
const JUMPS: [(i64, &str, &str); 4] = [
    (-60, "−1m", "Back one minute"),
    (-10, "−10s", "Back ten seconds"),
    (10, "+10s", "Ahead ten seconds"),
    (60, "+1m", "Ahead one minute"),
];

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
pub(crate) fn kind_color(k: RecordingKind) -> u32 {
    match k {
        RecordingKind::Continuous => 0x5b5b62,
        RecordingKind::Motion => colors().accent_ink,
        RecordingKind::Alarm => colors().danger,
        RecordingKind::Event => colors().warn,
        _ => colors().text_2,
    }
}

pub(crate) fn kind_label(k: RecordingKind) -> &'static str {
    match k {
        RecordingKind::Continuous => "Continuous",
        RecordingKind::Event => "Event",
        RecordingKind::Motion => "Motion",
        RecordingKind::Alarm => "Alarm",
        RecordingKind::Manual => "Manual",
        RecordingKind::Other => "Other",
    }
}

/// The whole of `day` in `tz`, up to `now`: midnight to the next midnight, however long the
/// day is where clocks change. `None` for a day that hasn't started.
fn day_range(day: NaiveDate, tz: Tz, now: chrono::DateTime<Utc>) -> Option<TimeRange> {
    let midnight = |d: NaiveDate| {
        tz.from_local_datetime(&d.and_hms_opt(0, 0, 0)?)
            .earliest()
            // Midnight skipped by a clock change: the day starts an hour in.
            .or_else(|| tz.from_local_datetime(&d.and_hms_opt(1, 0, 0)?).earliest())
            .map(|t| t.with_timezone(&Utc))
    };
    let start = midnight(day)?;
    let end = midnight(day.succ_opt()?)?.min(now);
    TimeRange::new(start, end).ok()
}

/// The days of a month laid out in weeks from Monday; `None` pads the first and last week.
fn month_grid(year: i32, month: u32) -> Vec<Option<NaiveDate>> {
    let Some(first) = NaiveDate::from_ymd_opt(year, month, 1) else {
        return Vec::new();
    };
    let mut cells: Vec<Option<NaiveDate>> =
        vec![None; first.weekday().num_days_from_monday() as usize];
    cells.extend(
        first
            .iter_days()
            .take_while(|d| d.month() == month)
            .map(Some),
    );
    while !cells.len().is_multiple_of(7) {
        cells.push(None);
    }
    cells
}

/// The month before (`step` -1) or after (`step` 1) `(year, month)`.
fn step_month((year, month): (i32, u32), step: i32) -> (i32, u32) {
    let index = year * 12 + month as i32 - 1 + step;
    (index.div_euclid(12), index.rem_euclid(12) as u32 + 1)
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Holds the folder the user chose for exported clips and snapshots.
const EXPORT_DIR_FILE: &str = "export-folder";

/// Where the files the user saves go: the folder they chose, or `fallback` in the data
/// folder ("exports" for clips, "snapshots" for pictures).
pub(crate) fn save_dir(data_dir: &Path, fallback: &str) -> PathBuf {
    std::fs::read_to_string(data_dir.join(EXPORT_DIR_FILE))
        .ok()
        .map(|saved| PathBuf::from(saved.trim_end_matches(['\r', '\n'])))
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| data_dir.join(fallback))
}

pub(crate) fn export_dir(data_dir: &Path) -> PathBuf {
    save_dir(data_dir, "exports")
}

fn save_export_dir(file: &Path, dir: &Path) -> std::io::Result<()> {
    use std::io::Write;
    let text = dir
        .to_str()
        .ok_or_else(|| std::io::Error::other("the folder's name isn't valid text"))?;
    let parent = file
        .parent()
        .ok_or_else(|| std::io::Error::other("missing settings folder"))?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(text.as_bytes())?;
    tmp.persist(file).map_err(|e| e.error)?;
    Ok(())
}

/// Status line of a finished export: the file's name and the start of its SHA-256. The
/// folder is shown in the panel, so the full path would only push the name out of view.
fn exported_line(path: &str, sha256: &str) -> String {
    let name = std::path::Path::new(path)
        .file_name()
        .map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned());
    match sha256.get(..16) {
        Some(prefix) => format!("Exported {name} · sha256 {prefix}"),
        None => format!("Exported {name}"),
    }
}

impl Root {
    pub fn site_tz(&self, cid: &ChannelId) -> Tz {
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
    pub(crate) fn can_search_recordings(&self, cid: &ChannelId) -> bool {
        if !self.perms.view_recording.contains(cid) {
            return false;
        }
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
            // A Dahua or Imou device over P2P is asked like one on the local network: a
            // check that couldn't finish leaves "unknown", and a camera without the web API
            // is saved as unsupported.
            CapabilityStatus::Unknown => !matches!(
                dev.vendor,
                Vendor::Ezviz
                    | Vendor::GenericRtsp
                    | Vendor::EzvizCloud
                    | Vendor::HikConnect
                    | Vendor::EzvizAccount
                    | Vendor::HikConnectAccount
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
    pub(crate) fn hold_refused(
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
    pub(crate) fn search(&mut self, cx: &mut Context<Self>) {
        if self.rec.busy {
            // One search per recorder at a time; the newest request runs next.
            self.rec.again = true;
            return cx.notify();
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
            self.rec.again = true;
            self.set_status(
                "Waiting for the search already running on this device",
                false,
            );
            return cx.notify();
        }
        let user = device.as_ref().and_then(|d| self.tile_user(&d.id));
        let now = Utc::now();
        let range = match self.rec.day {
            Some(day) => day_range(day, self.site_tz(&cid), now),
            None => TimeRange::new(now - Duration::hours(self.rec.hours), now).ok(),
        };
        let Some(range) = range else {
            self.rec.note = Some("That day hasn't started yet".to_string());
            return cx.notify();
        };
        let generation = self.next_gen();
        let session = self.session_gen;
        self.rec.drop_thumbs();
        let mut in_flight_devices = std::mem::take(&mut self.rec.in_flight_devices);
        if let Some(ref d) = device {
            in_flight_devices.insert(d.id.clone());
        }
        self.rec = crate::root::RecState {
            hours: self.rec.hours,
            day: self.rec.day,
            month: self.rec.month,
            clip_secs: self.rec.clip_secs,
            position: self.rec.position,
            ticked: self.rec.ticked,
            stale_thumbs: std::mem::take(&mut self.rec.stale_thumbs),
            hidden_kinds: std::mem::take(&mut self.rec.hidden_kinds),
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
                if root.rec.again {
                    root.rec.again = false;
                    if root.rec.search == generation {
                        root.rec.busy = false;
                    }
                    if refused.is_none() && !root.rec.busy {
                        return root.search(cx);
                    }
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
                            .then(|| "No recordings in this range".to_string());
                        root.rec.spans = spans;
                        root.load_thumbs(cx);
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

    /// Fetches the pictures along the timeline for the results just found, one at a time so
    /// the recorder serves one extra stream at most. A new search, another camera or closing
    /// the panel stops it.
    fn load_thumbs(&mut self, cx: &mut Context<Self>) {
        self.rec.drop_thumbs();
        let (Some(channel), Some(range)) = (self.rec.channel.clone(), self.rec.range) else {
            return;
        };
        let slots: Vec<_> = (0..THUMBS)
            .map(|i| range.start + range.duration() * (2 * i + 1) / (2 * THUMBS))
            .collect();
        // Only where there is footage; the other places stay empty.
        let wanted: Vec<_> = slots
            .iter()
            .enumerate()
            .filter_map(|(i, at)| {
                let span = self
                    .rec
                    .spans
                    .iter()
                    .find(|s| s.range.start <= *at && *at < s.range.end)?;
                Some((i, *at, span.range.end))
            })
            .collect();
        if wanted.is_empty() {
            return;
        }
        let generation = self.next_gen();
        let sess_gen = self.session_gen;
        self.rec.thumbs_gen = generation;
        self.rec.thumbs = slots.into_iter().map(|at| (at, None)).collect();
        let app = self.app.clone();
        cx.spawn(async move |this, cx| {
            for (i, at, end) in wanted {
                let allowed = this
                    .read_with(cx, |root, _| {
                        root.session_gen == sess_gen
                            && root.rec.thumbs_gen == generation
                            && root.show_recordings
                            && root.held_back(&channel).is_none()
                    })
                    .unwrap_or(false);
                if !allowed {
                    return;
                }
                let (app, channel_id) = (app.clone(), channel.clone());
                let frame = cx
                    .background_executor()
                    .spawn(async move { grab_frame(&app, &channel_id, at, end) })
                    .await;
                let frame = match frame {
                    Ok(frame) => frame,
                    Err(GrabError::Refused(refusal, wrong_pw)) => {
                        let _ = this.update(cx, |root, cx| {
                            if let Some(dev) = root.device_of(&channel).cloned() {
                                let user = root.tile_user(&dev.id);
                                let problem = refusal.problem();
                                let detail = refusal.detail();
                                root.hold_refused(
                                    (&dev, user),
                                    &problem,
                                    detail,
                                    true,
                                    wrong_pw,
                                    cx,
                                );
                                if root.session_gen == sess_gen {
                                    root.mark_refused(&dev, &problem, detail);
                                    root.rec.note = Some(root.held_back_text(&dev, &problem));
                                }
                                cx.notify();
                            }
                        });
                        return;
                    }
                    Err(GrabError::Aborted) => return,
                };
                let wanted = this.update(cx, |root, cx| {
                    if root.session_gen != sess_gen
                        || root.rec.thumbs_gen != generation
                        || !root.show_recordings
                    {
                        return false;
                    }
                    if let Some(slot) = root.rec.thumbs.get_mut(i) {
                        slot.1 = frame.as_ref().and_then(crate::tile::to_render_image);
                        cx.notify();
                    }
                    true
                });
                if !wanted.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Plays from `secs` after (or before) where the recording is now. Before the first
    /// recording it starts there; in a gap it goes on with the next one.
    fn jump(&mut self, secs: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.rec.position.or(self.rec.mark) else {
            return;
        };
        let first = self.rec.spans.iter().map(|s| s.range.start).min();
        let at = (at + Duration::seconds(secs)).max(first.unwrap_or(at));
        self.seek(vms_domain::seek_range(&self.rec.spans, at), window, cx);
    }

    /// Moves the playback position on with the clock, from the frame timer. Devices don't
    /// report where a recording is, so it is counted from where playback was asked to start:
    /// while frames arrive, at the speed asked for. It can drift by what the stream buffers.
    pub(crate) fn tick_playback(&mut self, cx: &mut Context<Self>) {
        let now = std::time::Instant::now();
        let last = self.rec.ticked.replace(now);
        let Some(tile) = self.tiles.get(self.selected) else {
            return;
        };
        let (Some(range), Some(at), Some(last)) = (tile.playback, self.rec.position, last) else {
            return;
        };
        if tile.paused() || tile.state() != vms_domain::SessionState::Playing {
            return;
        }
        let run = now.duration_since(last).as_millis() as f64 * tile.rate();
        let next = (at + Duration::milliseconds(run as i64)).min(range.end);
        if next.timestamp() != at.timestamp() {
            cx.notify();
        }
        self.rec.position = Some(next);
    }

    /// Plays `range` on the selected tile. The stream is looked up off the UI thread; what
    /// the tile shows keeps playing until it is found.
    pub(crate) fn play(&mut self, range: TimeRange, window: &mut Window, cx: &mut Context<Self>) {
        let idx = self.selected;
        let Some((cid, _)) = self.tiles[idx].channel.clone() else {
            return;
        };
        if !self.results_match(&cid) {
            return;
        }
        if self.talk.as_ref().is_some_and(|(tc, _)| *tc == cid) {
            self.stop_talk();
        }
        self.sync_playback = false;
        let open = self.wait_for_playback(idx, cid, Want::Play(range));
        self.run_lookups(vec![open], window, cx);
    }

    /// Lets the paused recording on the selected tile run for a moment and pauses it again.
    /// Devices pause and resume a stream, not single frames, so a step is a few frames long.
    fn step_playback(&mut self, cx: &mut Context<Self>) {
        let idx = self.selected;
        let Some(range) = self.tiles[idx].playback else {
            return;
        };
        self.tiles[idx].set_paused(false);
        let session = self.session_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(STEP_RUN).await;
            let _ = this.update(cx, |root, cx| {
                if root.session_gen == session
                    && let Some(tile) = root.tiles.get_mut(idx)
                    && tile.playback == Some(range)
                {
                    tile.set_paused(true);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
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
            self.rec.picking = false;
            self.rec.drop_thumbs();
            self.back_to_live(window, cx);
            cx.notify();
        }
    }

    fn results_match(&mut self, cid: &vms_domain::ChannelId) -> bool {
        let ok = self.rec.channel.as_ref() == Some(cid);
        if !ok {
            self.set_status("These results belong to another camera; search again", true);
        }
        ok
    }

    /// Asks for the folder exported clips go to and remembers it.
    fn choose_export_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker_open {
            return;
        }
        self.picker_open = true;
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Save clips and snapshots here".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = picker.await;
            let _ = this.update(cx, |root, cx| {
                root.picker_open = false;
                if let Ok(Ok(Some(paths))) = answer
                    && let Some(dir) = paths.into_iter().next()
                {
                    match save_export_dir(&crate::data_dir().join(EXPORT_DIR_FILE), &dir) {
                        Ok(()) => root.set_status(
                            format!("Clips and snapshots are saved to {}", dir.display()),
                            false,
                        ),
                        Err(e) => root.set_status(format!("Couldn't keep that folder: {e}"), true),
                    }
                }
                cx.notify();
            });
        })
        .detach();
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
        let origin = self.rec.position.or(self.rec.mark);
        let Some(range) = clip_range(span.range, origin, self.rec.clip_secs) else {
            return;
        };
        let dir = export_dir(&crate::data_dir());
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
                        exported_line(
                            &j.output_path.unwrap_or_default(),
                            &j.sha256.unwrap_or_default(),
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
        if index >= self.tiles.len() {
            return;
        }
        let channel = self.tiles[index].channel.as_ref().map(|(id, _)| id.clone());
        if self.show_recordings {
            if index != self.selected {
                if !self.sync_playback {
                    self.back_to_live(window, cx);
                }
                let searchable = channel
                    .as_ref()
                    .is_some_and(|id| self.can_search_recordings(id));
                if searchable {
                    self.selected = index;
                    self.rec.clear_results();
                    self.search(cx);
                    cx.notify();
                    return;
                }
                self.close_recordings(window, cx);
            }
            self.selected = index;
            cx.notify();
        } else {
            if self.rec.channel.as_ref() != channel.as_ref() {
                self.rec.clear_results();
            }
            self.selected = index;
            cx.notify();
        }
    }

    pub fn open_recordings(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tiles.len() {
            return;
        }
        if index != self.selected && !self.sync_playback {
            self.back_to_live(window, cx);
        }
        let channel = self.tiles[index].channel.as_ref().map(|(id, _)| id.clone());
        if self.rec.channel.as_ref() != channel.as_ref() {
            self.rec.clear_results();
        }
        self.selected = index;
        if self.maximized_tile.is_some() && self.tiles[index].channel.is_some() {
            self.maximized_tile = Some(index);
        }
        self.show_recordings = channel
            .as_ref()
            .is_some_and(|id| self.can_search_recordings(id));
        // The panel opens on what the camera recorded, without a press on Search. Results
        // already shown for this camera stay.
        if self.show_recordings
            && (self.rec.channel != channel
                || (self.rec.spans.is_empty() && self.rec.note.is_none()))
        {
            self.search(cx);
        }
        cx.notify();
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

    /// Month calendar of the day picker. Picking a day searches it right away; days that
    /// haven't come yet can't be picked.
    fn render_day_picker(&self, day: NaiveDate, tz: Tz, cx: &mut Context<Self>) -> Div {
        let today = Utc::now().with_timezone(&tz).date_naive();
        let shown = self.rec.month.unwrap_or((day.year(), day.month()));
        let this_month = (today.year(), today.month());
        let month_step = |id, path, tip, step: i32, enabled: bool| {
            icon_button(id, path, tip)
                .when(!enabled, |d| d.opacity(0.4).cursor_default())
                .when(enabled, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        this.rec.month = Some(step_month(shown, step));
                        cx.notify();
                    }))
                })
        };
        let cell = || {
            div()
                .flex_1()
                .h(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.))
        };
        let weeks = month_grid(shown.0, shown.1);
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(4.))
            .p(px(8.))
            .max_w(px(300.))
            .rounded(px(RADIUS_L))
            .border_1()
            .border_color(hairline())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(month_step(
                        "day-prev-month",
                        crate::assets::ICON_CHEVRON_LEFT,
                        "Previous month",
                        -1,
                        true,
                    ))
                    .child(heading(format!(
                        "{} {}",
                        MONTHS[shown.1 as usize - 1],
                        shown.0
                    )))
                    .child(month_step(
                        "day-next-month",
                        crate::assets::ICON_CHEVRON_RIGHT,
                        "Next month",
                        1,
                        shown < this_month,
                    )),
            )
            .child(
                div().flex().children(
                    ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
                        .map(|d| cell().text_color(rgb(colors().muted)).child(d)),
                ),
            )
            .children(weeks.chunks(7).enumerate().map(|(w, week)| {
                div()
                    .flex()
                    .children(week.iter().enumerate().map(|(i, date)| {
                        let Some(date) = *date else {
                            return cell().into_any_element();
                        };
                        let picked = date == day;
                        let future = date > today;
                        cell()
                            .id(("day", w * 7 + i))
                            .rounded(px(RADIUS))
                            .font_family(MONO)
                            .text_color(rgb(if picked {
                                colors().accent_ink
                            } else if date == today {
                                colors().text
                            } else {
                                colors().text_2
                            }))
                            .when(date == today, |d| d.font_weight(FontWeight::MEDIUM))
                            .when(picked, |d| d.bg(rgb(colors().selected)))
                            .when(future, |d| d.opacity(0.4))
                            .when(!future, |d| {
                                d.cursor_pointer()
                                    .when(!picked, |d| d.hover(|s| s.bg(rgb(colors().hover))))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.rec.day = Some(date);
                                        this.rec.month = None;
                                        this.search(cx);
                                        this.rec.picking = false;
                                        cx.notify();
                                    }))
                            })
                            .child(date.day().to_string())
                            .into_any_element()
                    }))
            }))
    }

    pub fn render_recordings(&self, compact: bool, cx: &mut Context<Self>) -> Option<Div> {
        if !self.show_recordings {
            return None;
        }
        let tile = &self.tiles[self.selected];
        let (cid, name) = tile.channel.clone()?;
        let content = div()
            .id("recordings-content")
            .debug_selector(|| "recordings-content".into())
            .flex_1()
            .min_h_0()
            .flex()
            .gap(px(16.))
            .p(px(16.))
            .when(!compact, |d| d.flex_row().overflow_hidden())
            .when(compact, |d| d.flex_col().overflow_y_scroll());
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
        // Kinds switched off in the legend leave the timeline and the list.
        let shown: Vec<RecordingSpan> = self
            .rec
            .spans
            .iter()
            .filter(|s| !self.rec.hidden_kinds.contains(&s.kind))
            .copied()
            .collect();
        let playing = tile.playback.is_some();
        let paused = tile.paused();
        // Where the recording is now, as far as the app can tell (see `tick_playback`).
        let position = self.rec.position.filter(|_| playing);
        let timeline = self
            .rec
            .range
            .filter(|_| !self.rec.spans.is_empty())
            .map(|r| {
                let total = r.duration().num_milliseconds().max(1) as f32;
                let min_len = Duration::milliseconds((total * MIN_MARKER) as i64);
                let painted: Vec<RecordingSpan> = shown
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
                let mark = position
                    .or(self.rec.mark)
                    .filter(|m| r.start <= *m && *m < r.end)
                    .map(|m| (m - r.start).num_milliseconds() as f32 / total);
                let mut kinds: Vec<RecordingKind> = Vec::new();
                for s in &self.rec.spans {
                    if !kinds.contains(&s.kind) {
                        kinds.push(s.kind);
                    }
                }
                let bar = div()
                    .flex_none()
                    .h(px(44.))
                    .w_full()
                    .relative()
                    .overflow_hidden()
                    .rounded(px(RADIUS))
                    .bg(rgb(colors().bg))
                    .border_1()
                    .border_color(hairline())
                    .children(shown.iter().enumerate().map(|(i, s)| {
                        let left = (s.range.start - r.start).num_milliseconds() as f32 / total;
                        let width =
                            (s.range.duration().num_milliseconds() as f32 / total).max(MIN_MARKER);
                        div()
                            .id(("span", i))
                            .absolute()
                            .top(px(6.))
                            .bottom(px(6.))
                            .left(relative(left))
                            .w(relative(width))
                            .rounded(px(RADIUS_S))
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
                                let at = seek_target(&shown, &painted, seg.start);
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
                                        // Adjacent slices share an edge; only one may act.
                                        cx.stop_propagation();
                                        this.seek(at, window, cx)
                                    }))
                            }),
                    );
                // A picture of the recording at each place, to find a moment by eye. Clicking
                // one plays from there.
                let strip = (!self.rec.thumbs.is_empty()).then(|| {
                    div()
                        .flex_none()
                        .h(px(64.))
                        .w_full()
                        .flex()
                        .gap(px(2.))
                        .children(self.rec.thumbs.iter().enumerate().map(|(i, (at, image))| {
                            let target = seek_target(&shown, &painted, *at);
                            div()
                                .id(("thumb", i))
                                .flex_1()
                                .h_full()
                                .overflow_hidden()
                                .rounded(px(RADIUS_S))
                                .bg(rgb(colors().bg))
                                .cursor_pointer()
                                .tooltip(tooltip(format!("Play from {}", hm(*at))))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.seek(target, window, cx)
                                }))
                                .when_some(image.clone(), |d, image| {
                                    d.child(
                                        img(ImageSource::Render(image))
                                            .size_full()
                                            .object_fit(ObjectFit::Cover),
                                    )
                                })
                        }))
                });
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .children(strip)
                    .child(bar)
                    .child(div().flex().justify_between().children(
                        (0..=TICKS).map(|i| meta(hm(r.start + r.duration() * i / TICKS))),
                    ))
                    .when(!playing, |d| {
                        d.child(hint("Click the bar to play from that time"))
                    })
                    .child(div().flex().flex_wrap().gap(px(4.)).children(
                        kinds.into_iter().enumerate().map(|(i, k)| {
                            let hidden = self.rec.hidden_kinds.contains(&k);
                            div()
                                .id(("kind", i))
                                .h(px(24.))
                                .px(px(6.))
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .rounded(px(RADIUS))
                                .text_size(px(12.))
                                .text_color(rgb(colors().text_2))
                                .cursor_pointer()
                                .when(hidden, |d| d.opacity(0.4))
                                .hover(|s| s.bg(rgb(colors().hover)))
                                .tooltip(tooltip(if hidden {
                                    "Show these recordings"
                                } else {
                                    "Hide these recordings"
                                }))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let hidden = &mut this.rec.hidden_kinds;
                                    match hidden.iter().position(|h| *h == k) {
                                        Some(at) => {
                                            hidden.remove(at);
                                        }
                                        None => hidden.push(k),
                                    }
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex_none()
                                        .size(px(8.))
                                        .rounded(px(RADIUS_S))
                                        .bg(rgb(kind_color(k))),
                                )
                                .child(kind_label(k))
                        }),
                    ))
            });
        // The dock under the video: what plays and when on the left, the list on the right.
        let left = div()
            .id("rec-left")
            .when(!compact, |d| {
                d.flex_1().min_w_0().min_h_0().h_full().overflow_y_scroll()
            })
            .when(compact, |d| d.w_full().flex_none())
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .clip_line()
                            .text_color(rgb(colors().text_2))
                            .child(name),
                    )
                    .when(searchable, |d| d.child(hint(format!("Times in {tz}")))),
            )
            .when(!searchable, |d| {
                d.child(
                    hint("Live view only. Recordings on this camera can't be played here")
                        .flex_none(),
                )
            })
            .when(searchable, |d| {
                d.child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            segmented()
                                .children([1i64, 6, 24].map(|h| {
                                    toggle(
                                        ("hours", h as usize),
                                        format!("Last {h}h"),
                                        self.rec.day.is_none() && self.rec.hours == h,
                                    )
                                    .h(px(26.))
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.rec.hours = h;
                                            this.rec.day = None;
                                            this.rec.month = None;
                                            // Picking a range searches it, like picking a day.
                                            this.search(cx);
                                            cx.notify();
                                        },
                                    ))
                                }))
                                .child(
                                    icon_toggle(
                                        "by-day",
                                        crate::assets::ICON_CALENDAR,
                                        match self.rec.day {
                                            Some(day) => day.format("%-d %b").to_string(),
                                            None => "Date".to_string(),
                                        },
                                        self.rec.day.is_some(),
                                    )
                                    .h(px(26.))
                                    .tooltip(tooltip("Pick a day"))
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            // The first press shows today right away; every
                                            // press opens or closes the calendar.
                                            let open = !this.rec.picking;
                                            if this.rec.day.is_none() {
                                                this.rec.day = Some(
                                                    Utc::now().with_timezone(&tz).date_naive(),
                                                );
                                                this.rec.month = None;
                                                this.search(cx);
                                            }
                                            this.rec.picking = open;
                                            cx.notify();
                                        },
                                    )),
                                ),
                        )
                        .child(if self.rec.busy || search_held {
                            primary_disabled("search", "Refresh")
                        } else {
                            primary("search", "Refresh")
                                .on_click(cx.listener(|this, _, _, cx| this.search(cx)))
                        }),
                )
            })
            .when_some(
                self.rec.day.filter(|_| searchable && self.rec.picking),
                |d, day| {
                d.child(self.render_day_picker(day, tz, cx))
            })
            .when(self.rec.busy, |d| d.child(hint("Searching…").flex_none()))
            .when_some(held_line.filter(|_| searchable), |d, line| {
                d.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_start()
                        .gap(px(8.))
                        .text_size(px(12.))
                        .text_color(rgb(colors().warn))
                        .child(dot(colors().warn).mt(px(4.)))
                        .child(div().flex_1().min_w_0().child(line)),
                )
            })
            .when_some(self.rec.note.clone(), |d, n| {
                d.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_start()
                        .gap(px(8.))
                        .text_size(px(12.))
                        .text_color(rgb(colors().warn))
                        .child(dot(colors().warn).mt(px(4.)))
                        .child(div().flex_1().min_w_0().child(n)),
                )
            })
            .when(playing, |d| {
                let rate = tile.rate();
                let range = tile.playback;
                let standalone = self.app.remote().is_none();
                d.child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.))
                                .when(standalone, |d| d.child(
                                    icon_label_button(
                                        "playback-pause",
                                        if paused {
                                            crate::assets::ICON_PLAY
                                        } else {
                                            crate::assets::ICON_PAUSE
                                        },
                                        if paused { "Resume" } else { "Pause" },
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            let idx = this.selected;
                                            this.tiles[idx].set_paused(!paused);
                                            cx.notify();
                                        },
                                    )),
                                ))
                                .child(segmented().children(JUMPS.map(|(secs, text, tip)| {
                                    toggle(("jump", (secs + 60) as usize), text, false)
                                        .h(px(26.))
                                        .tooltip(tooltip(tip))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.jump(secs, window, cx)
                                        }))
                                })))
                                .when_some(position, |d, at| {
                                    d.child(
                                        div()
                                            .font_family(MONO)
                                            .text_size(px(14.))
                                            .child(hms(at)),
                                    )
                                })
                                .when(paused, |d| {
                                    d.child(
                                        button("playback-step", "Step")
                                            .tooltip(tooltip("Play on for a moment, then pause again"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.step_playback(cx)
                                            })),
                                    )
                                })
                                .when(standalone, |d| d.child(segmented().children(SPEEDS.map(|(speed, text)| {
                                    toggle(
                                        ("speed", (speed * 100.) as usize),
                                        text,
                                        (rate - speed).abs() < 0.01,
                                    )
                                    .h(px(26.))
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            let idx = this.selected;
                                            this.tiles[idx].set_rate(speed);
                                            cx.notify();
                                        },
                                    ))
                                })))),
                        )
                        .when(tile.rate_refused(), |d| {
                            d.child(field_warning(
                                "This recorder didn't take that speed, so playback stays at normal speed",
                            ))
                        })
                        .when_some(range, |d, range| {
                            d.child(
                                text_button("play-on-all", "Play this time on all cameras").on_click(
                                    cx.listener(move |this, _, window, cx| {
                                        let start = this.rec.position.or(this.rec.mark).unwrap_or(range.start);
                                        if let Ok(range) = TimeRange::new(start, range.end) {
                                            this.play_on_all(range, window, cx);
                                        }
                                    }),
                                ),
                            )
                        }),
                )
            })
            .when_some(timeline, |d, t| d.child(t));
        let right = div()
            .id("rec-right")
            .when(!compact, |d| {
                d.w(px(320.))
                    .flex_none()
                    .min_h_0()
                    .h_full()
                    .overflow_y_scroll()
            })
            .when(compact, |d| d.w_full().flex_none())
            .flex()
            .flex_col()
            .gap(px(12.))
            .when(!self.rec.spans.is_empty() && can_export, |d| {
                d.child(
                    div()
                        .flex_none()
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
                                .child(meta(match self.rec.position.or(self.rec.mark) {
                                    Some(m) => format!("from {}", hms(m)),
                                    None => "from start".to_string(),
                                })),
                        )
                        .child({
                            let dir = export_dir(&crate::data_dir());
                            let shown = dir.clone();
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    meta(format!("Saved to {}", dir.display()))
                                        .flex_1()
                                        .clip_line(),
                                )
                                .child(
                                    button("export-dir-show", "Open")
                                        .h(px(26.))
                                        .tooltip(tooltip("Show the folder"))
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            let _ = std::fs::create_dir_all(&shown);
                                            cx.open_with_system(&shown);
                                        })),
                                )
                                .child(button("export-dir", "Change…").h(px(26.)).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.choose_export_dir(window, cx)
                                    }),
                                ))
                        }),
                )
            })
            .when(!self.rec.spans.is_empty(), |d| {
                d.child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .pb(px(4.))
                                .child(label("Recordings found"))
                                .child(meta(if shown.len() == self.rec.spans.len() {
                                    shown.len().to_string()
                                } else {
                                    format!("{} of {}", shown.len(), self.rec.spans.len())
                                })),
                        )
                        .children(shown.iter().enumerate().map(|(i, s)| {
                            let span = *s;
                            div()
                                .flex_none()
                                .h(px(40.))
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .border_t_1()
                                .border_color(hairline())
                                .child(
                                    div()
                                        .flex_none()
                                        .size(px(8.))
                                        .rounded(px(RADIUS_S))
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
                                                .clip_line()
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
        let content = content.child(left).child(right);
        Some(
            div()
                .w_full()
                .h(relative(if compact { 0.5 } else { 0.42 }))
                .border_t_1()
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
    use super::{clip_range, day_range, month_grid, step_month};
    use chrono::{NaiveDate, TimeZone, Utc};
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

    #[test]
    fn a_day_runs_midnight_to_midnight_in_the_camera_zone_and_stops_at_now() {
        let tz: chrono_tz::Tz = "Asia/Jakarta".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        let utc = |d: u32, h: u32| Utc.with_ymd_and_hms(2026, 12, d, h, 0, 0).unwrap();
        // Jakarta is UTC+7: the day starts at 17:00 UTC the day before.
        let full = day_range(day, tz, utc(9, 0)).unwrap();
        assert_eq!((full.start, full.end), (utc(6, 17), utc(7, 17)));
        let running = day_range(day, tz, utc(7, 3)).unwrap();
        assert_eq!((running.start, running.end), (utc(6, 17), utc(7, 3)));
        assert!(day_range(day, tz, utc(6, 10)).is_none());
    }

    #[test]
    fn month_grid_starts_weeks_on_monday_and_steps_across_years() {
        // December 2026 starts on a Tuesday and has 31 days.
        let grid = month_grid(2026, 12);
        assert_eq!(grid.len(), 35);
        assert_eq!(grid[0], None);
        assert_eq!(grid[1], NaiveDate::from_ymd_opt(2026, 12, 1));
        assert_eq!(grid[31], NaiveDate::from_ymd_opt(2026, 12, 31));
        assert_eq!(step_month((2026, 12), 1), (2027, 1));
        assert_eq!(step_month((2026, 1), -1), (2025, 12));
    }

    #[test]
    fn export_status_names_the_file_not_its_folder() {
        let sha = "294aece0af394ea60a923b12a517d0bf759cff375cef0cd318e19c6d208ca656";
        assert_eq!(
            super::exported_line("/Users/a/exports/Channel_1.mp4", sha),
            "Exported Channel_1.mp4 · sha256 294aece0af394ea6"
        );
        assert_eq!(super::exported_line("clip.mp4", ""), "Exported clip.mp4");
    }

    #[test]
    fn clips_go_to_the_chosen_folder_and_to_exports_without_one() {
        let data = tempfile::tempdir().unwrap();
        assert_eq!(super::export_dir(data.path()), data.path().join("exports"));
        assert_eq!(
            super::save_dir(data.path(), "snapshots"),
            data.path().join("snapshots")
        );
        let chosen = data.path().join("My clips");
        super::save_export_dir(&data.path().join(super::EXPORT_DIR_FILE), &chosen).unwrap();
        assert_eq!(super::export_dir(data.path()), chosen);
        assert_eq!(super::save_dir(data.path(), "snapshots"), chosen);
        std::fs::write(data.path().join(super::EXPORT_DIR_FILE), "not/absolute").unwrap();
        assert_eq!(super::export_dir(data.path()), data.path().join("exports"));
    }
}
