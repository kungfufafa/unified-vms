//! User & permission management (`v4.1` `07.1`): roster, role ceilings, per-site 5-col RBAC
//! matrix, camera exceptions, and administrator password resets.
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_application::SecretString;
use vms_domain::{Action, Grant, Role, Scope, SiteId, User};

use crate::login::inspect_password_rules;
use crate::root::{Page, Root, input};
use crate::text_input::TextInput;
use crate::theme::*;

pub struct UserAdmin {
    pub users: Vec<User>,
    /// Selected user with an editable copy of their grants.
    pub edit: Option<(User, Vec<Grant>)>,
    pub search: Entity<TextInput>,
    pub new_name: Entity<TextInput>,
    pub new_display: Entity<TextInput>,
    pub new_pass: Entity<TextInput>,
    pub new_role: Role,
    /// Site access ticked on the New user form; starts with Live and Recordings everywhere.
    pub new_grants: Vec<(SiteId, Action)>,
    /// The New user form waits for the account: hashing its password takes a moment.
    pub creating: bool,
    pub create_mode: bool,
    pub reset_open: bool,
    pub reset_pass: Entity<TextInput>,
    pub resetting: bool,
}

impl UserAdmin {
    pub fn new(cx: &mut Context<Root>) -> Self {
        let search = input(cx, "Filter users…", false, "");
        cx.observe(&search, |_, _, cx| cx.notify()).detach();
        Self {
            users: Vec::new(),
            edit: None,
            search,
            new_name: input(cx, "username", false, ""),
            new_display: input(cx, "display name", false, ""),
            new_pass: input(cx, "password", true, ""),
            new_role: Role::Operator,
            new_grants: Vec::new(),
            creating: false,
            create_mode: false,
            reset_open: false,
            reset_pass: input(cx, "New password (10+ mixed chars)", true, ""),
            resetting: false,
        }
    }

    pub fn reset_logout(&mut self, cx: &mut Context<Root>) {
        self.users.clear();
        self.edit = None;
        self.new_role = Role::Operator;
        self.new_grants.clear();
        self.creating = false;
        self.create_mode = false;
        self.reset_open = false;
        self.resetting = false;
        for f in [
            &self.search,
            &self.new_name,
            &self.new_display,
            &self.new_pass,
            &self.reset_pass,
        ] {
            f.update(cx, |t, cx| t.set_text("", cx));
        }
    }
}

pub const SITE_ACTIONS: [(Action, &str); 5] = [
    (Action::ViewLive, "Live"),
    (Action::ViewRecording, "Recordings"),
    (Action::Snapshot, "Snapshot"),
    (Action::Export, "Export"),
    (Action::Ptz, "PTZ"),
];

/// Returns up to two uppercase initials for user roster & topbar badges.
pub fn user_initials(name: &str) -> String {
    let mut parts = name
        .split(|c: char| c.is_whitespace() || matches!(c, '.' | '_' | '-'))
        .filter(|s| !s.is_empty());
    let first = parts
        .next()
        .and_then(|s| s.chars().next())
        .map(|c| c.to_uppercase().to_string());
    let second = parts
        .next()
        .and_then(|s| s.chars().next())
        .map(|c| c.to_uppercase().to_string());
    match (first, second) {
        (Some(a), Some(b)) => format!("{a}{b}"),
        (Some(a), None) => a,
        _ => "U".into(),
    }
}

/// Drops any grants above `role`'s ceiling so UI toggles cannot keep stale capabilities.
pub fn sanitized_grants_for_role(role: Role, grants: &[Grant]) -> Vec<Grant> {
    if role.implicit_global() {
        return Vec::new();
    }
    grants
        .iter()
        .filter(|g| role.ceiling(g.action))
        .cloned()
        .collect()
}

impl Root {
    pub fn open_users(&mut self, cx: &mut Context<Self>) {
        self.page = Page::Users;
        self.admin.reset_open = false;
        self.reset_new_grants();
        self.reload_users(cx);
    }

    /// Empties user password inputs, so secrets do not stay behind closed panels.
    pub fn forget_new_password(&mut self, cx: &mut Context<Self>) {
        self.admin.new_pass.update(cx, |t, cx| t.set_text("", cx));
        self.admin.reset_pass.update(cx, |t, cx| t.set_text("", cx));
        self.admin.reset_open = false;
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
        if !self.admin.new_role.ceiling(action) {
            return;
        }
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
                let prev_id = self.admin.edit.take().map(|(e, _)| e.id);
                let selected = prev_id
                    .and_then(|id| u.iter().find(|x| x.id == id).cloned())
                    .or_else(|| u.first().cloned());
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

    pub(crate) fn select_user(&mut self, user: User) {
        match self.app.user_grants(&user.id) {
            Ok(g) => {
                self.admin.create_mode = false;
                self.admin.reset_open = false;
                self.admin.edit = Some((user, g));
            }
            Err(e) => self.set_status(e.to_string(), true),
        }
    }

    fn toggle_grant(&mut self, site: SiteId, action: Action) {
        let Some((user, grants)) = &mut self.admin.edit else {
            return;
        };
        if !user.role.ceiling(action) {
            return;
        }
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
        let clean = sanitized_grants_for_role(user.role, grants);
        match self.app.update_user_access(user, &clean) {
            Ok(()) => {
                self.set_status(format!("Saved {}", user.username), false);
                self.reload_users(cx);
                self.refresh_perms();
            }
            Err(e) => self.set_status(e.to_string(), true),
        }
    }

    pub(crate) fn reset_selected_password(&mut self, cx: &mut Context<Self>) {
        if self.admin.resetting {
            return;
        }
        let pw_text = self.admin.reset_pass.read(cx).text();
        if !inspect_password_rules(&pw_text).ready {
            return;
        }
        let Some((user, _)) = &self.admin.edit else {
            return;
        };
        let uid = user.id.clone();
        let target_id = uid.clone();
        let username = user.username.clone();
        let pass = SecretString::new(pw_text);
        let app = self.app.clone();
        let session = self.session_gen;
        self.admin.resetting = true;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { app.reset_user_password(&uid, pass.expose()) })
                .await;
            let _ = this.update(cx, |root, cx| {
                if root.session_gen != session {
                    return;
                }
                root.admin.resetting = false;
                match res {
                    Ok(()) => {
                        if root
                            .admin
                            .edit
                            .as_ref()
                            .is_some_and(|(u, _)| u.id == target_id)
                        {
                            root.admin.reset_pass.update(cx, |t, cx| t.set_text("", cx));
                            root.admin.reset_open = false;
                        }
                        root.set_status(format!("Reset password for {username}"), false);
                    }
                    Err(e) => root.set_status(e.to_string(), true),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Creates the account on the background executor: Argon2 makes hashing its password
    /// slow on purpose.
    pub(crate) fn create_user(&mut self, cx: &mut Context<Self>) {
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
        let grants: Vec<Grant> = if user.role.implicit_global() {
            Vec::new()
        } else {
            self.admin
                .new_grants
                .iter()
                .filter(|(site, a)| {
                    user.role.ceiling(*a) && self.sites.iter().any(|s| s.id == *site)
                })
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
                        root.admin.create_mode = false;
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
        let me = self.app.current_user();
        let my_id = me.as_ref().map(|u| &u.id);
        let actor_is_owner = me.as_ref().is_some_and(|u| u.role == Role::SystemOwner);
        let q = self.admin.search.read(cx).text().trim().to_lowercase();

        let filtered: Vec<&User> = self
            .admin
            .users
            .iter()
            .filter(|u| {
                q.is_empty()
                    || u.username.to_lowercase().contains(&q)
                    || u.display_name.to_lowercase().contains(&q)
                    || u.role.label().to_lowercase().contains(&q)
            })
            .collect();

        let roster_card = div()
            .w(px(312.))
            .flex_none()
            .bg(rgb(colors().card))
            .border_1()
            .border_color(hairline())
            .flex()
            .flex_col()
            .child(
                div()
                    .px(px(14.))
                    .py(px(12.))
                    .border_b_1()
                    .border_color(hairline())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(section_label(format!("USERS ({})", self.admin.users.len())))
                    .child(
                        icon_label_button("users-new-btn", crate::assets::ICON_PLUS, "New")
                            .h(px(26.))
                            .when(self.admin.create_mode, |b| {
                                b.bg(rgb(colors().selected))
                                    .border_color(rgb(colors().accent_ink))
                                    .text_color(rgb(colors().accent_ink))
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                let next = !this.admin.create_mode;
                                this.forget_new_password(cx);
                                this.admin.create_mode = next;
                                if next {
                                    window.focus(&this.admin.new_name.focus_handle(cx));
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .p(px(10.))
                    .border_b_1()
                    .border_color(hairline())
                    .child(self.admin.search.clone()),
            )
            .child(
                div()
                    .id("users-roster-list")
                    .debug_selector(|| "users-roster".into())
                    .max_h(px(560.))
                    .overflow_y_scroll()
                    .p(px(6.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .when(filtered.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .p(px(12.))
                                .child(hint("No matching users")),
                        )
                    })
                    .children(filtered.into_iter().enumerate().map(|(i, u)| {
                        let user = u.clone();
                        let selected = !self.admin.create_mode
                            && self.admin.edit.as_ref().is_some_and(|(e, _)| e.id == u.id);
                        let is_owner = u.role == Role::SystemOwner;
                        div()
                            .id(("user", i))
                            .flex_none()
                            .px(px(10.))
                            .py(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .cursor_pointer()
                            .when(selected, |d| {
                                d.bg(rgb(colors().selected))
                                    .border_1()
                                    .border_color(rgb(colors().accent_ink))
                            })
                            .when(!selected, |d| d.hover(|s| s.bg(rgb(colors().raised))))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.forget_new_password(cx);
                                this.select_user(user.clone());
                                cx.notify();
                            }))
                            .child(avatar_box(user_initials(&u.display_name), 28., is_owner))
                            .child(
                                div()
                                    .w(px(234.))
                                    .flex_none()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .child({
                                                let name_w = if u.disabled { 164. } else { 234. };
                                                div()
                                                    .truncate_at(name_w)
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(u.display_name.clone())
                                            })
                                            .when(u.disabled, |d| {
                                                d.child(status_pill(
                                                    "Disabled",
                                                    colors().danger,
                                                    false,
                                                ))
                                            }),
                                    )
                                    .child(
                                        hint(format!("@{} · {}", u.username, u.role.label()))
                                            .truncate_at(234.),
                                    ),
                            )
                    })),
            );

        let workspace = if self.admin.create_mode || self.admin.users.is_empty() {
            self.render_create_user_card(actor_is_owner, cx)
        } else if let Some((u, grants)) = &self.admin.edit {
            let is_me = my_id.is_some_and(|id| *id == u.id);
            self.render_user_editor(u, grants, is_me, actor_is_owner, cx)
        } else {
            card().child(hint("Select a user from the roster to edit permissions."))
        };

        div()
            .flex()
            .flex_wrap()
            .items_start()
            .gap(px(16.))
            .child(roster_card)
            .child(div().flex_1().min_w(px(520.)).child(workspace))
    }

    fn render_create_user_card(&self, actor_is_owner: bool, cx: &mut Context<Self>) -> Div {
        let pw_txt = self.admin.new_pass.read(cx).text();
        let pw_check = inspect_password_rules(&pw_txt);
        let meter =
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .h(px(4.))
                        .flex()
                        .gap(px(4.))
                        .children((0..4).map(|idx| {
                            let filled = idx < pw_check.bars;
                            let col = if !filled {
                                colors().border
                            } else if pw_check.bars >= 4 {
                                colors().ok
                            } else if pw_check.bars >= 2 {
                                colors().warn
                            } else {
                                colors().danger
                            };
                            div().flex_1().h_full().bg(rgb(col))
                        })),
                );

        card()
            .gap(px(14.))
            .child(
                div()
                    .pb(px(10.))
                    .border_b_1()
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
                            .child(heading("Create local workstation user"))
                            .child(hint("Role sets the ceiling; site checkboxes grant site access below that ceiling.")),
                    )
                    .when(!self.admin.users.is_empty(), |d| {
                        d.child(button("new-user-cancel", "Cancel").h(px(28.)).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.admin.create_mode = false;
                                this.forget_new_password(cx);
                                cx.notify();
                            }),
                        ))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(12.))
                    .child(div().flex_1().min_w(px(180.)).child(field("Username", self.admin.new_name.clone())))
                    .child(div().flex_1().min_w(px(180.)).child(field("Display name", self.admin.new_display.clone()))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(field("Initial password", self.admin.new_pass.clone()))
                    .child(meter),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(section_label("ROLE"))
                    .child(self.role_picker(
                        "new-role",
                        self.admin.new_role,
                        actor_is_owner,
                        true,
                        cx,
                        |this, r| {
                            this.admin.new_role = r;
                            this.admin
                                .new_grants
                                .retain(|(_, a)| r.ceiling(*a));
                        },
                    )),
            )
            .when(!self.admin.new_role.implicit_global(), |d| {
                d.child(self.render_rbac_matrix(
                    "new-grant",
                    self.admin.new_role,
                    |sid, a| {
                        self.admin
                            .new_grants
                            .iter()
                            .any(|(site, action)| *site == *sid && *action == a)
                    },
                    true,
                    cx,
                    Self::toggle_new_grant,
                ))
            })
            .child(
                div()
                    .pt(px(4.))
                    .flex()
                    .justify_end()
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

    fn role_picker(
        &self,
        prefix: &'static str,
        current: Role,
        actor_is_owner: bool,
        editable: bool,
        cx: &mut Context<Self>,
        set: fn(&mut Root, Role),
    ) -> Div {
        let roles: Vec<Role> = Role::ALL
            .into_iter()
            .filter(|r| *r != Role::SystemOwner || actor_is_owner || current == Role::SystemOwner)
            .collect();
        div()
            .flex()
            .flex_wrap()
            .gap(px(4.))
            .children(roles.into_iter().enumerate().map(|(i, r)| {
                let c = chip((prefix, i), r.label(), current == r);
                if editable {
                    c.on_click(cx.listener(move |this, _, _, cx| {
                        set(this, r);
                        cx.notify();
                    }))
                } else {
                    c.opacity(0.6).cursor_default()
                }
            }))
    }

    fn render_rbac_matrix(
        &self,
        prefix: &'static str,
        role: Role,
        has: impl Fn(&SiteId, Action) -> bool,
        editable: bool,
        cx: &mut Context<Self>,
        toggle: fn(&mut Root, SiteId, Action),
    ) -> Div {
        if role.implicit_global() {
            return notice(
                NoticeKind::Info,
                "Implicit global access",
                format!(
                    "{} has access to every site, camera, device setting, user roster, and audit log.",
                    role.label()
                ),
            );
        }
        if self.sites.is_empty() {
            return div().child(hint("No sites yet — add a device to create a site."));
        }
        div()
            .border_1()
            .border_color(hairline())
            .bg(rgb(colors().bg))
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(30.))
                    .pl(px(10.))
                    .bg(rgb(colors().raised))
                    .border_b_1()
                    .border_color(hairline())
                    .flex()
                    .items_center()
                    .child(div().flex_1().min_w(px(120.)).child(section_label("SITE")))
                    .children(SITE_ACTIONS.into_iter().map(|(_, col_label)| {
                        div()
                            .w(px(68.))
                            .flex_none()
                            .flex()
                            .justify_center()
                            .child(section_label(col_label.to_uppercase()))
                    })),
            )
            .children(self.sites.iter().enumerate().map(|(i, site)| {
                div()
                    .h(px(36.))
                    .pl(px(10.))
                    .border_t_1()
                    .border_color(hairline())
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(120.))
                            .pr(px(8.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .child(site.name.clone()),
                    )
                    .children(SITE_ACTIONS.into_iter().enumerate().map(|(j, (act, _))| {
                        let allowed = role.ceiling(act);
                        if !allowed {
                            return div()
                                .id(("rbac-cap", i * 10 + j))
                                .w(px(68.))
                                .h_full()
                                .flex_none()
                                .bg(rgb(colors().bg_deep))
                                .border_l_1()
                                .border_color(hairline())
                                .flex()
                                .items_center()
                                .justify_center()
                                .tooltip(tooltip(format!(
                                    "Capped above {} role ceiling",
                                    role.label()
                                )))
                                .child(meta("–"))
                                .into_any_element();
                        }
                        let sid = site.id.clone();
                        let on = has(&site.id, act);
                        let box_id = ElementId::Name(format!("{prefix}-{i}-{j}").into());
                        let cb = checkbox(box_id, "", on).gap(px(0.));
                        let interactive = if editable {
                            cb.on_click(cx.listener(move |this, _, _, cx| {
                                toggle(this, sid.clone(), act);
                                cx.notify();
                            }))
                        } else {
                            cb.opacity(0.6).cursor_default()
                        };
                        div()
                            .w(px(68.))
                            .h_full()
                            .flex_none()
                            .border_l_1()
                            .border_color(hairline())
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(interactive)
                            .into_any_element()
                    }))
            }))
    }

    fn render_user_editor(
        &self,
        u: &User,
        grants: &[Grant],
        is_me: bool,
        actor_is_owner: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let owner_locked = u.role == Role::SystemOwner && !actor_is_owner;
        let editable = !owner_locked;
        let camera_grants: Vec<&Grant> = grants
            .iter()
            .filter(|g| matches!(g.scope, Scope::Channel(_)))
            .collect();

        let cap_chip = |lbl: &'static str, on: bool| {
            div()
                .h(px(24.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(5.))
                .border_1()
                .border_color(if on {
                    rgba((colors().accent << 8) | 0x55)
                } else {
                    hairline()
                })
                .bg(if on {
                    rgba((colors().accent << 8) | 0x18)
                } else {
                    rgb(colors().bg_deep)
                })
                .font_family(MONO)
                .text_size(px(11.))
                .text_color(rgb(if on {
                    colors().accent_ink
                } else {
                    colors().muted
                }))
                .child(lbl)
        };

        let reset_strip = self.admin.reset_open.then(|| {
            let pw = self.admin.reset_pass.read(cx).text();
            let check = inspect_password_rules(&pw);
            div()
                .p(px(12.))
                .bg(rgb(colors().bg_deep))
                .border_1()
                .border_color(hairline())
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(section_label(format!("RESET PASSWORD FOR @{}", u.username)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(self.admin.reset_pass.clone()),
                        )
                        .child(button("reset-pw-cancel", "Cancel").h(px(30.)).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.admin.reset_open = false;
                                this.admin.reset_pass.update(cx, |t, cx| t.set_text("", cx));
                                cx.notify();
                            }),
                        ))
                        .child(if self.admin.resetting {
                            primary_busy("reset-pw-go", "Updating…")
                        } else if !check.ready {
                            primary_disabled("reset-pw-go", "Set password")
                        } else {
                            primary("reset-pw-go", "Set password").on_click(
                                cx.listener(|this, _, _, cx| this.reset_selected_password(cx)),
                            )
                        }),
                )
                .child(hint(format!(
                    "Rule check: {} / 4 requirements met",
                    check.bars
                )))
        });

        card()
            .gap(px(14.))
            .child(
                div()
                    .pb(px(12.))
                    .border_b_1()
                    .border_color(hairline())
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(avatar_box(
                                user_initials(&u.display_name),
                                34.,
                                u.role == Role::SystemOwner,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .child(heading(u.display_name.clone()).clip_line())
                                            .when(is_me, |d| {
                                                d.child(status_pill("You", colors().accent_ink, false))
                                            }),
                                    )
                                    .child(
                                        hint(format!("@{} · {}", u.username, u.role.label()))
                                            .clip_line(),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .when(!is_me && editable, |d| {
                                d.child(
                                    switch_toggle(
                                        "user-active-sw",
                                        if u.disabled { "Disabled" } else { "Active" },
                                        !u.disabled,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some((u, _)) = &mut this.admin.edit {
                                            u.disabled = !u.disabled;
                                        }
                                        cx.notify();
                                    })),
                                )
                            })
                            .when(editable, |d| {
                                d.child(
                                    icon_label_button(
                                        "user-reset-pw",
                                        crate::assets::ICON_KEY,
                                        "Reset password",
                                    )
                                    .h(px(30.))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let next = !this.admin.reset_open;
                                        this.admin.reset_open = next;
                                        if next {
                                            window.focus(&this.admin.reset_pass.focus_handle(cx));
                                        } else {
                                            this.admin.reset_pass.update(cx, |t, cx| t.set_text("", cx));
                                        }
                                        cx.notify();
                                    })),
                                )
                                .child(if is_me && camera_grants.is_empty() {
                                    primary_disabled("save-user", "Save changes")
                                } else {
                                    primary("save-user", "Save changes").on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.save_user(cx);
                                            cx.notify();
                                        },
                                    ))
                                })
                            }),
                    ),
            )
            .when(owner_locked, |d| {
                d.child(notice(
                    NoticeKind::Warn,
                    "System owner protection",
                    "Only another System owner can edit, reset passwords for, or disable System owner accounts.",
                ))
            })
            .children(reset_strip)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(section_label("ROLE"))
                            .child(self.role_picker(
                                "edit-role",
                                u.role,
                                actor_is_owner,
                                !is_me && editable,
                                cx,
                                |this, r| {
                                    if let Some((u, grants)) = &mut this.admin.edit {
                                        u.role = r;
                                        *grants = sanitized_grants_for_role(r, grants);
                                    }
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(section_label("ROLE CEILINGS"))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(4.))
                                    .child(cap_chip("Live · Rec · Snap", u.role.ceiling(Action::Snapshot)))
                                    .child(cap_chip("Export · PTZ", u.role.ceiling(Action::Export)))
                                    .child(cap_chip("Admin · Audit", u.role.implicit_global())),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(section_label("PER-SITE RBAC MATRIX"))
                    .child(self.render_rbac_matrix(
                        "grant",
                        u.role,
                        |sid, act| {
                            grants
                                .iter()
                                .any(|g| g.action == act && g.scope == Scope::Site(sid.clone()))
                        },
                        editable,
                        cx,
                        Self::toggle_grant,
                    )),
            )
            .when(!camera_grants.is_empty(), |d| {
                d.child(
                    div()
                        .p(px(10.))
                        .bg(rgb(colors().bg_deep))
                        .border_1()
                        .border_color(hairline())
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(section_label(format!(
                            "CAMERA EXCEPTIONS ({})",
                            camera_grants.len()
                        )))
                        .child(
                            div().flex().flex_wrap().gap(px(6.)).children(
                                camera_grants.into_iter().enumerate().map(|(i, g)| {
                                    let cid = match &g.scope {
                                        Scope::Channel(c) => c.clone(),
                                        _ => unreachable!(),
                                    };
                                    let cam_lbl = self
                                        .find_channel(&cid)
                                        .map(|c| c.name)
                                        .unwrap_or_else(|| {
                                            let s = cid.to_string();
                                            format!("Camera {}", &s[..s.len().min(8)])
                                        });
                                    let act = g.action;
                                    let cid_rm = cid.clone();
                                    div()
                                        .max_w_full()
                                        .h(px(26.))
                                        .px(px(8.))
                                        .bg(rgb(colors().card))
                                        .border_1()
                                        .border_color(hairline())
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .text_size(px(11.5))
                                        .child(div().clip_line().child(cam_lbl))
                                        .child(meta(act.as_str()).flex_none())
                                        .when(editable, |chip| {
                                            chip.child(
                                                icon_button(
                                                    ("rm-cam-grant", i),
                                                    crate::assets::ICON_X,
                                                    "Remove camera exception",
                                                )
                                                .size(px(20.))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Some((_, list)) = &mut this.admin.edit {
                                                        list.retain(|x| {
                                                            !(x.scope == Scope::Channel(cid_rm.clone())
                                                                && x.action == act)
                                                        });
                                                    }
                                                    cx.notify();
                                                })),
                                            )
                                        })
                                }),
                            ),
                        ),
                )
            })
            .child(hint(
                "System owners are created at first run or promoted by another System owner; non-owner Administrators cannot create, edit, reset, or demote System owners.",
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::{sanitized_grants_for_role, user_initials};
    use vms_domain::{Action, Grant, Role, Scope, SiteId, UserId};

    #[test]
    fn user_initials_formats_cleanly() {
        assert_eq!(user_initials("Dimas Pratama"), "DP");
        assert_eq!(user_initials("Alice"), "A");
        assert_eq!(user_initials("ops.lead"), "OL");
        assert_eq!(user_initials("   "), "U");
    }

    #[test]
    fn sanitized_grants_prune_actions_above_role_ceiling() {
        let uid = UserId::new();
        let site = SiteId::new();
        let grants = [
            Action::ViewLive,
            Action::ViewRecording,
            Action::Snapshot,
            Action::Export,
            Action::Ptz,
        ]
        .into_iter()
        .map(|action| Grant {
            user_id: uid.clone(),
            scope: Scope::Site(site.clone()),
            action,
        })
        .collect::<Vec<_>>();
        let op = sanitized_grants_for_role(Role::Operator, &grants);
        assert_eq!(op.len(), 3);
        assert!(op.iter().all(|g| Role::Operator.ceiling(g.action)));
        let sup = sanitized_grants_for_role(Role::Supervisor, &grants);
        assert_eq!(sup.len(), 5);
        assert!(sanitized_grants_for_role(Role::Administrator, &grants).is_empty());
        assert!(sanitized_grants_for_role(Role::SystemOwner, &grants).is_empty());
    }
}
