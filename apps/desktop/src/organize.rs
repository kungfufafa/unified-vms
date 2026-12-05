//! Camera groups, saved layouts, per-user last view and the channel editor (PRD UC-02, VMS-010).
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{CameraGroup, Channel, ChannelId, GridSize, SavedLayout, SiteId};

use crate::root::Root;
use crate::text_input::TextInput;
use crate::theme::*;

pub struct ChannelEditor {
    pub channel: Channel,
    pub name: Entity<TextInput>,
    pub live_path: Entity<TextInput>,
    pub sub_path: Entity<TextInput>,
}

/// Smallest grid that fits `n` cameras (capped at 3x3).
pub fn grid_for(n: usize) -> GridSize {
    GridSize::ALL
        .into_iter()
        .find(|g| g.cells() >= n)
        .unwrap_or(GridSize::Nine)
}

fn text(e: &Entity<TextInput>, cx: &Context<Root>) -> String {
    e.read(cx).text().trim().to_string()
}

impl Root {
    pub fn tile_slots(&self) -> Vec<Option<ChannelId>> {
        self.tiles
            .iter()
            .map(|t| t.channel.as_ref().map(|(id, _)| id.clone()))
            .collect()
    }

    /// Auto-save the grid so it is restored after the next sign-in.
    pub fn persist_view(&mut self) {
        if let Err(e) = self.app.save_last_view(self.grid, &self.tile_slots()) {
            self.set_status(format!("Could not save view: {e}"), true);
        }
    }

    pub fn reload_organize(&mut self) {
        match (self.app.groups(), self.app.layouts()) {
            (Ok(g), Ok(l)) => {
                self.groups = g;
                self.layouts = l;
            }
            (Err(e), _) | (_, Err(e)) => {
                self.set_status(format!("Failed to load groups: {e}"), true)
            }
        }
    }

    /// Replace the grid with `slots`, opening each camera at the grid's stream quality.
    pub fn apply_slots(
        &mut self,
        grid: GridSize,
        slots: &[Option<ChannelId>],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for t in &mut self.tiles {
            t.clear(window);
        }
        self.rec.spans.clear();
        self.rec.note = None;
        self.selected = 0;
        self.set_grid(grid, window, cx);
        for (i, id) in slots.iter().enumerate().take(grid.cells()) {
            if let Some(ch) = id.as_ref().and_then(|id| self.find_channel(id)) {
                self.open_live(i, &ch, window, cx);
            }
        }
        self.persist_view();
        cx.notify();
    }

    pub fn restore_last_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.app.last_view() {
            Ok(Some(v)) => self.apply_slots(v.grid, v.slots(), window, cx),
            Ok(None) => {}
            Err(e) => self.set_status(format!("Could not restore view: {e}"), true),
        }
    }

    fn selected_channel(&self) -> Option<Channel> {
        self.tiles[self.selected]
            .channel
            .as_ref()
            .and_then(|(id, _)| self.find_channel(id))
    }

    fn site_of(&self, ch: &Channel) -> Option<SiteId> {
        self.devices
            .iter()
            .find(|d| d.id == ch.device_id)
            .map(|d| d.site_id.clone())
    }

    fn create_group(&mut self, cx: &mut Context<Self>) {
        let name = text(&self.group_name, cx);
        let selected = self.selected_channel();
        let result = CameraGroup::new(name, selected.as_ref().and_then(|c| self.site_of(c)))
            .and_then(|mut g| {
                if let Some(c) = &selected {
                    g.add(c.id.clone());
                }
                self.app.save_group(&g)
            });
        match result {
            Ok(()) => {
                self.group_name.update(cx, |t, cx| t.set_text("", cx));
                self.set_status("Group created", false);
            }
            Err(e) => self.set_status(e.to_string(), true),
        }
        self.reload_organize();
        cx.notify();
    }

    fn edit_group(&mut self, idx: usize, add: bool, cx: &mut Context<Self>) {
        let (Some(mut g), Some(ch)) = (self.groups.get(idx).cloned(), self.selected_channel())
        else {
            self.set_status("Select a tile showing a camera first.", true);
            cx.notify();
            return;
        };
        if add {
            g.add(ch.id.clone());
        } else {
            g.remove(&ch.id);
        }
        if let Err(e) = self.app.save_group(&g) {
            self.set_status(e.to_string(), true);
        }
        self.reload_organize();
        cx.notify();
    }

    fn save_layout(&mut self, cx: &mut Context<Self>) {
        let name = text(&self.layout_name, cx);
        let result = SavedLayout::new(name, None, self.grid).and_then(|mut l| {
            if !self.layout_shared {
                l.owner = self.app.current_user().map(|u| u.id);
            }
            for (i, c) in self.tile_slots().into_iter().enumerate() {
                l.set_slot(i, c)?;
            }
            self.app.save_layout(&l)
        });
        match result {
            Ok(()) => {
                self.layout_name.update(cx, |t, cx| t.set_text("", cx));
                self.set_status("Layout saved", false);
            }
            Err(e) => self.set_status(e.to_string(), true),
        }
        self.reload_organize();
        cx.notify();
    }

    pub fn open_editor(&mut self, ch: Channel, cx: &mut Context<Self>) {
        let mk = |cx: &mut Context<Self>, placeholder: &str, value: &str| {
            let (p, v) = (placeholder.to_string(), value.to_string());
            cx.new(move |cx| {
                let mut t = TextInput::new(cx, p, false);
                t.set_text(v, cx);
                t
            })
        };
        let name = mk(cx, "camera label", &ch.name);
        let live_path = mk(
            cx,
            "/path?query (optional)",
            ch.live_path_override.as_deref().unwrap_or(""),
        );
        let sub_path = mk(
            cx,
            "/path?query (optional)",
            ch.sub_path_override.as_deref().unwrap_or(""),
        );
        self.editor = Some(ChannelEditor {
            channel: ch,
            name,
            live_path,
            sub_path,
        });
        cx.notify();
    }

    fn save_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ed) = &self.editor else { return };
        let mut ch = ed.channel.clone();
        ch.name = text(&ed.name, cx);
        let opt = |s: String| (!s.is_empty()).then_some(s);
        ch.live_path_override = opt(text(&ed.live_path, cx));
        ch.sub_path_override = opt(text(&ed.sub_path, cx));
        match self.app.save_channel(&ch) {
            Ok(()) => {
                self.editor = None;
                self.reload();
                // Reopen live tiles so a changed stream path takes effect.
                for i in 0..self.tiles.len() {
                    let Some((id, n)) = &mut self.tiles[i].channel else {
                        continue;
                    };
                    if *id != ch.id {
                        continue;
                    }
                    *n = ch.name.clone();
                    if self.tiles[i].playback.is_none() {
                        self.open_live(i, &ch, window, cx);
                    }
                }
                self.set_status(format!("Saved camera \"{}\"", ch.name), false);
            }
            Err(e) => self.set_status(e.to_string(), true),
        }
        cx.notify();
    }

    pub fn render_editor(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let ed = self.editor.as_ref()?;
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(rgb(BORDER))
                .child(heading(format!("CAMERA · channel {}", ed.channel.index)))
                .child(field("Label", ed.name.clone()))
                .child(field(
                    "Main stream RTSP path (no host/credentials)",
                    ed.live_path.clone(),
                ))
                .child(field("Sub stream RTSP path", ed.sub_path.clone()))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(primary("save-ch", "Save").on_click(
                            cx.listener(|this, _, window, cx| this.save_editor(window, cx)),
                        ))
                        .child(button("cancel-ch", "Cancel").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.editor = None;
                                cx.notify();
                            },
                        ))),
                ),
        )
    }

    pub fn render_organize(&self, cx: &mut Context<Self>) -> Div {
        let mut out = div()
            .flex()
            .flex_col()
            .gap_1()
            .mt_3()
            .child(heading("GROUPS"))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(div().flex_1().child(self.group_name.clone()))
                    .child(
                        button("add-group", "+ Group")
                            .on_click(cx.listener(|this, _, _, cx| this.create_group(cx))),
                    ),
            );
        for (i, g) in self.groups.iter().enumerate() {
            out = out.child(self.render_group_row(i, g, cx));
        }
        out = out.child(div().mt_2().child(heading("LAYOUTS"))).child(
            div()
                .flex()
                .gap_1()
                .child(div().flex_1().child(self.layout_name.clone()))
                .child(
                    toggle("layout-shared", "Shared", self.layout_shared).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.layout_shared = !this.layout_shared;
                            cx.notify();
                        },
                    )),
                )
                .child(
                    button("save-layout", "Save view")
                        .on_click(cx.listener(|this, _, _, cx| this.save_layout(cx))),
                ),
        );
        for (i, l) in self.layouts.iter().enumerate() {
            out = out.child(self.render_layout_row(i, l, cx));
        }
        out.when(self.groups.is_empty() && self.layouts.is_empty(), |d| {
            d.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("Select a camera tile, then create a group or save the view."),
            )
        })
    }

    fn render_group_row(&self, i: usize, g: &CameraGroup, cx: &mut Context<Self>) -> Div {
        let members = g.members.clone();
        let gid = g.id.clone();
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .id(("group", i))
                    .flex_1()
                    .text_sm()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0x252a33)))
                    .child(format!("{} ({})", g.name, g.members.len()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let slots: Vec<_> = members.iter().cloned().map(Some).collect();
                        this.apply_slots(grid_for(slots.len()), &slots, window, cx)
                    })),
            )
            .child(
                button(("gadd", i), "+")
                    .on_click(cx.listener(move |this, _, _, cx| this.edit_group(i, true, cx))),
            )
            .child(
                button(("grm", i), "-")
                    .on_click(cx.listener(move |this, _, _, cx| this.edit_group(i, false, cx))),
            )
            .child(
                button(("gdel", i), "x").on_click(cx.listener(move |this, _, _, cx| {
                    if let Err(e) = this.app.delete_group(&gid) {
                        this.set_status(e.to_string(), true);
                    }
                    this.reload_organize();
                    cx.notify();
                })),
            )
    }

    fn render_layout_row(&self, i: usize, l: &SavedLayout, cx: &mut Context<Self>) -> Div {
        let (grid, slots, lid) = (l.grid, l.slots().to_vec(), l.id.clone());
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .id(("layout", i))
                    .flex_1()
                    .text_sm()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0x252a33)))
                    .child(format!(
                        "{} · {} tiles{}",
                        l.name,
                        l.grid.cells(),
                        if l.owner.is_none() { " · shared" } else { "" }
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.apply_slots(grid, &slots, window, cx)
                    })),
            )
            .child(
                button(("ldel", i), "x").on_click(cx.listener(move |this, _, _, cx| {
                    if let Err(e) = this.app.delete_layout(&lid) {
                        this.set_status(e.to_string(), true);
                    }
                    this.reload_organize();
                    cx.notify();
                })),
            )
    }
}
