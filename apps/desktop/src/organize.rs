//! Camera groups, saved layouts, per-user last view and the channel editor (PRD UC-02, VMS-010).
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{CameraGroup, Channel, ChannelId, GridSize, GroupId, SavedLayout, SiteId, Vendor};

use crate::dialog::{Dialog, DialogFrame};
use crate::location_rules::{
    ActiveView, camera_matches_filter, grid_for_location, location_summary, move_member,
    toggle_device_members, toggle_member,
};
use crate::root::{Root, input};
use crate::text_input::{Edited, TextInput};
use crate::theme::*;

pub struct ChannelEditor {
    pub channel: Channel,
    pub name: Entity<TextInput>,
    pub live_path: Entity<TextInput>,
    pub sub_path: Entity<TextInput>,
}

/// Modal dialog for creating or editing a cross-brand Location (`CameraGroup`).
pub struct LocationDialog {
    pub editing: Option<GroupId>,
    pub site_id: Option<SiteId>,
    pub name: Entity<TextInput>,
    pub filter: Entity<TextInput>,
    pub vendor_filter: Option<Vendor>,
    pub selected: Vec<ChannelId>,
    pub name_error: Option<SharedString>,
    pub error: Option<SharedString>,
    pub _edits: [Subscription; 2],
}

/// Smallest grid that fits `n` cameras (capped at 4×4).
pub fn grid_for(n: usize) -> GridSize {
    grid_for_location(n)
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
                self.collapsed_groups
                    .retain(|id| self.groups.iter().any(|g| &g.id == id));
                match &self.active_view {
                    ActiveView::Group { id, .. } if !self.groups.iter().any(|g| &g.id == id) => {
                        self.active_view = ActiveView::Free;
                    }
                    ActiveView::Layout { id, .. } if !self.layouts.iter().any(|l| &l.id == id) => {
                        self.active_view = ActiveView::Free;
                    }
                    _ => {}
                }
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
        self.show_recordings = false;
        self.rec.clear_results();
        self.selected = 0;
        self.resize_grid(grid, window, cx);
        let opens: Vec<(usize, Channel)> = slots
            .iter()
            .enumerate()
            .take(grid.cells())
            .filter_map(|(i, id)| Some((i, self.find_channel(id.as_ref()?)?)))
            .collect();
        self.open_live_tiles(opens, window, cx);
        self.persist_view();
        cx.notify();
    }

    /// After sign-in: the user's last view, or the first cameras when there is none yet.
    pub fn restore_last_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.app.last_view() {
            Ok(Some(v)) => self.apply_slots(v.grid, v.slots(), window, cx),
            Ok(None) => {
                let channels = self.channels_in_sidebar_order();
                self.auto_place(&channels, window, cx);
            }
            Err(e) => self.set_status(format!("Could not restore view: {e}"), true),
        }
    }

    /// Shows the first nine of `channels` (in the order given) on the smallest grid that
    /// fits them, selects the first tile and saves the view. Does nothing without cameras.
    pub fn auto_place(
        &mut self,
        channels: &[Channel],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if channels.is_empty() {
            return;
        }
        let slots: Vec<_> = channels
            .iter()
            .take(GridSize::Nine.cells())
            .map(|c| Some(c.id.clone()))
            .collect();
        self.apply_slots(grid_for(slots.len()), &slots, window, cx);
    }

    fn selected_channel(&self) -> Option<Channel> {
        self.tiles[self.selected]
            .channel
            .as_ref()
            .and_then(|(id, _)| self.find_channel(id))
    }

    pub fn open_location_dialog(
        &mut self,
        group: Option<CameraGroup>,
        prefill_from_grid: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (editing, site_id, initial_name, selected) = match group {
            Some(g) => {
                let valid: Vec<ChannelId> = g
                    .members
                    .into_iter()
                    .filter(|id| self.find_channel(id).is_some())
                    .collect();
                (Some(g.id), g.site_id, g.name, valid)
            }
            None => {
                let mut pre = Vec::new();
                if prefill_from_grid {
                    for slot in self.tile_slots().into_iter().flatten() {
                        if !pre.contains(&slot) {
                            pre.push(slot);
                        }
                    }
                } else if let Some(ch) = self.selected_channel() {
                    pre.push(ch.id);
                }
                (None, None, String::new(), pre)
            }
        };
        let name = input(cx, "e.g. Parkiran, Lobi, Gudang", false, &initial_name);
        let filter = input(cx, "Filter by camera, device, or brand", false, "");
        let edits = [
            cx.subscribe(&name, |root, _, _: &Edited, cx| {
                if let Some(Dialog::Location(d)) = &mut root.dialog {
                    d.name_error = None;
                    d.error = None;
                    cx.notify();
                }
            }),
            cx.subscribe(&filter, |_, _, _: &Edited, cx| cx.notify()),
        ];
        self.open_dialog(
            Dialog::Location(Box::new(LocationDialog {
                editing,
                site_id,
                name,
                filter,
                vendor_filter: None,
                selected,
                name_error: None,
                error: None,
                _edits: edits,
            })),
            window,
            cx,
        );
    }

    pub fn save_location_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Location(d)) = &mut self.dialog else {
            return;
        };
        let name = text(&d.name, cx);
        let site_id = d.site_id.clone();
        let editing = d.editing.clone();
        let selected = d.selected.clone();
        let mut group = match CameraGroup::new(name, site_id) {
            Ok(g) => g,
            Err(e) => {
                d.name_error = Some(e.to_string().into());
                cx.notify();
                return;
            }
        };
        if let Some(id) = editing {
            group.id = id;
        }
        group.members = selected;
        if let Err(e) = group.validate().and_then(|_| self.app.save_group(&group)) {
            if let Some(Dialog::Location(d)) = &mut self.dialog {
                d.error = Some(e.to_string().into());
                cx.notify();
            }
            return;
        }
        let saved_id = group.id.clone();
        let saved_name = group.name.clone();
        self.close_dialog(window, cx);
        self.reload_organize();
        self.open_group(saved_id, window, cx);
        self.set_status(format!("Saved location \"{saved_name}\""), false);
        cx.notify();
    }

    pub fn delete_location_group(
        &mut self,
        id: &GroupId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_active =
            matches!(&self.active_view, ActiveView::Group { id: cur, .. } if cur == id);
        if let Err(e) = self.app.delete_group(id) {
            self.set_status(e.to_string(), true);
        } else {
            self.set_status("Location deleted", false);
        }
        self.reload_organize();
        if was_active {
            self.open_free_view(window, cx);
        }
        cx.notify();
    }

    pub fn location_dialog_frame(&self, d: &LocationDialog, cx: &mut Context<Self>) -> DialogFrame {
        let title = if d.editing.is_some() {
            "Edit location"
        } else {
            "New location"
        };
        let query = d.filter.read(cx).text();
        let mut vendors: Vec<Vendor> = Vec::new();
        for dev in &self.devices {
            if !vendors.contains(&dev.vendor) {
                vendors.push(dev.vendor);
            }
        }

        let mut selected_list = div()
            .id("loc-selected")
            .max_h(px(148.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(2.))
            .p(px(6.))
            .rounded(px(RADIUS))
            .bg(rgb(colors().bg_deep))
            .border_1()
            .border_color(hairline());
        let total_sel = d.selected.len();
        for (idx, cid) in d.selected.iter().enumerate() {
            let (cam_name, brand_meta) = match self.find_channel(cid) {
                Some(ch) => {
                    let meta_str = self
                        .device_of(cid)
                        .map(|dev| format!("{} · {}", dev.vendor.label(), dev.name))
                        .unwrap_or_default();
                    (ch.name, meta_str)
                }
                None => ("Missing camera".to_string(), String::new()),
            };
            selected_list = selected_list.child(
                div()
                    .flex_none()
                    .h(px(28.))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(RADIUS))
                    .hover(|s| s.bg(rgb(colors().raised)))
                    .child(meta(format!("#{}", idx + 1)).flex_none())
                    .child(
                        div()
                            .flex_1()
                            .clip_line()
                            .text_size(px(12.))
                            .child(cam_name),
                    )
                    .when(!brand_meta.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_none()
                                .max_w(px(160.))
                                .clip_line()
                                .text_size(px(11.))
                                .text_color(rgb(colors().muted))
                                .child(brand_meta),
                        )
                    })
                    .when(idx > 0, |row| {
                        row.child(
                            icon_button(("loc-up", idx), crate::assets::ICON_ARROW_UP, "Move up")
                                .size(px(24.))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(Dialog::Location(loc)) = &mut this.dialog {
                                        move_member(&mut loc.selected, idx, -1);
                                        cx.notify();
                                    }
                                })),
                        )
                    })
                    .when(idx + 1 < total_sel, |row| {
                        row.child(
                            icon_button(
                                ("loc-dn", idx),
                                crate::assets::ICON_ARROW_DOWN,
                                "Move down",
                            )
                            .size(px(24.))
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Some(Dialog::Location(loc)) = &mut this.dialog {
                                        move_member(&mut loc.selected, idx, 1);
                                        cx.notify();
                                    }
                                },
                            )),
                        )
                    })
                    .child(
                        icon_button(("loc-rm", idx), crate::assets::ICON_X, "Remove")
                            .size(px(24.))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(Dialog::Location(loc)) = &mut this.dialog {
                                    loc.selected.remove(idx);
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }

        let mut picker = div()
            .id("loc-picker")
            .max_h(px(240.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(8.))
            .rounded(px(RADIUS))
            .bg(rgb(colors().bg_deep))
            .border_1()
            .border_color(hairline());
        let mut any_match = false;
        for (di, dev) in self.devices.iter().enumerate() {
            let chans = self.channels.get(&dev.id).map(Vec::as_slice).unwrap_or(&[]);
            let matching: Vec<&Channel> = chans
                .iter()
                .filter(|c| {
                    camera_matches_filter(&query, d.vendor_filter, &c.name, &dev.name, dev.vendor)
                })
                .collect();
            if matching.is_empty() {
                continue;
            }
            any_match = true;
            let dev_ids: Vec<ChannelId> = matching.iter().map(|c| c.id.clone()).collect();
            let all_on = !dev_ids.is_empty() && dev_ids.iter().all(|id| d.selected.contains(id));
            let toggle_ids = dev_ids.clone();
            let mut block = div().flex_none().flex().flex_col().gap(px(2.)).child(
                div()
                    .flex_none()
                    .h(px(28.))
                    .px(px(4.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(icon(crate::assets::ICON_DEVICE))
                    .child(
                        div()
                            .flex_1()
                            .clip_line()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors().text))
                            .child(dev.name.clone()),
                    )
                    .child(hint(dev.vendor.label()).flex_none())
                    .child(
                        text_button(
                            ("loc-dev-all", di),
                            if all_on { "Clear" } else { "Select all" },
                        )
                        .text_size(px(11.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(Dialog::Location(loc)) = &mut this.dialog {
                                toggle_device_members(&mut loc.selected, &toggle_ids);
                                cx.notify();
                            }
                        })),
                    ),
            );
            for (ci, ch) in matching.iter().enumerate() {
                let cid = ch.id.clone();
                let checked = d.selected.contains(&cid);
                let row_id = SharedString::from(format!("loc-pick-{di}-{ci}"));
                block = block.child(div().flex_none().pl(px(16.)).overflow_hidden().child(
                    checkbox(row_id, ch.name.clone(), checked).on_click(cx.listener(
                        move |this, _, _, cx| {
                            if let Some(Dialog::Location(loc)) = &mut this.dialog {
                                toggle_member(&mut loc.selected, cid.clone());
                                cx.notify();
                            }
                        },
                    )),
                ));
            }
            picker = picker.child(block);
        }
        if !any_match {
            picker = picker.child(
                div()
                    .flex_none()
                    .p(px(8.))
                    .child(hint("No matching cameras")),
            );
        }

        let mut frame = DialogFrame::new(title)
            .width(560.)
            .body_id("loc-dialog-body")
            .child(
                field("Location name", d.name.clone())
                    .when_some(d.name_error.clone(), |f, e| f.child(field_error(e)))
                    .child(hint(location_summary(total_sel))),
            )
            .when(total_sel > 0, |f| {
                f.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(label(format!("Grid order ({total_sel})")))
                        .child(selected_list),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(label("Cameras from any device / brand"))
                    .child(d.filter.clone())
                    .when(vendors.len() > 1, |col| {
                        col.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(6.))
                                .child(
                                    chip("loc-v-all", "All", d.vendor_filter.is_none()).on_click(
                                        cx.listener(|this, _, _, cx| {
                                            if let Some(Dialog::Location(loc)) = &mut this.dialog {
                                                loc.vendor_filter = None;
                                                cx.notify();
                                            }
                                        }),
                                    ),
                                )
                                .children(vendors.into_iter().map(|v| {
                                    chip(
                                        SharedString::from(format!("loc-v-{}", v.as_str())),
                                        v.label(),
                                        d.vendor_filter == Some(v),
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            if let Some(Dialog::Location(loc)) = &mut this.dialog {
                                                loc.vendor_filter = Some(v);
                                                cx.notify();
                                            }
                                        },
                                    ))
                                })),
                        )
                    })
                    .child(picker),
            )
            .when_some(d.error.clone(), |f, e| f.child(field_error(e)))
            .footer_right(
                button("loc-cancel", "Cancel")
                    .on_click(cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx))),
            )
            .footer_right(primary("loc-save", "Save location").on_click(
                cx.listener(|this, _, window, cx| this.save_location_dialog(window, cx)),
            ));
        if let Some(gid) = d.editing.clone() {
            frame = frame.footer_left(danger("loc-delete", "Delete").on_click(cx.listener(
                move |this, _, window, cx| {
                    this.close_dialog(window, cx);
                    this.delete_location_group(&gid, window, cx);
                },
            )));
        }
        frame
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
            self.app.save_layout(&l, true)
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
                let mut reopen = Vec::new();
                for i in 0..self.tiles.len() {
                    let Some((id, n)) = &mut self.tiles[i].channel else {
                        continue;
                    };
                    if *id != ch.id {
                        continue;
                    }
                    *n = ch.name.clone();
                    if self.tiles[i].playback.is_none() {
                        reopen.push((i, ch.clone()));
                    }
                }
                self.open_live_tiles(reopen, window, cx);
                self.set_status(format!("Saved camera \"{}\"", ch.name), false);
            }
            Err(e) => self.set_status(e.to_string(), true),
        }
        cx.notify();
    }

    pub fn render_editor(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let ed = self.editor.as_ref()?;
        Some(
            card()
                .flex_none()
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .justify_between()
                        .gap(px(8.))
                        .child(heading("Edit camera"))
                        .child(meta(format!("Channel {}", ed.channel.index)).flex_none()),
                )
                .child(field("Label", ed.name.clone()))
                .child(field("Main stream path", ed.live_path.clone()))
                .child(field_hint(
                    "Sub stream path",
                    ed.sub_path.clone(),
                    "RTSP path only, without host or credentials",
                ))
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(primary("save-ch", "Save").flex_1().on_click(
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

    pub fn render_locations_sidebar(&self, q: &str, cx: &mut Context<Self>) -> Div {
        let admin = self.perms.manage_device;
        let on_screen: Vec<_> = self
            .tiles
            .iter()
            .filter_map(|t| t.channel.as_ref().map(|(id, _)| id.clone()))
            .collect();
        let hit = |s: &str| q.is_empty() || s.to_lowercase().contains(q);
        let section = |title: &'static str| {
            div()
                .h(px(24.))
                .mt(px(12.))
                .px(px(8.))
                .flex()
                .items_center()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors().text_2))
                .child(title)
        };
        let mut out = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(4.))
            .when(admin, |d| {
                d.child(
                    div().px(px(4.)).pb(px(4.)).child(
                        icon_label_button("new-loc-side", crate::assets::ICON_PLUS, "New location")
                            .w_full()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_location_dialog(None, false, window, cx)
                            })),
                    ),
                )
            });
        let mut any_loc = false;
        for (i, g) in self.groups.iter().enumerate() {
            let group_hit = hit(&g.name);
            // The brand only tells cameras apart where a location mixes brands.
            let mixed = {
                let mut vendors = g
                    .members
                    .iter()
                    .filter_map(|cid| self.device_of(cid))
                    .map(|d| d.vendor);
                vendors
                    .next()
                    .is_some_and(|first| vendors.any(|v| v != first))
            };
            let members: Vec<(Channel, Option<String>)> = g
                .members
                .iter()
                .filter_map(|cid| {
                    let ch = self.find_channel(cid)?;
                    let brand = self.device_of(cid).map(|d| d.vendor.label().to_string());
                    let dev_name = self.device_of(cid).map(|d| d.name.as_str()).unwrap_or("");
                    if group_hit
                        || hit(&ch.name)
                        || hit(dev_name)
                        || brand.as_deref().is_some_and(hit)
                    {
                        Some((ch, brand.filter(|_| mixed)))
                    } else {
                        None
                    }
                })
                .collect();
            if !q.is_empty() && !group_hit && members.is_empty() {
                continue;
            }
            any_loc = true;
            let active = matches!(&self.active_view, ActiveView::Group { id, .. } if *id == g.id);
            let collapsed = q.is_empty() && self.collapsed_groups.contains(&g.id);
            let gid_toggle = g.id.clone();
            let gid_open = g.id.clone();
            let gid_del = g.id.clone();
            let g_edit = g.clone();
            let hover_group = SharedString::from(format!("loc-{}", g.id));
            out = out.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .child(
                        icon_button(
                            ("loc-col", i),
                            if collapsed {
                                crate::assets::ICON_CHEVRON_RIGHT
                            } else {
                                crate::assets::ICON_CHEVRON_DOWN
                            },
                            if collapsed { "Expand" } else { "Collapse" },
                        )
                        .size(px(24.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.collapsed_groups.remove(&gid_toggle) {
                                this.collapsed_groups.insert(gid_toggle.clone());
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        row(("group", i))
                            .group(hover_group.clone())
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .pr(px(2.))
                            .when(active, |r| r.bg(rgb(colors().selected)))
                            .child(div().flex_1().clip_line().child(g.name.clone()))
                            .child(hint(g.members.len().to_string()).flex_none().pr(px(6.)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_group(gid_open.clone(), window, cx)
                            }))
                            // Edit and Delete show while the row is hovered, over the count.
                            .when(admin, |r| {
                                r.child(Self::action_overlay(
                                    hover_group,
                                    false,
                                    colors().raised,
                                    2.,
                                    Self::row_actions(colors().raised)
                                        .child(
                                            icon_button(
                                                ("gedit", i),
                                                crate::assets::ICON_PENCIL,
                                                "Edit location",
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    cx.stop_propagation();
                                                    this.open_location_dialog(
                                                        Some(g_edit.clone()),
                                                        false,
                                                        window,
                                                        cx,
                                                    )
                                                }),
                                            ),
                                        )
                                        .child(
                                            icon_button(
                                                ("gdel", i),
                                                crate::assets::ICON_TRASH,
                                                "Delete location",
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    cx.stop_propagation();
                                                    this.delete_location_group(&gid_del, window, cx)
                                                }),
                                            ),
                                        ),
                                ))
                            }),
                    ),
            );
            if !collapsed {
                for (ci, (ch, brand)) in members.into_iter().enumerate() {
                    let c = ch.clone();
                    let shown_now = on_screen.contains(&ch.id);
                    out = out.child(
                        row(("loc-ch", i * 1000 + ci))
                            .pl(px(32.))
                            .pr(px(6.))
                            .child(
                                icon(crate::assets::ICON_VIDEO).text_color(rgb(if shown_now {
                                    colors().accent_ink
                                } else {
                                    colors().muted
                                })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .clip_line()
                                    .text_color(rgb(if shown_now {
                                        colors().text
                                    } else {
                                        colors().text_2
                                    }))
                                    .child(ch.name.clone()),
                            )
                            .when_some(brand, |r, b| {
                                r.child(
                                    div()
                                        .flex_none()
                                        .text_size(px(11.))
                                        .text_color(rgb(colors().muted))
                                        .child(b),
                                )
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.assign_channel(&c, window, cx)
                            })),
                    );
                }
            }
        }
        if !any_loc {
            out = out.child(div().px(px(8.)).py(px(4.)).child(hint(if q.is_empty() {
                if admin {
                    "Create a location to group cameras from Hikvision, Dahua & EZVIZ in one fixed grid"
                } else {
                    "No locations yet"
                }
            } else {
                "No locations match"
            })));
        }

        let manage_shared = self.app.can_connect_devices();
        out = out.child(section("Saved layouts")).child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .px(px(8.))
                .pb(px(4.))
                .child(self.layout_name.clone())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().when(manage_shared, |d| {
                            d.child(
                                checkbox("layout-shared", "Shared", self.layout_shared).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.layout_shared = !this.layout_shared;
                                        cx.notify();
                                    }),
                                ),
                            )
                        }))
                        .child(
                            button("save-layout", "Save view")
                                .on_click(cx.listener(|this, _, _, cx| this.save_layout(cx))),
                        ),
                ),
        );
        for (i, l) in self.layouts.iter().enumerate() {
            if !hit(&l.name) {
                continue;
            }
            out = out.child(self.render_layout_row(i, l, manage_shared, cx));
        }
        out
    }

    fn render_layout_row(
        &self,
        i: usize,
        l: &SavedLayout,
        admin: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        // Anyone may delete their own layouts; shared ones need device management.
        let deletable = admin || l.owner.is_some();
        let lid_open = l.id.clone();
        let lid_del = l.id.clone();
        let grid_icon = match l.grid {
            GridSize::One => crate::assets::ICON_GRID_1,
            GridSize::Four => crate::assets::ICON_GRID_4,
            GridSize::Nine => crate::assets::ICON_GRID_9,
            GridSize::Sixteen => crate::assets::ICON_GRID_16,
        };
        div()
            .flex()
            .items_center()
            .gap(px(2.))
            .child(
                row(("layout", i))
                    .flex_1()
                    .min_w_0()
                    .child(icon(grid_icon))
                    .child(div().flex_1().clip_line().child(l.name.clone()))
                    .when(l.owner.is_none(), |d| d.child(hint("Shared").flex_none()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_layout(lid_open.clone(), window, cx)
                    })),
            )
            .when(deletable, |d| {
                d.child(
                    icon_button(("ldel", i), crate::assets::ICON_X, "Delete layout").on_click(
                        cx.listener(move |this, _, window, cx| {
                            let was_active = matches!(&this.active_view, ActiveView::Layout { id, .. } if *id == lid_del);
                            if let Err(e) = this.app.delete_layout(&lid_del) {
                                this.set_status(e.to_string(), true);
                            }
                            this.reload_organize();
                            if was_active {
                                this.open_free_view(window, cx);
                            }
                            cx.notify();
                        }),
                    ),
                )
            })
    }
}
