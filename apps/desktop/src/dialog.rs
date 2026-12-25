//! Modal dialogs (spec §6.1): one at a time, drawn over the whole window, with a focus
//! order of their own. `Root` owns the open [`Dialog`]; each kind renders through
//! [`DialogFrame`], and later stages add their kinds to the enum.
use std::rc::Rc;

use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{Site, VmsError};

use crate::add_shop::AddShop;
use crate::device_wizard::{DeviceWizard, RemoveDevice};
use crate::organize::LocationDialog;
use crate::problem_text::{message, sentence};
use crate::root::{Root, SidebarRow, input};
use crate::setup_transfer::SetupTransfer;
use crate::site_link_setup::SiteLinkSetup;
use crate::text_input::{Edited, FocusNext, FocusPrev, TextInput};
use crate::theme::*;

actions!(dialog, [Confirm, Cancel]);

/// Enter confirms from a dialog's text field and on the sign-in card; Escape cancels a
/// dialog; Tab and Shift-Tab stay inside the dialog. Bind after `text_input::bind_keys`.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("enter", Confirm, Some("Dialog > TextInput")),
        KeyBinding::new("enter", Confirm, Some("Login > TextInput")),
        KeyBinding::new("escape", Cancel, Some("Dialog > TextInput")),
        KeyBinding::new("escape", Cancel, Some("Dialog")),
        KeyBinding::new("tab", FocusNext, Some("Dialog")),
        KeyBinding::new("shift-tab", FocusPrev, Some("Dialog")),
    ]);
}

/// The open dialog.
pub enum Dialog {
    EditSite(Box<EditSite>),
    RemoveSite(RemoveSite),
    /// Add a device (Brand, Connect, Review) or edit one.
    Device(Box<DeviceWizard>),
    RemoveDevice(RemoveDevice),
    /// Create or edit a cross-brand location (camera group).
    Location(Box<LocationDialog>),
    /// The setup file chooser, Export and Import.
    Setup(Box<SetupTransfer>),
    /// Software update check, download, and install.
    Update,
    /// Keyboard shortcuts reference modal.
    Shortcuts,
    /// Erase local accounts, catalog data, and saved credentials to restart setup.
    ResetWorkstation(ResetWorkstation),
    /// Add a shop to the Site Link fleet by a one-time code.
    AddShop(Box<AddShop>),
    /// The hub address and owner token the shop console opens with at the next launch.
    SiteLink(Box<SiteLinkSetup>),
}

/// "Reset this computer?": typed confirmation gate before wiping local data.
pub struct ResetWorkstation {
    pub confirm: Entity<TextInput>,
    pub resetting: Option<u64>,
    pub error: Option<SharedString>,
    _edit: Subscription,
}

/// "Edit site": the site's name, time zone and map coordinates.
pub struct EditSite {
    pub site: Site,
    pub name: Entity<TextInput>,
    pub timezone: Entity<TextInput>,
    pub latitude: Entity<TextInput>,
    pub longitude: Entity<TextInput>,
    pub name_error: Option<SharedString>,
    pub timezone_error: Option<SharedString>,
    pub error: Option<SharedString>,
    /// Clear a field's error as soon as the person edits it.
    _edits: Vec<Subscription>,
}

/// "Remove site?": only offered for sites without devices.
pub struct RemoveSite {
    pub site: Site,
    pub error: Option<SharedString>,
}

impl Dialog {
    /// The fields of the current step in Tab order. The first one gets focus when the
    /// dialog opens or its step changes; without fields the dialog itself has focus.
    pub fn focus_order(&self, cx: &App) -> Vec<FocusHandle> {
        match self {
            Dialog::EditSite(d) => [&d.name, &d.timezone, &d.latitude, &d.longitude]
                .map(|input| input.focus_handle(cx))
                .to_vec(),
            Dialog::Device(w) => w.focus_order(cx),
            Dialog::Location(d) => vec![d.name.focus_handle(cx), d.filter.focus_handle(cx)],
            Dialog::Setup(s) => s.focus_order(cx),
            Dialog::ResetWorkstation(d) => vec![d.confirm.focus_handle(cx)],
            Dialog::AddShop(d) => d.focus_order(cx),
            Dialog::SiteLink(d) => d.focus_order(cx),
            Dialog::RemoveSite(_)
            | Dialog::RemoveDevice(_)
            | Dialog::Update
            | Dialog::Shortcuts => Vec::new(),
        }
    }

    /// Whether the dialog waits for a task. A busy dialog can't be dismissed.
    pub fn busy(&self) -> bool {
        match self {
            Dialog::EditSite(_)
            | Dialog::RemoveSite(_)
            | Dialog::Location(_)
            | Dialog::Update
            | Dialog::Shortcuts => false,
            Dialog::Device(w) => w.busy(),
            Dialog::RemoveDevice(d) => d.removing.is_some(),
            Dialog::Setup(s) => s.busy(),
            Dialog::ResetWorkstation(d) => d.resetting.is_some(),
            Dialog::AddShop(d) => d.adding(),
            Dialog::SiteLink(d) => d.busy(),
        }
    }

    /// Clears the password, code and passphrase fields, before the dialog goes away.
    pub fn forget_secrets(&self, cx: &mut App) {
        match self {
            Dialog::Device(w) => {
                w.pass.update(cx, |t, cx| t.set_text("", cx));
                if let Some(flow) = w.guided.as_ref().and_then(|g| g.accounts.as_ref()) {
                    flow.forget_secrets(cx);
                }
            }
            Dialog::Setup(s) => s.forget_secrets(cx),
            Dialog::ResetWorkstation(d) => d.confirm.update(cx, |t, cx| t.set_text("", cx)),
            Dialog::SiteLink(d) => d.token.update(cx, |t, cx| t.set_text("", cx)),
            Dialog::EditSite(_)
            | Dialog::RemoveSite(_)
            | Dialog::RemoveDevice(_)
            | Dialog::Location(_)
            | Dialog::Update
            | Dialog::Shortcuts
            | Dialog::AddShop(_) => {}
        }
    }
}

/// The frame every dialog shares: a scrim over the window, and a card with the title, a
/// scrolling body and the footer actions. The card holds the "Dialog" key context, so
/// Enter confirms, Escape cancels and Tab cycles through the focus order.
pub struct DialogFrame {
    title: SharedString,
    width: f32,
    /// Step labels and the index of the current one.
    steps: Option<(&'static [&'static str], usize)>,
    body_id: ElementId,
    body: Vec<AnyElement>,
    footer_left: Vec<AnyElement>,
    footer_right: Vec<AnyElement>,
    focus_order: Vec<FocusHandle>,
}

impl FluentBuilder for DialogFrame {}

impl DialogFrame {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            width: 440.,
            steps: None,
            body_id: "dialog-body".into(),
            body: Vec::new(),
            footer_left: Vec::new(),
            footer_right: Vec::new(),
            focus_order: Vec::new(),
        }
    }

    /// Step labels under the title ("Brand · Connect · Review"), `current` in full text.
    pub fn steps(mut self, labels: &'static [&'static str], current: usize) -> Self {
        self.steps = Some((labels, current));
        self
    }

    /// Scroll id of the body; key it by step so each step starts at the top.
    pub fn body_id(mut self, id: impl Into<ElementId>) -> Self {
        self.body_id = id.into();
        self
    }

    /// Card width in pixels (440 by default).
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// Adds a block to the body.
    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.body.push(child.into_any_element());
        self
    }

    /// Adds an action to the left side of the footer, like "Back".
    pub fn footer_left(mut self, action: impl IntoElement) -> Self {
        self.footer_left.push(action.into_any_element());
        self
    }

    /// Adds an action to the right side of the footer, left to right.
    pub fn footer_right(mut self, action: impl IntoElement) -> Self {
        self.footer_right.push(action.into_any_element());
        self
    }

    /// Fields Tab cycles through, in order (from [`Dialog::focus_order`]).
    pub fn focus_order(mut self, order: Vec<FocusHandle>) -> Self {
        self.focus_order = order;
        self
    }

    pub fn render(self, focus: &FocusHandle, cx: &mut Context<Root>) -> AnyElement {
        let next = Rc::new(self.focus_order);
        let prev = next.clone();
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x000000a6))
            .occlude()
            .child(
                div()
                    .id("dialog")
                    .debug_selector(|| "dialog-card".into())
                    .key_context("Dialog")
                    .track_focus(focus)
                    .on_action(
                        cx.listener(|root, _: &Confirm, window, cx| {
                            root.confirm_dialog(window, cx)
                        }),
                    )
                    .on_action(
                        cx.listener(|root, _: &Cancel, window, cx| root.cancel_dialog(window, cx)),
                    )
                    .capture_action(cx.listener(move |root, _: &FocusNext, window, cx| {
                        cycle_focus(&next, &root.dialog_focus, true, window);
                        cx.stop_propagation();
                    }))
                    .capture_action(cx.listener(move |root, _: &FocusPrev, window, cx| {
                        cycle_focus(&prev, &root.dialog_focus, false, window);
                        cx.stop_propagation();
                    }))
                    .w(px(self.width))
                    .max_w(relative(0.95))
                    .max_h(relative(0.9))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .bg(rgb(colors().card))
                    .rounded(px(RADIUS_L))
                    .border_1()
                    .border_color(hairline())
                    .shadow_lg()
                    .child(
                        div()
                            .flex_none()
                            .px(px(20.))
                            .py(px(14.))
                            .border_b_1()
                            .border_color(hairline())
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(12.))
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(colors().text))
                                    .child(self.title),
                            )
                            .when_some(self.steps, |d, (labels, current)| {
                                d.child(step_labels(labels, current))
                            }),
                    )
                    .child(
                        div()
                            .id(self.body_id)
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .px(px(20.))
                            .py(px(16.))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .w_full()
                                    .flex_none()
                                    .flex()
                                    .flex_col()
                                    .gap(px(14.))
                                    .children(self.body),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(20.))
                            .py(px(12.))
                            .border_t_1()
                            .border_color(hairline())
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .when(self.footer_left.is_empty(), |d| d.justify_end())
                            .when(!self.footer_left.is_empty(), |d| d.justify_between())
                            .gap(px(8.))
                            .when(!self.footer_left.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(8.))
                                        .children(self.footer_left),
                                )
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.))
                                    .children(self.footer_right),
                            ),
                    ),
            )
            .into_any_element()
    }
}

/// Clean unboxed typography steps ("1 Brand · 2 Connect · 3 Review").
fn step_labels(labels: &'static [&'static str], current: usize) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.))
        .text_size(px(12.))
        .children(labels.iter().enumerate().map(|(i, step)| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .when(i > 0, |d| {
                    d.child(div().text_color(rgb(colors().muted)).child("·"))
                })
                .child(
                    div()
                        .when(i < current, |d| d.text_color(rgb(colors().text_2)))
                        .when(i == current, |d| {
                            d.font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors().text))
                        })
                        .when(i > current, |d| d.text_color(rgb(colors().muted)))
                        .child(format!("{} {step}", i + 1)),
                )
        }))
}

/// Moves focus to the next (or previous) handle of `order`, wrapping around; `fallback`
/// takes focus when the step has no fields.
fn cycle_focus(order: &[FocusHandle], fallback: &FocusHandle, forward: bool, window: &mut Window) {
    let n = order.len();
    if n == 0 {
        window.focus(fallback);
        return;
    }
    let at = order.iter().position(|h| h.is_focused(window));
    let next = match (at, forward) {
        (Some(i), true) => (i + 1) % n,
        (Some(i), false) => (i + n - 1) % n,
        (None, true) => 0,
        (None, false) => n - 1,
    };
    window.focus(&order[next]);
}

/// A field with its error (if any) and a hint under the input.
pub(crate) fn checked_field(
    label_text: &'static str,
    input: &Entity<TextInput>,
    error: Option<&SharedString>,
    hint_text: Option<&'static str>,
) -> Div {
    field(label_text, input.clone())
        .when_some(error.cloned(), |d, e| d.child(field_error(e)))
        .when_some(hint_text, |d, h| d.child(hint(h)))
}

pub(crate) fn set_site_coordinates(
    site: &mut Site,
    latitude: &str,
    longitude: &str,
) -> Result<(), VmsError> {
    let parse = |label: &str, value: &str| {
        let value = value.trim();
        if value.is_empty() {
            Ok(None)
        } else {
            value
                .parse()
                .map(Some)
                .map_err(|_| VmsError::Validation(format!("{label} must be a number")))
        }
    };
    site.set_coordinates(parse("latitude", latitude)?, parse("longitude", longitude)?)
}

impl Root {
    /// Opens `dialog` over everything else and focuses its first field. Focus goes back
    /// to where it was when the dialog closes.
    pub fn open_dialog(&mut self, dialog: Dialog, window: &mut Window, cx: &mut Context<Self>) {
        match self.dialog.take() {
            // A dialog replaced by another one still lets go of its secrets.
            Some(replaced) => replaced.forget_secrets(cx),
            None => self.dialog_prev_focus = window.focused(cx),
        }
        self.dialog = Some(dialog);
        self.refocus_dialog(window, cx);
        cx.notify();
    }

    /// Closes the dialog (dropping it and its inputs) and restores the focus saved when
    /// it opened.
    pub fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A guided Add device lets go of its picture check and an unsaved passed test.
        self.release_review();
        self.release_accounts(cx);
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        dialog.forget_secrets(cx);
        match self.dialog_prev_focus.take() {
            Some(prev) => window.focus(&prev),
            None if self.screen == crate::root::Screen::Main => window.focus(&self.workspace_focus),
            None => window.blur(),
        }
        cx.notify();
    }

    /// Focuses the first field of the dialog's current step, else the dialog itself. Call
    /// it after every step change and after a native panel (file picker) returns.
    pub fn refocus_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &self.dialog else { return };
        match dialog.focus_order(cx).first() {
            Some(first) => window.focus(first),
            None => window.focus(&self.dialog_focus),
        }
    }

    /// Escape or Cancel: closes the dialog unless it waits for a task. After an import it
    /// closes as "Done" does; on the export's "Replace …?" it goes back to the form, as that
    /// step's Cancel does.
    pub fn cancel_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker_open {
            return;
        }
        match &self.dialog {
            Some(dialog) if dialog.busy() => {}
            Some(Dialog::Update) if self.update.is_busy() || self.update.is_downloading() => {}
            Some(Dialog::Setup(s)) if s.imported() => self.close_import(window, cx),
            Some(Dialog::Setup(s)) if s.replacing() => self.keep_existing_file(window, cx),
            _ => self.close_dialog(window, cx),
        }
    }

    /// Enter in a dialog field.
    fn confirm_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.dialog {
            Some(Dialog::EditSite(_)) => self.save_site_dialog(window, cx),
            Some(Dialog::Device(_)) => self.confirm_device_wizard(window, cx),
            Some(Dialog::Location(d)) => {
                if d.name.focus_handle(cx).is_focused(window) {
                    self.save_location_dialog(window, cx);
                }
            }
            Some(Dialog::Setup(_)) => self.confirm_setup(window, cx),
            Some(Dialog::ResetWorkstation(_)) => self.confirm_reset_workstation(window, cx),
            Some(Dialog::AddShop(_)) => self.get_shop_code(window, cx),
            Some(Dialog::SiteLink(_)) => self.save_site_link(window, cx),
            // Removing takes a click on the button.
            Some(
                Dialog::RemoveSite(_)
                | Dialog::RemoveDevice(_)
                | Dialog::Update
                | Dialog::Shortcuts,
            )
            | None => {}
        }
    }

    /// The open dialog, drawn last so it covers the window.
    pub fn render_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.dialog.as_ref()?;
        let frame = match dialog {
            Dialog::EditSite(d) => self.edit_site_frame(d, cx),
            Dialog::RemoveSite(d) => self.remove_site_frame(d, cx),
            Dialog::Device(w) => self.device_wizard_frame(w, cx),
            Dialog::RemoveDevice(d) => self.remove_device_frame(d, cx),
            Dialog::Location(d) => self.location_dialog_frame(d, cx),
            Dialog::Setup(s) => self.setup_frame(s, cx),
            Dialog::Update => self.update_dialog_frame(cx),
            Dialog::Shortcuts => self.shortcuts_dialog_frame(cx),
            Dialog::ResetWorkstation(d) => self.reset_workstation_frame(d, cx),
            Dialog::AddShop(d) => self.add_shop_frame(d, cx),
            Dialog::SiteLink(d) => self.site_link_frame(d, cx),
        };
        Some(
            frame
                .focus_order(dialog.focus_order(cx))
                .render(&self.dialog_focus, cx),
        )
    }

    pub fn open_edit_site(&mut self, site: Site, window: &mut Window, cx: &mut Context<Self>) {
        let name = input(cx, "e.g. Jakarta office", false, &site.name);
        let timezone = input(cx, "Asia/Jakarta", false, &site.timezone);
        let latitude = input(
            cx,
            "e.g. -6.2088",
            false,
            &site.latitude.map(|v| v.to_string()).unwrap_or_default(),
        );
        let longitude = input(
            cx,
            "e.g. 106.8456",
            false,
            &site.longitude.map(|v| v.to_string()).unwrap_or_default(),
        );
        let mut edits = vec![
            cx.subscribe(&name, |root, _, _: &Edited, cx| {
                if let Some(Dialog::EditSite(d)) = &mut root.dialog {
                    d.name_error = None;
                    d.error = None;
                    cx.notify();
                }
            }),
            cx.subscribe(&timezone, |root, _, _: &Edited, cx| {
                if let Some(Dialog::EditSite(d)) = &mut root.dialog {
                    d.timezone_error = None;
                    d.error = None;
                    cx.notify();
                }
            }),
        ];
        edits.extend([&latitude, &longitude].map(|field| {
            cx.subscribe(field, |root, _, _: &Edited, cx| {
                if let Some(Dialog::EditSite(d)) = &mut root.dialog {
                    d.error = None;
                    cx.notify();
                }
            })
        }));
        let dialog = EditSite {
            site,
            name,
            timezone,
            latitude,
            longitude,
            name_error: None,
            timezone_error: None,
            error: None,
            _edits: edits,
        };
        self.open_dialog(Dialog::EditSite(Box::new(dialog)), window, cx);
    }

    fn save_site_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::EditSite(d)) = &mut self.dialog else {
            return;
        };
        let mut site = d.site.clone();
        site.name = d.name.read(cx).text().trim().to_string();
        let typed = d.timezone.read(cx).text();
        d.error = None;
        d.timezone_error = None;
        match vms_application::normalize_timezone(&typed) {
            Some(tz) => site.timezone = tz,
            None => d.timezone_error = Some("Unknown time zone".into()),
        }
        // The time zone is either valid now or still the saved one, so only the name fails.
        d.name_error = site.validate().err().map(|e| message(&e).into());
        let invalid = if d.name_error.is_some() {
            Some(d.name.focus_handle(cx))
        } else if d.timezone_error.is_some() {
            Some(d.timezone.focus_handle(cx))
        } else {
            None
        };
        if let Some(field) = invalid {
            window.focus(&field);
            cx.notify();
            return;
        }
        if let Err(e) = set_site_coordinates(
            &mut site,
            &d.latitude.read(cx).text(),
            &d.longitude.read(cx).text(),
        ) {
            d.error = Some(message(&e).into());
            cx.notify();
            return;
        }
        match self.app.save_site(&site) {
            Ok(()) => {
                self.close_dialog(window, cx);
                self.reload();
                self.set_status(format!("Saved {}", site.name), false);
            }
            Err(e) => {
                if let Some(Dialog::EditSite(d)) = &mut self.dialog {
                    match &e {
                        VmsError::Validation(m) if m.contains("name") => {
                            d.name_error = Some(sentence(m).into());
                            window.focus(&d.name.focus_handle(cx));
                        }
                        _ => d.error = Some(message(&e).into()),
                    }
                }
            }
        }
        cx.notify();
    }

    fn edit_site_frame(&self, d: &EditSite, cx: &mut Context<Self>) -> DialogFrame {
        DialogFrame::new("Edit site")
            .child(checked_field(
                "Site name",
                &d.name,
                d.name_error.as_ref(),
                None,
            ))
            .child(checked_field(
                "Time zone",
                &d.timezone,
                d.timezone_error.as_ref(),
                Some("For example Asia/Jakarta (WIB), Asia/Makassar (WITA) or Asia/Jayapura (WIT)"),
            ))
            .child(checked_field(
                "Latitude (optional)",
                &d.latitude,
                None,
                None,
            ))
            .child(checked_field(
                "Longitude (optional)",
                &d.longitude,
                None,
                None,
            ))
            .when_some(d.error.clone(), |f, e| {
                f.child(notice(NoticeKind::Error, "Couldn't save the site", e))
            })
            .footer_right(
                button("site-cancel", "Cancel")
                    .on_click(cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx))),
            )
            .footer_right(
                primary("site-save", "Save")
                    .on_click(cx.listener(|this, _, window, cx| this.save_site_dialog(window, cx))),
            )
    }

    pub fn open_remove_site(&mut self, site: Site, window: &mut Window, cx: &mut Context<Self>) {
        self.open_dialog(
            Dialog::RemoveSite(RemoveSite { site, error: None }),
            window,
            cx,
        );
    }

    fn remove_site(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::RemoveSite(d)) = &self.dialog else {
            return;
        };
        let (id, name) = (d.site.id.clone(), d.site.name.clone());
        match self.app.delete_site(&id) {
            Ok(()) => {
                self.close_dialog(window, cx);
                if self.selected_row == Some(SidebarRow::Site(id)) {
                    self.selected_row = None;
                }
                self.reload();
                self.set_status(format!("Removed {name}"), false);
            }
            Err(e) => {
                if let Some(Dialog::RemoveSite(d)) = &mut self.dialog {
                    d.error = Some(message(&e).into());
                }
            }
        }
        cx.notify();
    }

    fn remove_site_frame(&self, d: &RemoveSite, cx: &mut Context<Self>) -> DialogFrame {
        DialogFrame::new("Remove site?")
            .width(400.)
            .child(
                div()
                    .text_color(rgb(colors().text_2))
                    .child(format!("{} is removed from this computer", d.site.name)),
            )
            .when_some(d.error.clone(), |f, e| {
                f.child(notice(NoticeKind::Error, "Couldn't remove the site", e))
            })
            .footer_right(
                button("site-keep", "Cancel")
                    .on_click(cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx))),
            )
            .footer_right(
                danger("site-remove", "Remove site")
                    .on_click(cx.listener(|this, _, window, cx| this.remove_site(window, cx))),
            )
    }

    pub fn open_reset_workstation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.app.remote().is_some() {
            return;
        }
        if self.screen == crate::root::Screen::Main {
            let is_owner = self
                .app
                .current_user()
                .is_some_and(|u| u.role == vms_domain::Role::SystemOwner);
            if !is_owner || self.rec.export_cancel.is_some() {
                return;
            }
        }
        let confirm = input(cx, "Type RESET", false, "");
        let edit = cx.subscribe(&confirm, |root, _, _: &Edited, cx| {
            if let Some(Dialog::ResetWorkstation(d)) = &mut root.dialog {
                d.error = None;
                cx.notify();
            }
        });
        self.open_dialog(
            Dialog::ResetWorkstation(ResetWorkstation {
                confirm,
                resetting: None,
                error: None,
                _edit: edit,
            }),
            window,
            cx,
        );
    }

    pub(crate) fn confirm_reset_workstation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Dialog::ResetWorkstation(d)) = &self.dialog else {
            return;
        };
        if d.resetting.is_some()
            || !d
                .confirm
                .read(cx)
                .text()
                .trim()
                .eq_ignore_ascii_case("RESET")
        {
            return;
        }
        let generation = self.next_gen();
        if let Some(Dialog::ResetWorkstation(d)) = &mut self.dialog {
            d.resetting = Some(generation);
            d.error = None;
        }
        let app = self.app.clone();
        let session = self.session_gen;
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { app.reset_workstation() })
                .await;
            let _ = this.update_in(cx, |root, window, cx| {
                if root.session_gen != session {
                    return;
                }
                let matches_gen = matches!(
                    &root.dialog,
                    Some(Dialog::ResetWorkstation(d)) if d.resetting == Some(generation)
                );
                if !matches_gen {
                    return;
                }
                match result {
                    Ok(()) => {
                        root.close_dialog(window, cx);
                        root.logout(window, cx);
                        root.refusals = crate::device_rules::Refusals::default();
                        root.bootstrap = true;
                        root.login.remember_me = false;
                        root.login.auto_login = false;
                        root.login.notice = None;
                        window.focus(&root.login.user.focus_handle(cx));
                        root.set_status(
                            "This computer was reset. Create a new system owner or import a .uvms file.",
                            false,
                        );
                    }
                    Err(e) => {
                        if let Some(Dialog::ResetWorkstation(d)) = &mut root.dialog {
                            d.resetting = None;
                            d.error = Some(message(&e).into());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn reset_workstation_frame(&self, d: &ResetWorkstation, cx: &mut Context<Self>) -> DialogFrame {
        let busy = d.resetting.is_some();
        let unlocked = d
            .confirm
            .read(cx)
            .text()
            .trim()
            .eq_ignore_ascii_case("RESET");
        let cancel_btn = button("reset-cancel", "Cancel")
            .when(busy, |b| b.opacity(0.5).cursor_default())
            .when(!busy, |b| {
                b.on_click(cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)))
            });
        let action_btn = if busy {
            danger_busy("reset-busy", "Resetting…")
        } else if unlocked {
            danger("reset-confirm", "Reset this computer").on_click(
                cx.listener(|this, _, window, cx| this.confirm_reset_workstation(window, cx)),
            )
        } else {
            danger("reset-disabled", "Reset this computer")
                .opacity(0.45)
                .cursor_default()
        };
        DialogFrame::new("Reset this computer?")
            .width(460.)
            .child(notice(
                NoticeKind::Warn,
                "All local accounts, cameras, and saved passwords will be erased",
                "Sites, devices, saved device passwords, user accounts, and layouts on this computer will be permanently deleted. Exported MP4 clips in the exports folder are kept. Afterwards you can create a new system owner or import a .uvms backup.",
            ))
            .child(field_hint(
                "Confirmation",
                d.confirm.clone(),
                "Type RESET to unlock the reset button",
            ))
            .when_some(d.error.clone(), |f, e| {
                f.child(notice(NoticeKind::Error, "Couldn't reset this computer", e))
            })
            .footer_right(cancel_btn)
            .footer_right(action_btn)
    }
}
