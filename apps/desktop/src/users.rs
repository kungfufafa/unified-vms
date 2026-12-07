//! User & permission management (PRD §4.6, VMS-010): roles, disabled accounts, per-site grants.
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_application::SecretString;
use vms_domain::{Action, Grant, Role, Scope, Site, SiteId, User};

use crate::root::{Page, Root};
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
    /// Site access ticked on the New user form; starts with Live and Recordings everywhere.
    pub new_grants: Vec<(SiteId, Action)>,
    /// The New user form waits for the account: hashing its password takes a moment.
    pub creating: bool,
}

const SITE_ACTIONS: [(Action, &str); 4] = [
    (Action::ViewLive, "Live"),
    (Action::ViewRecording, "Recordings"),
    (Action::Export, "Export"),
    (Action::Ptz, "PTZ"),
];

impl Root {
    pub fn render_audit(&self) -> Div {
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .child(heading("Audit log"))
                    .child(hint("Newest first")),
            )
            .child(div().flex().flex_col().children(self.audit.iter().map(|e| {
                let ok = e.outcome == "ok" || e.outcome == "success";
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(hairline())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(meta(e.at.format("%Y-%m-%d %H:%M:%S").to_string()))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .text_size(px(12.))
                                    .text_color(rgb(if ok {
                                        colors().muted
                                    } else {
                                        colors().danger
                                    }))
                                    .when(!ok, |d| d.child(dot(colors().danger)))
                                    .child(e.outcome.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_color(rgb(colors().text_2))
                                    .child(e.username.clone().unwrap_or_else(|| "system".into())),
                            )
                            .child(e.action.clone()),
                    )
                    .when(!e.target.is_empty(), |d| {
                        d.child(hint(e.target.clone()).truncate())
                    })
            })))
    }

    pub fn open_users(&mut self, cx: &mut Context<Self>) {
        self.page = Page::Users;
        self.reset_new_grants();
        self.reload_users(cx);
    }

    /// Empties the New user password, so it doesn't stay behind a closed panel.
    pub fn forget_new_password(&mut self, cx: &mut Context<Self>) {
        self.admin.new_pass.update(cx, |t, cx| t.set_text("", cx));
    }

    /// New operators and supervisors start with live view and recordings on every site.
    fn reset_new_grants(&mut self) {
        self.admin.new_grants = self
            .sites
            .iter()
            .flat_map(|s| [Action::ViewLive, Action::ViewRecording].map(|a| (s.id.clone(), a)))
            .collect();
    }

    fn toggle_new_grant(&mut self, site: SiteId, action: Action) {
        let grants = &mut self.admin.new_grants;
        match grants.iter().position(|(s, a)| *s == site && *a == action) {
            Some(i) => {
                grants.remove(i);
            }
            None => grants.push((site, action)),
        }
    }

    pub fn reload_users(&mut self, cx: &mut Context<Self>) {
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
                if self.page == Page::Users {
                    self.page = Page::Live;
                }
                self.forget_new_password(cx);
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

    fn save_user(&mut self, cx: &mut Context<Self>) {
        let Some((user, grants)) = &self.admin.edit else {
            return;
        };
        match self.app.update_user_access(user, grants) {
            Ok(()) => {
                self.set_status(format!("Saved {}", user.username), false);
                self.reload_users(cx);
                // The signed-in account may have changed its own access.
                self.refresh_perms();
            }
            Err(e) => self.set_status(e.to_string(), true),
        }
    }

    /// Creates the account on the background executor: Argon2 makes hashing its password
    /// slow on purpose.
    fn create_user(&mut self, cx: &mut Context<Self>) {
        if self.admin.creating {
            return;
        }
        let name = self.admin.new_name.read(cx).text().trim().to_string();
        let display = self.admin.new_display.read(cx).text().trim().to_string();
        let display = if display.is_empty() {
            name.clone()
        } else {
            display
        };
        let user = match User::new(&name, display, self.admin.new_role) {
            Ok(u) => u,
            Err(e) => return self.set_status(e.to_string(), true),
        };
        // Administrators reach every site through their role.
        let grants: Vec<Grant> = if user.role.implicit_global() {
            Vec::new()
        } else {
            self.admin
                .new_grants
                .iter()
                .filter(|(site, _)| self.sites.iter().any(|s| s.id == *site))
                .map(|(site, action)| Grant {
                    user_id: user.id.clone(),
                    scope: Scope::Site(site.clone()),
                    action: *action,
                })
                .collect()
        };
        let pass = SecretString::new(self.admin.new_pass.read(cx).text());
        let app = self.app.clone();
        let session = self.session_gen;
        self.admin.creating = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    app.create_user(&user, pass.expose(), &grants)
                        .map(|()| user)
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.session_gen != session {
                    return;
                }
                root.admin.creating = false;
                match result {
                    Ok(u) => {
                        for i in [
                            &root.admin.new_name,
                            &root.admin.new_display,
                            &root.admin.new_pass,
                        ] {
                            i.update(cx, |t, cx| t.set_text("", cx));
                        }
                        root.set_status(format!("Created {}", u.username), false);
                        root.reset_new_grants();
                        root.reload_users(cx);
                        root.select_user(u);
                    }
                    Err(e) => root.set_status(e.to_string(), true),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn render_users(&self, cx: &mut Context<Self>) -> Div {
        let me = self.app.current_user().map(|u| u.id);
        let list = self.admin.users.iter().enumerate().map(|(i, u)| {
            let user = u.clone();
            let selected = self.admin.edit.as_ref().is_some_and(|(e, _)| e.id == u.id);
            row(("user", i))
                .h(px(40.))
                .when(selected, |d| d.bg(rgb(colors().raised)))
                .child(
                    div()
                        .flex_none()
                        .size(px(24.))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(rgb(if selected {
                            colors().hover
                        } else {
                            colors().raised
                        }))
                        .text_size(px(12.))
                        .text_color(rgb(colors().text_2))
                        .child(
                            u.display_name
                                .chars()
                                .next()
                                .map(|c| c.to_uppercase().to_string())
                                .unwrap_or_default(),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().truncate().child(u.username.clone()))
                        .child(hint(u.role.label())),
                )
                .when(u.disabled, |d| d.child(hint("Disabled")))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_user(user.clone());
                    cx.notify();
                }))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(heading("Users and permissions"))
            .child(div().flex().flex_col().gap(px(2.)).children(list))
            .when_some(self.admin.edit.as_ref(), |d, (u, grants)| {
                d.child(self.render_user_editor(u, grants, me.as_ref() == Some(&u.id), cx))
            })
            .child(
                card()
                    .child(heading("New user"))
                    .child(field("Username", self.admin.new_name.clone()))
                    .child(field("Display name", self.admin.new_display.clone()))
                    .child(field("Password", self.admin.new_pass.clone()))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(label("Role"))
                            .child(self.role_picker(
                                "new-role",
                                self.admin.new_role,
                                cx,
                                |this, r| this.admin.new_role = r,
                            )),
                    )
                    .when(!self.admin.new_role.implicit_global(), |d| {
                        d.children(self.sites.iter().enumerate().map(|(i, s)| {
                            let has = |a: Action| {
                                self.admin
                                    .new_grants
                                    .iter()
                                    .any(|(site, action)| *site == s.id && *action == a)
                            };
                            self.site_grants(("new-grant", i), s, has, cx, Self::toggle_new_grant)
                        }))
                    })
                    .child(if self.admin.creating {
                        primary_busy("create-user", "Creating user…")
                    } else {
                        primary("create-user", "Create user").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.create_user(cx);
                                cx.notify();
                            },
                        ))
                    }),
            )
    }

    /// A site's name with a checkbox per site action; `toggle` flips one.
    fn site_grants(
        &self,
        prefix: (&'static str, usize),
        site: &Site,
        has: impl Fn(Action) -> bool,
        cx: &mut Context<Self>,
        toggle: fn(&mut Root, SiteId, Action),
    ) -> Div {
        let (prefix, i) = prefix;
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pt(px(12.))
            .border_t_1()
            .border_color(hairline())
            .child(label(site.name.clone()))
            .child(div().flex().flex_wrap().gap_x(px(16.)).children(
                SITE_ACTIONS.into_iter().enumerate().map(|(j, (a, text))| {
                    let id = site.id.clone();
                    checkbox(
                        ElementId::Name(format!("{prefix}-{i}-{j}").into()),
                        text,
                        has(a),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        toggle(this, id.clone(), a);
                        cx.notify();
                    }))
                }),
            ))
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
            .gap(px(4.))
            .children(Role::ALL.into_iter().enumerate().map(|(i, r)| {
                chip((prefix, i), r.label(), current == r).on_click(cx.listener(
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
            "Administrators can access every site, so site grants are not needed"
        } else {
            "Site grants are capped by the role. Operators get live and recordings only"
        };
        card()
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .child(heading(u.username.clone()))
                    .when(is_me, |d| d.child(hint("You"))),
            )
            .when(!is_me, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(label("Role"))
                        .child(self.role_picker("edit-role", u.role, cx, |this, r| {
                            if let Some((u, _)) = &mut this.admin.edit {
                                u.role = r;
                            }
                        })),
                )
                .child(div().flex().child(
                    checkbox("disabled", "Account disabled", u.disabled).on_click(cx.listener(
                        |this, _, _, cx| {
                            if let Some((u, _)) = &mut this.admin.edit {
                                u.disabled = !u.disabled;
                            }
                            cx.notify();
                        },
                    )),
                ))
            })
            .child(hint(note))
            .children(self.sites.iter().enumerate().map(|(i, s)| {
                self.site_grants(("grant", i), s, |a| has(&s.id, a), cx, Self::toggle_grant)
            }))
            .when(camera_grants > 0, |d| {
                d.child(hint(format!(
                    "{camera_grants} per-camera grant{} kept",
                    if camera_grants == 1 { "" } else { "s" }
                )))
            })
            .child(
                primary("save-user", "Save changes").on_click(cx.listener(|this, _, _, cx| {
                    this.save_user(cx);
                    cx.notify();
                })),
            )
    }
}
