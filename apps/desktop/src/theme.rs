//! Design tokens and shared controls.
//!
//! Direction: a control room on a night shift. The chrome is a quiet graphite ramp so the camera
//! feeds and the recording timeline carry the color. One accent (the brand blue from the logo)
//! marks the primary action and the selected tile. The session-state dot is the signature detail.
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    Animation, AnimationExt, AnyView, App, AppContext, Div, ElementId, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Svg, Transformation, Window, div, percentage, px, rgb,
    rgba, svg,
};

// Neutral ramp (graphite, dark).
/// Deepest surface: top bar, side panels, status bar.
pub const BG_DEEP: u32 = 0x0f0f10;
/// Page background behind the camera grid.
pub const BG: u32 = 0x141415;
/// Cards inside panels.
pub const CARD: u32 = 0x19191b;
/// Inputs, secondary buttons, selected rows.
pub const RAISED: u32 = 0x232325;
/// Hover step above `RAISED`.
pub const HOVER: u32 = 0x2b2b2e;
/// Hairline: primary text at 8%.
pub const HAIRLINE: u32 = 0xededed14;

// Text roles.
pub const TEXT: u32 = 0xededed;
pub const TEXT_2: u32 = 0xa1a1a6;
pub const MUTED: u32 = 0x85858b;

// Accent: brand blue. `ACCENT` carries white text (5.2:1); `ACCENT_INK` is for lines and
// marks on dark surfaces.
pub const ACCENT: u32 = 0x2563eb;
pub const ACCENT_HOVER: u32 = 0x1d4ed8;
pub const ACCENT_INK: u32 = 0x5b9bf8;

// Semantic colors, toned to the ramp.
pub const OK: u32 = 0x4cc38a;
pub const WARN: u32 = 0xd6a23e;
pub const DANGER: u32 = 0xe5484d;
pub const DANGER_HOVER: u32 = 0xcc3d42;

/// Interface family: the platform UI font (SF Pro on macOS, Segoe UI on Windows).
pub const FONT: &str = ".SystemUIFont";

/// Figures, timestamps and other meta.
#[cfg(target_os = "macos")]
pub const MONO: &str = "Menlo";
#[cfg(target_os = "windows")]
pub const MONO: &str = "Consolas";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub const MONO: &str = "DejaVu Sans Mono";

/// Control height for buttons, inputs and segmented items.
pub const CONTROL_H: f32 = 32.;
/// Row height for lists.
pub const ROW_H: f32 = 32.;

pub fn hairline() -> gpui::Rgba {
    rgba(HAIRLINE)
}

/// A lucide line icon (16px, 1.5 stroke) in the muted text role.
pub fn icon(path: &'static str) -> Svg {
    svg()
        .path(path)
        .flex_none()
        .size(px(16.))
        .text_color(rgb(MUTED))
}

/// Small session-state dot, the signature detail.
pub fn dot(color: u32) -> Div {
    div().flex_none().size(px(8.)).rounded_full().bg(rgb(color))
}

/// A status dot that can carry a tooltip or a click.
pub fn status_dot(id: impl Into<ElementId>, color: u32) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .size(px(16.))
        .flex()
        .items_center()
        .justify_center()
        .child(dot(color))
}

/// `loader` turning, for work in progress. Every frame re-renders the view while it shows,
/// so keep it to dialogs and cards, never the camera grid.
fn spin(id: impl Into<ElementId>, loader: Svg) -> gpui::AnimationElement<Svg> {
    loader.with_animation(
        id,
        Animation::new(Duration::from_secs(1)).repeat(),
        |svg, delta| svg.with_transformation(Transformation::rotate(percentage(delta))),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    Error,
    Warn,
    /// Neutral guidance, like steps to take before connecting.
    Info,
}

/// Tinted panel with an icon, a title and a line of help (left out when empty).
pub fn notice(
    kind: NoticeKind,
    title: impl Into<SharedString>,
    body: impl Into<SharedString>,
) -> Div {
    let body = body.into();
    let lines = if body.is_empty() {
        Vec::new()
    } else {
        vec![notice_text(body).into_any_element()]
    };
    notice_lines(kind, title, lines)
}

/// A line of help inside a notice.
pub fn notice_text(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .line_height(px(16.))
        .text_color(rgb(TEXT_2))
        .child(text.into())
}

/// [`notice`] with any lines under the title, like numbered steps or a details line.
pub fn notice_lines(
    kind: NoticeKind,
    title: impl Into<SharedString>,
    lines: Vec<gpui::AnyElement>,
) -> Div {
    let (color, path) = match kind {
        NoticeKind::Error => (DANGER, crate::assets::ICON_ERROR),
        NoticeKind::Warn => (WARN, crate::assets::ICON_WARN),
        NoticeKind::Info => (TEXT_2, crate::assets::ICON_INFO),
    };
    let panel = div()
        .flex()
        .gap(px(10.))
        .p(px(12.))
        .rounded(px(10.))
        .border_1();
    let panel = if kind == NoticeKind::Info {
        panel.bg(rgb(RAISED)).border_color(hairline())
    } else {
        panel
            .bg(rgba((color << 8) | 0x1a))
            .border_color(rgba((color << 8) | 0x4d))
    };
    panel
        .child(icon(path).mt(px(1.)).text_color(rgb(color)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(TEXT))
                        .child(title.into()),
                )
                .children(lines),
        )
}

/// A warning under the field it belongs to; unlike an error it doesn't stop the action.
pub fn field_warning(text: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .gap(px(6.))
        .text_size(px(12.))
        .line_height(px(16.))
        .text_color(rgb(WARN))
        .child(icon(crate::assets::ICON_WARN).text_color(rgb(WARN)))
        .child(div().flex_1().min_w_0().child(text.into()))
}

/// An error under the field it belongs to.
pub fn field_error(text: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .gap(px(6.))
        .text_size(px(12.))
        .line_height(px(16.))
        .text_color(rgb(DANGER))
        .child(icon(crate::assets::ICON_ERROR).text_color(rgb(DANGER)))
        .child(div().flex_1().min_w_0().child(text.into()))
}

fn control(id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(CONTROL_H))
        .px(px(12.))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .rounded(px(8.))
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
}

/// The primary action while its task runs: a spinner before the label, no hover step.
pub fn primary_busy(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    control(id)
        .bg(rgb(ACCENT))
        .text_color(rgb(0xffffff))
        .cursor_default()
        .child(spin(
            "busy",
            icon(crate::assets::ICON_LOADER).text_color(rgb(0xffffff)),
        ))
        .child(label.into())
}

/// The primary action while it can't run yet (the reason is shown next to the field).
pub fn primary_disabled(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    control(id)
        .bg(rgb(ACCENT))
        .text_color(rgb(0xffffff))
        .opacity(0.5)
        .cursor_default()
        .child(label.into())
}

/// Destructive action, like removing something for good.
pub fn danger(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    control(id)
        .bg(rgb(DANGER))
        .text_color(rgb(0xffffff))
        .hover(|s| s.bg(rgb(DANGER_HOVER)))
        .child(label.into())
}

/// The destructive action while its task runs: a spinner before the label, no hover step.
pub fn danger_busy(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    control(id)
        .bg(rgb(DANGER))
        .text_color(rgb(0xffffff))
        .cursor_default()
        .child(spin(
            "busy",
            icon(crate::assets::ICON_LOADER).text_color(rgb(0xffffff)),
        ))
        .child(label.into())
}

/// A section that opens and closes, like "Advanced": a chevron and the label.
pub fn disclosure(
    id: impl Into<ElementId>,
    label_text: impl Into<SharedString>,
    open: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(28.))
        .flex()
        .items_center()
        .gap(px(6.))
        .cursor_pointer()
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(TEXT_2))
        .hover(|s| s.text_color(rgb(TEXT)))
        .child(icon(if open {
            crate::assets::ICON_CHEVRON_DOWN
        } else {
            crate::assets::ICON_CHEVRON_RIGHT
        }))
        .child(label_text.into())
}

/// Link-style action inside text and empty states.
pub fn text_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(ACCENT_INK))
        .cursor_pointer()
        .hover(|s| s.underline())
        .child(label.into())
}

/// A choice shown as a card, like the brands on the welcome card. Neutral, not the accent.
pub fn brand_card(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    subtitle: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap(px(2.))
        .px(px(16.))
        .py(px(12.))
        .rounded(px(10.))
        .bg(rgb(RAISED))
        .border_1()
        .border_color(hairline())
        .cursor_pointer()
        .hover(|s| s.bg(rgb(HOVER)))
        .child(
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(TEXT))
                .child(title.into()),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgb(TEXT_2))
                .child(subtitle.into()),
        )
}

/// Secondary button: raised surface with a hairline.
pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    control(id)
        .bg(rgb(RAISED))
        .border_1()
        .border_color(hairline())
        .text_color(rgb(TEXT))
        .hover(|s| s.bg(rgb(HOVER)))
        .child(label.into())
}

/// Secondary button with a leading icon.
pub fn icon_label_button(
    id: impl Into<ElementId>,
    path: &'static str,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    control(id)
        .pl(px(10.))
        .bg(rgb(RAISED))
        .border_1()
        .border_color(hairline())
        .text_color(rgb(TEXT))
        .hover(|s| s.bg(rgb(HOVER)))
        .child(icon(path).text_color(rgb(TEXT_2)))
        .child(label.into())
}

/// The one primary action of a view.
pub fn primary(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    control(id)
        .bg(rgb(ACCENT))
        .text_color(rgb(0xffffff))
        .hover(|s| s.bg(rgb(ACCENT_HOVER)))
        .child(label.into())
}

fn toggle_base(id: impl Into<ElementId>, on: bool) -> Stateful<Div> {
    let c = control(id).px(px(10.)).border_1();
    if on {
        c.bg(rgb(RAISED))
            .border_color(hairline())
            .text_color(rgb(TEXT))
    } else {
        c.border_color(rgba(0))
            .text_color(rgb(TEXT_2))
            .hover(|s| s.bg(rgb(CARD)).text_color(rgb(TEXT)))
    }
}

/// Segmented / toggle item. The active state is a surface step with a hairline, not the accent.
pub fn toggle(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    toggle_base(id, on).child(label.into())
}

/// Toggle with a leading icon.
pub fn icon_toggle(
    id: impl Into<ElementId>,
    path: &'static str,
    label: impl Into<SharedString>,
    on: bool,
) -> Stateful<Div> {
    toggle_base(id, on)
        .pl(px(8.))
        .child(icon(path).text_color(rgb(if on { TEXT } else { MUTED })))
        .child(label.into())
}

/// Single-choice chip, for pickers that stand on their own (vendor, role, site). A label
/// wider than the row is cut short with an ellipsis.
pub fn chip(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    let c = control(id).max_w_full().h(px(28.)).px(px(10.)).border_1();
    if on {
        c.bg(rgb(RAISED))
            .border_color(rgba(0xededed33))
            .text_color(rgb(TEXT))
    } else {
        c.border_color(hairline())
            .text_color(rgb(TEXT_2))
            .hover(|s| s.bg(rgb(CARD)).text_color(rgb(TEXT)))
    }
    .child(div().min_w_0().truncate().child(label.into()))
}

/// Checkbox with its label, for on/off settings.
pub fn checkbox(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(28.))
        .flex()
        .items_center()
        .gap(px(8.))
        .cursor_pointer()
        .text_size(px(13.))
        .text_color(rgb(if on { TEXT } else { TEXT_2 }))
        .child(
            div()
                .flex_none()
                .size(px(16.))
                .rounded(px(4.))
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .map(|d| {
                    if on {
                        d.bg(rgb(ACCENT))
                            .border_color(rgb(ACCENT))
                            .child(icon(crate::assets::ICON_CHECK).text_color(rgb(0xffffff)))
                    } else {
                        d.bg(rgb(RAISED)).border_color(rgba(0xededed33))
                    }
                }),
        )
        .child(label.into())
}

/// Square icon-only button with a tooltip.
pub fn icon_button(
    id: impl Into<ElementId>,
    path: &'static str,
    tip: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .size(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(RAISED)))
        .tooltip(tooltip(tip))
        .child(icon(path))
}

/// A row of segmented items on a sunken track.
pub fn segmented() -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(10.))
        .bg(rgb(BG_DEEP))
        .border_1()
        .border_color(hairline())
}

/// Section title inside a panel.
pub fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(TEXT))
        .child(text.into())
}

/// Small label above a field or a group.
pub fn label(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .text_color(rgb(TEXT_2))
        .child(text.into())
}

/// Muted caption or hint.
pub fn hint(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .line_height(px(16.))
        .text_color(rgb(MUTED))
        .child(text.into())
}

/// Mono meta text, like timestamps and counts.
pub fn meta(text: impl Into<SharedString>) -> Div {
    div()
        .font_family(MONO)
        .text_size(px(12.))
        .text_color(rgb(MUTED))
        .child(text.into())
}

pub fn field(label_text: impl Into<SharedString>, input: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(label(label_text))
        .child(input)
}

/// A field with a muted hint under the input.
pub fn field_hint(
    label_text: impl Into<SharedString>,
    input: impl IntoElement,
    hint_text: impl Into<SharedString>,
) -> Div {
    field(label_text, input).child(hint(hint_text))
}

/// Bordered card inside a panel (forms, editors).
pub fn card() -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .p(px(16.))
        .rounded(px(12.))
        .bg(rgb(CARD))
        .border_1()
        .border_color(hairline())
}

/// Clickable list row with a hover step.
pub fn row(id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(ROW_H))
        .px(px(8.))
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded(px(6.))
        .text_size(px(13.))
        .text_color(rgb(TEXT))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(RAISED)))
}

/// Vertical hairline separator for toolbars.
pub fn vrule() -> Div {
    div().flex_none().w(px(1.)).h(px(20.)).bg(hairline())
}

/// Plain text tooltip.
pub fn tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_, cx| cx.new(|_| Tooltip(text.clone())).into()
}

pub struct Tooltip(pub SharedString);

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
            .font_family(FONT)
            .px(px(8.))
            .py(px(4.))
            .rounded(px(6.))
            .bg(rgb(RAISED))
            .border_1()
            .border_color(hairline())
            .text_size(px(12.))
            .text_color(rgb(TEXT))
            .child(self.0.clone())
    }
}
