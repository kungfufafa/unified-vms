use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::root::{Root, Screen};
use crate::theme::*;

impl Root {
    pub fn render_login(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let bootstrap = self.bootstrap;
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(380.))
                    .p_6()
                    .gap_3()
                    .flex()
                    .flex_col()
                    .bg(rgb(PANEL))
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .child(div().text_xl().child("Unified VMS"))
                    .child(heading(if bootstrap {
                        "Create the first account (IT / system owner)"
                    } else {
                        "Sign in"
                    }))
                    .child(field("Username", self.login_user.clone()))
                    .when(bootstrap, |d| {
                        d.child(field("Display name", self.login_display.clone()))
                    })
                    .child(field("Password", self.login_pass.clone()))
                    .when(bootstrap, |d| {
                        d.child(heading(
                        "At least 10 characters using 3 of: lowercase, uppercase, digit, symbol.",
                    ))
                    })
                    .child(
                        primary(
                            "login",
                            if bootstrap {
                                "Create administrator"
                            } else {
                                "Sign in"
                            },
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_login(cx))),
                    ),
            )
    }

    fn submit_login(&mut self, cx: &mut Context<Self>) {
        let user = self.login_user.read(cx).text().trim().to_string();
        let pass = self.login_pass.read(cx).text();
        let res = if self.bootstrap {
            let display = self.login_display.read(cx).text();
            let display = if display.trim().is_empty() {
                user.clone()
            } else {
                display
            };
            self.app
                .bootstrap_admin(&user, &display, &pass)
                .and_then(|_| self.app.login(&user, &pass))
        } else {
            self.app.login(&user, &pass)
        };
        self.login_pass.update(cx, |t, cx| t.set_text("", cx));
        match res {
            Ok(s) => {
                self.screen = Screen::Main;
                self.bootstrap = false;
                self.set_status(
                    format!(
                        "Signed in as {} ({})",
                        s.user.display_name,
                        s.user.role.label()
                    ),
                    false,
                );
                self.reload();
                self.pending_restore = true;
            }
            Err(e) => self.set_status(e.to_string(), true),
        }
        cx.notify();
    }

    pub fn logout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for t in &mut self.tiles {
            t.clear(window);
        }
        self.app.logout();
        self.screen = Screen::Login;
        self.sites.clear();
        self.devices.clear();
        self.channels.clear();
        self.audit.clear();
        self.groups.clear();
        self.layouts.clear();
        self.editor = None;
        self.pending_restore = false;
        self.show_audit = false;
        self.show_users = false;
        self.admin.users.clear();
        self.admin.edit = None;
        self.admin.new_role = vms_domain::Role::Operator;
        if let Some(c) = self.rec.export_cancel.take() {
            c.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.rec = crate::root::RecState::new();
        self.layout_shared = false;
        for i in [
            &self.admin.new_name,
            &self.admin.new_display,
            &self.admin.new_pass,
            &self.search,
            &self.group_name,
            &self.layout_name,
        ] {
            i.update(cx, |t, cx| t.set_text("", cx));
        }
        self.set_status("Signed out", false);
        cx.notify();
    }
}
