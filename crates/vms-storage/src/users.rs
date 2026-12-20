use crate::{Database, bad_value, db_err, fk_err, parse_ts, ts, unique_err};
use chrono::Utc;
use rusqlite::{OptionalExtension, Row, params};
use std::fmt;
use vms_domain::*;

/// A user row with its password hash. The hash is an Argon2id PHC string produced by
/// `vms-security`; storage never sees the plaintext. Debug output hides the hash.
#[derive(Clone)]
pub struct StoredUser {
    pub user: User,
    pub password_hash: String,
}

impl fmt::Debug for StoredUser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredUser")
            .field("user", &self.user)
            .field("password_hash", &"***")
            .finish()
    }
}

fn user_row(r: &Row) -> rusqlite::Result<StoredUser> {
    let role: String = r.get(3)?;
    Ok(StoredUser {
        user: User {
            id: UserId::from_raw(r.get::<_, String>(0)?),
            username: r.get(1)?,
            display_name: r.get(2)?,
            role: Role::parse(&role).ok_or_else(|| bad_value("role", &role))?,
            disabled: r.get(5)?,
        },
        password_hash: r.get(4)?,
    })
}

const USER_COLS: &str = "id, username, display_name, role, password_hash, disabled";

/// Refuses anything that isn't an Argon2 PHC string, so a plaintext password can't be
/// stored by mistake. Callers check the hash's parameters with `vms-security` first.
pub(crate) fn require_argon2(password_hash: &str) -> VmsResult<()> {
    if password_hash.starts_with("$argon2") {
        Ok(())
    } else {
        Err(VmsError::Validation(
            "password must be stored as an Argon2 hash".into(),
        ))
    }
}

/// A grant row's scope.
fn scope(kind: &str, id: String) -> rusqlite::Result<Scope> {
    Ok(match kind {
        "global" => Scope::Global,
        "site" => Scope::Site(SiteId::from_raw(id)),
        "channel" => Scope::Channel(ChannelId::from_raw(id)),
        other => return Err(bad_value("scope", other)),
    })
}

fn action(name: &str) -> rusqlite::Result<Action> {
    Action::parse(name).ok_or_else(|| bad_value("action", name))
}

impl Database {
    pub fn insert_user(&self, user: &User, password_hash: &str) -> VmsResult<()> {
        require_argon2(password_hash)?;
        self.conn()
            .execute(
                "INSERT INTO users (id, username, display_name, role, password_hash, disabled,
                 created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    user.id.as_str(),
                    user.username,
                    user.display_name,
                    user.role.as_str(),
                    password_hash,
                    user.disabled,
                    ts(Utc::now())
                ],
            )
            .map_err(|e| unique_err(e, "username already exists"))?;
        Ok(())
    }

    pub fn update_user(&self, user: &User) -> VmsResult<()> {
        let n = self
            .conn()
            .execute(
                "UPDATE users SET display_name = ?2, role = ?3, disabled = ?4 WHERE id = ?1",
                params![
                    user.id.as_str(),
                    user.display_name,
                    user.role.as_str(),
                    user.disabled
                ],
            )
            .map_err(db_err)?;
        if n == 0 {
            return Err(VmsError::not_found("user", &user.id));
        }
        Ok(())
    }

    pub fn set_password_hash(&self, id: &UserId, password_hash: &str) -> VmsResult<()> {
        self.conn()
            .execute(
                "UPDATE users SET password_hash = ?2 WHERE id = ?1",
                params![id.as_str(), password_hash],
            )
            .map_err(db_err)?;
        Ok(())
    }

    pub fn users(&self) -> VmsResult<Vec<StoredUser>> {
        let sql = format!("SELECT {USER_COLS} FROM users ORDER BY username");
        let mut s = self.conn().prepare(&sql).map_err(db_err)?;
        s.query_map([], user_row)
            .map_err(db_err)?
            .collect::<Result<_, _>>()
            .map_err(db_err)
    }

    pub fn user_by_name(&self, username: &str) -> VmsResult<Option<StoredUser>> {
        let sql = format!("SELECT {USER_COLS} FROM users WHERE username = ?1");
        self.conn()
            .query_row(&sql, [username], user_row)
            .optional()
            .map_err(db_err)
    }

    pub fn user_count(&self) -> VmsResult<i64> {
        self.conn()
            .query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
            .map_err(db_err)
    }

    pub fn user_created_at(&self, id: &UserId) -> VmsResult<chrono::DateTime<Utc>> {
        self.conn()
            .query_row(
                "SELECT created_at FROM users WHERE id = ?1",
                [id.as_str()],
                |row| parse_ts(&row.get::<_, String>(0)?),
            )
            .optional()
            .map_err(db_err)?
            .ok_or_else(|| VmsError::not_found("user", id))
    }

    /// Replaces the user's grants; grants that name another user are ignored.
    ///
    /// Opens its own transaction. Inside a [`Database::write`] closure, run only the `*_in`
    /// helpers (here [`Database::set_grants_in`]) and plain statements.
    pub fn set_grants(&mut self, user: &UserId, grants: &[Grant]) -> VmsResult<()> {
        self.write(|db| db.set_grants_in(user, grants))
    }

    /// [`Database::set_grants`] for use inside [`Database::write`]; fails outside a
    /// transaction.
    pub fn set_grants_in(&self, user: &UserId, grants: &[Grant]) -> VmsResult<()> {
        self.require_write("set_grants_in")?;
        self.conn()
            .execute("DELETE FROM grants WHERE user_id = ?1", [user.as_str()])
            .map_err(db_err)?;
        for g in grants.iter().filter(|g| &g.user_id == user) {
            let (kind, id) = match &g.scope {
                Scope::Global => ("global", ""),
                Scope::Site(s) => ("site", s.as_str()),
                Scope::Channel(c) => ("channel", c.as_str()),
            };
            self.conn()
                .execute(
                    "INSERT OR IGNORE INTO grants (user_id, scope_kind, scope_id, action)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![user.as_str(), kind, id, g.action.as_str()],
                )
                .map_err(fk_err)?;
        }
        Ok(())
    }

    pub fn grants(&self, user: &UserId) -> VmsResult<Vec<Grant>> {
        let mut s = self
            .conn()
            .prepare("SELECT scope_kind, scope_id, action FROM grants WHERE user_id = ?1")
            .map_err(db_err)?;
        s.query_map([user.as_str()], |r| {
            Ok(Grant {
                user_id: user.clone(),
                scope: scope(&r.get::<_, String>(0)?, r.get(1)?)?,
                action: action(&r.get::<_, String>(2)?)?,
            })
        })
        .map_err(db_err)?
        .collect::<Result<_, _>>()
        .map_err(db_err)
    }

    /// Every grant of every user.
    pub(crate) fn all_grants(&self) -> VmsResult<Vec<Grant>> {
        let mut s = self
            .conn()
            .prepare(
                "SELECT user_id, scope_kind, scope_id, action FROM grants
                 ORDER BY user_id, scope_kind, scope_id, action",
            )
            .map_err(db_err)?;
        s.query_map([], |r| {
            Ok(Grant {
                user_id: UserId::from_raw(r.get::<_, String>(0)?),
                scope: scope(&r.get::<_, String>(1)?, r.get(2)?)?,
                action: action(&r.get::<_, String>(3)?)?,
            })
        })
        .map_err(db_err)?
        .collect::<Result<_, _>>()
        .map_err(db_err)
    }
}
