//! Live view tools: snapshots of what a tile shows and the tour through a location's pages.
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use gpui::{Context, Window};
use vms_domain::{Action, CapabilityKind, CapabilityStatus, ChannelId, PtzMove};
use vms_media::Frame;

use crate::location_rules::{ActiveView, page_count};
use crate::root::Root;

/// How long one press on the PTZ pad moves the camera.
pub const PTZ_NUDGE: Duration = Duration::from_millis(500);

/// How long a tour stays on each page of a location.
pub const TOUR_STEP: Duration = Duration::from_secs(10);

/// File name of a snapshot: the camera's name without characters a file name can't hold,
/// then the time in the camera's zone.
fn snapshot_name(camera: &str, at: DateTime<Utc>, tz: Tz) -> String {
    let mut name: String = camera
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    while name.contains("__") {
        name = name.replace("__", "_");
    }
    let name = name.trim_matches('_');
    let name = if name.is_empty() { "camera" } else { name };
    format!(
        "{name}_{}.jpg",
        at.with_timezone(&tz).format("%Y%m%d_%H%M%S_%3f")
    )
}

/// The frame as a JPEG. Frames arrive as BGRA.
fn encode_jpeg(frame: &Frame) -> Option<Vec<u8>> {
    let rgb: Vec<u8> = frame
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[2], p[1], p[0]])
        .collect();
    let image = image::RgbImage::from_raw(frame.width, frame.height, rgb)?;
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90)
        .encode_image(&image)
        .ok()?;
    Some(out)
}

/// Where the magnified picture sits in its tile, as fractions of the tile: its left and
/// top edge. The center `pan` is kept far enough from the edges that the tile stays full.
pub fn zoom_origin(zoom: u8, pan: (f32, f32)) -> (f32, f32) {
    let z = f32::from(zoom.max(1));
    let edge = 0.5 / z;
    let axis = |c: f32| -(c.clamp(edge, 1. - edge) * z - 0.5);
    (axis(pan.0), axis(pan.1))
}

/// The page a tour shows after `page` of `pages`: the next one, then the first again.
fn next_tour_page(page: usize, pages: usize) -> usize {
    if pages == 0 { 0 } else { (page + 1) % pages }
}

impl Root {
    /// Saves what tile `idx` shows right now as a JPEG in the snapshots folder. The picture
    /// has the size the tile plays at, so a single-camera view gives the sharpest one.
    pub fn snapshot(&mut self, idx: usize, cx: &mut Context<Self>) {
        let tile = &self.tiles[idx];
        let Some((cid, name)) = tile.channel.clone() else {
            return;
        };
        let Some(frame) = tile.session.as_ref().and_then(|s| s.latest_frame()) else {
            self.set_status("No picture to save yet", true);
            return cx.notify();
        };
        if !self.app.can_on_channel(&cid, Action::Snapshot) {
            self.set_status("Your account may not take snapshots of this camera", true);
            return cx.notify();
        }
        let file = snapshot_name(&name, Utc::now(), self.site_tz(&cid));
        let dir = crate::recording::save_dir(&crate::data_dir(), "snapshots");
        let folder = dir.clone();
        let app = self.app.clone();
        let session = self.session_gen;
        cx.spawn(async move |this, cx| {
            let saved = file.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    if let Some(gateway) = app.remote() {
                        gateway
                            .request_snapshot(&cid, &file)
                            .map_err(|_| "the gateway didn't allow the snapshot")?;
                    }
                    let bytes = encode_jpeg(&frame).ok_or("the picture couldn't be encoded")?;
                    std::fs::create_dir_all(&dir).map_err(|_| "the folder couldn't be made")?;
                    std::fs::write(dir.join(&file), bytes)
                        .map_err(|_| "the file couldn't be written")?;
                    if app.remote().is_none() {
                        app.snapshot_taken(&cid, &file)
                            .map_err(|_| "the snapshot couldn't be recorded")?;
                    }
                    Ok::<_, &'static str>(())
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.session_gen != session {
                    return;
                }
                match result {
                    Ok(()) => root.set_status(
                        format!("Snapshot saved: {saved} in {}", folder.display()),
                        false,
                    ),
                    Err(why) => root.set_status(format!("Snapshot not saved: {why}"), true),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether the PTZ pad is offered for the camera: its device reported PTZ at the last
    /// connection check and the user may move it.
    pub fn can_ptz(&self, cid: &ChannelId) -> bool {
        if !self.perms.ptz.contains(cid) {
            return false;
        }
        let Some(ch) = self.find_channel(cid) else {
            return false;
        };
        self.capabilities.get(&ch.device_id).is_some_and(|c| {
            matches!(
                c.status(CapabilityKind::Ptz, Some(ch.index)),
                CapabilityStatus::Supported | CapabilityStatus::Partial
            )
        })
    }

    /// One press on the PTZ pad: the camera of tile `idx` moves for [`PTZ_NUDGE`], then
    /// stops. The stop is sent even when the app signs out meanwhile, so no camera keeps
    /// turning.
    pub fn ptz_nudge(&mut self, idx: usize, mv: PtzMove, cx: &mut Context<Self>) {
        let Some((cid, _)) = self.tiles[idx].channel.clone() else {
            return;
        };
        if self.held_back(&cid).is_some() {
            self.set_status(
                "The device's password needs a connection check before the camera can move",
                true,
            );
            return cx.notify();
        }
        let cid_err = cid.clone();
        let app = self.app.clone();
        let session = self.session_gen;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { app.ptz_nudge(&cid, mv, PTZ_NUDGE) })
                .await;
            if let Err(e) = result {
                let _ = this.update(cx, |root, cx| {
                    let problem = e.device_problem();
                    let detail = e.to_string();
                    if crate::device_rules::refused_sign_in(&problem)
                        && let Some(dev) = root.device_of(&cid_err).cloned()
                    {
                        let user = root.tile_user(&dev.id);
                        root.hold_refused((&dev, user), &problem, &detail, false, 1, cx);
                        if root.session_gen == session {
                            root.mark_refused(&dev, &problem, &detail);
                        }
                    }
                    if root.session_gen == session {
                        root.set_status(format!("The camera didn't move: {e}"), true);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Switches live tile `idx` between the main stream in full quality and the stream the
    /// grid prefers. The tile reopens.
    pub fn toggle_hd(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ch) = self.tiles[idx]
            .channel
            .as_ref()
            .and_then(|(id, _)| self.find_channel(id))
        else {
            return;
        };
        self.tiles[idx].force_main = !self.tiles[idx].force_main;
        self.open_live(idx, &ch, window, cx);
    }

    /// Digital zoom of tile `idx`: whole picture, 2×, 4×, then the whole picture again.
    pub fn cycle_zoom(&mut self, idx: usize, cx: &mut Context<Self>) {
        let tile = &mut self.tiles[idx];
        tile.zoom = match tile.zoom.max(1) {
            1 => {
                tile.pan = (0.5, 0.5);
                2
            }
            2 => 4,
            _ => {
                tile.pan = (0.5, 0.5);
                1
            }
        };
        cx.notify();
    }

    /// Moves the magnified view of tile `idx` a quarter of what it shows.
    pub fn pan_zoom(&mut self, idx: usize, dx: f32, dy: f32, cx: &mut Context<Self>) {
        let tile = &mut self.tiles[idx];
        let z = f32::from(tile.zoom.max(1));
        let (step, edge) = (0.25 / z, 0.5 / z);
        tile.pan = (
            (tile.pan.0 + dx * step).clamp(edge, 1. - edge),
            (tile.pan.1 + dy * step).clamp(edge, 1. - edge),
        );
        cx.notify();
    }

    /// Plays `range` on every tile whose camera has searchable recordings, with the grid
    /// on screen. The streams start one after the other, so they run within a second or
    /// two of each other, not frame by frame.
    pub fn play_on_all(
        &mut self,
        range: vms_domain::TimeRange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets: Vec<(usize, ChannelId)> = self
            .tiles
            .iter()
            .enumerate()
            .filter_map(|(i, t)| {
                let (id, _) = t.channel.as_ref()?;
                (self.can_search_recordings(id) && self.held_back(id).is_none())
                    .then(|| (i, id.clone()))
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        self.sync_playback = true;
        self.maximized_tile = None;
        self.stop_talk();
        self.show_recordings = false;
        let opens = targets
            .into_iter()
            .map(|(i, id)| self.wait_for_playback(i, id, crate::tile::Want::Play(range)))
            .collect();
        self.run_lookups(opens, window, cx);
    }

    /// Ends playing on all cameras: every tile that plays recordings goes back to live.
    pub fn all_back_to_live(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_playback = false;
        let tiles: Vec<_> = self
            .tiles
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                t.playback.is_some() || matches!(t.pending, Some((_, crate::tile::Want::Play(_))))
            })
            .filter_map(|(i, t)| {
                let (id, _) = t.channel.as_ref()?;
                Some((i, self.find_channel(id)?))
            })
            .collect();
        self.open_live_tiles(tiles, window, cx);
    }

    /// Turns the sound of live tile `idx` on, or off when it is on. One tile sounds at a
    /// time. The tiles concerned reopen, since sound is chosen when a stream opens.
    pub fn toggle_sound(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.audio_tile;
        self.audio_tile = if before == Some(idx) { None } else { Some(idx) };
        let mut tiles = vec![idx];
        if let Some(b) = before.filter(|b| *b != idx) {
            tiles.push(b);
        }
        let reopen: Vec<_> = tiles
            .into_iter()
            .filter(|i| self.tiles.get(*i).is_some_and(|t| t.playback.is_none()))
            .filter_map(|i| {
                let (id, _) = self.tiles[i].channel.as_ref()?;
                Some((i, self.find_channel(id)?))
            })
            .collect();
        self.open_live_tiles(reopen, window, cx);
    }

    /// Whether the device of camera `cid` can be talked to from here.
    pub fn can_talk(&self, cid: &ChannelId) -> bool {
        self.app.remote().is_none()
            && self
                .find_channel(cid)
                .and_then(|ch| self.devices.iter().find(|d| d.id == ch.device_id))
                .is_some_and(|d| !d.https && vms_application::talk_supported(d.vendor))
    }

    pub fn stop_talk(&mut self) {
        if let Some((_, stop)) = self.talk.take() {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Ends a talk whose camera is no longer on screen. Runs from the frame timer.
    pub fn end_orphan_talk(&mut self, cx: &mut Context<Self>) {
        let Some((cid, _)) = &self.talk else { return };
        let shown = self
            .tiles
            .iter()
            .any(|t| t.channel.as_ref().is_some_and(|(id, _)| id == cid));
        if !shown {
            self.stop_talk();
            cx.notify();
        }
    }

    /// Mutes the active audio tile if one is enabled so audio never leaks off the wall.
    pub fn mute_active_audio(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(idx) = self.audio_tile {
            self.toggle_sound(idx, window, cx);
        }
    }

    /// Starts talking to the camera of tile `idx` through this computer's microphone, or
    /// stops when it is being talked to. One camera at a time.
    pub fn toggle_talk(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some((cid, _)) = self.tiles[idx].channel.clone() else {
            return;
        };
        let was_this = self.talk.as_ref().is_some_and(|(c, _)| *c == cid);
        self.stop_talk();
        if was_this {
            return cx.notify();
        }
        if self.held_back(&cid).is_some() {
            self.set_status(
                "The device's password needs a connection check before you can talk",
                true,
            );
            return cx.notify();
        }
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.talk = Some((cid.clone(), stop.clone()));
        let cid_err = cid.clone();
        let app = self.app.clone();
        let session = self.session_gen;
        cx.spawn(async move |this, cx| {
            let flag = stop.clone();
            let result = cx
                .background_executor()
                .spawn(async move { app.talk(&cid, &flag) })
                .await;
            let _ = this.update(cx, |root, cx| {
                if let Err(e) = &result {
                    let problem = e.device_problem();
                    let detail = e.to_string();
                    if crate::device_rules::refused_sign_in(&problem)
                        && let Some(dev) = root.device_of(&cid_err).cloned()
                    {
                        let user = root.tile_user(&dev.id);
                        root.hold_refused((&dev, user), &problem, &detail, false, 1, cx);
                        if root.session_gen == session {
                            root.mark_refused(&dev, &problem, &detail);
                        }
                    }
                }
                if root.session_gen != session {
                    return;
                }
                let mine = root
                    .talk
                    .as_ref()
                    .is_some_and(|(_, s)| std::sync::Arc::ptr_eq(s, &stop));
                if mine {
                    root.talk = None;
                    match &result {
                        Ok(()) => root.set_status("The talk ended", false),
                        Err(e) => root.set_status(format!("The talk ended: {e}"), true),
                    }
                } else if let Err(e) = &result
                    && !stop.load(std::sync::atomic::Ordering::Relaxed)
                {
                    root.set_status(format!("The talk ended: {e}"), true);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Starts or stops the tour through the pages of the open location.
    pub fn toggle_tour(&mut self, cx: &mut Context<Self>) {
        self.tour = match self.tour {
            Some(_) => None,
            None => Some(Instant::now() + TOUR_STEP),
        };
        cx.notify();
    }

    /// Moves a running tour to the next page when its time has come. It waits while the
    /// recordings panel or a dialog is open, and ends when the view is no location with
    /// more than one page. Runs from the frame timer.
    pub fn run_tour(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.tour else { return };
        let ActiveView::Group { id, page, .. } = &self.active_view else {
            self.tour = None;
            return cx.notify();
        };
        let members = self
            .groups
            .iter()
            .find(|g| g.id == *id)
            .map_or(0, |g| g.members.len());
        let pages = page_count(members, self.grid.cells());
        if pages < 2 {
            self.tour = None;
            return cx.notify();
        }
        if Instant::now() < at {
            return;
        }
        self.tour = Some(Instant::now() + TOUR_STEP);
        if self.show_recordings || self.dialog.is_some() {
            return;
        }
        let next = next_tour_page(*page, pages);
        self.set_group_page(next, window, cx);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{encode_jpeg, next_tour_page, snapshot_name};
    use chrono::{TimeZone, Utc};
    use std::time::Instant;
    use vms_media::Frame;

    #[test]
    fn snapshot_names_are_safe_file_names_in_the_camera_zone() {
        let at = Utc.with_ymd_and_hms(2026, 12, 8, 6, 28, 53).unwrap();
        let tz: chrono_tz::Tz = "Asia/Jakarta".parse().unwrap();
        assert_eq!(
            snapshot_name("Gudang / Pintu: 1", at, tz),
            "Gudang_Pintu_1_20261208_132853_000.jpg"
        );
        assert_eq!(
            snapshot_name("///", at, tz),
            "camera_20261208_132853_000.jpg"
        );
    }

    #[test]
    fn a_bgra_frame_becomes_a_jpeg() {
        let frame = Frame {
            width: 2,
            height: 2,
            data: vec![0u8; 16].into(),
            received_at: Instant::now(),
        };
        let jpeg = encode_jpeg(&frame).unwrap();
        assert_eq!(&jpeg[..2], &[0xff, 0xd8]);
        let short = Frame {
            width: 4,
            height: 4,
            data: vec![0u8; 16].into(),
            received_at: Instant::now(),
        };
        assert!(encode_jpeg(&short).is_none());
    }

    #[test]
    fn a_magnified_picture_keeps_the_tile_full() {
        use super::zoom_origin;
        assert_eq!(zoom_origin(0, (0.5, 0.5)), (0., 0.));
        assert_eq!(zoom_origin(2, (0.5, 0.5)), (-0.5, -0.5));
        // A center at the corner is pulled in to the nearest full view.
        assert_eq!(zoom_origin(2, (0., 1.)), (0., -1.));
        assert_eq!(zoom_origin(4, (1., 0.5)), (-3., -1.5));
    }

    #[test]
    fn a_tour_wraps_to_the_first_page() {
        assert_eq!(next_tour_page(0, 3), 1);
        assert_eq!(next_tour_page(2, 3), 0);
        assert_eq!(next_tour_page(0, 0), 0);
    }
}
