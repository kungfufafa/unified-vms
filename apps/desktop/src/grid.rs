use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{
    Channel, ChannelId, Device, DeviceId, DeviceProblem, FailureKind, GridSize, GroupId, LayoutId,
    SessionState, StreamQuality, Vendor, VmsError,
};
use vms_media::LiveConfig;

use crate::device_rules::{held_back, refusal_health, refused_tile_problem};
use crate::location_rules::{
    ActiveView, grid_for_location, is_locked, locate_member, move_member, page_count, page_slots,
};
use crate::problem_text::{error_line, held_back_line, message, problem_text, stream_problem};
use crate::root::{DeviceHealth, Root};
use crate::theme::*;
use crate::tile::{Lookup, Tile, Want, lookup, retries_on_main, store_failed};

/// A stream lookup queued for a tile. Its result counts only while the tile still waits for
/// `generation` in the same session.
pub struct Open {
    pub tile: usize,
    pub generation: u64,
    pub channel: ChannelId,
    pub want: Want,
}

/// Color of the session-state dot.
pub fn state_color(s: &SessionState) -> u32 {
    match s {
        SessionState::Playing => 0x5ec96f,
        SessionState::Offline { .. } => 0xff7a70,
        SessionState::Idle | SessionState::Ended | SessionState::Paused => VIDEO_MUTED,
        _ => 0xedaa3b,
    }
}

fn stream_config(grid: GridSize, want: Want) -> LiveConfig {
    let size = match want {
        Want::Live(_) => grid,
        Want::Play(_) | Want::Resume(_) => GridSize::One,
    };
    let (w, h, fps) = match size {
        GridSize::One => (1920, 1080, 25),
        GridSize::Four => (960, 540, 15),
        GridSize::Nine => (640, 360, 12),
        GridSize::Sixteen => (480, 270, 10),
    };
    LiveConfig {
        max_width: w,
        max_height: h,
        max_fps: Some(fps),
        ..LiveConfig::default()
    }
}

impl Root {
    /// Single view uses the main stream; multi-tile grids prefer the sub-stream (PRD §4.6).
    fn live_quality(&self) -> StreamQuality {
        if self.grid == GridSize::One {
            StreamQuality::Main
        } else {
            StreamQuality::Sub
        }
    }

    /// Opens live video of `ch` on tile `idx`. The stream is looked up off the UI thread;
    /// meanwhile the tile shows it connecting.
    pub fn open_live(
        &mut self,
        idx: usize,
        ch: &Channel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_live_tiles(vec![(idx, ch.clone())], window, cx);
    }

    /// [`Root::open_live`] for several tiles at once, with one lookup after the other.
    pub fn open_live_tiles(
        &mut self,
        tiles: Vec<(usize, Channel)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let quality = self.live_quality();
        let mut opens = Vec::with_capacity(tiles.len());
        for (idx, ch) in tiles {
            self.tiles[idx].main_retry = false;
            let quality = if self.tiles[idx].force_main {
                StreamQuality::Main
            } else {
                quality
            };
            opens.push(self.wait_for_live(idx, &ch, quality, window));
        }
        self.run_lookups(opens, window, cx);
    }

    /// Stops tile `idx` and queues the lookup of `ch`'s live stream for it.
    fn wait_for_live(
        &mut self,
        idx: usize,
        ch: &Channel,
        quality: StreamQuality,
        window: &mut Window,
    ) -> Open {
        let generation = self.next_gen();
        let want = Want::Live(quality);
        self.tiles[idx].wait((ch.id.clone(), ch.name.clone()), generation, want, window);
        Open {
            tile: idx,
            generation,
            channel: ch.id.clone(),
            want,
        }
    }

    /// Queues a lookup of `channel`'s recordings for tile `idx`. What the tile shows keeps
    /// playing until the stream is found.
    pub fn wait_for_playback(&mut self, idx: usize, channel: ChannelId, want: Want) -> Open {
        let generation = self.next_gen();
        self.tiles[idx].pending = Some((generation, want));
        Open {
            tile: idx,
            generation,
            channel,
            want,
        }
    }

    /// Looks up the streams of `opens` one after the other on the background executor (it
    /// reads device passwords from the password store) and starts each tile as its stream
    /// is found. Once the store fails, the lookups after it fail the same way without
    /// asking it again.
    pub fn run_lookups(&mut self, opens: Vec<Open>, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if opens.is_empty() {
            return;
        }
        let app = self.app.clone();
        let session = self.session_gen;
        cx.spawn_in(window, async move |this, cx| {
            let mut store: Option<VmsError> = None;
            for open in opens {
                // A tile that moved on meanwhile doesn't need its stream any more.
                let waits = this
                    .read_with(cx, |root, _| root.waits_for(&open, session))
                    .unwrap_or(false);
                if !waits {
                    continue;
                }
                let found = match &store {
                    Some(e) => Lookup::Failed(e.clone()),
                    None => {
                        let (app, channel, want) = (app.clone(), open.channel.clone(), open.want);
                        cx.background_executor()
                            .spawn(async move { lookup(&app, &channel, want) })
                            .await
                    }
                };
                if let Lookup::Failed(e) = &found
                    && store_failed(&found)
                {
                    store = Some(e.clone());
                }
                let applied = this.update_in(cx, |root, window, cx| {
                    root.finish_lookup(open, session, found, window, cx)
                });
                if applied.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Whether the tile of `open` still waits for its result in this session.
    fn waits_for(&self, open: &Open, session: u64) -> bool {
        self.session_gen == session
            && self
                .tiles
                .get(open.tile)
                .is_some_and(|t| t.pending == Some((open.generation, open.want)))
    }

    /// Starts the tile of `open` with what its lookup found, or says why it can't.
    fn finish_lookup(
        &mut self,
        open: Open,
        session: u64,
        found: Lookup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.waits_for(&open, session) {
            return;
        }
        let idx = open.tile;
        self.tiles[idx].pending = None;
        let ch = self.find_channel(&open.channel);
        let name = ch
            .as_ref()
            .map(|c| c.name.clone())
            .or_else(|| self.tiles[idx].channel.as_ref().map(|(_, n)| n.clone()))
            .unwrap_or_default();
        let label = (open.channel.clone(), name.clone());
        match (open.want, found) {
            (want, Lookup::Stream(d)) => {
                if let Want::Play(range) = want
                    && self.rec.channel.as_ref() == Some(&open.channel)
                {
                    self.rec.mark = Some(range.start);
                    self.rec.position = Some(range.start);
                }
                let mut cfg = match want {
                    // Several cameras play together: each at the size of its tile.
                    Want::Play(_) if self.sync_playback => {
                        stream_config(self.grid, Want::Live(StreamQuality::Main))
                    }
                    _ => stream_config(self.grid, want),
                };
                // The main stream was asked for to see detail: keep its pixels and frame rate.
                if matches!(want, Want::Live(_)) && self.tiles[idx].force_main {
                    cfg.max_width = 1920;
                    cfg.max_height = 1080;
                    cfg.max_fps = Some(25);
                }
                cfg.audio = matches!(want, Want::Live(_)) && self.audio_tile == Some(idx);
                self.tiles[idx].start(label, d, cfg, window);
            }
            // Recordings can't play: the tile keeps what it shows.
            (Want::Play(_), Lookup::Failed(e)) => self.set_status(e.to_string(), true),
            (Want::Play(_), Lookup::RecordingsOnly) => {}
            (Want::Resume(_), _) => {
                if let Some(ch) = ch {
                    self.open_live(idx, &ch, window, cx);
                }
            }
            (Want::Live(_), Lookup::RecordingsOnly) => {
                self.tiles[idx].stop(window);
                self.tiles[idx].channel = Some(label);
                self.tiles[idx].note = Some("Recordings only".into());
                self.set_status(
                    format!("{name}: recordings only (no live permission)"),
                    false,
                );
            }
            // Keep the assignment (and the saved view) even when the stream can't open yet.
            (Want::Live(_), Lookup::Failed(e)) => {
                let why = match self.device_of(&open.channel) {
                    Some(dev) => {
                        error_line(&e, dev.vendor, &dev.host, dev.http_port, dev.rtsp_port)
                    }
                    None => message(&e),
                };
                self.tiles[idx].stop(window);
                self.tiles[idx].channel = Some(label);
                self.tiles[idx].note = Some(why.clone());
                self.set_status(format!("{name}: {why}"), true);
            }
        }
        cx.notify();
    }

    /// Multi-tile grids open cameras on the sub stream. When the device has none there
    /// ("Stream not found"), the tile reopens once on the main stream; a camera the device
    /// refused to the saved account doesn't (see [`retries_on_main`]). Runs from the frame
    /// timer, never while rendering.
    pub fn retry_sub_streams_on_main(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut opens = Vec::new();
        for i in 0..self.tiles.len() {
            let t = &self.tiles[i];
            if t.quality != Some(StreamQuality::Sub)
                || t.playback.is_some()
                || t.pending.is_some()
                || t.main_retry
            {
                continue;
            }
            let SessionState::Offline { failure, detail } = t.state() else {
                continue;
            };
            let Some(ch) = t.channel.as_ref().and_then(|(id, _)| self.find_channel(id)) else {
                continue;
            };
            let missing = self
                .device_of(&ch.id)
                .is_some_and(|d| retries_on_main(failure, &detail, d.vendor));
            if !missing {
                continue;
            }
            self.tiles[i].main_retry = true;
            opens.push(self.wait_for_live(i, &ch, StreamQuality::Main, window));
        }
        if !opens.is_empty() {
            self.run_lookups(opens, window, cx);
        }
    }

    /// Marks the device of each tile whose video was refused its saved password (or asked for
    /// Basic sign-in), once per session: the device row shows a failed check, so Check
    /// connection opens Edit connection for a refused password, and the status bar says why.
    /// The wrong passwords the session says the device refused (its own sign-in, and a
    /// re-proof of the password on a camera that worked) count for the lockout lines, under
    /// the tile's username. A lock the device's password is held back for stays the row's.
    pub fn note_refusals(&mut self) {
        for i in 0..self.tiles.len() {
            if self.tiles[i].refusal_noted {
                continue;
            }
            let Some(refusal) = self.tiles[i].refusal() else {
                continue;
            };
            self.tiles[i].refusal_noted = true;
            let Some(device) = self.tiles[i]
                .channel
                .as_ref()
                .and_then(|(id, _)| self.device_of(id))
                .cloned()
            else {
                continue;
            };
            self.refusals
                .saved_refused(&device.id, refusal.problem(), refusal.detail(), false);
            let wrong = self.tiles[i]
                .session
                .as_ref()
                .map_or(0, |s| s.stats().wrong_passwords);
            if let Some(user) = self.tiles[i].user.clone() {
                for _ in 0..wrong {
                    self.refusals.sent(&device.host, &user);
                }
            }
            self.mark_refused(&device, &refusal.problem(), refusal.detail());
        }
    }

    /// Shows on `device`'s row that its saved password got `problem`, or the refusal it is held
    /// back for (see [`refusal_health`]), and once in the status bar.
    pub fn mark_refused(&mut self, device: &Device, problem: &DeviceProblem, detail: &str) {
        let current = self.device_health.get(&device.id);
        let held = self.refusals.held(&device.id);
        let Some(health) = refusal_health(current, held, problem.clone(), detail) else {
            return;
        };
        // The row may show the refusal the password is held back for instead, like a lock.
        let shown = match &health {
            DeviceHealth::Failed { problem, .. } => problem.clone(),
            _ => problem.clone(),
        };
        self.device_health.insert(device.id.clone(), health);
        let line = held_back_line(
            &shown,
            device.vendor,
            &device.host,
            device.http_port,
            device.rtsp_port,
            self.perms.manage_device,
        );
        self.set_status(format!("{}: {line}", device.name), true);
    }

    /// The username `device`'s video signs in with, from a tile showing one of its cameras.
    pub fn tile_user(&self, device: &DeviceId) -> Option<String> {
        self.tiles.iter().find_map(|t| {
            let (id, _) = t.channel.as_ref()?;
            let user = t.user.clone()?;
            (&self.device_of(id)?.id == device).then_some(user)
        })
    }

    /// Counts `count` wrong passwords that reached `device` from a recording search or a clip
    /// export, under `user` (from its tiles when the call started), the username its tiles sign
    /// in with now or, for administrators, the saved one (read in the background: the password
    /// store is slow).
    pub fn count_refused(
        &mut self,
        device: &Device,
        user: Option<String>,
        count: u32,
        cx: &mut Context<Self>,
    ) {
        if count == 0 {
            return;
        }
        let host = device.host.clone();
        if let Some(user) = user.or_else(|| self.tile_user(&device.id)) {
            for _ in 0..count {
                self.refusals.sent(&host, &user);
            }
            return;
        }
        if !self.perms.manage_device {
            return;
        }
        let app = self.app.clone();
        let id = device.id.clone();
        cx.spawn(async move |this, cx| {
            let user = cx
                .background_executor()
                .spawn(async move { app.device_username(&id) })
                .await;
            // Devices count wrong passwords per computer, across sign-outs.
            if let Ok(Some(user)) = user {
                let _ = this.update(cx, |root, _| {
                    for _ in 0..count {
                        root.refusals.sent(&host, &user);
                    }
                });
            }
        })
        .detach();
    }

    /// Why recordings of `channel`'s device can't be searched or exported from here now, if
    /// so (see [`held_back`]).
    pub fn held_back(&self, channel: &ChannelId) -> Option<(Device, DeviceProblem)> {
        let device = self.device_of(channel)?.clone();
        let video = self.tiles.iter().find_map(|t| {
            let refusal = t.refusal()?;
            let (id, _) = t.channel.as_ref()?;
            (self.device_of(id)?.id == device.id).then_some(refusal)
        });
        let problem = held_back(
            self.device_health.get(&device.id),
            self.refusals.held(&device.id).map(|(p, _)| p),
            video,
        )?;
        Some((device, problem))
    }

    pub fn find_channel(&self, id: &vms_domain::ChannelId) -> Option<Channel> {
        self.channels
            .values()
            .flatten()
            .find(|c| &c.id == id)
            .cloned()
    }

    pub fn toggle_maximize(&mut self, idx: usize, _window: &mut Window, cx: &mut Context<Self>) {
        if idx >= self.tiles.len() {
            return;
        }
        self.selected = idx;
        self.maximized_tile = if self.maximized_tile == Some(idx) {
            None
        } else {
            Some(idx)
        };
        cx.notify();
    }

    pub fn open_free_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.maximized_tile = None;
        self.mute_active_audio(window, cx);
        self.reset_live_tools();
        self.active_view = ActiveView::Free;
        if let Some((grid, slots)) = self.free_view.take() {
            self.apply_slots(grid, &slots, window, cx);
        } else {
            cx.notify();
        }
    }

    pub fn open_group(&mut self, id: GroupId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(members) = self
            .groups
            .iter()
            .find(|g| g.id == id)
            .map(|g| g.members.clone())
        else {
            return;
        };
        self.maximized_tile = None;
        self.mute_active_audio(window, cx);
        self.reset_live_tools();
        if self.active_view == ActiveView::Free {
            self.free_view = Some((self.grid, self.tile_slots()));
        }
        let grid = grid_for_location(members.len());
        let (page, slots) = page_slots(&members, grid, 0);
        self.active_view = ActiveView::Group {
            id,
            page,
            locked: true,
        };
        self.apply_slots(grid, &slots, window, cx);
    }

    pub fn open_layout(&mut self, id: LayoutId, window: &mut Window, cx: &mut Context<Self>) {
        let Some((grid, slots)) = self
            .layouts
            .iter()
            .find(|l| l.id == id)
            .map(|l| (l.grid, l.slots().to_vec()))
        else {
            return;
        };
        self.maximized_tile = None;
        self.mute_active_audio(window, cx);
        self.reset_live_tools();
        if self.active_view == ActiveView::Free {
            self.free_view = Some((self.grid, self.tile_slots()));
        }
        self.active_view = ActiveView::Layout { id, locked: true };
        self.apply_slots(grid, &slots, window, cx);
    }

    pub fn set_group_page(&mut self, page: usize, window: &mut Window, cx: &mut Context<Self>) {
        let ActiveView::Group { id, locked, .. } = self.active_view.clone() else {
            return;
        };
        let Some(members) = self
            .groups
            .iter()
            .find(|g| g.id == id)
            .map(|g| g.members.clone())
        else {
            return;
        };
        let active_tour = self
            .tour
            .map(|_| std::time::Instant::now() + crate::live_tools::TOUR_STEP);
        self.maximized_tile = None;
        self.mute_active_audio(window, cx);
        self.reset_live_tools();
        self.tour = active_tour;
        let (clamped, slots) = page_slots(&members, self.grid, page);
        self.active_view = ActiveView::Group {
            id,
            page: clamped,
            locked,
        };
        self.apply_slots(self.grid, &slots, window, cx);
    }

    pub fn toggle_view_lock(&mut self, cx: &mut Context<Self>) {
        let admin = self.perms.manage_device;
        let user_id = self.app.current_user().map(|u| u.id);
        match &mut self.active_view {
            ActiveView::Free => {}
            ActiveView::Group { locked, .. } => {
                if !admin {
                    return;
                }
                *locked = !*locked;
            }
            ActiveView::Layout { id, locked } => {
                let can_edit = self.app.can_connect_devices()
                    || self
                        .layouts
                        .iter()
                        .find(|l| l.id == *id)
                        .is_some_and(|l| l.owner.is_some() && l.owner == user_id);
                if !can_edit {
                    return;
                }
                *locked = !*locked;
            }
        }
        cx.notify();
    }

    pub fn reorder_group_tile(
        &mut self,
        tile_idx: usize,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ActiveView::Group {
            id,
            page,
            locked: false,
        } = self.active_view.clone()
        else {
            return;
        };
        if !self.perms.manage_device {
            return;
        }
        let Some(mut group) = self.groups.iter().find(|g| g.id == id).cloned() else {
            return;
        };
        let global_idx = page * self.grid.cells() + tile_idx;
        let Some(new_global) = move_member(&mut group.members, global_idx, delta) else {
            return;
        };
        if let Err(e) = self.app.save_group(&group) {
            self.set_status(e.to_string(), true);
            cx.notify();
            return;
        }
        self.reload_organize();
        let target_page = new_global / self.grid.cells();
        let target_tile = new_global % self.grid.cells();
        self.set_group_page(target_page, window, cx);
        self.selected = target_tile.min(self.tiles.len().saturating_sub(1));
        cx.notify();
    }

    pub fn remove_group_tile(
        &mut self,
        tile_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ActiveView::Group {
            id,
            page,
            locked: false,
        } = self.active_view.clone()
        else {
            return;
        };
        if !self.perms.manage_device {
            return;
        }
        let Some(mut group) = self.groups.iter().find(|g| g.id == id).cloned() else {
            return;
        };
        let global_idx = page * self.grid.cells() + tile_idx;
        if global_idx >= group.members.len() {
            return;
        }
        group.members.remove(global_idx);
        if let Err(e) = self.app.save_group(&group) {
            self.set_status(e.to_string(), true);
            cx.notify();
            return;
        }
        self.reload_organize();
        self.set_group_page(page, window, cx);
        cx.notify();
    }

    pub fn update_active_layout(&mut self, cx: &mut Context<Self>) {
        let ActiveView::Layout { id, .. } = self.active_view.clone() else {
            return;
        };
        let Some(mut layout) = self.layouts.iter().find(|l| l.id == id).cloned() else {
            return;
        };
        layout.resize(self.grid);
        for (i, slot) in self.tile_slots().into_iter().enumerate() {
            if let Err(e) = layout.set_slot(i, slot) {
                self.set_status(e.to_string(), true);
                cx.notify();
                return;
            }
        }
        match self.app.save_layout(&layout, false) {
            Ok(()) => {
                self.reload_organize();
                self.active_view = ActiveView::Layout { id, locked: true };
                self.set_status(format!("Saved layout \"{}\"", layout.name), false);
            }
            Err(e) => self.set_status(e.to_string(), true),
        }
        cx.notify();
    }

    pub fn assign_channel(&mut self, ch: &Channel, window: &mut Window, cx: &mut Context<Self>) {
        // An empty editable slot is an explicit assignment target, even when this camera
        // already appears in another slot.
        let filling_slot = self.tiles[self.selected].channel.is_none()
            && matches!(
                self.active_view,
                ActiveView::Free | ActiveView::Layout { locked: false, .. }
            );
        if !filling_slot {
            let shows_camera =
                |tile: &Tile| tile.channel.as_ref().is_some_and(|(id, _)| *id == ch.id);
            if shows_camera(&self.tiles[self.selected]) {
                self.open_recordings(self.selected, window, cx);
                return;
            }
            if let Some(index) = self.tiles.iter().position(shows_camera) {
                self.open_recordings(index, window, cx);
                return;
            }
        }
        match self.active_view.clone() {
            ActiveView::Group { id, page, locked } => {
                let Some(mut group) = self.groups.iter().find(|g| g.id == id).cloned() else {
                    return;
                };
                if let Some((target_page, tile_idx)) =
                    locate_member(&group.members, &ch.id, self.grid)
                {
                    if target_page != page {
                        self.set_group_page(target_page, window, cx);
                    }
                    self.open_recordings(tile_idx, window, cx);
                    return;
                }
                if locked || !self.perms.manage_device {
                    self.set_status(
                        format!(
                            "Location \"{}\" is locked. Switch to Free or unlock Edit to add cameras.",
                            group.name
                        ),
                        false,
                    );
                    cx.notify();
                    return;
                }
                group.add(ch.id.clone());
                if let Err(e) = self.app.save_group(&group) {
                    self.set_status(e.to_string(), true);
                    cx.notify();
                    return;
                }
                self.reload_organize();
                if let Some((target_page, tile_idx)) =
                    locate_member(&group.members, &ch.id, self.grid)
                {
                    self.set_group_page(target_page, window, cx);
                    if self.maximized_tile.is_some() {
                        self.maximized_tile = Some(tile_idx);
                    }
                    self.select_tile(tile_idx, window, cx);
                }
            }
            ActiveView::Layout { locked: true, .. } => {
                self.set_status(
                    "Layout is locked. Unlock to edit slots, or switch to Free view.",
                    false,
                );
                cx.notify();
            }
            ActiveView::Free | ActiveView::Layout { locked: false, .. } => {
                let idx = if self.tiles[self.selected].channel.is_none() {
                    self.selected
                } else {
                    self.tiles
                        .iter()
                        .position(|t| t.channel.is_none())
                        .unwrap_or(self.selected)
                };
                if self.maximized_tile.is_some() {
                    self.maximized_tile = Some(idx);
                }
                self.open_live(idx, ch, window, cx);
                self.select_tile(idx, window, cx);
                self.persist_view();
            }
        }
    }

    pub fn set_grid(&mut self, g: GridSize, window: &mut Window, cx: &mut Context<Self>) {
        self.maximized_tile = None;
        self.mute_active_audio(window, cx);
        self.reset_live_tools();
        if let ActiveView::Group { id, locked, .. } = self.active_view.clone()
            && let Some(members) = self
                .groups
                .iter()
                .find(|gr| gr.id == id)
                .map(|gr| gr.members.clone())
        {
            let selected_ch = self
                .tiles
                .get(self.selected)
                .and_then(|t| t.channel.as_ref().map(|(cid, _)| cid.clone()));
            let (target_page, target_tile) = selected_ch
                .as_ref()
                .and_then(|cid| locate_member(&members, cid, g))
                .unwrap_or((0, 0));
            let (clamped, slots) = page_slots(&members, g, target_page);
            self.active_view = ActiveView::Group {
                id,
                page: clamped,
                locked,
            };
            self.apply_slots(g, &slots, window, cx);
            self.selected = target_tile.min(self.tiles.len().saturating_sub(1));
            cx.notify();
            return;
        }
        self.resize_grid(g, window, cx);
    }

    /// Makes the grid `g` cells large and keeps the cameras that still fit. Unlike
    /// [`Self::set_grid`] it doesn't lay a location's cameras out again, so
    /// [`Self::apply_slots`] can call it while a location is open.
    pub fn resize_grid(&mut self, g: GridSize, window: &mut Window, cx: &mut Context<Self>) {
        self.grid = g;
        while self.tiles.len() > g.cells() {
            if let Some(mut t) = self.tiles.pop() {
                t.clear(window);
            }
        }
        self.tiles.resize_with(g.cells(), Tile::default);
        if self.selected >= g.cells() {
            self.selected = g.cells() - 1;
            self.show_recordings = false;
            self.rec.clear_results();
        }
        if self.maximized_tile.is_some_and(|m| m >= g.cells()) {
            self.maximized_tile = None;
        }
        let live: Vec<(usize, Channel)> = (0..self.tiles.len())
            .filter(|&i| self.tiles[i].playback.is_none())
            .filter_map(|i| {
                let (id, _) = self.tiles[i].channel.as_ref()?;
                Some((i, self.find_channel(id)?))
            })
            .collect();
        self.open_live_tiles(live, window, cx);
        self.persist_view();
        cx.notify();
    }

    pub(crate) fn render_topbar_views(&self, cx: &mut Context<Self>) -> Div {
        let admin = self.perms.manage_device;
        let playing_all = self.sync_playback && self.tiles.iter().any(|t| t.playback.is_some());
        let user_id = self.app.current_user().map(|u| u.id);
        let mut tabs = div()
            .id("view-tabs")
            .flex_1()
            .min_w(px(56.))
            .overflow_x_scroll()
            .flex()
            .items_center()
            .gap(px(4.))
            .child(
                toggle(
                    "tab-free",
                    "Free view",
                    self.active_view == ActiveView::Free,
                )
                .h(px(28.))
                .on_click(cx.listener(|this, _, window, cx| this.open_free_view(window, cx))),
            );
        for (i, g) in self.groups.iter().enumerate() {
            let active = matches!(&self.active_view, ActiveView::Group { id, .. } if *id == g.id);
            let gid = g.id.clone();
            tabs =
                tabs.child(
                    icon_toggle(
                        ("tab-grp", i),
                        crate::assets::ICON_GROUP,
                        format!("{} ({})", g.name, g.members.len()),
                        active,
                    )
                    .h(px(28.))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_group(gid.clone(), window, cx)
                    })),
                );
        }
        if !self.layouts.is_empty() {
            tabs = tabs.child(vrule());
            for (i, l) in self.layouts.iter().enumerate() {
                let active =
                    matches!(&self.active_view, ActiveView::Layout { id, .. } if *id == l.id);
                let lid = l.id.clone();
                tabs = tabs.child(
                    toggle(("tab-lay", i), l.name.clone(), active)
                        .h(px(28.))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_layout(lid.clone(), window, cx)
                        })),
                );
            }
        }
        if admin {
            let prefill = self.active_view == ActiveView::Free;
            tabs = tabs.child(
                icon_label_button("tab-add-loc", crate::assets::ICON_PLUS, "Location")
                    .h(px(28.))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_location_dialog(None, prefill, window, cx)
                    })),
            );
        }

        let mut right = div().flex_none().flex().items_center().gap(px(6.));
        if playing_all {
            right = right
                .child(meta("Playing recordings"))
                .child(
                    icon_label_button(
                        "all-back-to-live",
                        crate::assets::ICON_ARROW_LEFT,
                        "Back to live",
                    )
                    .h(px(28.))
                    .on_click(cx.listener(|this, _, window, cx| this.all_back_to_live(window, cx))),
                )
                .child(vrule());
        }
        match &self.active_view {
            ActiveView::Free => {}
            ActiveView::Group { id, page, locked } => {
                if let Some(group) = self.groups.iter().find(|g| g.id == *id) {
                    let total_pages = page_count(group.members.len(), self.grid.cells());
                    let cur = *page;
                    if total_pages > 1 {
                        right = right
                            .child(
                                icon_button(
                                    "page-prev",
                                    crate::assets::ICON_CHEVRON_LEFT,
                                    "Previous page",
                                )
                                .when(cur == 0, |b| b.opacity(0.4).cursor_default())
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        if cur > 0 {
                                            this.set_group_page(cur - 1, window, cx);
                                        }
                                    },
                                )),
                            )
                            .child(meta(format!("{}/{}", cur + 1, total_pages)))
                            .child(
                                icon_button(
                                    "page-next",
                                    crate::assets::ICON_CHEVRON_RIGHT,
                                    "Next page",
                                )
                                .when(cur + 1 >= total_pages, |b| b.opacity(0.4).cursor_default())
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        if cur + 1 < total_pages {
                                            this.set_group_page(cur + 1, window, cx);
                                        }
                                    },
                                )),
                            )
                            .child(
                                icon_button(
                                    "tour",
                                    if self.tour.is_some() {
                                        crate::assets::ICON_PAUSE
                                    } else {
                                        crate::assets::ICON_PLAY
                                    },
                                    if self.tour.is_some() {
                                        "Stop tour"
                                    } else {
                                        "Tour: show the next page every 10 seconds"
                                    },
                                )
                                .when(self.tour.is_some(), |b| b.bg(rgb(colors().hover)))
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_tour(cx))),
                            )
                            .child(vrule());
                    }
                    let lock_btn = icon_label_button(
                        "view-lock",
                        if *locked {
                            crate::assets::ICON_LOCK
                        } else {
                            crate::assets::ICON_LOCK_OPEN
                        },
                        if *locked { "Locked" } else { "Editing" },
                    )
                    .h(px(28.))
                    .when(!*locked, |b| {
                        b.border_color(rgb(colors().warn))
                            .text_color(rgb(colors().warn))
                    });
                    let lock_btn = if admin {
                        lock_btn.on_click(cx.listener(|this, _, _, cx| this.toggle_view_lock(cx)))
                    } else {
                        lock_btn.cursor_default()
                    };
                    right = right.child(lock_btn);
                    if admin {
                        let edit_group = group.clone();
                        right = right.child(
                            icon_label_button(
                                "edit-active-loc",
                                crate::assets::ICON_PENCIL,
                                "Edit",
                            )
                            .h(px(28.))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.open_location_dialog(
                                        Some(edit_group.clone()),
                                        false,
                                        window,
                                        cx,
                                    )
                                },
                            )),
                        );
                    }
                }
            }
            ActiveView::Layout { id, locked } => {
                let can_edit = self.app.can_connect_devices()
                    || self
                        .layouts
                        .iter()
                        .find(|l| l.id == *id)
                        .is_some_and(|l| l.owner.is_some() && l.owner == user_id);
                let lock_btn = icon_label_button(
                    "view-lock",
                    if *locked {
                        crate::assets::ICON_LOCK
                    } else {
                        crate::assets::ICON_LOCK_OPEN
                    },
                    if *locked { "Locked" } else { "Editing" },
                )
                .h(px(28.))
                .when(!*locked, |b| {
                    b.border_color(rgb(colors().warn))
                        .text_color(rgb(colors().warn))
                });
                let lock_btn = if can_edit {
                    lock_btn.on_click(cx.listener(|this, _, _, cx| this.toggle_view_lock(cx)))
                } else {
                    lock_btn.cursor_default()
                };
                right = right.child(lock_btn);
                if can_edit && !*locked {
                    right = right.child(
                        primary("save-active-layout", "Save")
                            .h(px(28.))
                            .on_click(cx.listener(|this, _, _, cx| this.update_active_layout(cx))),
                    );
                }
            }
        }

        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(tabs)
            .child(right)
    }

    pub fn render_grid(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let cols = self.grid.columns();
        // Cameras with the same name on screen get their device's name in front.
        let names: Vec<&str> = self
            .tiles
            .iter()
            .filter_map(|t| t.channel.as_ref().map(|(_, n)| n.as_str()))
            .collect();
        let shared: Vec<&str> = names
            .iter()
            .copied()
            .filter(|n| names.iter().filter(|m| *m == n).count() > 1)
            .collect();
        if let Some(m) = self
            .maximized_tile
            .filter(|&m| m < self.tiles.len() && self.tiles[m].channel.is_some())
        {
            return div()
                .debug_selector(|| "live-grid".into())
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .overflow_hidden()
                .p(px(2.))
                .flex()
                .bg(rgb(VIDEO_WALL))
                .child(self.render_tile(m, &shared, true, cx));
        }
        div()
            .debug_selector(|| "live-grid".into())
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .p(px(2.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .bg(rgb(VIDEO_WALL))
            .children((0..cols).map(|r| {
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .flex()
                    .gap(px(2.))
                    .children((0..cols).map(|c| self.render_tile(r * cols + c, &shared, true, cx)))
            }))
    }

    /// The bottom line of a tile: stream figures while playing, else the state and why.
    fn tile_status(&self, t: &Tile, state: &SessionState) -> Option<String> {
        let device = t.channel.as_ref().and_then(|(id, _)| self.device_of(id));
        let reason = |failure: FailureKind, detail: Option<&str>| match device
            .and_then(|d| stream_problem(failure, detail, d.vendor).map(|p| (p, d)))
        {
            Some((p, d)) => problem_text(&p, d.vendor, &d.host, d.http_port, d.rtsp_port).0,
            None => failure.label().to_string(),
        };
        let stats = t.session.as_ref().map(|s| s.stats());
        match state {
            SessionState::Playing => stats
                .filter(|st| st.width > 0 && st.height > 0)
                .map(|st| format!("{}×{} · {:.0} fps", st.width, st.height, st.fps)),
            SessionState::Idle => t.note.clone(),
            SessionState::Reconnecting { last_failure, .. } => {
                let detail = stats.and_then(|st| st.last_error);
                Some(format!(
                    "Reconnecting · {}",
                    reason(*last_failure, detail.as_deref())
                ))
            }
            SessionState::Offline { failure, detail } => {
                let why = match (t.refusal(), device) {
                    // What holds the password back: a lock reads as one, not as a refusal.
                    (Some(refusal), Some(d)) => held_back_line(
                        &refused_tile_problem(
                            self.device_health.get(&d.id),
                            self.refusals.held(&d.id).map(|(p, _)| p),
                            refusal,
                        ),
                        d.vendor,
                        &d.host,
                        d.http_port,
                        d.rtsp_port,
                        self.perms.manage_device,
                    ),
                    _ => reason(*failure, Some(detail)),
                };
                Some(format!("Offline · {why}"))
            }
            SessionState::Connecting
            | SessionState::Paused
            | SessionState::Stalled
            | SessionState::Ended => Some(state.label()),
        }
    }

    /// The PTZ pad of tile `i`: four directions and zoom, on the video. Each press moves
    /// the camera a short step.
    fn render_ptz_pad(&self, i: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        use vms_domain::PtzMove;
        let key = |id: &'static str, path, tip: &'static str, mv: PtzMove| {
            video_button((id, i), path, tip).on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.ptz_nudge(i, mv, cx);
            }))
        };
        let gap = || div().size(px(28.));
        let row = || div().flex().gap(px(2.));
        div()
            .id(("ptz-pad", i))
            .occlude()
            .on_click(|_, _, cx| cx.stop_propagation())
            .absolute()
            .bottom(px(8.))
            .right(px(8.))
            .flex()
            .items_center()
            .gap(px(8.))
            .p(px(4.))
            .rounded(px(RADIUS))
            .bg(rgba(0x000000b3))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(row().child(gap()).child(key(
                        "ptz-up",
                        crate::assets::ICON_ARROW_UP,
                        "Tilt up",
                        PtzMove::UP,
                    )))
                    .child(
                        row()
                            .child(key(
                                "ptz-left",
                                crate::assets::ICON_ARROW_LEFT,
                                "Pan left",
                                PtzMove::LEFT,
                            ))
                            .child(gap())
                            .child(key(
                                "ptz-right",
                                crate::assets::ICON_ARROW_RIGHT,
                                "Pan right",
                                PtzMove::RIGHT,
                            )),
                    )
                    .child(row().child(gap()).child(key(
                        "ptz-down",
                        crate::assets::ICON_ARROW_DOWN,
                        "Tilt down",
                        PtzMove::DOWN,
                    ))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(key(
                        "ptz-in",
                        crate::assets::ICON_PLUS,
                        "Zoom in",
                        PtzMove::ZOOM_IN,
                    ))
                    .child(key(
                        "ptz-out",
                        crate::assets::ICON_MINUS,
                        "Zoom out",
                        PtzMove::ZOOM_OUT,
                    )),
            )
    }

    /// Arrows that move the magnified view of tile `i` around the picture.
    fn render_zoom_pad(&self, i: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let key = |id: &'static str, path, tip: &'static str, dx: f32, dy: f32| {
            video_button((id, i), path, tip).on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.pan_zoom(i, dx, dy, cx);
            }))
        };
        div()
            .id(("zoom-pad", i))
            .occlude()
            .on_click(|_, _, cx| cx.stop_propagation())
            .absolute()
            .bottom(px(8.))
            .left(relative(0.5))
            .ml(px(-64.))
            .flex()
            .items_center()
            .gap(px(2.))
            .p(px(4.))
            .rounded(px(RADIUS))
            .bg(rgba(0x000000b3))
            .child(key(
                "zoom-left",
                crate::assets::ICON_ARROW_LEFT,
                "Look left",
                -1.,
                0.,
            ))
            .child(key(
                "zoom-up",
                crate::assets::ICON_ARROW_UP,
                "Look up",
                0.,
                -1.,
            ))
            .child(key(
                "zoom-down",
                crate::assets::ICON_ARROW_DOWN,
                "Look down",
                0.,
                1.,
            ))
            .child(key(
                "zoom-right",
                crate::assets::ICON_ARROW_RIGHT,
                "Look right",
                1.,
                0.,
            ))
    }

    pub(super) fn render_tile(
        &self,
        i: usize,
        shared: &[&str],
        in_grid: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = &self.tiles[i];
        let state = t.display_state();
        let selected = i == self.selected;
        let stats = self.tile_status(t, &state);
        // Overlays sit on the video, so they keep a dark scrim of their own.
        let scrim = || {
            div()
                .absolute()
                .overflow_hidden()
                .h(px(24.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded(px(RADIUS))
                .bg(rgba(0x000000b3))
                .text_size(px(12.))
                .text_color(rgb(VIDEO_TEXT))
        };
        let locked = is_locked(&self.active_view);
        let editing_group = matches!(
            &self.active_view,
            ActiveView::Group { locked: false, .. } if self.perms.manage_device
        );
        let show_brand = matches!(&self.active_view, ActiveView::Group { .. });
        let group_len = match &self.active_view {
            ActiveView::Group { id, .. } => self
                .groups
                .iter()
                .find(|g| g.id == *id)
                .map_or(0, |g| g.members.len()),
            _ => 0,
        };
        let global_pos = match &self.active_view {
            ActiveView::Group { page, .. } => page * self.grid.cells() + i,
            _ => i,
        };
        let talk_on = t
            .channel
            .as_ref()
            .is_some_and(|(cid, _)| self.talk.as_ref().is_some_and(|(tc, _)| tc == cid));
        let is_max = self.maximized_tile == Some(i);
        let tile_grp = SharedString::from(format!("tile-grp-{i}"));
        div()
            .id(("tile", i))
            .group(tile_grp.clone())
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .relative()
            .overflow_hidden()
            .rounded(px(RADIUS_S))
            .bg(rgb(VIDEO_BG))
            .when(in_grid, |d| {
                d.border_1()
                    .when(talk_on, |b| b.border_2())
                    .border_color(if talk_on {
                        rgb(colors().danger)
                    } else if selected {
                        rgb(colors().accent_ink)
                    } else {
                        rgb(crate::theme::VIDEO_BORDER)
                    })
                    .when(t.channel.is_some(), |d| d.cursor_pointer())
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if let ClickEvent::Mouse(m) = event
                            && m.down.click_count >= 2
                        {
                            if this.tiles[i].channel.is_some() {
                                this.toggle_maximize(i, window, cx);
                            }
                        } else {
                            this.select_tile(i, window, cx);
                        }
                    }))
            })
            .when_some(t.image.clone(), |d, image| {
                d.child({
                    let zoom = f32::from(t.zoom.max(1));
                    let (left, top) = crate::live_tools::zoom_origin(t.zoom, t.pan);
                    img(ImageSource::Render(image))
                        .absolute()
                        .top(relative(top))
                        .left(relative(left))
                        .w(relative(zoom))
                        .h(relative(zoom))
                        .object_fit(ObjectFit::Contain)
                })
            })
            .map(|d| match &t.channel {
                Some((id, name)) => {
                    let dev = self.device_of(id);
                    let id_rec = id.clone();
                    let can_rec = self.can_search_recordings(&id_rec);
                    let can_snap = t.image.is_some() && self.perms.snapshot.contains(id);
                    let recovery_layer = if t.image.is_none() {
                        if matches!(state, SessionState::Offline { .. })
                            && self.perms.manage_device
                            && let Some(dev_ref) = dev.filter(|d| d.vendor != Vendor::GenericRtsp)
                        {
                            let did = dev_ref.id.clone();
                            let refused = t.refusal().is_some();
                            Some(
                                div()
                                    .size_full()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(8.))
                                    .px(px(16.))
                                    .child(
                                        icon(crate::assets::ICON_WARN)
                                            .size(px(20.))
                                            .text_color(rgb(colors().warn)),
                                    )
                                    .child(
                                        div()
                                            .px(px(10.))
                                            .h(px(28.))
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .bg(rgb(colors().accent))
                                            .text_color(rgb(ON_ACCENT))
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .cursor_pointer()
                                            .hover(|s| s.bg(rgb(colors().accent_hover)))
                                            .id(("tile-recover", i))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                if refused {
                                                    this.open_edit_device(&did, false, window, cx);
                                                } else {
                                                    this.check_connection(&did, window, cx);
                                                }
                                            }))
                                            .child(if refused {
                                                "Edit credentials"
                                            } else {
                                                "Check connection"
                                            }),
                                    ),
                            )
                        } else if matches!(state, SessionState::Idle)
                            && t.note.as_deref() == Some("Recordings only")
                            && can_rec
                        {
                            Some(
                                div()
                                    .size_full()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(8.))
                                    .px(px(16.))
                                    .child(
                                        div()
                                            .font_family(MONO)
                                            .text_size(px(11.))
                                            .text_color(rgb(VIDEO_MUTED))
                                            .child("RECORDINGS ONLY"),
                                    )
                                    .child(
                                        div()
                                            .id(("tile-rec-only", i))
                                            .px(px(10.))
                                            .h(px(28.))
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .bg(rgba(0xffffff1a))
                                            .border_1()
                                            .border_color(rgb(VIDEO_BORDER))
                                            .text_color(rgb(VIDEO_TEXT))
                                            .text_size(px(12.))
                                            .cursor_pointer()
                                            .hover(|s| s.bg(rgba(0xffffff2c)))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.open_recordings(i, window, cx);
                                            }))
                                            .child("Open playback"),
                                    ),
                            )
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    d.children(recovery_layer)
                        .child(
                            scrim()
                                .top(px(8.))
                                .left(px(8.))
                                .max_w(relative(0.8))
                                .child(dot(state_color(&state)))
                                .child(div().clip_line().child(
                                    match dev.filter(|_| shared.contains(&name.as_str())) {
                                        Some(dev) => format!("{} · {name}", dev.name),
                                        None => name.clone(),
                                    },
                                ))
                                .when(show_brand, |s| {
                                    s.when_some(dev, |s, dev| {
                                        s.child(
                                            div()
                                                .flex_none()
                                                .text_color(rgb(VIDEO_MUTED))
                                                .child(dev.vendor.label()),
                                        )
                                    })
                                })
                                .when(talk_on, |s| {
                                    s.child(
                                        div()
                                            .flex_none()
                                            .px(px(5.))
                                            .bg(rgb(DESTRUCTIVE_BG))
                                            .font_family(MONO)
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(ON_ACCENT))
                                            .child("TALK"),
                                    )
                                })
                                .when_some(
                                    match (t.playback, t.quality) {
                                        (Some(_), _) => Some("Playback"),
                                        (None, Some(q)) => Some(q.label()),
                                        (None, None) => None,
                                    },
                                    |s, lbl| {
                                        s.child(
                                            div()
                                                .flex_none()
                                                .text_color(rgb(VIDEO_MUTED))
                                                .child(lbl),
                                        )
                                    },
                                ),
                        )
                        .when_some(stats, |d, s| {
                            d.child(
                                scrim()
                                    .bottom(px(8.))
                                    .left(px(8.))
                                    .max_w(relative(0.9))
                                    .font_family(MONO)
                                    .text_color(rgb(VIDEO_MUTED))
                                    .child(div().clip_line().child(s)),
                            )
                        })
                        .when(self.ptz_tile == Some(i) && self.can_ptz(id), |d| {
                            d.child(self.render_ptz_pad(i, cx))
                        })
                        .when(t.zoom > 1 && t.image.is_some(), |d| {
                            d.child(self.render_zoom_pad(i, cx))
                        })
                        .map(|d| {
                            let edits = in_grid && !locked;
                            let pb_open = self.show_recordings && self.selected == i;
                            let insp_open = self.inspector_open && self.selected == i;
                            let compact_tile = self.grid.columns() >= 3 && !is_max;
                            let always_show_hud = selected
                                || is_max
                                || talk_on
                                || self.ptz_tile == Some(i)
                                || self.audio_tile == Some(i)
                                || pb_open
                                || insp_open;
                            d.child(
                                div()
                                    .id(("tile-hud", i))
                                    .occlude()
                                    .on_click(|_, _, cx| cx.stop_propagation())
                                    .absolute()
                                    .top(px(6.))
                                    .right(px(6.))
                                    .max_w(relative(0.94))
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .gap(px(2.))
                                    .rounded(px(RADIUS))
                                    .bg(rgba(0x000000b3))
                                    .when(!always_show_hud, |bar| {
                                        bar.invisible()
                                            .group_hover(tile_grp.clone(), |s| s.visible())
                                    })
                                    .when(can_rec, |bar| {
                                        bar.child(
                                            video_button(
                                                ("tile-pb", i),
                                                crate::assets::ICON_HISTORY,
                                                if pb_open {
                                                    "Close playback dock"
                                                } else {
                                                    "Open playback timeline"
                                                },
                                            )
                                            .when(pb_open, |b| b.bg(rgba(0xffffff26)))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                if pb_open {
                                                    this.close_recordings(window, cx);
                                                } else {
                                                    this.open_recordings(i, window, cx);
                                                }
                                            })),
                                        )
                                    })
                                    .when(!compact_tile && self.can_ptz(id), |bar| {
                                        let open = self.ptz_tile == Some(i);
                                        bar.child(
                                            video_button(
                                                ("ptz", i),
                                                crate::assets::ICON_MOVE,
                                                if open {
                                                    "Hide camera controls"
                                                } else {
                                                    "Move the camera"
                                                },
                                            )
                                            .when(open, |b| b.bg(rgba(0xffffff26)))
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.ptz_tile =
                                                        if open { None } else { Some(i) };
                                                    cx.notify();
                                                }),
                                            ),
                                        )
                                    })
                                    .when(
                                        !compact_tile
                                            && t.session.is_some()
                                            && t.playback.is_none()
                                            && self.grid != GridSize::One,
                                        |bar| {
                                            let hd = t.force_main;
                                            bar.child(
                                                div()
                                                    .id(("hd", i))
                                                    .flex_none()
                                                    .h(px(28.))
                                                    .px(px(6.))
                                                    .flex()
                                                    .items_center()
                                                    .rounded(px(RADIUS))
                                                    .cursor_pointer()
                                                    .font_family(MONO)
                                                    .text_size(px(11.))
                                                    .text_color(rgb(VIDEO_TEXT))
                                                    .when(hd, |b| b.bg(rgba(0xffffff26)))
                                                    .hover(|s| s.bg(rgba(0xffffff26)))
                                                    .tooltip(tooltip(if hd {
                                                        "Back to the lighter stream"
                                                    } else {
                                                        "Show this camera in full quality"
                                                    }))
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            cx.stop_propagation();
                                                            this.toggle_hd(i, window, cx);
                                                        },
                                                    ))
                                                    .child(if hd { "HD" } else { "SD" }),
                                            )
                                        },
                                    )
                                    .when(!compact_tile && t.image.is_some(), |bar| {
                                        let level = t.zoom.max(1);
                                        bar.child(
                                            video_button(
                                                ("zoom", i),
                                                crate::assets::ICON_ZOOM,
                                                match level {
                                                    1 => "Zoom in on the picture (2×)",
                                                    2 => "Zoom in more (4×)",
                                                    _ => "Show the whole picture",
                                                },
                                            )
                                            .when(level > 1, |b| b.bg(rgba(0xffffff26)))
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.cycle_zoom(i, cx);
                                                }),
                                            ),
                                        )
                                    })
                                    .when(!compact_tile && t.session.is_some() && t.playback.is_none() && self.app.remote().is_none(), |bar| {
                                        let on = self.audio_tile == Some(i);
                                        bar.child(
                                            video_button(
                                                ("sound", i),
                                                if on {
                                                    crate::assets::ICON_VOLUME
                                                } else {
                                                    crate::assets::ICON_VOLUME_OFF
                                                },
                                                if on {
                                                    "Turn sound off"
                                                } else {
                                                    "Turn sound on (if the camera has a microphone)"
                                                },
                                            )
                                            .when(on, |b| b.bg(rgba(0xffffff26)))
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    cx.stop_propagation();
                                                    this.toggle_sound(i, window, cx);
                                                }),
                                            ),
                                        )
                                    })
                                    .when(
                                        talk_on
                                            || (!compact_tile
                                                && t.session.is_some()
                                                && t.playback.is_none()
                                                && t.channel
                                                    .as_ref()
                                                    .is_some_and(|(id, _)| self.can_talk(id))),
                                        |bar| {
                                            bar.child(
                                                video_button(
                                                    ("talk", i),
                                                    crate::assets::ICON_MIC,
                                                    if talk_on {
                                                        "Stop talking"
                                                    } else {
                                                        "Talk through this computer's microphone (ends after 2 minutes)"
                                                    },
                                                )
                                                .when(talk_on, |b| b.bg(rgb(colors().danger)))
                                                .on_click(cx.listener(
                                                    move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.toggle_talk(i, cx);
                                                    },
                                                )),
                                            )
                                        },
                                    )
                                    .when(!compact_tile && can_snap, |bar| {
                                        bar.child(
                                            video_button(
                                                ("snapshot", i),
                                                crate::assets::ICON_CAMERA,
                                                "Save a snapshot",
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.snapshot(i, cx);
                                                }),
                                            ),
                                        )
                                    })
                                    .child(
                                        video_button(
                                            ("tile-insp", i),
                                            crate::assets::ICON_PANEL_RIGHT,
                                            if insp_open {
                                                "Hide camera inspector"
                                            } else {
                                                "Inspect camera"
                                            },
                                        )
                                        .when(insp_open, |b| b.bg(rgba(0xffffff26)))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            if insp_open {
                                                this.inspector_open = false;
                                                cx.notify();
                                            } else {
                                                this.select_tile(i, window, cx);
                                                this.inspector_open = true;
                                                cx.notify();
                                            }
                                        })),
                                    )
                                    .child(
                                        video_button(
                                            ("tile-max", i),
                                            if is_max {
                                                crate::assets::ICON_MINIMIZE
                                            } else {
                                                crate::assets::ICON_MAXIMIZE
                                            },
                                            if is_max {
                                                "Restore grid (Esc)"
                                            } else {
                                                "Focus 1×1 (double-click)"
                                            },
                                        )
                                        .when(is_max, |b| b.bg(rgba(0xffffff26)))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.toggle_maximize(i, window, cx);
                                        })),
                                    )
                                    .when(!compact_tile && edits && editing_group && global_pos > 0, |bar| {
                                        bar.child(
                                            video_button(
                                                ("tleft", i),
                                                crate::assets::ICON_ARROW_LEFT,
                                                "Move earlier",
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    cx.stop_propagation();
                                                    this.reorder_group_tile(i, -1, window, cx);
                                                }),
                                            ),
                                        )
                                    })
                                    .when(
                                        !compact_tile && edits && editing_group && global_pos + 1 < group_len,
                                        |bar| {
                                            bar.child(
                                                video_button(
                                                    ("tright", i),
                                                    crate::assets::ICON_ARROW_RIGHT,
                                                    "Move later",
                                                )
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        cx.stop_propagation();
                                                        this.reorder_group_tile(i, 1, window, cx);
                                                    },
                                                )),
                                            )
                                        },
                                    )
                                    .when(edits, |bar| {
                                        bar.child(
                                            video_button(
                                                ("close", i),
                                                crate::assets::ICON_X,
                                                if editing_group {
                                                    "Remove from location"
                                                } else {
                                                    "Close camera"
                                                },
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    cx.stop_propagation();
                                                    if editing_group {
                                                        this.remove_group_tile(i, window, cx);
                                                    } else {
                                                        if this.maximized_tile == Some(i) {
                                                            this.maximized_tile = None;
                                                        }
                                                        if this.audio_tile == Some(i) {
                                                            this.audio_tile = None;
                                                        }
                                                        if this.ptz_tile == Some(i) {
                                                            this.ptz_tile = None;
                                                        }
                                                        this.tiles[i].clear(window);
                                                        if i == this.selected {
                                                            this.show_recordings = false;
                                                            this.rec.clear_results();
                                                        }
                                                        this.persist_view();
                                                        cx.notify();
                                                    }
                                                }),
                                            ),
                                        )
                                    }),
                            )
                        })
                }
                None => d.child(
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(8.))
                        .px(px(12.))
                        .text_center()
                        .bg(rgb(VIDEO_BG))
                        .child(icon(crate::assets::ICON_VIDEO).text_color(rgb(VIDEO_MUTED)))
                        .child(
                            hint(if locked {
                                "Empty slot"
                            } else if selected {
                                "Pick a camera from the list to show it here"
                            } else {
                                "Empty"
                            })
                            .text_color(rgb(VIDEO_MUTED)),
                        ),
                ),
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{GridSize, StreamQuality, Want, stream_config};
    use chrono::{Duration, Utc};
    use vms_domain::TimeRange;

    #[test]
    fn opening_and_resuming_recordings_use_single_camera_dimensions_in_every_grid() {
        let start = Utc::now();
        let range = TimeRange::new(start, start + Duration::minutes(1)).unwrap();
        for grid in GridSize::ALL {
            for want in [Want::Play(range), Want::Resume(range)] {
                let config = stream_config(grid, want);
                assert_eq!(
                    (config.max_width, config.max_height, config.max_fps),
                    (1920, 1080, Some(25))
                );
            }
        }
        let config = stream_config(GridSize::Sixteen, Want::Live(StreamQuality::Sub));
        assert_eq!(
            (config.max_width, config.max_height, config.max_fps),
            (480, 270, Some(10))
        );
    }
}
