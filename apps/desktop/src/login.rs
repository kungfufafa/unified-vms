//! The sign-in card, which creates the first administrator when no account exists yet.
//! Argon2 makes signing in slow on purpose, so both run on the background executor.
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_application::{SecretString, Session};
use vms_domain::{Role, User, VmsError, VmsResult};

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
    /// Keep username and password in the OS secret store for the next launch.
    pub remember_me: bool,
    /// Sign in automatically when the app starts with remembered credentials.
    pub auto_login: bool,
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
            remember_me: false,
            auto_login: false,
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

/// Another way to start on a fresh install, under the first-run form.
fn first_run_card(title: &'static str, body: &'static str, action: impl IntoElement) -> Div {
    div()
        .flex_none()
        .mt(px(4.))
        .p(px(14.))
        .bg(rgb(colors().card))
        .border_1()
        .border_color(hairline())
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(heading(title))
                .child(hint(body)),
        )
        .child(action)
}

pub struct PasswordCheck {
    pub len_ok: bool,
    pub lower: bool,
    pub upper: bool,
    pub digit: bool,
    pub symbol: bool,
    pub ready: bool,
    /// Number of filled strength bars (0..=4).
    pub bars: usize,
}

/// Evaluates local password policy rules live as the user types on first-run setup.
pub fn inspect_password_rules(password: &str) -> PasswordCheck {
    let len = password.chars().count();
    let len_ok = (10..=256).contains(&len);
    let lower = password.chars().any(|c| c.is_ascii_lowercase());
    let upper = password.chars().any(|c| c.is_ascii_uppercase());
    let digit = password.chars().any(|c| c.is_ascii_digit());
    let symbol = password.chars().any(|c| !c.is_ascii_alphanumeric());
    let classes = [lower, upper, digit, symbol]
        .into_iter()
        .filter(|x| *x)
        .count();
    let ready = len_ok && classes >= 3;
    let bars = if len == 0 {
        0
    } else if ready {
        4
    } else {
        (usize::from(len >= 6) + usize::from(len_ok) + classes.min(2)).clamp(1, 3)
    };
    PasswordCheck {
        len_ok,
        lower,
        upper,
        digit,
        symbol,
        ready,
        bars,
    }
}

impl Root {
    pub fn render_login(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bootstrap = self.bootstrap;
        let remote = self.app.remote();
        let f = &self.login;
        let pw_text = f.pass.read(cx).text();
        let pw_check = inspect_password_rules(&pw_text);
        let wide = window.viewport_size().width >= px(920.);
        let field_with = |label_text: &'static str,
                          entity: &Entity<TextInput>,
                          error: &Option<SharedString>,
                          hint_text: Option<&'static str>| {
            field(label_text, entity.clone())
                .flex_none()
                .when_some(error.clone(), |d, e| d.child(field_error(e)))
                .when_some(hint_text, |d, h| d.child(hint(h)))
        };
        let label_txt = match (bootstrap, f.busy) {
            (true, false) => "Create system owner",
            (true, true) => "Creating system owner…",
            (false, false) => "Sign in to workspace",
            (false, true) => "Signing in…",
        };
        let submit = if f.busy {
            primary_busy("login", label_txt)
        } else {
            primary("login", label_txt)
                .on_click(cx.listener(|this, _, window, cx| this.submit_login(window, cx)))
        };

        let top_bar = div()
            .flex_none()
            .h(px(44.))
            .px(px(20.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .bg(rgb(colors().bg_deep))
            .border_b_1()
            .border_color(hairline())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(img(crate::assets::LOGO).size(px(22.)).flex_none())
                    .child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(colors().text))
                            .child("Unified VMS"),
                    )
                    .child(meta(crate::updater::CurrentVersion::detect().display).flex_none())
                    .child(vrule())
                    .child(
                        section_label(if bootstrap {
                            "FIRST-TIME WORKSTATION SETUP"
                        } else {
                            "AUTHENTICATION · SHIFT SIGN IN"
                        })
                        .clip_line(),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(meta("LOCAL ARGON2ID"))
                    .child(vrule())
                    .child(meta("12H SESSION"))
                    .child(self.render_theme_toggle(cx)),
            );

        let strength_gauge = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().h(px(4.)).flex().gap(px(4.)).children((0..4).map(|i| {
                let filled = i < pw_check.bars;
                let col = if !filled {
                    colors().border
                } else if pw_check.ready {
                    colors().ok
                } else {
                    colors().accent
                };
                div().flex_1().h_full().bg(rgb(col))
            })))
            .child(
                div().flex().flex_wrap().gap(px(8.)).children(
                    [
                        ("10+ chars", pw_check.len_ok),
                        ("a-z", pw_check.lower),
                        ("A-Z", pw_check.upper),
                        ("0-9 / symbol", pw_check.digit || pw_check.symbol),
                    ]
                    .map(|(txt, ok)| {
                        div()
                            .font_family(MONO)
                            .text_size(px(11.))
                            .text_color(rgb(if ok { colors().ok } else { colors().muted }))
                            .child(format!("{} {txt}", if ok { "✓" } else { "·" }))
                    }),
                ),
            );

        let top_content = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(24.))
            .child(
                div()
                    .debug_selector(|| "login-header".into())
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        section_label(if bootstrap {
                            "FIRST RUN · WORKSTATION CLAIM"
                        } else {
                            "SHIFT HANDOFF · LOCAL OPERATOR"
                        })
                        .text_color(rgb(colors().accent_ink)),
                    )
                    .child(
                        div()
                            .text_size(px(26.))
                            .line_height(px(32.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors().text))
                            .child(if bootstrap {
                                "Set up your control room"
                            } else {
                                "Sign in"
                            }),
                    )
                    .child(
                        hint(if let Some(gateway) = remote {
                            format!("Sign in to gateway {}", gateway.origin())
                        } else if bootstrap {
                            "Create the local IT / System owner account for this workstation."
                                .into()
                        } else {
                            "Enter your local username and password to unlock workspace controls."
                                .into()
                        })
                        .line_height(px(18.)),
                    ),
            )
            .when_some(f.notice.clone(), |d, n| {
                d.child(notice(NoticeKind::Warn, "Session ended", n).flex_none())
            })
            .when_some(self.secrets_notice(), |d, n| d.child(n.flex_none()))
            .child(
                div()
                    .debug_selector(|| "login-fields".into())
                    .flex_none()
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
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(field_with("Password", &f.pass, &f.errors.pass, None))
                            .when(bootstrap, |d| d.child(strength_gauge)),
                    )
                    .when(bootstrap, |d| {
                        d.child(field_with(
                            "Repeat password",
                            &f.repeat,
                            &f.errors.repeat,
                            None,
                        ))
                    })
                    .when(remote.is_none(), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(12.))
                                .child(
                                    checkbox("login-remember", "Remember me", f.remember_me)
                                        .debug_selector(|| "login-remember".into())
                                        .when(!f.busy, |c| {
                                            c.on_click(cx.listener(|this, _, _, cx| {
                                                this.login.remember_me = !this.login.remember_me;
                                                if !this.login.remember_me {
                                                    this.login.auto_login = false;
                                                    if !this.bootstrap {
                                                        let _ = this.app.clear_remembered_login();
                                                    }
                                                }
                                                cx.notify();
                                            }))
                                        }),
                                )
                                .child(
                                    checkbox("login-auto", "Auto sign-in", f.auto_login)
                                        .debug_selector(|| "login-auto".into())
                                        .when(!f.busy, |c| {
                                            c.on_click(cx.listener(|this, _, _, cx| {
                                                this.login.auto_login = !this.login.auto_login;
                                                if this.login.auto_login {
                                                    this.login.remember_me = true;
                                                } else if !this.bootstrap && this.login.remember_me
                                                {
                                                    let _ = this.app.set_auto_login(false);
                                                }
                                                cx.notify();
                                            }))
                                        }),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .debug_selector(|| "login-submit".into())
                    .flex_none()
                    .pt(px(2.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .when_some(f.errors.form.clone(), |d, e| d.child(field_error(e)))
                    .child(submit.w_full().h(px(40.))),
            )
            .when(bootstrap, |d| {
                d.child(first_run_card(
                    "Moving from another computer?",
                    "Restore sites, devices, and accounts from a .uvms file",
                    icon_label_button(
                        "first-run-import",
                        crate::assets::ICON_HARD_DRIVE,
                        "Import .uvms…",
                    )
                    .when(f.busy, |b| b.opacity(0.5).cursor_default())
                    .when(!f.busy, |b| {
                        b.on_click(
                            cx.listener(|this, _, window, cx| this.open_import_setup(window, cx)),
                        )
                    }),
                ))
                .child(first_run_card(
                    "Viewing your shops from here?",
                    "Open this computer as a read-only console for your shops",
                    icon_label_button(
                        "first-run-console",
                        crate::assets::ICON_GRID_4,
                        "Set up the shop console…",
                    )
                    .debug_selector(|| "first-run-console".into())
                    .when(f.busy, |b| b.opacity(0.5).cursor_default())
                    .when(!f.busy, |b| {
                        b.on_click(
                            cx.listener(|this, _, window, cx| this.open_site_link(window, cx)),
                        )
                    }),
                ))
            });

        let left_form = div()
            .id("login-form-col")
            .debug_selector(|| "login-form-col".into())
            .key_context("Login")
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                this.submit_login(window, cx)
            }))
            .when(wide, |d| d.w(px(500.)).flex_none())
            .when(!wide, |d| d.w_full().flex_1())
            .min_h_0()
            .overflow_y_scroll()
            .px(px(40.))
            .py(px(36.))
            .flex()
            .flex_col()
            .justify_between()
            .gap(px(24.))
            .bg(rgb(colors().bg))
            .when(wide, |d| d.border_r_1().border_color(hairline()))
            .child(top_content)
            .when(!bootstrap, |d| {
                d.child(
                    div()
                        .debug_selector(|| "login-footer".into())
                        .flex_none()
                        .pt(px(16.))
                        .border_t_1()
                        .border_color(hairline())
                        .flex()
                        .items_start()
                        .gap(px(8.))
                        .child(icon(crate::assets::ICON_INFO).mt(px(1.)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .items_start()
                                .gap(px(8.))
                                .child(hint(
                                    "Sessions unlock controls for 12 hours. Forgotten passwords can be reset by an IT / System owner.",
                                ))
                                .when(remote.is_none(), |d| d.child(
                                    text_button(
                                        "login-reset-workstation",
                                        "Forgot password? Reset this computer…",
                                    )
                                    .debug_selector(|| "login-reset-btn".into())
                                    .when(f.busy, |b| b.opacity(0.5).cursor_default())
                                    .when(!f.busy, |b| {
                                        b.on_click(cx.listener(|this, _, window, cx| {
                                            this.open_reset_workstation(window, cx)
                                        }))
                                    }),
                                )),
                        ),
                )
            });

        let right_stage = wide.then(|| {
            let art = if bootstrap {
                crate::assets::AUTH_ART_CONTROL_ROOM
            } else {
                crate::assets::AUTH_ART_VAULT
            };
            div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .p(px(28.))
                .flex()
                .flex_col()
                .gap(px(14.))
                .bg(rgb(colors().bg_deep))
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            section_label(if bootstrap {
                                "LOCAL WORKSTATION NODE"
                            } else {
                                "PRE-AUTH SECURITY ISOLATION"
                            })
                            .flex_1()
                            .min_w_0(),
                        )
                        .child(status_pill(
                            if bootstrap {
                                "62-ch Engine Ready"
                            } else {
                                "Catalog Sealed Until Sign-In"
                            },
                            colors().ok,
                            true,
                        )),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .border_1()
                        .border_color(hairline())
                        .bg(rgb(VIDEO_WALL))
                        .p(px(12.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(img(art).size_full().object_fit(ObjectFit::Contain)),
                )
                .child(
                    div()
                        .flex_none()
                        .p(px(12.))
                        .bg(rgb(colors().card))
                        .border_1()
                        .border_color(hairline())
                        .border_l_2()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    section_label(if bootstrap {
                                        "FIG 01 // LOCAL MULTI-VENDOR CONTROL NODE"
                                    } else {
                                        "FIG 02 // ZERO DATA EXPOSURE BEFORE AUTH"
                                    })
                                    .text_color(rgb(colors().accent_ink)),
                                )
                                .child(hint(if bootstrap {
                                    "7 vendor protocols · AES-256-GCM vault · SHA-256 hash-chained SQLite audit"
                                } else {
                                    "Site names, camera labels, and RBAC rights load strictly after Argon2id sign-in"
                                })),
                        )
                        .child(status_pill("Zero Cloud", colors().text_2, false)),
                )
        });

        div()
            .w_full()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(colors().bg))
            .child(top_bar)
            .child(
                div()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(left_form)
                    .children(right_stage),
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
        let remember = f.remember_me;
        let auto_login = remember && f.auto_login;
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
                    let session = app.login(&user, pass.expose())?;
                    if app.remote().is_none() {
                        if remember {
                            let _ = app.set_remembered_login(&user, pass.expose(), auto_login);
                        } else {
                            let _ = app.clear_remembered_login();
                        }
                    }
                    Ok(session)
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
        window.focus(&self.workspace_focus);
        self.set_status(
            format!("Signed in as {} ({})", user.display_name, user.role.label()),
            false,
        );
        self.reload();
        self.pending_restore = true;
        if self.app.can_connect_devices() {
            self.check_secrets(false, cx);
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
        self.release_review();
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
        self.events = crate::events::EventsState::new(cx);
        self.alarms = crate::alarms::LiveAlarms::new();
        self.selected_row = None;
        self.active_view = crate::location_rules::ActiveView::Free;
        self.free_view = None;
        self.drawer_open = true;
        self.drawer_tab = crate::location_rules::DrawerTab::Sites;
        self.inspector_open = false;
        self.attention_open = false;
        self.maximized_tile = None;
        self.account_menu_open = false;
        self.palette.open = false;
        self.fleet_ui.health = crate::fleet::HealthFilter::All;
        self.fleet_ui.site = None;
        self.audit_ui.category = crate::audit_ui::AuditCategory::All;
        self.audit_ui.failed_only = false;
        self.audit_ui.selected_seq = None;
        self.audit_ui.chain = crate::audit_ui::ChainStatus::Unchecked;
        self.collapsed_devices.clear();
        self.collapsed_groups.clear();
        self.audit.clear();
        self.groups.clear();
        self.layouts.clear();
        self.editor = None;
        self.pending_restore = false;
        self.page = crate::root::Page::Live;
        self.show_recordings = false;
        self.admin.reset_logout(cx);
        if let Some(c) = self.rec.export_cancel.take() {
            c.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        if let Some(p) = self.update.progress.take() {
            p.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.update.task_gen += 1;
        // Stops the connection checks after an import. An open file panel stays marked
        // until it closes, so no second one opens meanwhile.
        self.setup_checks = None;
        self.rec.drop_thumbs();
        for img in self.rec.stale_thumbs.drain(..) {
            let _ = window.drop_image(img);
        }
        self.rec = crate::root::RecState::new();
        self.selected = 0;
        self.grid = vms_domain::GridSize::Four;
        self.tiles.resize_with(4, crate::tile::Tile::default);
        self.layout_shared = false;
        self.login.busy = false;
        self.login.errors = LoginErrors::default();
        self.login.notice = None;
        self.login.clear_passwords(cx);
        for i in [
            &self.login.user,
            &self.login.display,
            &self.search,
            &self.group_name,
            &self.layout_name,
            &self.palette.query,
            &self.fleet_ui.search,
            &self.audit_ui.search,
        ] {
            i.update(cx, |t, cx| t.set_text("", cx));
        }
        window.focus(&self.login.user.focus_handle(cx));
        self.set_status("Signed out", false);
        self.apply_remembered_login(false, window, cx);
        cx.notify();
    }

    /// Loads remembered credentials from the OS secret store into the login card, and
    /// automatically submits once at app launch when auto sign-in is enabled.
    pub fn apply_remembered_login(
        &mut self,
        allow_auto_submit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.bootstrap {
            self.login.remember_me = false;
            self.login.auto_login = false;
            window.focus(&self.login.user.focus_handle(cx));
            return;
        }
        if let Some(saved) = self.app.remembered_login() {
            self.login.remember_me = true;
            self.login.auto_login = saved.auto_login;
            self.login
                .user
                .update(cx, |t, cx| t.set_text(&saved.username, cx));
            let saved_pass = saved.password.expose().to_string();
            self.login
                .pass
                .update(cx, move |t, cx| t.set_text(saved_pass, cx));
            self.login.errors = LoginErrors::default();
            window.focus(&self.login.pass.focus_handle(cx));
            if allow_auto_submit && saved.auto_login {
                self.submit_login(window, cx);
            }
        } else {
            self.login.remember_me = false;
            self.login.auto_login = false;
            window.focus(&self.login.user.focus_handle(cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::inspect_password_rules;

    #[test]
    fn password_gauge_tracks_policy_classes_live() {
        let empty = inspect_password_rules("");
        assert_eq!((empty.bars, empty.ready), (0, false));
        let weak = inspect_password_rules("short");
        assert!(!weak.ready && !weak.len_ok);
        let strong = inspect_password_rules("VmsOwner#2026");
        assert!(strong.ready);
        assert_eq!(strong.bars, 4);
        assert!(strong.len_ok && strong.lower && strong.upper && (strong.digit || strong.symbol));
    }
}
