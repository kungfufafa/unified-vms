//! `⌘K` Command Palette (`03.7`) and `?` Keyboard Shortcuts reference modal (`03.8`).
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::dialog::{Dialog, DialogFrame};
use crate::root::{Page, Root, input};
use crate::theme::*;

actions!(
    workspace,
    [
        OpenPalette,
        CloseOverlay,
        OpenShortcuts,
        PaletteConfirm,
        PaletteNext,
        PalettePrev
    ]
);

/// Registers workspace-level hotkeys (`Cmd/Ctrl+K` palette, `?` shortcuts, palette navigation, and `Esc` dismiss).
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("secondary-k", OpenPalette, None),
        KeyBinding::new("?", OpenShortcuts, Some("Workspace")),
        KeyBinding::new("escape", CloseOverlay, Some("Workspace")),
        KeyBinding::new("escape", CloseOverlay, Some("Palette")),
        KeyBinding::new("escape", CloseOverlay, Some("Palette > TextInput")),
        KeyBinding::new("enter", PaletteConfirm, Some("Palette > TextInput")),
        KeyBinding::new("down", PaletteNext, Some("Palette > TextInput")),
        KeyBinding::new("up", PalettePrev, Some("Palette > TextInput")),
    ]);
}

pub struct PaletteState {
    pub open: bool,
    pub query: Entity<crate::text_input::TextInput>,
    pub selected: usize,
}

impl PaletteState {
    pub fn new(cx: &mut Context<Root>) -> Self {
        let query = input(cx, "Jump to camera, site, device, or action…", false, "");
        cx.subscribe(&query, |root, _, _: &crate::text_input::Edited, cx| {
            root.palette.selected = 0;
            cx.notify();
        })
        .detach();
        Self {
            open: false,
            query,
            selected: 0,
        }
    }
}

/// Multi-token case-insensitive matching across item label and secondary metadata.
pub fn palette_matches(query: &str, title: &str, subtitle: &str) -> bool {
    let hay = format!("{title} {subtitle}").to_lowercase();
    query
        .split_whitespace()
        .all(|tok| hay.contains(&tok.to_lowercase()))
}

enum PaletteTarget {
    Channel(vms_domain::Channel),
    Group(vms_domain::GroupId),
    Layout(vms_domain::LayoutId),
    Device(vms_domain::DeviceId),
    Page(Page),
    AddDevice,
    ToggleTheme,
    Shortcuts,
}

impl Root {
    pub fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != crate::root::Screen::Main || self.dialog.is_some() {
            return;
        }
        self.account_menu_open = false;
        self.palette.open = true;
        self.palette.selected = 0;
        self.palette.query.update(cx, |t, cx| t.set_text("", cx));
        window.focus(&self.palette.query.focus_handle(cx));
        cx.notify();
    }

    pub fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.open {
            self.palette.open = false;
            self.palette.selected = 0;
            if self.screen == crate::root::Screen::Main {
                window.focus(&self.workspace_focus);
            } else {
                window.blur();
            }
            cx.notify();
        }
    }

    pub fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            self.cancel_dialog(window, cx);
        } else if self.palette.open {
            self.close_palette(window, cx);
        } else if self.account_menu_open {
            self.account_menu_open = false;
            cx.notify();
        } else if self.attention_open {
            self.attention_open = false;
            cx.notify();
        } else if self.maximized_tile.is_some() {
            self.maximized_tile = None;
            cx.notify();
        }
    }

    pub fn open_shortcuts_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != crate::root::Screen::Main || self.dialog.is_some() {
            return;
        }
        self.account_menu_open = false;
        self.palette.open = false;
        self.open_dialog(Dialog::Shortcuts, window, cx);
    }

    pub fn shortcuts_dialog_frame(&self, cx: &mut Context<Self>) -> DialogFrame {
        let row = |keys: &'static str, desc: &'static str| {
            div()
                .py(px(6.))
                .border_b_1()
                .border_color(hairline())
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.5))
                        .text_color(rgb(colors().text))
                        .child(desc),
                )
                .child(
                    div()
                        .flex_none()
                        .px(px(7.))
                        .py(px(2.))
                        .bg(rgb(colors().raised))
                        .border_1()
                        .border_color(hairline())
                        .font_family(MONO)
                        .text_size(px(11.))
                        .text_color(rgb(colors().text_2))
                        .child(keys),
                )
        };
        DialogFrame::new("Keyboard shortcuts")
            .width(560.)
            .body_id("shortcuts-dialog")
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(row("⌘K / Ctrl+K", "Open quick jump command palette"))
                    .child(row(
                        "Double-click tile",
                        "Maximize / restore 1×1 camera focus",
                    ))
                    .child(row(
                        "Click tile",
                        "Select camera (switches Playback if open)",
                    ))
                    .child(row("Enter", "Submit sign-in or confirm active dialog"))
                    .child(row(
                        "Tab / Shift+Tab",
                        "Move focus cleanly across form controls",
                    ))
                    .child(row(
                        "Esc",
                        "Close palette, menu, attention drawer, or 1×1 focus",
                    )),
            )
            .footer_right(
                primary("shortcuts-done", "Done")
                    .on_click(cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx))),
            )
    }

    fn palette_items(&self, cx: &App) -> Vec<(&'static str, String, String, PaletteTarget)> {
        let q = self.palette.query.read(cx).text();
        let mut items: Vec<(&'static str, String, String, PaletteTarget)> = Vec::new();
        for ch in self.channels_in_sidebar_order() {
            let dev_name = self
                .device_of(&ch.id)
                .map(|d| d.name.clone())
                .unwrap_or_default();
            if palette_matches(&q, &ch.name, &dev_name) {
                items.push((
                    crate::assets::ICON_VIDEO,
                    ch.name.clone(),
                    dev_name,
                    PaletteTarget::Channel(ch),
                ));
            }
            if items.len() >= 10 {
                break;
            }
        }
        for g in &self.groups {
            if palette_matches(&q, &g.name, "Location") {
                items.push((
                    crate::assets::ICON_GROUP,
                    g.name.clone(),
                    format!("Location · {} cams", g.members.len()),
                    PaletteTarget::Group(g.id.clone()),
                ));
            }
        }
        for l in &self.layouts {
            if palette_matches(&q, &l.name, "Layout") {
                items.push((
                    crate::assets::ICON_GRID_4,
                    l.name.clone(),
                    "Saved layout".into(),
                    PaletteTarget::Layout(l.id.clone()),
                ));
            }
        }
        if self.perms.manage_device {
            for d in &self.devices {
                if palette_matches(&q, &d.name, &d.host) {
                    items.push((
                        crate::assets::ICON_DEVICE,
                        d.name.clone(),
                        format!("Edit {} · {}", d.vendor.label(), d.host),
                        PaletteTarget::Device(d.id.clone()),
                    ));
                }
            }
        }
        let mut actions_list: Vec<(&'static str, &'static str, &'static str, PaletteTarget)> = vec![
            (
                crate::assets::ICON_VIDEO,
                "Live monitoring wall",
                "Workspace page",
                PaletteTarget::Page(Page::Live),
            ),
            (
                crate::assets::ICON_BELL,
                "Events & live alarms",
                "Workspace page",
                PaletteTarget::Page(Page::Events),
            ),
            (
                crate::assets::ICON_SETTINGS,
                "System settings & .uvms",
                "Backups, updates & theme",
                PaletteTarget::Page(Page::Settings),
            ),
            (
                crate::assets::ICON_SUN,
                "Toggle Dark / Light theme",
                "Switch appearance",
                PaletteTarget::ToggleTheme,
            ),
            (
                crate::assets::ICON_KEYBOARD,
                "Keyboard shortcuts",
                "Quick reference",
                PaletteTarget::Shortcuts,
            ),
        ];
        if self.app.can_connect_devices() {
            actions_list.push((
                crate::assets::ICON_DEVICE,
                "Fleet & devices hub",
                "Check all & health",
                PaletteTarget::Page(Page::Fleet),
            ));
            actions_list.push((
                crate::assets::ICON_PLUS,
                "Add camera or NVR",
                "3-step connection wizard",
                PaletteTarget::AddDevice,
            ));
        }
        if self.perms.manage_users {
            actions_list.push((
                crate::assets::ICON_USERS,
                "Users & permissions",
                "Roles & site grants",
                PaletteTarget::Page(Page::Users),
            ));
        }
        if self.perms.view_audit {
            actions_list.push((
                crate::assets::ICON_AUDIT,
                "Audit log & SHA-256 chain",
                "Verify & export CSV",
                PaletteTarget::Page(Page::Audit),
            ));
        }
        for (ic_path, title, sub, target) in actions_list {
            if palette_matches(&q, title, sub) {
                items.push((ic_path, title.into(), sub.into(), target));
            }
        }
        items.truncate(12);
        items
    }

    pub fn render_palette(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if !self.palette.open {
            return None;
        }
        let items = self.palette_items(cx);
        let sel = if items.is_empty() {
            0
        } else {
            self.palette.selected.min(items.len() - 1)
        };

        Some(
            div()
                .id("palette-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .bg(rgba(0x05080d99))
                .flex()
                .items_start()
                .justify_center()
                .pt(px(92.))
                .px(px(16.))
                .pb(px(24.))
                .on_click(cx.listener(|this, _, window, cx| this.close_palette(window, cx)))
                .child(
                    div()
                        .id("palette-card")
                        .debug_selector(|| "palette-card".into())
                        .key_context("Palette")
                        .on_action(cx.listener(|this, _: &PaletteConfirm, window, cx| {
                            let items = this.palette_items(cx);
                            if !items.is_empty() {
                                let idx = this.palette.selected.min(items.len() - 1);
                                this.execute_palette_target(&items[idx].3, window, cx);
                            }
                        }))
                        .on_action(cx.listener(|this, _: &PaletteNext, _, cx| {
                            let len = this.palette_items(cx).len();
                            if len > 0 {
                                this.palette.selected = (this.palette.selected + 1) % len;
                                cx.notify();
                            }
                        }))
                        .on_action(cx.listener(|this, _: &PalettePrev, _, cx| {
                            let len = this.palette_items(cx).len();
                            if len > 0 {
                                this.palette.selected = if this.palette.selected == 0 {
                                    len - 1
                                } else {
                                    this.palette.selected - 1
                                };
                                cx.notify();
                            }
                        }))
                        .occlude()
                        .w(px(580.))
                        .max_w_full()
                        .max_h(px(480.))
                        .bg(rgb(colors().card))
                        .border_1()
                        .border_color(hairline())
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .p(px(12.))
                                .border_b_1()
                                .border_color(hairline())
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(icon(crate::assets::ICON_SEARCH))
                                .child(div().flex_1().min_w_0().child(self.palette.query.clone()))
                                .child(meta("ESC")),
                        )
                        .child(
                            div()
                                .id("palette-list")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .p(px(6.))
                                .when(items.is_empty(), |d| {
                                    d.child(
                                        div().p(px(16.)).child(hint(
                                            "No matching cameras, devices, or commands",
                                        )),
                                    )
                                })
                                .children(items.into_iter().enumerate().map(
                                    |(i, (ic_path, title, sub, target))| {
                                        div()
                                            .id(("pal-item", i))
                                            .flex_none()
                                            .overflow_hidden()
                                            .h(px(36.))
                                            .px(px(10.))
                                            .flex()
                                            .items_center()
                                            .gap(px(10.))
                                            .cursor_pointer()
                                            .when(i == sel, |d| d.bg(rgb(colors().selected)))
                                            .hover(|s| s.bg(rgb(colors().hover)))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.execute_palette_target(&target, window, cx)
                                            }))
                                            .child(icon(ic_path))
                                            .child(
                                                div()
                                                    .max_w(px(310.))
                                                    .clip_line()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(title),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .clip_line()
                                                    .text_size(px(12.))
                                                    .text_color(rgb(colors().muted))
                                                    .child(sub),
                                            )
                                    },
                                )),
                        ),
                ),
        )
    }

    fn execute_palette_target(
        &mut self,
        target: &PaletteTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_palette(window, cx);
        match target {
            PaletteTarget::Channel(ch) => {
                self.switch_page(Page::Live, window, cx);
                self.assign_channel(ch, window, cx);
            }
            PaletteTarget::Group(gid) => {
                self.switch_page(Page::Live, window, cx);
                self.open_group(gid.clone(), window, cx);
            }
            PaletteTarget::Layout(lid) => {
                self.switch_page(Page::Live, window, cx);
                self.open_layout(lid.clone(), window, cx);
            }
            PaletteTarget::Device(did) => {
                self.open_edit_device(did, false, window, cx);
            }
            PaletteTarget::Page(page) => {
                self.switch_page(*page, window, cx);
            }
            PaletteTarget::AddDevice => {
                self.open_add_device(None, window, cx);
            }
            PaletteTarget::ToggleTheme => {
                let _ = toggle_mode();
                cx.refresh_windows();
            }
            PaletteTarget::Shortcuts => {
                self.open_shortcuts_dialog(window, cx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::palette_matches;

    #[test]
    fn palette_matches_multi_token_queries_case_insensitively() {
        assert!(palette_matches("", "Lobi Utama", "NVR Gedung A"));
        assert!(palette_matches("lobi gedung", "Lobi Utama", "NVR Gedung A"));
        assert!(!palette_matches("kasir", "Lobi Utama", "NVR Gedung A"));
    }
}
