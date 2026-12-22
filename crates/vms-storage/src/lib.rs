//! SQLite persistence for the Unified VMS catalog, layouts, users, audit and export jobs.
//!
//! The database never holds device passwords; devices reference credentials through an
//! opaque [`vms_domain::CredentialRef`] resolved by `vms-security`.
//!
//! Writes that must land together run inside [`Database::write`]. Moving a setup to another
//! computer reads it with [`Database::snapshot`] and brings it in with
//! [`Database::plan_import`] (the preview) and [`Database::apply_import`].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod audit;
mod catalog;
mod events;
mod exports;
mod import;
mod layouts;
mod plan;
mod snapshot;
mod users;
mod vendor_accounts;

pub use audit::{
    AuditCategory, AuditEvent, AuditFilter, AuditOutcome, NewAuditEvent, audit_matches_category,
    csv_escape, format_audit_csv,
};
pub use exports::{ExportJob, ExportState};
pub use import::{
    Change, Counts, Decision, DeviceAddress, DeviceChange, DevicePlan, DroppedRefs, IdMap,
    ImportInput, ImportPlan, ImportStats, ImportUser, PasswordPlan, PlanRow, SiteChange, SitePlan,
    SkipReason, UserPlan,
};
pub use snapshot::Snapshot;
pub use users::StoredUser;
pub use vendor_accounts::SyncCounts;

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, ffi, params};
use std::path::Path;
use vms_domain::{VmsError, VmsResult};

const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_initial.sql"),
    include_str!("../migrations/0002_layout_owner.sql"),
    include_str!("../migrations/0003_grid_16.sql"),
    include_str!("../migrations/0004_site_coordinates.sql"),
    include_str!("../migrations/0005_device_certificate_pins.sql"),
    include_str!("../migrations/0006_onvif_source_identity.sql"),
    include_str!("../migrations/0007_device_certificate_pin_lifecycle.sql"),
    include_str!("../migrations/0008_alarm_events.sql"),
    include_str!("../migrations/0009_vendor_accounts.sql"),
    include_str!("../migrations/0010_account_local_route.sql"),
];

/// Owns one SQLite connection. Wrap in a mutex to share across threads.
pub struct Database {
    conn: Connection,
}

impl Database {
    pub fn open(path: impl AsRef<Path>) -> VmsResult<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| VmsError::Storage(e.to_string()))?;
        }
        let conn = Connection::open(path).map_err(db_err)?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(db_err)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> VmsResult<Self> {
        Self::init(Connection::open_in_memory().map_err(db_err)?)
    }

    fn init(conn: Connection) -> VmsResult<Self> {
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(db_err)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(db_err)?;
        let mut db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&mut self) -> VmsResult<()> {
        let current = self.schema_version()?;
        if current > MIGRATIONS.len() as i64 {
            return Err(VmsError::Storage(format!(
                "database schema v{current} is newer than this build supports (v{})",
                MIGRATIONS.len()
            )));
        }
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(current as usize) {
            let tx = self.conn.transaction().map_err(db_err)?;
            tx.execute_batch(sql).map_err(db_err)?;
            tx.pragma_update(None, "user_version", (i + 1) as i64)
                .map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            tracing::info!(version = i + 1, "applied database migration");
        }
        Ok(())
    }

    pub fn schema_version(&self) -> VmsResult<i64> {
        self.conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(db_err)
    }

    pub fn setting(&self, key: &str) -> VmsResult<Option<String>> {
        self.conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()
            .map_err(db_err)
    }

    pub fn device_certificate_pin(&self, host: &str, port: u16) -> VmsResult<Option<String>> {
        self.conn
            .query_row(
                "SELECT sha256 FROM device_certificate_pins WHERE host = ?1 AND port = ?2",
                params![host, port],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)
    }

    pub fn trust_device_certificate(&self, host: &str, port: u16, sha256: &str) -> VmsResult<()> {
        let n = self
            .conn
            .execute(
                "INSERT INTO device_certificate_pins (host, port, sha256) VALUES (?1, ?2, ?3)
             ON CONFLICT (host, port) DO UPDATE SET sha256 = excluded.sha256
             WHERE device_certificate_pins.sha256 = excluded.sha256",
                params![host, port, sha256],
            )
            .map_err(db_err)?;
        if n == 0 {
            return Err(VmsError::Validation(
                "A different certificate is already trusted; reset the pin first".into(),
            ));
        }
        Ok(())
    }

    pub fn reset_device_certificate(&self, host: &str, port: u16) -> VmsResult<()> {
        self.conn
            .execute(
                "DELETE FROM device_certificate_pins WHERE host = ?1 AND port = ?2",
                params![host, port],
            )
            .map(|_| ())
            .map_err(db_err)
    }

    pub fn orphan_certificate_pins(&self) -> VmsResult<Vec<(String, u16, String)>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT host, port, sha256 FROM orphan_device_certificate_pins ORDER BY host, port",
            )
            .map_err(db_err)?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(db_err)?
            .collect::<Result<_, _>>()
            .map_err(db_err)
    }

    pub fn retire_orphan_certificate_pin(
        &self,
        host: &str,
        port: u16,
        sha256: &str,
    ) -> VmsResult<()> {
        let removed = self
            .conn
            .execute(
                "DELETE FROM device_certificate_pins WHERE host = ?1 AND port = ?2 AND sha256 = ?3
             AND EXISTS (SELECT 1 FROM orphan_device_certificate_pins
                         WHERE host = ?1 AND port = ?2)",
                params![host, port, sha256],
            )
            .map_err(db_err)?;
        if removed == 0 {
            return Err(VmsError::Validation(
                "Certificate pin is no longer an orphan with this fingerprint".into(),
            ));
        }
        Ok(())
    }

    pub fn set_setting(&self, key: &str, value: &str) -> VmsResult<()> {
        self.conn
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map(|_| ())
            .map_err(db_err)
    }

    /// Wipes all accounts, grants, catalog rows, layouts, groups, exports, settings, and audit
    /// entries inside one write transaction, restarts the hash-chained audit trail with a
    /// `system.reset` entry, and scrubs freed pages and WAL frames on disk.
    pub fn reset(&mut self) -> VmsResult<()> {
        self.write(|db| {
            db.conn()
                .execute_batch(
                    "DROP TRIGGER IF EXISTS audit_no_update;
                     DROP TRIGGER IF EXISTS audit_no_delete;
                     DELETE FROM events;
                     DELETE FROM vendor_account_cameras;
                     DELETE FROM vendor_accounts;
                     DELETE FROM grants;
                     DELETE FROM layout_slots;
                     DELETE FROM layouts;
                     DELETE FROM group_members;
                     DELETE FROM camera_groups;
                     DELETE FROM capabilities;
                     DELETE FROM channels;
                     DELETE FROM devices;
                     DELETE FROM device_certificate_pins;
                     DELETE FROM areas;
                     DELETE FROM sites;
                     DELETE FROM export_jobs;
                     DELETE FROM settings;
                     DELETE FROM users;
                     DELETE FROM audit_events;
                     DELETE FROM sqlite_sequence WHERE name = 'audit_events';
                     CREATE TRIGGER audit_no_update BEFORE UPDATE ON audit_events
                     BEGIN SELECT RAISE(ABORT, 'audit events are append-only'); END;
                     CREATE TRIGGER audit_no_delete BEFORE DELETE ON audit_events
                     BEGIN SELECT RAISE(ABORT, 'audit events are append-only'); END;",
                )
                .map_err(db_err)?;
            db.append_audit_in(&NewAuditEvent {
                user_id: None,
                username: None,
                action: "system.reset".into(),
                target: "system".into(),
                outcome: AuditOutcome::Success,
                detail: "workstation factory reset".into(),
            })?;
            Ok(())
        })?;
        let _ = self
            .conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;");
        Ok(())
    }

    /// Runs `f` in one write transaction (`BEGIN IMMEDIATE`) and commits when it returns
    /// `Ok`. When `f` returns `Err` or panics, everything it wrote is rolled back.
    ///
    /// Inside `f`, run only plain statements (the single-row methods such as
    /// [`Database::upsert_device`]) and the `*_in` helpers such as
    /// [`Database::save_layout_in`]. Methods that open their own transaction (`write`,
    /// [`Database::snapshot`], [`Database::plan_import`], [`Database::apply_import`]) fail
    /// there with a storage error and change nothing, and the `&mut self` wrappers such as
    /// [`Database::save_layout`] can't be called from `f` at all. Keep everything that can
    /// wait on something other than SQLite (keyring, network, prompts) outside `f`: the
    /// write lock is held until it returns.
    ///
    /// ```compile_fail,E0502
    /// # use vms_domain::{GridSize, SavedLayout};
    /// # let mut db = vms_storage::Database::open_in_memory().unwrap();
    /// let layout = SavedLayout::new("Lobby", None, GridSize::Four).unwrap();
    /// // Doesn't compile: `save_layout` takes `&mut self` while `write` holds `&self`.
    /// db.write(|_| db.save_layout(&layout)).unwrap();
    /// ```
    pub fn write<T>(&self, f: impl FnOnce(&Database) -> VmsResult<T>) -> VmsResult<T> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(db_err)?;
        // On `Err` or a panic, dropping `tx` rolls back.
        let value = f(self)?;
        tx.commit().map_err(db_err)?;
        Ok(value)
    }

    /// Runs `f` in one read transaction, so every query in it sees the same state.
    /// Anything `f` writes is rolled back.
    pub(crate) fn read<T>(&self, f: impl FnOnce(&Database) -> VmsResult<T>) -> VmsResult<T> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Deferred)
            .map_err(db_err)?;
        let value = f(self)?;
        tx.rollback().map_err(db_err)?;
        Ok(value)
    }

    /// Fails unless a transaction is open. The `*_in` helpers write several rows that only
    /// make sense together, so they refuse to run statement by statement.
    pub(crate) fn require_write(&self, helper: &str) -> VmsResult<()> {
        if self.conn.is_autocommit() {
            return Err(VmsError::Internal(format!(
                "{helper} must run inside Database::write"
            )));
        }
        Ok(())
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }
}

pub(crate) fn db_err(e: rusqlite::Error) -> VmsError {
    VmsError::Storage(e.to_string())
}

pub(crate) fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(crate) fn parse_ts(s: &str) -> rusqlite::Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|t| t.with_timezone(&Utc))
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })
}

pub(crate) fn bad_value(what: &str, value: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        format!("invalid {what}: {value}").into(),
    )
}

/// Error text when a write points at a row that isn't there (a FOREIGN KEY failure).
const MISSING_REFERENCE: &str = "referenced item no longer exists";

/// The constraint a failed statement broke, as far as the error mapping cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Broken {
    /// A UNIQUE or PRIMARY KEY constraint (extended codes 2067 and 1555).
    Unique,
    /// A FOREIGN KEY constraint.
    ForeignKey,
}

/// Which constraint `e` reports, or `None` for CHECK failures, trigger aborts and every
/// error that isn't a constraint failure.
fn broken(e: &rusqlite::Error) -> Option<Broken> {
    let rusqlite::Error::SqliteFailure(f, msg) = e else {
        return None;
    };
    if f.code != rusqlite::ErrorCode::ConstraintViolation {
        return None;
    }
    match f.extended_code {
        ffi::SQLITE_CONSTRAINT_UNIQUE | ffi::SQLITE_CONSTRAINT_PRIMARYKEY => Some(Broken::Unique),
        ffi::SQLITE_CONSTRAINT_FOREIGNKEY => Some(Broken::ForeignKey),
        // SQLite runs `ON DELETE RESTRICT` as a built-in trigger, so it fails as a trigger
        // abort with the foreign key message rather than with the foreign key code.
        ffi::SQLITE_CONSTRAINT_TRIGGER
            if msg.as_deref() == Some("FOREIGN KEY constraint failed") =>
        {
            Some(Broken::ForeignKey)
        }
        _ => None,
    }
}

/// Maps a uniqueness violation (UNIQUE or PRIMARY KEY) to `Validation(duplicate)` and a
/// FOREIGN KEY failure to `Validation("referenced item no longer exists")`. Every other
/// failure, CHECK and trigger aborts included, is a storage error.
pub(crate) fn unique_err(e: rusqlite::Error, duplicate: &str) -> VmsError {
    match broken(&e) {
        Some(Broken::Unique) => VmsError::Validation(duplicate.to_string()),
        Some(Broken::ForeignKey) => VmsError::Validation(MISSING_REFERENCE.into()),
        None => db_err(e),
    }
}

/// Maps a FOREIGN KEY failure to `Validation("referenced item no longer exists")`; every
/// other error is a storage error.
pub(crate) fn fk_err(e: rusqlite::Error) -> VmsError {
    match broken(&e) {
        Some(Broken::ForeignKey) => VmsError::Validation(MISSING_REFERENCE.into()),
        _ => db_err(e),
    }
}

/// Maps a delete that rows elsewhere still point at (`ON DELETE RESTRICT`) to
/// `Validation(msg)`; every other error is a storage error.
pub(crate) fn restrict_err(e: rusqlite::Error, msg: &str) -> VmsError {
    match broken(&e) {
        Some(Broken::ForeignKey) => VmsError::Validation(msg.to_string()),
        _ => db_err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_are_idempotent_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vms.db");
        {
            let db = Database::open(&path).unwrap();
            assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len() as i64);
            db.set_setting("k", "v").unwrap();
        }
        let db = Database::open(&path).unwrap();
        assert_eq!(db.setting("k").unwrap().as_deref(), Some("v"));
    }

    #[test]
    fn schema_never_stores_passwords_for_devices() {
        let db = Database::open_in_memory().unwrap();
        let mut stmt = db
            .conn()
            .prepare("SELECT name FROM pragma_table_info('devices')")
            .unwrap();
        let cols: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            cols.iter()
                .all(|c| !c.contains("password") && !c.contains("secret"))
        );
        assert!(cols.contains(&"credential_ref".to_string()));
    }

    #[test]
    fn read_rolls_back_whatever_it_wrote() {
        let db = Database::open_in_memory().unwrap();
        let got = db
            .read(|db| {
                db.set_setting("k", "v")?;
                db.setting("k")
            })
            .unwrap();
        assert_eq!(got.as_deref(), Some("v"));
        assert_eq!(db.setting("k").unwrap(), None);
        assert!(db.conn().is_autocommit());
    }

    /// The `&mut self` wrappers can't be called inside a `write` closure (the borrow checker
    /// refuses), so open the outer transaction by hand to see what a nested call does.
    #[test]
    fn wrappers_nested_in_an_open_transaction_fail_without_touching_it() {
        use vms_domain::*;
        let mut db = Database::open_in_memory().unwrap();
        let site = Site::new("Kantor", "Asia/Jakarta").unwrap();
        let device = Device::new(site.id.clone(), "NVR", Vendor::Hikvision, "10.0.0.1");
        let layout = SavedLayout::new("Lobby", None, GridSize::One).unwrap();
        let group = CameraGroup::new("Doors", None).unwrap();
        let event = NewAuditEvent {
            user_id: None,
            username: None,
            action: "site.save".into(),
            target: "system".into(),
            outcome: AuditOutcome::Success,
            detail: String::new(),
        };

        db.conn().execute_batch("BEGIN IMMEDIATE").unwrap();
        db.upsert_site(&site).unwrap();
        db.upsert_device(&device).unwrap();
        let nested = [
            db.save_layout(&layout),
            db.save_group(&group),
            db.set_grants(&UserId::new(), &[]),
            db.replace_capabilities(&device.id, &CapabilitySet::default()),
            db.append_audit(&event).map(|_| ()),
        ];
        for result in nested {
            let Err(VmsError::Storage(msg)) = result else {
                panic!("expected a storage error, got {result:?}");
            };
            assert!(msg.contains("within a transaction"), "{msg}");
        }
        // The outer transaction is still open, holds what it wrote and nothing else.
        assert!(!db.conn().is_autocommit());
        assert_eq!(db.sites().unwrap(), vec![site.clone()]);
        assert_eq!(db.devices(None).unwrap(), vec![device]);
        assert!(db.layouts().unwrap().is_empty() && db.groups().unwrap().is_empty());
        assert!(db.audit_events(10).unwrap().is_empty());
        // It still decides alone what happens to its writes.
        db.conn().execute_batch("ROLLBACK").unwrap();
        assert!(db.sites().unwrap().is_empty() && db.devices(None).unwrap().is_empty());

        db.save_layout(&layout).unwrap();
        db.append_audit(&event).unwrap();
        assert_eq!(db.layouts().unwrap(), vec![layout]);
        assert_eq!(db.verify_audit_chain().unwrap(), 1);
    }

    #[test]
    fn constraint_failures_map_by_kind() {
        let db = Database::open_in_memory().unwrap();
        let c = db.conn();
        c.execute_batch(
            "CREATE TABLE p (id TEXT PRIMARY KEY, n INTEGER CHECK (n > 0), u TEXT UNIQUE);
             CREATE TABLE r (id TEXT PRIMARY KEY, p TEXT NOT NULL REFERENCES p ON DELETE RESTRICT);
             CREATE TRIGGER t BEFORE DELETE ON r BEGIN SELECT RAISE(ABORT, 'kept'); END;
             INSERT INTO p VALUES ('a', 1, 'x');
             INSERT INTO r VALUES ('r', 'a');",
        )
        .unwrap();
        let fail = |sql: &str| c.execute(sql, []).unwrap_err();
        let unique = fail("INSERT INTO p VALUES ('b', 1, 'x')");
        let primary = fail("INSERT INTO p VALUES ('a', 1, 'y')");
        let missing = fail("INSERT INTO r VALUES ('s', 'zz')");
        let restrict = fail("DELETE FROM p WHERE id = 'a'");
        let check = fail("INSERT INTO p VALUES ('c', 0, 'z')");
        let trigger = fail("DELETE FROM r");
        assert_eq!(broken(&unique), Some(Broken::Unique));
        assert_eq!(broken(&primary), Some(Broken::Unique));
        assert_eq!(broken(&missing), Some(Broken::ForeignKey));
        assert_eq!(broken(&restrict), Some(Broken::ForeignKey));
        assert_eq!(broken(&check), None);
        assert_eq!(broken(&trigger), None);
        assert_eq!(
            restrict_err(restrict, "in use"),
            VmsError::Validation("in use".into())
        );
        assert_eq!(
            unique_err(missing, "taken"),
            VmsError::Validation(MISSING_REFERENCE.into())
        );
        assert!(matches!(unique_err(check, "taken"), VmsError::Storage(_)));
        assert!(matches!(fk_err(trigger), VmsError::Storage(_)));
    }
}
