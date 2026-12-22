//! Design tokens and shared controls.
//!
//! Light and dark chrome share the same hierarchy. Video keeps its own dark surface and
//! foreground colors so changing the interface theme never obscures camera overlays.
use std::cell::Cell;
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    Animation, AnimationExt, AnyView, App, AppContext, Div, ElementId, FontWeight, Img,
    InteractiveElement, IntoElement, ObjectFit, ParentElement, Render, SharedString, Stateful,
    StatefulInteractiveElement, Styled, StyledImage, Svg, Transformation, Window, div, img,
    percentage, px, rgb, rgba, svg,
};
use vms_domain::Vendor;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeMode {
    Light,
    #[default]
    Dark,
}

impl ThemeMode {
    fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    fn opposite(self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::Light,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg_deep: u32,
    pub bg: u32,
    pub card: u32,
    pub raised: u32,
    pub hover: u32,
    pub border: u32,
    pub selected: u32,
    pub text: u32,
    pub text_2: u32,
    pub muted: u32,
    pub accent: u32,
    pub accent_hover: u32,
    pub accent_ink: u32,
    pub ok: u32,
    pub warn: u32,
    pub danger: u32,
    pub danger_hover: u32,
}

impl ThemeMode {
    fn palette(self) -> Palette {
        match self {
            Self::Light => Palette {
                bg_deep: 0xffffff,
                bg: 0xf5f7fa,
                card: 0xffffff,
                raised: 0xeef1f6,
                hover: 0xe3e8f0,
                border: 0xc2cbd6,
                selected: 0xe4effd,
                text: 0x141920,
                text_2: 0x414b57,
                muted: 0x586370,
                accent: 0x1664d9,
                accent_hover: 0x1152b5,
                accent_ink: 0x0f4fb2,
                ok: 0x1f6e32,
                warn: 0x824f05,
                danger: 0xad2215,
                danger_hover: 0xb02418,
            },
            Self::Dark => Palette {
                bg_deep: 0x0a0d12,
                bg: 0x0f1319,
                card: 0x141921,
                raised: 0x1b212c,
                hover: 0x232b38,
                border: 0x333d4d,
                selected: 0x13243b,
                text: 0xf8fafc,
                text_2: 0xbac3cf,
                muted: 0x8f9aa8,
                accent: 0x1664d9,
                accent_hover: 0x1969df,
                accent_ink: 0x5eb8ff,
                ok: 0x5ec96f,
                warn: 0xedaa3b,
                danger: 0xff7a70,
                danger_hover: 0xb02418,
            },
        }
    }
}

// GPUI renders the entire desktop on its UI thread. Helpers also used by custom text painting
// read the same palette without storing stale colors in individual views.
thread_local! {
    static MODE: Cell<ThemeMode> = const { Cell::new(ThemeMode::Dark) };
}

pub fn mode() -> ThemeMode {
    MODE.get()
}

pub fn colors() -> Palette {
    mode().palette()
}

pub fn init() {
    let saved = read_mode(&crate::data_dir().join("appearance"));
    MODE.set(saved);
}

fn read_mode(path: &Path) -> ThemeMode {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|value| ThemeMode::parse(&value))
        .unwrap_or_default()
}

fn save_mode(path: &Path, mode: ThemeMode) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing settings directory"))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(mode.as_str().as_bytes())?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Apply immediately. A persistence failure is reported to the user by the caller.
pub fn toggle_mode() -> io::Result<()> {
    let next = mode().opposite();
    MODE.set(next);
    save_mode(&crate::data_dir().join("appearance"), next)
}

pub const VIDEO_WALL: u32 = 0x07090d;
pub const VIDEO_BG: u32 = 0x0d1015;
pub const VIDEO_TEXT: u32 = 0xf3f6fa;
pub const VIDEO_MUTED: u32 = 0xaeb7c4;
/// Hairline between camera tiles, on the video surface in both themes.
pub const VIDEO_BORDER: u32 = 0x242c38;
/// Selected text in an input (with alpha).
pub const SELECTION: u32 = 0x1664d940;
/// High-contrast white ink on Unified VMS Blue primary surfaces (5.44:1).
pub const ON_ACCENT: u32 = 0xffffff;
pub const DESTRUCTIVE_BG: u32 = 0xc92a1d;

/// Interface family: the platform UI font (SF Pro on macOS, Segoe UI on Windows).
pub const FONT: &str = ".SystemUIFont";

/// Figures, timestamps and other meta.
#[cfg(target_os = "macos")]
pub const MONO: &str = "Menlo";
#[cfg(target_os = "windows")]
pub const MONO: &str = "Consolas";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub const MONO: &str = "DejaVu Sans Mono";

/// Sharp `0 px` geometry across every structural level (`DESIGN_SPEC.md` §6).
pub const RADIUS_S: f32 = 0.;
pub const RADIUS: f32 = 0.;
pub const RADIUS_L: f32 = 0.;

/// Control height for buttons, inputs and segmented items.
pub const CONTROL_H: f32 = 30.;
/// Row height for lists.
pub const ROW_H: f32 = 30.;

pub fn hairline() -> gpui::Rgba {
    rgb(colors().border)
}

/// A lucide line icon (16px, 1.75 stroke) in the muted text role.
pub fn icon(path: &'static str) -> Svg {
    svg()
        .path(path)
        .flex_none()
        .size(px(16.))
        .text_color(rgb(colors().muted))
}

/// Small sharp status mark (`0 px` geometry).
pub fn dot(color: u32) -> Div {
    div().flex_none().size(px(7.)).bg(rgb(color))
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
        .text_color(rgb(colors().text_2))
        .child(text.into())
}

/// [`notice`] with any lines under the title, like numbered steps or a details line.
pub fn notice_lines(
    kind: NoticeKind,
    title: impl Into<SharedString>,
    lines: Vec<gpui::AnyElement>,
) -> Div {
    let (color, path) = match kind {
        NoticeKind::Error => (colors().danger, crate::assets::ICON_ERROR),
        NoticeKind::Warn => (colors().warn, crate::assets::ICON_WARN),
        NoticeKind::Info => (colors().text_2, crate::assets::ICON_INFO),
    };
    let panel = div()
        .flex_none()
        .flex()
        .gap(px(10.))
        .p(px(12.))
        .rounded(px(RADIUS_L))
        .border_1();
    let panel = if kind == NoticeKind::Info {
        panel.bg(rgb(colors().raised)).border_color(hairline())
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
                        .text_color(rgb(colors().text))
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
        .text_color(rgb(colors().warn))
        .child(icon(crate::assets::ICON_WARN).text_color(rgb(colors().warn)))
        .child(div().flex_1().min_w_0().child(text.into()))
}

/// An error under the field it belongs to.
pub fn field_error(text: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .gap(px(6.))
        .text_size(px(12.))
        .line_height(px(16.))
        .text_color(rgb(colors().danger))
        .child(icon(crate::assets::ICON_ERROR).text_color(rgb(colors().danger)))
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
        .rounded(px(RADIUS))
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
}

/// The primary action while its task runs: a spinner before the label, no hover step.
pub fn primary_busy(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    control(id)
        .bg(rgb(colors().accent))
        .text_color(rgb(ON_ACCENT))
        .cursor_default()
        .child(spin(
            "busy",
            icon(crate::assets::ICON_LOADER).text_color(rgb(ON_ACCENT)),
        ))
        .child(label.into())
}

/// The primary action while it can't run yet (the reason is shown next to the field).
pub fn primary_disabled(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    control(id)
        .bg(rgb(colors().accent))
        .text_color(rgb(ON_ACCENT))
        .opacity(0.5)
        .cursor_default()
        .child(label.into())
}

/// Destructive action, like removing something for good.
pub fn danger(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    control(id)
        .bg(rgb(DESTRUCTIVE_BG))
        .text_color(rgb(0xffffff))
        .hover(|s| s.bg(rgb(colors().danger_hover)))
        .child(label.into())
}

/// The destructive action while its task runs: a spinner before the label, no hover step.
pub fn danger_busy(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    control(id)
        .bg(rgb(DESTRUCTIVE_BG))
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
        .text_color(rgb(colors().text_2))
        .hover(|s| s.text_color(rgb(colors().text)))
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
        .text_color(rgb(colors().accent_ink))
        .cursor_pointer()
        .hover(|s| s.underline())
        .child(label.into())
}

#[derive(Clone, Copy)]
pub enum BrandLogoSize {
    Card,
    Inline,
    Compact,
}

/// Official multi-color or theme-adapted vector/raster logo for a vendor family.
pub fn brand_logo(vendor: Vendor, size: BrandLogoSize) -> Option<Img> {
    let path = crate::assets::vendor_logo(vendor, mode() == ThemeMode::Light)?;
    let (w, h) = match (vendor, size) {
        (
            Vendor::Hikvision | Vendor::HikConnect | Vendor::HikConnectAccount,
            BrandLogoSize::Card,
        ) => (148., 20.5),
        (Vendor::Dahua | Vendor::DahuaEasy4ip, BrandLogoSize::Card) => (106., 33.),
        (Vendor::Ezviz | Vendor::EzvizCloud | Vendor::EzvizAccount, BrandLogoSize::Card) => {
            (110., 34.)
        }
        (Vendor::Imou, BrandLogoSize::Card) => (96., 24.),
        (
            Vendor::Hikvision | Vendor::HikConnect | Vendor::HikConnectAccount,
            BrandLogoSize::Inline,
        ) => (112., 15.),
        (Vendor::Dahua | Vendor::DahuaEasy4ip, BrandLogoSize::Inline) => (77., 24.),
        (Vendor::Ezviz | Vendor::EzvizCloud | Vendor::EzvizAccount, BrandLogoSize::Inline) => {
            (78., 24.)
        }
        (Vendor::Imou, BrandLogoSize::Inline) => (72., 18.),
        (
            Vendor::Hikvision | Vendor::HikConnect | Vendor::HikConnectAccount,
            BrandLogoSize::Compact,
        ) => (82., 11.),
        (Vendor::Dahua | Vendor::DahuaEasy4ip, BrandLogoSize::Compact) => (58., 18.),
        (Vendor::Ezviz | Vendor::EzvizCloud | Vendor::EzvizAccount, BrandLogoSize::Compact) => {
            (59., 18.)
        }
        (Vendor::Imou, BrandLogoSize::Compact) => (52., 13.),
        (Vendor::GenericRtsp | Vendor::Onvif, _) => return None,
    };
    Some(
        img(path)
            .flex_none()
            .w(px(w))
            .h(px(h))
            .object_fit(ObjectFit::Contain),
    )
}

fn subtle_border() -> gpui::Rgba {
    rgb(if mode() == ThemeMode::Light {
        0xd8dfe8
    } else {
        0x232b37
    })
}

/// Calm single-surface `0px` logo tile for brand selection.
pub fn brand_card(
    id: impl Into<ElementId>,
    vendor: Vendor,
    subtitle: impl Into<SharedString>,
) -> Stateful<Div> {
    let surface = if mode() == ThemeMode::Light {
        colors().bg
    } else {
        colors().raised
    };
    let header_mark = match brand_logo(vendor, BrandLogoSize::Card) {
        Some(logo) => logo.into_any_element(),
        None => heading(vendor.label()).into_any_element(),
    };
    div()
        .id(id)
        .w_full()
        .min_w_0()
        .px(px(18.))
        .pt(px(20.))
        .pb(px(14.))
        .flex()
        .flex_col()
        .gap(px(14.))
        .bg(rgb(surface))
        .border_1()
        .border_color(subtle_border())
        .cursor_pointer()
        .tooltip(tooltip(vendor.label()))
        .hover(|s| {
            s.bg(rgb(colors().selected))
                .border_color(rgb(colors().accent))
        })
        .child(
            div()
                .w_full()
                .h(px(42.))
                .flex()
                .items_center()
                .justify_center()
                .child(header_mark),
        )
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .clip_line()
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(rgb(colors().muted))
                        .child(subtitle.into()),
                )
                .child(
                    icon(crate::assets::ICON_ARROW_RIGHT)
                        .size(px(13.))
                        .text_color(rgb(colors().muted)),
                ),
        )
}

/// Secondary button: raised surface with a hairline.
pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    control(id)
        .bg(rgb(colors().raised))
        .border_1()
        .border_color(hairline())
        .text_color(rgb(colors().text))
        .hover(|s| s.bg(rgb(colors().hover)))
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
        .bg(rgb(colors().raised))
        .border_1()
        .border_color(hairline())
        .text_color(rgb(colors().text))
        .hover(|s| s.bg(rgb(colors().hover)))
        .child(icon(path).text_color(rgb(colors().text_2)))
        .child(label.into())
}

/// The one primary action of a view.
pub fn primary(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    control(id)
        .bg(rgb(colors().accent))
        .text_color(rgb(ON_ACCENT))
        .hover(|s| s.bg(rgb(colors().accent_hover)))
        .child(label.into())
}

/// Primary action with a leading icon.
pub fn icon_primary(
    id: impl Into<ElementId>,
    path: &'static str,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    control(id)
        .pl(px(10.))
        .bg(rgb(colors().accent))
        .text_color(rgb(ON_ACCENT))
        .hover(|s| s.bg(rgb(colors().accent_hover)))
        .child(icon(path).text_color(rgb(ON_ACCENT)))
        .child(label.into())
}

/// Segmented / toggle item: the active one sits on a darker surface step.
fn toggle_base(id: impl Into<ElementId>, on: bool) -> Stateful<Div> {
    let c = control(id).px(px(10.)).border_1();
    if on {
        c.bg(rgb(colors().hover))
            .border_color(hairline())
            .text_color(rgb(colors().text))
    } else {
        c.border_color(rgba(0))
            .text_color(rgb(colors().text_2))
            .hover(|s| s.bg(rgb(colors().card)).text_color(rgb(colors().text)))
    }
}

/// Segmented / toggle item: the active one sits on a darker surface step.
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
        .child(icon(path).text_color(rgb(if on { colors().text } else { colors().muted })))
        .child(label.into())
}

/// Single-choice chip, for pickers that stand on their own (vendor, role, site). A label
/// wider than the row is cut short with an ellipsis.
pub fn chip(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    let c = control(id).max_w_full().h(px(28.)).px(px(10.)).border_1();
    if on {
        c.bg(rgb(colors().selected))
            .border_color(rgb(colors().accent_ink))
            .text_color(rgb(colors().accent_ink))
    } else {
        c.border_color(hairline())
            .text_color(rgb(colors().text_2))
            .hover(|s| s.bg(rgb(colors().card)).text_color(rgb(colors().text)))
    }
    .child(div().clip_line().child(label.into()))
}

/// Checkbox with its label, for on/off settings.
pub fn checkbox(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .flex_none()
        .max_w_full()
        .h(px(28.))
        .flex()
        .items_center()
        .gap(px(8.))
        .cursor_pointer()
        .text_size(px(13.))
        .text_color(rgb(if on { colors().text } else { colors().text_2 }))
        .child(
            div()
                .flex_none()
                .size(px(16.))
                .rounded(px(RADIUS_S))
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .map(|d| {
                    if on {
                        d.bg(rgb(colors().accent))
                            .border_color(rgb(colors().accent))
                            .child(icon(crate::assets::ICON_CHECK).text_color(rgb(ON_ACCENT)))
                    } else {
                        d.bg(rgb(colors().raised)).border_color(hairline())
                    }
                }),
        )
        .when(!label.is_empty(), |d| {
            d.child(div().clip_line().child(label))
        })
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
        .rounded(px(RADIUS))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(colors().raised)))
        .tooltip(tooltip(tip))
        .child(icon(path))
}

/// Camera actions retain readable foregrounds and a dark hover scrim in both themes.
pub fn video_button(
    id: impl Into<ElementId>,
    path: &'static str,
    tip: impl Into<SharedString>,
) -> Stateful<Div> {
    control(id)
        .size(px(28.))
        .px_0()
        .rounded(px(RADIUS))
        .hover(|s| s.bg(rgba(0xffffff26)))
        .tooltip(tooltip(tip))
        .child(icon(path).text_color(rgb(VIDEO_TEXT)))
}

/// A row of segmented items on a sunken track.
pub fn segmented() -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(RADIUS_L))
        .bg(rgb(colors().bg_deep))
        .border_1()
        .border_color(hairline())
}

/// Section title inside a panel.
pub fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(colors().text))
        .child(text.into())
}

/// Small label above a field or a group.
pub fn label(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .text_color(rgb(colors().text_2))
        .child(text.into())
}

/// Muted caption or hint.
pub fn hint(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .line_height(px(16.))
        .text_color(rgb(colors().muted))
        .child(text.into())
}

/// Safe single-line text helpers for GPUI 0.2.2.
///
/// GPUI 0.2.2 caches `WhiteSpace::Nowrap` text on the very first measurement pass, so calling
/// `.truncate()` inside a `flex_1()` (`0px` flex-basis) container permanently collapses text
/// to `"…"`. Use `.clip_line()` inside flexible/auto-sized boxes and `.truncate_at(width)`
/// only when an exact fixed pixel width applies directly to that element.
pub trait SingleLineExt: Styled + Sized {
    fn clip_line(self) -> Self {
        self.min_w_0().overflow_hidden().whitespace_nowrap()
    }

    fn truncate_at(self, width: f32) -> Self {
        self.w(px(width)).flex_none().truncate()
    }
}

impl<T: Styled> SingleLineExt for T {}

/// One line of text clipped at the container edge without ellipsis.
pub fn one_line(text: impl Into<SharedString>) -> Div {
    div().clip_line().child(text.into())
}

/// Mono meta text, like timestamps and counts.
pub fn meta(text: impl Into<SharedString>) -> Div {
    div()
        .font_family(MONO)
        .text_size(px(12.))
        .text_color(rgb(colors().muted))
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
        .rounded(px(RADIUS_L))
        .bg(rgb(colors().card))
        .border_1()
        .border_color(hairline())
}

/// Clickable list row with a hover step.
pub fn row(id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(ROW_H))
        .px(px(8.))
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded(px(RADIUS))
        .text_size(px(13.))
        .text_color(rgb(colors().text))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(colors().raised)))
}

/// Vertical hairline separator for toolbars.
pub fn vrule() -> Div {
    div().flex_none().w(px(1.)).h(px(20.)).bg(hairline())
}

/// Sharp square toggle switch (30x18).
pub fn switch_toggle(
    id: impl Into<ElementId>,
    label_text: impl Into<SharedString>,
    on: bool,
) -> Stateful<Div> {
    let label = label_text.into();
    div()
        .id(id)
        .flex_none()
        .max_w_full()
        .h(px(26.))
        .flex()
        .items_center()
        .gap(px(8.))
        .cursor_pointer()
        .text_size(px(12.))
        .text_color(rgb(if on { colors().text } else { colors().text_2 }))
        .child(
            div()
                .flex_none()
                .w(px(30.))
                .h(px(18.))
                .p(px(2.))
                .flex()
                .items_center()
                .justify_end()
                .when(!on, |d| d.justify_start())
                .bg(rgb(if on { colors().accent } else { colors().border }))
                .child(
                    div()
                        .size(px(14.))
                        .bg(rgb(if on { ON_ACCENT } else { 0xfdfcfb })),
                ),
        )
        .when(!label.is_empty(), |d| {
            d.child(div().clip_line().child(label))
        })
}

/// Crisp uppercase section label for drawers and inspectors.
pub fn section_label(text: impl Into<SharedString>) -> Div {
    div()
        .font_family(MONO)
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(colors().muted))
        .child(text.into())
}

/// Sharp monochrome or accent square avatar badge for user rosters and topbar menu.
pub fn avatar_box(initials: impl Into<SharedString>, size_px: f32, accent: bool) -> Div {
    div()
        .flex_none()
        .size(px(size_px))
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(if accent {
            rgb(colors().accent)
        } else {
            hairline()
        })
        .bg(rgb(if accent {
            colors().selected
        } else {
            colors().raised
        }))
        .font_family(MONO)
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(if accent {
            colors().accent_ink
        } else {
            colors().text
        }))
        .child(initials.into())
}

/// Sharp rectangular status badge with optional 7x7 square dot.
pub fn status_pill(label_text: impl Into<SharedString>, color: u32, with_dot: bool) -> Div {
    div()
        .flex_none()
        .h(px(22.))
        .px(px(8.))
        .flex()
        .items_center()
        .gap(px(5.))
        .bg(rgba((color << 8) | 0x1e))
        .border_1()
        .border_color(rgba((color << 8) | 0x44))
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(color))
        .when(with_dot, |d| d.child(dot(color)))
        .child(label_text.into())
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
            .rounded(px(RADIUS))
            .bg(rgb(colors().raised))
            .border_1()
            .border_color(hairline())
            .text_size(px(12.))
            .text_color(rgb(colors().text))
            .child(self.0.clone())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{
        DESTRUCTIVE_BG, ON_ACCENT, ThemeMode, VIDEO_BG, VIDEO_MUTED, VIDEO_TEXT, read_mode,
        save_mode,
    };

    #[test]
    fn theme_preference_survives_restarts_and_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("appearance");
        for mode in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::Dark] {
            save_mode(&path, mode).unwrap();
            assert_eq!(read_mode(&path), mode);
            assert_eq!(mode.opposite().opposite(), mode);
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn missing_or_invalid_preference_uses_dark_theme() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("appearance");
        assert_eq!(read_mode(&path), ThemeMode::Dark);
        std::fs::write(&path, "unknown").unwrap();
        assert_eq!(read_mode(&path), ThemeMode::Dark);
        std::fs::write(&path, "light\n").unwrap();
        assert_eq!(read_mode(&path), ThemeMode::Light);
    }

    #[test]
    fn failed_save_preserves_existing_preference() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("appearance");
        save_mode(&path, ThemeMode::Dark).unwrap();
        assert!(save_mode(&path.join("missing"), ThemeMode::Light).is_err());
        assert_eq!(read_mode(&path), ThemeMode::Dark);
    }

    fn luminance(color: u32) -> f64 {
        let channel = |shift: u32| {
            let value = f64::from((color >> shift) & 0xff_u32) / 255.;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }

    fn contrast(a: u32, b: u32) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn both_palettes_keep_text_controls_and_video_readable() {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let p = mode.palette();
            for surface in [p.bg, p.bg_deep, p.card, p.raised, p.hover, p.selected] {
                for text in [p.text, p.text_2, p.muted] {
                    assert!(
                        contrast(text, surface) >= 4.5,
                        "{mode:?} text {text:x} on {surface:x}"
                    );
                }
            }
            assert!(contrast(p.accent_ink, p.selected) >= 4.5);
            assert!(contrast(p.accent_ink, p.card) >= 4.5);
            assert!(contrast(ON_ACCENT, p.accent) >= 4.5);
            assert!(contrast(ON_ACCENT, p.accent_hover) >= 4.5);
            assert!(contrast(0xffffff, DESTRUCTIVE_BG) >= 4.5);
            for status in [p.ok, p.warn, p.danger] {
                assert!(
                    contrast(status, p.card) >= 4.5,
                    "{mode:?} status {status:x}"
                );
            }
        }
        assert!(contrast(VIDEO_TEXT, VIDEO_BG) >= 7.);
        assert!(contrast(VIDEO_MUTED, VIDEO_BG) >= 7.);
    }
}
