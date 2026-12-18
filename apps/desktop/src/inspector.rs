//! Selected-camera Right Inspector (`300 px`, `03.5`) for PTZ, quality/zoom/audio/talk tools,
//! stream telemetry, and quick admin edits.
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{PtzMove, SessionState, StreamQuality};

use crate::root::Root;
use crate::theme::*;

impl Root {
    /// Right-hand camera inspector shown on `Page::Live` when `self.inspector_open` is true.
    pub fn render_inspector(&self, _window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let idx = self.selected.min(self.tiles.len().saturating_sub(1));
        let tile = &self.tiles[idx];
        let admin = self.perms.manage_device;

        let header = div()
            .flex_none()
            .h(px(44.))
            .px(px(14.))
            .border_b_1()
            .border_color(hairline())
            .flex()
            .items_center()
            .justify_between()
            .child(section_label("CAMERA INSPECTOR"))
            .child(
                icon_button("insp-close", crate::assets::ICON_X, "Close inspector").on_click(
                    cx.listener(|this, _, _, cx| {
                        this.inspector_open = false;
                        cx.notify();
                    }),
                ),
            );

        let body =
            match &tile.channel {
                None => div().w_full().flex_none().p(px(16.)).child(notice(
                    NoticeKind::Info,
                    "No camera selected",
                    "Click any live tile or pick a camera from the drawer to inspect its stream.",
                )),
                Some((cid, cam_name)) => {
                    let cid = cid.clone();
                    let ch = self.find_channel(&cid);
                    let dev = self.device_of(&cid);
                    let site_name = dev
                        .and_then(|d| self.sites.iter().find(|s| s.id == d.site_id))
                        .map(|s| s.name.clone())
                        .unwrap_or_else(|| "Unknown site".into());
                    let state = tile.display_state();
                    let st_col = crate::grid::state_color(&state);
                    let stats = tile.session.as_ref().map(|s| s.stats());
                    let stats_line = stats
                        .filter(|st| st.width > 0 && st.height > 0)
                        .map(|st| format!("{}×{} · {:.0} fps", st.width, st.height, st.fps))
                        .unwrap_or_else(|| state.label());
                    let live = tile.session.is_some() && tile.playback.is_none();
                    let can_rec = self.can_search_recordings(&cid);
                    let can_snap = tile.image.is_some() && self.perms.snapshot.contains(&cid);
                    let talk_on = self.talk.as_ref().is_some_and(|(c, _)| *c == cid);
                    let can_talk = (live && self.can_talk(&cid)) || talk_on;
                    let is_max = self.maximized_tile == Some(idx);

                    let kv = |k: &'static str, v: String| {
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .text_size(px(12.))
                            .child(
                                div()
                                    .w(px(56.))
                                    .flex_none()
                                    .text_color(rgb(colors().muted))
                                    .child(k),
                            )
                            .child(
                                div()
                                    .truncate_at(184.)
                                    .text_right()
                                    .font_family(MONO)
                                    .text_color(rgb(colors().text_2))
                                    .child(v),
                            )
                    };

                    let ptz_section = self.can_ptz(&cid).then(|| {
                        let nudge_btn = |id: &'static str, path, mv: PtzMove, tip: &'static str| {
                            icon_button(id, path, tip)
                                .bg(rgb(colors().raised))
                                .border_1()
                                .border_color(hairline())
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.ptz_nudge(idx, mv, cx)),
                                )
                        };
                        div()
                            .p(px(14.))
                            .border_t_1()
                            .border_color(hairline())
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(section_label("PAN / TILT / ZOOM"))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.))
                                                    .child(div().size(px(28.)))
                                                    .child(nudge_btn(
                                                        "insp-ptz-up",
                                                        crate::assets::ICON_ARROW_UP,
                                                        PtzMove::UP,
                                                        "Tilt up",
                                                    ))
                                                    .child(div().size(px(28.))),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.))
                                                    .child(nudge_btn(
                                                        "insp-ptz-left",
                                                        crate::assets::ICON_ARROW_LEFT,
                                                        PtzMove::LEFT,
                                                        "Pan left",
                                                    ))
                                                    .child(
                                                        div()
                                                            .size(px(28.))
                                                            .border_1()
                                                            .border_color(hairline()),
                                                    )
                                                    .child(nudge_btn(
                                                        "insp-ptz-right",
                                                        crate::assets::ICON_ARROW_RIGHT,
                                                        PtzMove::RIGHT,
                                                        "Pan right",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.))
                                                    .child(div().size(px(28.)))
                                                    .child(nudge_btn(
                                                        "insp-ptz-down",
                                                        crate::assets::ICON_ARROW_DOWN,
                                                        PtzMove::DOWN,
                                                        "Tilt down",
                                                    ))
                                                    .child(div().size(px(28.))),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(6.))
                                            .child(
                                                icon_label_button(
                                                    "insp-zoom-in",
                                                    crate::assets::ICON_PLUS,
                                                    "Zoom +",
                                                )
                                                .h(px(28.))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.ptz_nudge(idx, PtzMove::ZOOM_IN, cx)
                                                })),
                                            )
                                            .child(
                                                icon_label_button(
                                                    "insp-zoom-out",
                                                    crate::assets::ICON_MINUS,
                                                    "Zoom -",
                                                )
                                                .h(px(28.))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.ptz_nudge(idx, PtzMove::ZOOM_OUT, cx)
                                                })),
                                            ),
                                    ),
                            )
                    });

                    div()
                        .w_full()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .p(px(14.))
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(dot(st_col))
                                        .child(
                                            div()
                                                .truncate_at(256.)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(cam_name.clone()),
                                        ),
                                )
                                .child(
                                    hint(format!(
                                        "{site_name} · {}",
                                        dev.map(|d| d.name.as_str()).unwrap_or("Recorder")
                                    ))
                                    .min_w_0(),
                                )
                                .child(
                                    div()
                                        .mt(px(4.))
                                        .p(px(10.))
                                        .bg(rgb(colors().card))
                                        .border_1()
                                        .border_color(hairline())
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.))
                                        .child(kv("Stream", stats_line))
                                        .child(kv(
                                            "Quality",
                                            tile.quality
                                                .map(|q| match q {
                                                    StreamQuality::Main => "Main (HD)",
                                                    StreamQuality::Sub => "Sub (SD)",
                                                })
                                                .unwrap_or(if tile.force_main {
                                                    "Main"
                                                } else {
                                                    "Auto"
                                                })
                                                .into(),
                                        ))
                                        .child(kv(
                                            "Protocol",
                                            dev.map(|d| {
                                                format!("{} · {}", d.vendor.label(), d.host)
                                            })
                                            .unwrap_or_else(|| "–".into()),
                                        ))
                                        .child(kv(
                                            "State",
                                            if matches!(state, SessionState::Playing) {
                                                "Playing".into()
                                            } else {
                                                state.label()
                                            },
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .p(px(14.))
                                .border_t_1()
                                .border_color(hairline())
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .child(section_label("QUICK TOOLS"))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap(px(6.))
                                        .when(can_rec, |d| {
                                            d.child(
                                                icon_label_button(
                                                    "insp-pb",
                                                    crate::assets::ICON_HISTORY,
                                                    "Playback",
                                                )
                                                .h(px(28.))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.open_recordings(idx, window, cx)
                                                    },
                                                )),
                                            )
                                        })
                                        .child(
                                            icon_label_button(
                                                "insp-max",
                                                if is_max {
                                                    crate::assets::ICON_MINIMIZE
                                                } else {
                                                    crate::assets::ICON_MAXIMIZE
                                                },
                                                if is_max { "Restore grid" } else { "Focus 1×1" },
                                            )
                                            .h(px(28.))
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    this.toggle_maximize(idx, window, cx)
                                                }),
                                            ),
                                        )
                                        .when(live && self.grid != vms_domain::GridSize::One, |d| {
                                            d.child(
                                                button(
                                                    "insp-hd",
                                                    if tile.force_main {
                                                        "Switch SD"
                                                    } else {
                                                        "Switch HD"
                                                    },
                                                )
                                                .h(px(28.))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.toggle_hd(idx, window, cx)
                                                    },
                                                )),
                                            )
                                        })
                                        .when(tile.image.is_some(), |d| {
                                            let z = tile.zoom.max(1);
                                            d.child(
                                                icon_label_button(
                                                    "insp-zoom",
                                                    crate::assets::ICON_ZOOM,
                                                    format!("Zoom {z}×"),
                                                )
                                                .h(px(28.))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.cycle_zoom(idx, cx)
                                                })),
                                            )
                                        })
                                        .when(live && self.grid != vms_domain::GridSize::One, |d| {
                                            let muted = self.audio_tile != Some(idx);
                                            d.child(
                                                icon_label_button(
                                                    "insp-audio",
                                                    if muted {
                                                        crate::assets::ICON_VOLUME_OFF
                                                    } else {
                                                        crate::assets::ICON_VOLUME
                                                    },
                                                    if muted { "Audio off" } else { "Audio on" },
                                                )
                                                .h(px(28.))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.toggle_sound(idx, window, cx)
                                                    },
                                                )),
                                            )
                                        })
                                        .when(can_talk, |d| {
                                            d.child(
                                                icon_label_button(
                                                    "insp-talk",
                                                    crate::assets::ICON_MIC,
                                                    if talk_on { "Stop talk" } else { "Talk (2m)" },
                                                )
                                                .h(px(28.))
                                                .when(talk_on, |b| {
                                                    b.border_color(rgb(colors().danger))
                                                        .text_color(rgb(colors().danger))
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.toggle_talk(idx, cx)
                                                })),
                                            )
                                        })
                                        .when(can_snap, |d| {
                                            d.child(
                                                icon_label_button(
                                                    "insp-snap",
                                                    crate::assets::ICON_CAMERA,
                                                    "Snapshot",
                                                )
                                                .h(px(28.))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.snapshot(idx, cx)
                                                })),
                                            )
                                        }),
                                ),
                        )
                        .children(ptz_section)
                        .when(admin, |d| {
                            let ch_edit = ch.clone();
                            let dev_id = dev.map(|x| x.id.clone());
                            d.child(
                                div()
                                    .p(px(14.))
                                    .border_t_1()
                                    .border_color(hairline())
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .when_some(ch_edit, |row, c| {
                                        row.child(
                                            button("insp-edit-cam", "Edit camera")
                                                .h(px(28.))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.drawer_open = true;
                                                    this.open_editor(c.clone(), cx);
                                                })),
                                        )
                                    })
                                    .when_some(dev_id, |row, did| {
                                        row.child(
                                            button("insp-edit-dev", "Device").h(px(28.)).on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    this.open_edit_device(&did, false, window, cx)
                                                }),
                                            ),
                                        )
                                    }),
                            )
                        })
                }
            };

        div()
            .id("camera-inspector")
            .debug_selector(|| "camera-inspector".into())
            .w(px(300.))
            .flex_none()
            .h_full()
            .overflow_hidden()
            .bg(rgb(colors().bg))
            .border_l_1()
            .border_color(hairline())
            .flex()
            .flex_col()
            .child(header)
            .child(
                div()
                    .id("insp-scroll")
                    .debug_selector(|| "insp-scroll".into())
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .child(body),
            )
    }
}
