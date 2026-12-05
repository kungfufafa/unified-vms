use crate::{Database, bad_value, db_err, ts, unique_err};
use chrono::Utc;
use rusqlite::{OptionalExtension, Row, params};
use vms_domain::*;

/// A user row with its password hash. The hash is an Argon2id PHC string produced by
/// `vms-security`; storage never sees the plaintext.
#[derive(Debug, Clone)]
pub struct StoredUser {
    pub user: User,
    pub password_hash: String,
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

impl Database {
    pub fn insert_user(&self, user: &User, password_hash: &str) -> VmsResult<()> {
        if !password_hash.starts_with("$argon2") {
            return Err(VmsError::Validation(
                "password must be stored as an Argon2 hash".into(),
            ));
        }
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

    pub fn set_grants(&mut self, user: &UserId, grants: &[Grant]) -> VmsResult<()> {
        let tx = self.conn_mut().transaction().map_err(db_err)?;
        tx.execute("DELETE FROM grants WHERE user_id = ?1", [user.as_str()])
            .map_err(db_err)?;
        for g in grants.iter().filter(|g| &g.user_id == user) {
            let (kind, id) = match &g.scope {
                Scope::Global => ("global", ""),
                Scope::Site(s) => ("site", s.as_str()),
                Scope::Channel(c) => ("channel", c.as_str()),
            };
            tx.execute(
                "INSERT OR IGNORE INTO grants (user_id, scope_kind, scope_id, action)
                 VALUES (?1, ?2, ?3, ?4)",
                params![user.as_str(), kind, id, g.action.as_str()],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)
    }

    pub fn grants(&self, user: &UserId) -> VmsResult<Vec<Grant>> {
        let mut s = self
            .conn()
            .prepare("SELECT scope_kind, scope_id, action FROM grants WHERE user_id = ?1")
            .map_err(db_err)?;
        s.query_map([user.as_str()], |r| {
            let kind: String = r.get(0)?;
            let id: String = r.get(1)?;
            let action: String = r.get(2)?;
            let scope = match kind.as_str() {
                "global" => Scope::Global,
                "site" => Scope::Site(SiteId::from_raw(id)),
                "channel" => Scope::Channel(ChannelId::from_raw(id)),
                other => return Err(bad_value("scope", other)),
            };
            Ok(Grant {
                user_id: user.clone(),
                scope,
                action: Action::parse(&action).ok_or_else(|| bad_value("action", &action))?,
            })
        })
        .map_err(db_err)?
        .collect::<Result<_, _>>()
        .map_err(db_err)
    }
}
