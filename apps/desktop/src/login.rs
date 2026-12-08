//! The sign-in card, which creates the first administrator when no account exists yet.
//! Argon2 makes signing in slow on purpose, so both run on the background executor.
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_application::{SecretString, Session};
use vms_domain::{Action, Role, User, VmsError, VmsResult};

use crate::dialog::Confirm;
use crate::problem_text::{message, sentence};
use crate::root::{Root, Screen, input};
use crate::text_input::{Edited, TextInput};
use crate::theme::*;

pub struct LoginForm {
    pub user: Entity<TextInput>,
    pub display: Entity<TextInput>,
    pub pass: Entity<TextInput>,
    /// "Repeat password", when creating the first administrator.
    pub repeat: Entity<TextInput>,
    /// Signing in (or creating the administrator) runs now.
    pub busy: bool,
    pub errors: LoginErrors,
    /// A line on the card, like why the session ended.
    pub notice: Option<SharedString>,
    /// Clear a field's error as soon as the person edits it.
    _edits: Vec<Subscription>,
}

/// Errors under the field they belong to, and one for the whole card.
#[derive(Default)]
pub struct LoginErrors {
    pub user: Option<SharedString>,
    pub display: Option<SharedString>,
    pub pass: Option<SharedString>,
    pub repeat: Option<SharedString>,
    pub form: Option<SharedString>,
}

#[derive(Clone, Copy)]
enum Field {
    User,
    Display,
    Pass,
    Repeat,
}

impl LoginForm {
    pub fn new(cx: &mut Context<Root>) -> Self {
        let user = input(cx, "username", false, "");
        let display = input(cx, "display name", false, "");
        let pass = input(cx, "password", true, "");
        let repeat = input(cx, "password", true, "");
        let edits = [
            (&user, Field::User),
            (&display, Field::Display),
            (&pass, Field::Pass),
            (&repeat, Field::Repeat),
        ]
        .map(|(entity, field)| {
            cx.subscribe(entity, move |root, _, _: &Edited, cx| {
                let e = &mut root.login.errors;
                match field {
                    Field::User => e.user = None,
                    Field::Display => e.display = None,
                    Field::Pass => e.pass = None,
                    Field::Repeat => e.repeat = None,
                }
                e.form = None;
                cx.notify();
            })
        })
        .into();
        Self {
            user,
            display,
            pass,
            repeat,
            busy: false,
            errors: LoginErrors::default(),
            notice: None,
            _edits: edits,
        }
    }

    fn input(&self, field: Field) -> &Entity<TextInput> {
        match field {
            Field::User => &self.user,
            Field::Display => &self.display,
            Field::Pass => &self.pass,
            Field::Repeat => &self.repeat,
        }
    }

    fn set_error(&mut self, field: Field, text: impl Into<SharedString>) {
        let text = Some(text.into());
        match field {
            Field::User => self.errors.user = text,
            Field::Display => self.errors.display = text,
            Field::Pass => self.errors.pass = text,
            Field::Repeat => self.errors.repeat = text,
        }
    }

    /// Empties the password fields: after a sign-in, a rejection and a sign-out.
    fn clear_passwords(&self, cx: &mut Context<Root>) {
        for i in [&self.pass, &self.repeat] {
            i.update(cx, |t, cx| t.set_text("", cx));
        }
    }
}

/// The field a bootstrap validation message is about, from the start of the message.
fn bootstrap_field(msg: &str) -> Option<Field> {
    if msg.starts_with("username") {
        Some(Field::User)
    } else if msg.starts_with("display name") {
        Some(Field::Display)
    } else if msg.starts_with("password") {
        Some(Field::Pass)
    } else {
        None
    }
}

impl Root {
    pub fn render_login(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let bootstrap = self.bootstrap;
        let f = &self.login;
        let field_with = |label_text: &'static str,
                          entity: &Entity<TextInput>,
                          error: &Option<SharedString>,
                          hint_text: Option<&'static str>| {
            field(label_text, entity.clone())
                .when_some(error.clone(), |d, e| d.child(field_error(e)))
                .when_some(hint_text, |d, h| d.child(hint(h)))
        };
        let label = match (bootstrap, f.busy) {
            (true, false) => "Create administrator",
            (true, true) => "Creating administrator…",
            (false, false) => "Sign in",
            (false, true) => "Signing in…",
        };
        let submit = if f.busy {
            primary_busy("login", label)
        } else {
            primary("login", label)
                .on_click(cx.listener(|this, _, window, cx| this.submit_login(window, cx)))
        };
        div()
            .size_full()
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .absolute()
                    .top(px(20.))
                    .right(px(20.))
                    .child(self.render_theme_toggle(cx)),
            )
            .child(
                div()
                    .key_context("Login")
                    .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                        this.submit_login(window, cx)
                    }))
                    .w(px(400.))
                    .p(px(32.))
                    .flex()
                    .flex_col()
                    .gap(px(24.))
                    .bg(rgb(colors().card))
                    .rounded(px(RADIUS_L))
                    .border_1()
                    .border_color(hairline())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(img(crate::assets::LOGO).size(px(40.)).flex_none())
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(px(18.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("Unified VMS"),
                                    )
                                    .child(hint(if bootstrap {
                                        "First account, for IT or the system owner"
                                    } else {
                                        "Sign in to view your sites and cameras"
                                    })),
                            ),
                    )
                    .when_some(f.notice.clone(), |d, n| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .text_size(px(12.))
                                .text_color(rgb(colors().text_2))
                                .child(dot(colors().warn))
                                .child(n),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(16.))
                            .child(field_with("Username", &f.user, &f.errors.user, None))
                            .when(bootstrap, |d| {
                                d.child(field_with(
                                    "Display name",
                                    &f.display,
                                    &f.errors.display,
                                    None,
                                ))
                            })
                            .child(field_with(
                                "Password",
                                &f.pass,
                                &f.errors.pass,
                                bootstrap.then_some(
                                    "At least 10 characters with 3 of: lowercase, uppercase, digit, symbol",
                                ),
                            ))
                            .when(bootstrap, |d| {
                                d.child(field_with(
                                    "Repeat password",
                                    &f.repeat,
                                    &f.errors.repeat,
                                    None,
                                ))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(12.))
                            .when_some(f.errors.form.clone(), |d, e| d.child(field_error(e)))
                            .child(submit.h(px(40.))),
                    )
                    .when(bootstrap, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_center()
                                .gap(px(4.))
                                .child(hint("Moving from another computer?"))
                                .child(
                                    text_button("first-run-import", "Import a setup file")
                                        .text_size(px(12.))
                                        .when(f.busy, |b| b.opacity(0.5).cursor_default())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_import_setup(window, cx)
                                        })),
                                ),
                        )
                    }),
            )
    }

    /// Enter on the card or the button: checks the form, then signs in (or creates the
    /// first administrator and signs in) off the UI thread.
    pub fn submit_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.login.busy || self.screen != Screen::Login {
            return;
        }
        let bootstrap = self.bootstrap;
        let f = &mut self.login;
        let user = f.user.read(cx).text().trim().to_string();
        let display = f.display.read(cx).text().trim().to_string();
        let display = if display.is_empty() {
            user.clone()
        } else {
            display
        };
        let pass = f.pass.read(cx).text();
        f.errors = LoginErrors::default();
        f.notice = None;
        let empty = if user.is_empty() {
            Some(Field::User)
        } else if pass.is_empty() {
            Some(Field::Pass)
        } else {
            None
        };
        if let Some(field) = empty {
            window.focus(&f.input(field).focus_handle(cx));
            cx.notify();
            return;
        }
        if bootstrap {
            let invalid = match User::new(&user, &display, Role::SystemOwner) {
                Err(VmsError::Validation(m)) => {
                    Some((bootstrap_field(&m).unwrap_or(Field::User), sentence(&m)))
                }
                Err(e) => Some((Field::User, message(&e))),
                Ok(_) if f.repeat.read(cx).text() != pass => {
                    f.repeat.update(cx, |t, cx| t.set_text("", cx));
                    Some((Field::Repeat, "Passwords don't match".to_string()))
                }
                Ok(_) => None,
            };
            if let Some((field, text)) = invalid {
                f.set_error(field, text);
                window.focus(&f.input(field).focus_handle(cx));
                cx.notify();
                return;
            }
        }
        f.busy = true;
        self.session_gen += 1;
        let session = self.session_gen;
        let app = self.app.clone();
        let pass = SecretString::new(pass);
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if bootstrap {
                        app.bootstrap_admin(&user, &display, pass.expose())?;
                    }
                    app.login(&user, pass.expose())
                })
                .await;
            let _ = this.update_in(cx, |root, window, cx| {
                root.finish_login(session, result, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_login(
        &mut self,
        session: u64,
        result: VmsResult<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if session != self.session_gen || self.screen != Screen::Login {
            return;
        }
        self.login.busy = false;
        match result {
            Ok(s) => self.show_main(&s.user, window, cx),
            Err(e) => self.show_login_error(&e, window, cx),
        }
        cx.notify();
    }

    /// Switches to the main screen for `user`, who just signed in (on the card, or through
    /// a first-run import): loads the catalog and restores their last view on the next
    /// frame.
    pub fn show_main(&mut self, user: &User, window: &mut Window, cx: &mut Context<Self>) {
        self.login.clear_passwords(cx);
        self.screen = Screen::Main;
        self.bootstrap = false;
        window.blur();
        self.set_status(
            format!("Signed in as {} ({})", user.display_name, user.role.label()),
            false,
        );
        self.reload();
        self.pending_restore = true;
        if self.app.can(Action::ManageDevice) {
            self.check_secrets(cx);
        }
    }

    /// Puts a failed sign-in on the card. The password stays unless it was rejected.
    fn show_login_error(&mut self, e: &VmsError, window: &mut Window, cx: &mut Context<Self>) {
        let was_bootstrap = self.bootstrap;
        // Someone may have created the first account meanwhile.
        self.bootstrap = self.app.needs_bootstrap().unwrap_or(was_bootstrap);
        let f = &mut self.login;
        let field = match e {
            VmsError::Unauthenticated if !was_bootstrap => {
                f.errors.form =
                    Some("Wrong username or password, or the account is disabled".into());
                Some(Field::Pass)
            }
            VmsError::Validation(m) if was_bootstrap && !self.bootstrap => {
                f.notice = Some(sentence(m).into());
                None
            }
            VmsError::Validation(m) if was_bootstrap => match bootstrap_field(m) {
                Some(field) => {
                    f.set_error(field, sentence(m));
                    Some(field)
                }
                None => {
                    f.errors.form = Some(sentence(m).into());
                    None
                }
            },
            e => {
                f.errors.form = Some(message(e).into());
                None
            }
        };
        if let Some(field) = field {
            if matches!(field, Field::Pass) {
                f.clear_passwords(cx);
            }
            window.focus(&f.input(field).focus_handle(cx));
        }
    }

    pub fn logout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for t in &mut self.tiles {
            t.clear(window);
        }
        self.app.logout();
        self.screen = Screen::Login;
        self.session_gen += 1;
        if let Some(dialog) = self.dialog.take() {
            dialog.forget_secrets(cx);
        }
        self.dialog_prev_focus = None;
        self.secrets_ok = true;
        self.sites.clear();
        self.devices.clear();
        self.channels.clear();
        self.capabilities.clear();
        self.device_health.clear();
        self.device_checks.clear();
        self.perms = crate::root::Perms::default();
        // Wrong-password counts and held-back passwords stay: the device's lockout doesn't end
        // with a sign-out, and vms-media keeps holding a refused password back.
        self.last_site = None;
        self.tour = None;
        self.ptz_tile = None;
        self.audio_tile = None;
        self.stop_talk();
        self.sync_playback = false;
        self.found = crate::device_tools::FoundDevices::default();
        self.events = crate::events::EventsState::new();
        self.alarms = crate::alarms::LiveAlarms::new();
        self.selected_row = None;
        self.active_view = crate::location_rules::ActiveView::Free;
        self.free_view = None;
        self.sidebar_tab = crate::location_rules::SidebarTab::Devices;
        self.collapsed_devices.clear();
        self.collapsed_groups.clear();
        self.audit.clear();
        self.groups.clear();
        self.layouts.clear();
        self.editor = None;
        self.pending_restore = false;
        self.page = crate::root::Page::Live;
        self.show_recordings = false;
        self.admin.users.clear();
        self.admin.edit = None;
        self.admin.new_role = vms_domain::Role::Operator;
        self.admin.new_grants.clear();
        self.admin.creating = false;
        if let Some(c) = self.rec.export_cancel.take() {
            c.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        // Stops the connection checks after an import. An open file panel stays marked
        // until it closes, so no second one opens meanwhile.
        self.setup_checks = None;
        self.rec = crate::root::RecState::new();
        self.layout_shared = false;
        self.login.busy = false;
        self.login.errors = LoginErrors::default();
        self.login.notice = None;
        self.login.clear_passwords(cx);
        for i in [
            &self.login.display,
            &self.admin.new_name,
            &self.admin.new_display,
            &self.admin.new_pass,
            &self.search,
            &self.group_name,
            &self.layout_name,
        ] {
            i.update(cx, |t, cx| t.set_text("", cx));
        }
        window.focus(&self.login.user.focus_handle(cx));
        self.set_status("Signed out", false);
        cx.notify();
    }
}
