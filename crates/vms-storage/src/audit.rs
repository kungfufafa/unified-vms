use crate::{Database, db_err, parse_ts, ts};
use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};
use vms_domain::{AuditId, UserId, VmsError, VmsResult};

const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditOutcome {
    Success,
    Denied,
    Failed,
}

impl AuditOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Denied => "denied",
            Self::Failed => "failed",
        }
    }
}

/// Audit input. `detail` must never include credentials or raw stream URIs.
#[derive(Debug, Clone)]
pub struct NewAuditEvent {
    pub user_id: Option<UserId>,
    pub username: Option<String>,
    pub action: String,
    pub target: String,
    pub outcome: AuditOutcome,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AuditEvent {
    pub seq: i64,
    pub id: AuditId,
    pub at: DateTime<Utc>,
    pub user_id: Option<UserId>,
    pub username: Option<String>,
    pub action: String,
    pub target: String,
    pub outcome: String,
    pub detail: String,
    pub hash: String,
}

fn chain_hash(prev: &str, id: &str, at: &str, e: &NewAuditEventRef<'_>) -> String {
    let mut h = Sha256::new();
    for part in [
        prev, id, at, e.user_id, e.username, e.action, e.target, e.outcome, e.detail,
    ] {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
    hex::encode(h.finalize())
}

struct NewAuditEventRef<'a> {
    user_id: &'a str,
    username: &'a str,
    action: &'a str,
    target: &'a str,
    outcome: &'a str,
    detail: &'a str,
}

impl Database {
    /// Append an event to the hash-chained audit log.
    ///
    /// Opens its own transaction. Inside a [`Database::write`] closure, run only the `*_in`
    /// helpers (here [`Database::append_audit_in`]) and plain statements.
    pub fn append_audit(&mut self, e: &NewAuditEvent) -> VmsResult<AuditEvent> {
        self.write(|db| db.append_audit_in(e))
    }

    /// [`Database::append_audit`] for use inside [`Database::write`], so the event commits
    /// or rolls back with the change it records; fails outside a transaction.
    pub fn append_audit_in(&self, e: &NewAuditEvent) -> VmsResult<AuditEvent> {
        self.require_write("append_audit_in")?;
        let prev: String = self
            .conn()
            .query_row(
                "SELECT hash FROM audit_events ORDER BY seq DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?
            .unwrap_or_else(|| GENESIS.to_string());
        let id = AuditId::new();
        let at = Utc::now();
        let at_s = ts(at);
        let r = NewAuditEventRef {
            user_id: e.user_id.as_ref().map(|u| u.as_str()).unwrap_or(""),
            username: e.username.as_deref().unwrap_or(""),
            action: &e.action,
            target: &e.target,
            outcome: e.outcome.as_str(),
            detail: &e.detail,
        };
        let hash = chain_hash(&prev, id.as_str(), &at_s, &r);
        self.conn()
            .execute(
                "INSERT INTO audit_events
                 (id, at, user_id, username, action, target, outcome, detail, prev_hash, hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    id.as_str(),
                    at_s,
                    e.user_id.as_ref().map(|u| u.as_str()),
                    e.username,
                    e.action,
                    e.target,
                    r.outcome,
                    e.detail,
                    prev,
                    hash
                ],
            )
            .map_err(db_err)?;
        let seq = self.conn().last_insert_rowid();
        Ok(AuditEvent {
            seq,
            id,
            at,
            user_id: e.user_id.clone(),
            username: e.username.clone(),
            action: e.action.clone(),
            target: e.target.clone(),
            outcome: r.outcome.to_string(),
            detail: e.detail.clone(),
            hash,
        })
    }

    /// Most recent events first.
    pub fn audit_events(&self, limit: usize) -> VmsResult<Vec<AuditEvent>> {
        let mut s = self
            .conn()
            .prepare(
                "SELECT seq, id, at, user_id, username, action, target, outcome, detail, hash
                 FROM audit_events ORDER BY seq DESC LIMIT ?1",
            )
            .map_err(db_err)?;
        s.query_map([limit as i64], |r| {
            Ok(AuditEvent {
                seq: r.get(0)?,
                id: AuditId::from_raw(r.get::<_, String>(1)?),
                at: parse_ts(&r.get::<_, String>(2)?)?,
                user_id: r.get::<_, Option<String>>(3)?.map(UserId::from_raw),
                username: r.get(4)?,
                action: r.get(5)?,
                target: r.get(6)?,
                outcome: r.get(7)?,
                detail: r.get(8)?,
                hash: r.get(9)?,
            })
        })
        .map_err(db_err)?
        .collect::<Result<_, _>>()
        .map_err(db_err)
    }

    /// Recompute the chain; returns the number of verified events or the first broken seq.
    pub fn verify_audit_chain(&self) -> VmsResult<usize> {
        let mut s = self
            .conn()
            .prepare(
                "SELECT seq, id, at, COALESCE(user_id, ''), COALESCE(username, ''), action,
                        target, outcome, detail, prev_hash, hash
                 FROM audit_events ORDER BY seq",
            )
            .map_err(db_err)?;
        let mut rows = s.query([]).map_err(db_err)?;
        let mut prev = GENESIS.to_string();
        let mut n = 0;
        while let Some(row) = rows.next().map_err(db_err)? {
            let get = |i| row.get::<_, String>(i).map_err(db_err);
            let seq: i64 = row.get(0).map_err(db_err)?;
            let (user_id, username, action) = (get(3)?, get(4)?, get(5)?);
            let (target, outcome, detail) = (get(6)?, get(7)?, get(8)?);
            let r = NewAuditEventRef {
                user_id: &user_id,
                username: &username,
                action: &action,
                target: &target,
                outcome: &outcome,
                detail: &detail,
            };
            let expected = chain_hash(&prev, &get(1)?, &get(2)?, &r);
            if get(9)? != prev || get(10)? != expected {
                return Err(VmsError::Storage(format!(
                    "audit chain broken at event {seq}"
                )));
            }
            prev = expected;
            n += 1;
        }
        Ok(n)
    }
}
