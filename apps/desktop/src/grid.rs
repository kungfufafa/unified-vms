use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{Channel, GridSize, SessionState, StreamQuality};
use vms_media::LiveConfig;

use crate::root::Root;
use crate::theme::*;
use crate::tile::Tile;

fn state_color(s: &SessionState) -> u32 {
    match s {
        SessionState::Playing => OK,
        SessionState::Offline { .. } => DANGER,
        SessionState::Idle | SessionState::Ended | SessionState::Paused => MUTED,
        _ => WARN,
    }
}

impl Root {
    pub fn live_config(&self) -> LiveConfig {
        let (w, h, fps) = match self.grid {
            GridSize::One => (1920, 1080, 25),
            GridSize::Four => (960, 540, 15),
            GridSize::Nine => (640, 360, 12),
        };
        LiveConfig {
            max_width: w,
            max_height: h,
            max_fps: Some(fps),
            ..LiveConfig::default()
        }
    }

    /// Single view uses the main stream; multi-tile grids prefer the sub-stream (PRD §4.6).
    pub fn open_live(
        &mut self,
        idx: usize,
        ch: &Channel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let want = if self.grid == GridSize::One {
            StreamQuality::Main
        } else {
            StreamQuality::Sub
        };
        let d = self.app.live_stream(&ch.id, want).or_else(|e| match want {
            StreamQuality::Sub => self.app.live_stream(&ch.id, StreamQuality::Main),
            StreamQuality::Main => Err(e),
        });
        match d {
            Ok(d) => {
                let cfg = self.live_config();
                self.tiles[idx].start((ch.id.clone(), ch.name.clone()), d, cfg, window);
            }
            // Recording-only grants: bind the camera without live video so playback works.
            Err(vms_domain::VmsError::PermissionDenied { .. })
                if self
                    .app
                    .authorize_quiet(&ch.id, vms_domain::Action::ViewRecording) =>
            {
                self.tiles[idx].stop(window);
                self.tiles[idx].channel = Some((ch.id.clone(), ch.name.clone()));
                self.set_status(
                    format!("{}: recordings only (no live permission)", ch.name),
                    false,
                );
            }
            // Keep the assignment (and the saved view) even when the stream can't open yet.
            Err(e) => {
                self.tiles[idx].stop(window);
                self.tiles[idx].channel = Some((ch.id.clone(), ch.name.clone()));
                self.set_status(format!("{}: {e}", ch.name), true);
            }
        }
        cx.notify();
    }

    pub fn find_channel(&self, id: &vms_domain::ChannelId) -> Option<Channel> {
        self.channels
            .values()
            .flatten()
            .find(|c| &c.id == id)
            .cloned()
    }

    pub fn assign_channel(&mut self, ch: &Channel, window: &mut Window, cx: &mut Context<Self>) {
        let idx = if self.tiles[self.selected].channel.is_none() {
            self.selected
        } else {
            self.tiles
                .iter()
                .position(|t| t.channel.is_none())
                .unwrap_or(self.selected)
        };
        self.rec.spans.clear();
        self.rec.note = None;
        self.selected = idx;
        self.open_live(idx, ch, window, cx);
        self.persist_view();
    }

    pub fn set_grid(&mut self, g: GridSize, window: &mut Window, cx: &mut Context<Self>) {
        self.grid = g;
        while self.tiles.len() > g.cells() {
            if let Some(mut t) = self.tiles.pop() {
                t.clear(window);
            }
        }
        self.tiles.resize_with(g.cells(), Tile::default);
        self.selected = self.selected.min(g.cells() - 1);
        for i in 0..self.tiles.len() {
            let live = self.tiles[i].playback.is_none();
            if let Some(ch) = self.tiles[i]
                .channel
                .clone()
                .and_then(|(id, _)| self.find_channel(&id))
                && live
            {
                self.open_live(i, &ch, window, cx);
            }
        }
        self.persist_view();
        cx.notify();
    }

    pub fn render_grid(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let cols = self.grid.columns();
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .h_full()
            .p_1()
            .flex()
            .flex_col()
            .gap_1()
            .children((0..cols).map(|r| {
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .flex()
                    .gap_1()
                    .children((0..cols).map(|c| self.render_tile(r * cols + c, cx)))
            }))
    }

    fn render_tile(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = &self.tiles[i];
        let state = t.state();
        let caption: SharedString = match (&t.channel, t.playback) {
            (Some((_, n)), Some(_)) => format!("{n} · PLAYBACK").into(),
            (Some((_, n)), None) => {
                format!("{n} · {}", t.quality.map(|q| q.label()).unwrap_or("")).into()
            }
            (None, _) => "Empty — pick a camera on the left".into(),
        };
        let badge = t.session.as_ref().map(|s| s.stats()).map(|st| {
            format!(
                "{} · {}x{} · {:.0} fps",
                state.label(),
                st.width,
                st.height,
                st.fps
            )
        });
        let overlay = || {
            div()
                .absolute()
                .px_2()
                .rounded_sm()
                .bg(rgba(0x000000aa))
                .text_xs()
        };
        div()
            .id(("tile", i))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(0x000000))
            .border_2()
            .border_color(rgb(if i == self.selected { ACCENT } else { BORDER }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = i;
                cx.notify();
            }))
            .when_some(t.image.clone(), |d, image| {
                d.child(
                    img(ImageSource::Render(image))
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                )
            })
            .child(overlay().top_1().left_1().child(caption))
            .when_some(badge, |d, b| {
                d.child(
                    overlay()
                        .bottom_1()
                        .left_1()
                        .text_color(rgb(state_color(&state)))
                        .child(b),
                )
            })
            .when(t.channel.is_some(), |d| {
                d.child(div().absolute().top_1().right_1().child(
                    button(("close", i), "x").on_click(cx.listener(move |this, _, window, cx| {
                        this.tiles[i].clear(window);
                        this.persist_view();
                        cx.notify();
                    })),
                ))
            })
            .into_any_element()
    }
}
