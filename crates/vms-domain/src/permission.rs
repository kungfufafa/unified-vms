use crate::{ChannelId, SiteId, UserId, VmsError, VmsResult};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Authorizable operations (PRD §6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    ViewLive,
    ViewRecording,
    Snapshot,
    Export,
    Ptz,
    ManageDevice,
    ManageUsers,
    ViewAudit,
}

impl Action {
    pub const ALL: [Action; 8] = [
        Self::ViewLive,
        Self::ViewRecording,
        Self::Snapshot,
        Self::Export,
        Self::Ptz,
        Self::ManageDevice,
        Self::ManageUsers,
        Self::ViewAudit,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ViewLive => "view_live",
            Self::ViewRecording => "view_recording",
            Self::Snapshot => "snapshot",
            Self::Export => "export",
            Self::Ptz => "ptz",
            Self::ManageDevice => "manage_device",
            Self::ManageUsers => "manage_users",
            Self::ViewAudit => "view_audit",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.as_str() == s)
    }

    /// Actions that are meaningful at site/channel scope (the rest are global-only).
    pub fn is_scoped(self) -> bool {
        matches!(
            self,
            Self::ViewLive | Self::ViewRecording | Self::Snapshot | Self::Export | Self::Ptz
        )
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Persona-level ceiling (PRD §2.1). A role caps what grants can give; it grants nothing
/// scoped by itself except for Administrator / SystemOwner, which are global by definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Operator,
    Supervisor,
    Administrator,
    SystemOwner,
}

impl Role {
    pub const ALL: [Role; 4] = [
        Self::Operator,
        Self::Supervisor,
        Self::Administrator,
        Self::SystemOwner,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Supervisor => "supervisor",
            Self::Administrator => "administrator",
            Self::SystemOwner => "system_owner",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Operator => "Operator",
            Self::Supervisor => "Supervisor",
            Self::Administrator => "Administrator",
            Self::SystemOwner => "IT / System owner",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.as_str() == s)
    }

    /// Upper bound of actions this role may ever perform.
    pub fn ceiling(self, action: Action) -> bool {
        use Action::*;
        match self {
            Role::Operator => matches!(action, ViewLive | ViewRecording | Snapshot),
            Role::Supervisor => {
                matches!(action, ViewLive | ViewRecording | Snapshot | Export | Ptz)
            }
            Role::Administrator => true,
            Role::SystemOwner => true,
        }
    }

    /// Whether the role implicitly holds a global grant for every action under its ceiling.
    pub fn implicit_global(self) -> bool {
        matches!(self, Role::Administrator | Role::SystemOwner)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Scope {
    Global,
    Site(SiteId),
    Channel(ChannelId),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Grant {
    pub user_id: UserId,
    pub scope: Scope,
    pub action: Action,
}

/// What an action is aimed at. Channel actions always carry their site for site-level grants.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AccessTarget {
    pub site_id: Option<SiteId>,
    pub channel_id: Option<ChannelId>,
}

impl AccessTarget {
    pub fn global() -> Self {
        Self::default()
    }

    pub fn site(site_id: SiteId) -> Self {
        Self {
            site_id: Some(site_id),
            channel_id: None,
        }
    }

    pub fn channel(site_id: SiteId, channel_id: ChannelId) -> Self {
        Self {
            site_id: Some(site_id),
            channel_id: Some(channel_id),
        }
    }
}

impl fmt::Display for AccessTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.site_id, &self.channel_id) {
            (_, Some(c)) => write!(f, "channel {c}"),
            (Some(s), None) => write!(f, "site {s}"),
            (None, None) => f.write_str("system"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct User {
    pub id: UserId,
    pub username: String,
    pub display_name: String,
    pub role: Role,
    pub disabled: bool,
}

impl User {
    pub fn new(
        username: impl Into<String>,
        display_name: impl Into<String>,
        role: Role,
    ) -> VmsResult<Self> {
        let user = Self {
            id: UserId::new(),
            username: username.into().trim().to_string(),
            display_name: display_name.into().trim().to_string(),
            role,
            disabled: false,
        };
        user.validate()?;
        Ok(user)
    }

    /// Checks what serde can't, with the rules of [`User::new`]: a username of 1-64 ASCII
    /// letters, digits, `.`, `_` or `-`, and a display name that passes the name rules.
    pub fn validate(&self) -> VmsResult<()> {
        let username = &self.username;
        if username.is_empty()
            || username.len() > 64
            || !username
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        {
            return Err(VmsError::Validation(
                "username must be 1-64 characters of letters, digits, '.', '_' or '-'".into(),
            ));
        }
        crate::model::require_name("display name", &self.display_name)
    }
}

/// Decide whether `user` may perform `action` on `target` (deny by default, PRD §4.8).
///
/// The role sets the ceiling; scoped actions additionally need a grant covering the target
/// (global, its site, or the channel itself) unless the role is implicitly global.
pub fn is_allowed(user: &User, grants: &[Grant], action: Action, target: &AccessTarget) -> bool {
    if user.disabled || !user.role.ceiling(action) {
        return false;
    }
    if user.role.implicit_global() {
        return true;
    }
    grants
        .iter()
        .filter(|g| g.user_id == user.id && g.action == action)
        .any(|g| match &g.scope {
            Scope::Global => true,
            Scope::Site(s) => target.site_id.as_ref() == Some(s),
            Scope::Channel(c) => target.channel_id.as_ref() == Some(c),
        })
}

pub fn authorize(
    user: &User,
    grants: &[Grant],
    action: Action,
    target: &AccessTarget,
) -> VmsResult<()> {
    if is_allowed(user, grants, action, target) {
        Ok(())
    } else {
        Err(VmsError::PermissionDenied {
            action,
            target: target.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(user: &User, scope: Scope, action: Action) -> Grant {
        Grant {
            user_id: user.id.clone(),
            scope,
            action,
        }
    }

    #[test]
    fn operator_is_denied_by_default_and_limited_by_role() {
        let op = User::new("op1", "Operator", Role::Operator).unwrap();
        let site = SiteId::new();
        let cam = ChannelId::new();
        let target = AccessTarget::channel(site.clone(), cam.clone());
        assert!(!is_allowed(&op, &[], Action::ViewLive, &target));
        let grants = vec![
            grant(&op, Scope::Site(site.clone()), Action::ViewLive),
            grant(&op, Scope::Global, Action::Export),
        ];
        assert!(is_allowed(&op, &grants, Action::ViewLive, &target));
        assert!(!is_allowed(
            &op,
            &grants,
            Action::ViewLive,
            &AccessTarget::site(SiteId::new())
        ));
        // Export exceeds the operator ceiling even with a grant.
        assert!(!is_allowed(&op, &grants, Action::Export, &target));
    }

    #[test]
    fn channel_grant_covers_only_that_channel() {
        let sup = User::new("sup", "Supervisor", Role::Supervisor).unwrap();
        let site = SiteId::new();
        let a = ChannelId::new();
        let grants = vec![grant(&sup, Scope::Channel(a.clone()), Action::Export)];
        assert!(is_allowed(
            &sup,
            &grants,
            Action::Export,
            &AccessTarget::channel(site.clone(), a)
        ));
        let other = AccessTarget::channel(site, ChannelId::new());
        assert!(authorize(&sup, &grants, Action::Export, &other).is_err());
    }

    #[test]
    fn disabled_admin_is_denied() {
        let mut admin = User::new("admin", "Admin", Role::Administrator).unwrap();
        assert!(is_allowed(
            &admin,
            &[],
            Action::ManageUsers,
            &AccessTarget::global()
        ));
        admin.disabled = true;
        assert!(!is_allowed(
            &admin,
            &[],
            Action::ViewLive,
            &AccessTarget::global()
        ));
    }

    #[test]
    fn usernames_are_validated() {
        assert!(User::new("bad name", "x", Role::Operator).is_err());
        assert!(User::new("", "x", Role::Operator).is_err());
    }

    #[test]
    fn user_validate_applies_the_rules_of_new() {
        let good = User::new("  op.1  ", " Operator Satu ", Role::Operator).unwrap();
        assert_eq!(good.username, "op.1");
        assert_eq!(good.display_name, "Operator Satu");
        good.validate().unwrap();
        // Deserialized users skip `new`, so each rule has to hold on its own.
        let with = |username: &str, display_name: &str| User {
            username: username.into(),
            display_name: display_name.into(),
            ..good.clone()
        };
        with(&"a".repeat(64), "A").validate().unwrap();
        for (username, display_name) in [
            ("bad name", "Bad"),
            (" padded", "Bad"),
            ("", "Bad"),
            (&"a".repeat(65), "Bad"),
            ("ádmin", "Bad"),
            ("admin\n", "Bad"),
            ("admin", ""),
            ("admin", "Admin\u{202E}"),
            ("admin", "Ad\u{200B}min"),
            ("admin", &"x".repeat(121)),
        ] {
            assert!(
                with(username, display_name).validate().is_err(),
                "{username:?} {display_name:?}"
            );
        }
    }
}
