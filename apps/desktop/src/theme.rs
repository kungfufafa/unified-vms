use gpui::{
    Div, ElementId, InteractiveElement, ParentElement, SharedString, Stateful, Styled, div, rgb,
};

pub const BG: u32 = 0x111318;
pub const PANEL: u32 = 0x181b21;
pub const BORDER: u32 = 0x2a2e37;
pub const TEXT: u32 = 0xe6e6e6;
pub const MUTED: u32 = 0x8b93a1;
pub const ACCENT: u32 = 0x3b82f6;
pub const DANGER: u32 = 0xef4444;
pub const OK: u32 = 0x22c55e;
pub const WARN: u32 = 0xf59e0b;

pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .bg(rgb(0x2a2f3a))
        .hover(|s| s.bg(rgb(0x353b48)))
        .cursor_pointer()
        .text_sm()
        .child(label.into())
}

pub fn primary(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    button(id, label)
        .bg(rgb(ACCENT))
        .hover(|s| s.bg(rgb(0x2563eb)))
}

pub fn toggle(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    let b = button(id, label);
    if on { b.bg(rgb(ACCENT)) } else { b }
}

pub fn heading(text: impl Into<SharedString>) -> Div {
    div().text_xs().text_color(rgb(MUTED)).child(text.into())
}

pub fn field(label: impl Into<SharedString>, input: impl gpui::IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(heading(label))
        .child(input)
}
