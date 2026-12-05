//! User & permission management (PRD §4.6, VMS-010): roles, disabled accounts, per-site grants.
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_domain::{Action, Grant, Role, Scope, SiteId, User};

use crate::root::Root;
use crate::text_input::TextInput;
use crate::theme::*;

pub struct UserAdmin {
    pub users: Vec<User>,
    /// Selected user with an editable copy of their grants.
    pub edit: Option<(User, Vec<Grant>)>,
    pub new_name: Entity<TextInput>,
    pub new_display: Entity<TextInput>,
    pub new_pass: Entity<TextInput>,
    pub new_role: Role,
}

const SITE_ACTIONS: [(Action, &str); 4] = [
    (Action::ViewLive, "Live"),
    (Action::ViewRecording, "Rec"),
    (Action::Export, "Export"),
    (Action::Ptz, "PTZ"),
];

impl Root {
    pub fn toggle_users(&mut self) {
        self.show_users = !self.show_users;
        if self.show_users {
            self.show_audit = false;
            self.reload_users();
        }
    }

    fn reload_users(&mut self) {
        match self.app.users() {
            Ok(u) => {
                // Re-read the selected user so a save never replays stale grants.
                let selected = self
                    .admin
                    .edit
                    .take()
                    .and_then(|(e, _)| u.iter().find(|x| x.id == e.id).cloned());
                self.admin.users = u;
                if let Some(user) = selected {
                    self.select_user(user);
                }
            }
            Err(e) => {
                self.show_users = false;
                self.set_status(e.to_string(), true);
            }
        }
    }

    fn select_user(&mut self, user: User) {
        match self.app.user_grants(&user.id) {
            Ok(g) => self.admin.edit = Some((user, g)),
            Err(e) => self.set_status(e.to_string(), true),
        }
    }

    fn toggle_grant(&mut self, site: SiteId, action: Action) {
        let Some((user, grants)) = &mut self.admin.edit else {
            return;
        };
        let scope = Scope::Site(site);
        match grants
            .iter()
            .position(|g| g.scope == scope && g.action == action)
        {
            Some(i) => {
                grants.remove(i);
            }
            None => grants.push(Grant {
                user_id: user.id.clone(),
                scope,
                action,
            }),
        }
    }

    fn save_user(&mut self) {
        let Some((user, grants)) = &self.admin.edit else {
            return;
        };
        match self.app.update_user_access(user, grants) {
            Ok(()) => {
                self.set_status(format!("Saved {}", user.username), false);
                self.reload_users();
            }
            Err(e) => self.set_status(e.to_string(), true),
        }
    }

    fn create_user(&mut self, cx: &mut Context<Self>) {
        let name = self.admin.new_name.read(cx).text().trim().to_string();
        let display = self.admin.new_display.read(cx).text().trim().to_string();
        let pass = self.admin.new_pass.read(cx).text();
        let display = if display.is_empty() {
            name.clone()
        } else {
            display
        };
        let result = User::new(&name, display, self.admin.new_role)
            .and_then(|u| self.app.create_user(&u, &pass, &[]).map(|()| u));
        match result {
            Ok(u) => {
                for i in [
                    &self.admin.new_name,
                    &self.admin.new_display,
                    &self.admin.new_pass,
                ] {
                    i.update(cx, |t, cx| t.set_text("", cx));
                }
                self.set_status(format!("Created {}", u.username), false);
                self.reload_users();
                self.select_user(u);
            }
            Err(e) => self.set_status(e.to_string(), true),
        }
    }

    pub fn render_users(&self, cx: &mut Context<Self>) -> Div {
        let me = self.app.current_user().map(|u| u.id);
        let list = self.admin.users.iter().enumerate().map(|(i, u)| {
            let user = u.clone();
            let selected = self.admin.edit.as_ref().is_some_and(|(e, _)| e.id == u.id);
            toggle(
                ("user", i),
                format!(
                    "{} · {}{}",
                    u.username,
                    u.role.label(),
                    if u.disabled { " · disabled" } else { "" }
                ),
                selected,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_user(user.clone());
                cx.notify();
            }))
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("USERS & PERMISSIONS"))
            .children(list)
            .when_some(self.admin.edit.as_ref(), |d, (u, grants)| {
                d.child(self.render_user_editor(u, grants, me.as_ref() == Some(&u.id), cx))
            })
            .child(heading("NEW USER"))
            .child(field("Username", self.admin.new_name.clone()))
            .child(field("Display name", self.admin.new_display.clone()))
            .child(field("Password", self.admin.new_pass.clone()))
            .child(
                self.role_picker("new-role", self.admin.new_role, cx, |this, r| {
                    this.admin.new_role = r
                }),
            )
            .child(
                primary("create-user", "Create user").on_click(cx.listener(|this, _, _, cx| {
                    this.create_user(cx);
                    cx.notify();
                })),
            )
    }

    fn role_picker(
        &self,
        prefix: &'static str,
        current: Role,
        cx: &mut Context<Self>,
        set: fn(&mut Root, Role),
    ) -> Div {
        div()
            .flex()
            .flex_wrap()
            .gap_1()
            .children(Role::ALL.into_iter().enumerate().map(|(i, r)| {
                toggle((prefix, i), r.label(), current == r).on_click(cx.listener(
                    move |this, _, _, cx| {
                        set(this, r);
                        cx.notify();
                    },
                ))
            }))
    }

    fn render_user_editor(
        &self,
        u: &User,
        grants: &[Grant],
        is_me: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let has = |site: &SiteId, a: Action| {
            grants
                .iter()
                .any(|g| g.action == a && g.scope == Scope::Site(site.clone()))
        };
        let camera_grants = grants
            .iter()
            .filter(|g| matches!(g.scope, Scope::Channel(_)))
            .count();
        let note = if u.role.implicit_global() {
            "Administrators can access every site; grants below are not needed."
        } else {
            "Site grants are capped by the role (operators: live and recordings only)."
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(rgb(BORDER))
            .child(heading(format!("EDIT {}", u.username)))
            .when(!is_me, |d| {
                d.child(self.role_picker("edit-role", u.role, cx, |this, r| {
                    if let Some((u, _)) = &mut this.admin.edit {
                        u.role = r;
                    }
                }))
                .child(
                    toggle("disabled", "Disabled", u.disabled).on_click(cx.listener(
                        |this, _, _, cx| {
                            if let Some((u, _)) = &mut this.admin.edit {
                                u.disabled = !u.disabled;
                            }
                            cx.notify();
                        },
                    )),
                )
            })
            .child(div().text_xs().text_color(rgb(MUTED)).child(note))
            .children(self.sites.iter().enumerate().map(|(i, s)| {
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().flex_1().text_sm().child(s.name.clone()))
                    .children(SITE_ACTIONS.into_iter().enumerate().map(|(j, (a, label))| {
                        let site = s.id.clone();
                        toggle(
                            ElementId::Name(format!("grant-{i}-{j}").into()),
                            label,
                            has(&s.id, a),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_grant(site.clone(), a);
                            cx.notify();
                        }))
                    }))
            }))
            .when(camera_grants > 0, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(format!("{camera_grants} per-camera grant(s) kept")),
                )
            })
            .child(
                primary("save-user", "Save").on_click(cx.listener(|this, _, _, cx| {
                    this.save_user();
                    cx.notify();
                })),
            )
    }
}
