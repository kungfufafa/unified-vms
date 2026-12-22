//! Linked vendor accounts and the camera lists their syncs saw. Secrets stay out: an account
//! row holds the [`CredentialRef`] of its vendor session and a hash of its vendor id.
use std::collections::HashSet;

use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, Row, params};
use vms_domain::*;

use crate::{Database, bad_value, db_err, fk_err, parse_ts, ts, unique_err};

const ACCOUNT_COLS: &str = "id, provider, region, fingerprint, label, site_id, status,
    credential_ref, linked_by, linked_at, last_sync_at";
const CAMERA_COLS: &str = "device_key, channel_no, channel_key, device_name, name, kind, serial,
    ownership, access, online, route_vendor, route_host, first_seen_at, last_seen_at,
    missing_since, channel_id, local_vendor, local_host";

fn account_row(row: &Row<'_>) -> rusqlite::Result<VendorAccount> {
    let id = VendorAccountId::from_raw(row.get::<_, String>(0)?);
    let credential_ref = CredentialRef::for_vendor_account(&id);
    if credential_ref.as_str() != row.get::<_, String>(7)? {
        return Err(bad_value("vendor credential reference", "mismatch"));
    }
    let provider: String = row.get(1)?;
    let region: String = row.get(2)?;
    let status: String = row.get(6)?;
    Ok(VendorAccount {
        id,
        provider: AccountProvider::parse(&provider)
            .ok_or_else(|| bad_value("account provider", &provider))?,
        region: AccountRegion::new(&region).map_err(|_| bad_value("account region", &region))?,
        fingerprint: row.get(3)?,
        label: row.get(4)?,
        site_id: SiteId::from_raw(row.get::<_, String>(5)?),
        status: AccountStatus::parse(&status)
            .ok_or_else(|| bad_value("account status", &status))?,
        credential_ref,
        linked_by: row.get::<_, Option<String>>(8)?.map(UserId::from_raw),
        linked_at: parse_ts(&row.get::<_, String>(9)?)?,
        last_sync_at: row
            .get::<_, Option<String>>(10)?
            .map(|t| parse_ts(&t))
            .transpose()?,
    })
}

fn camera_row(row: &Row<'_>) -> rusqlite::Result<AccountCamera> {
    let kind: String = row.get(5)?;
    let ownership: String = row.get(7)?;
    let access: String = row.get(8)?;
    let route_at = |i: usize| -> rusqlite::Result<Option<ImportRoute>> {
        match (
            row.get::<_, Option<String>>(i)?,
            row.get::<_, Option<String>>(i + 1)?,
        ) {
            (Some(vendor), Some(host)) => Ok(Some(ImportRoute {
                vendor: Vendor::parse(&vendor).ok_or_else(|| bad_value("vendor", &vendor))?,
                host,
            })),
            _ => Ok(None),
        }
    };
    let at = |i| -> rusqlite::Result<Option<DateTime<Utc>>> {
        row.get::<_, Option<String>>(i)?
            .map(|t| parse_ts(&t))
            .transpose()
    };
    Ok(AccountCamera {
        key: AccountCameraKey {
            device_key: row.get(0)?,
            channel: row.get(1)?,
        },
        channel_key: row.get(2)?,
        device_name: row.get(3)?,
        name: row.get(4)?,
        kind: DeviceKind::parse(&kind).ok_or_else(|| bad_value("device kind", &kind))?,
        serial: row.get(6)?,
        ownership: Ownership::parse(&ownership)
            .ok_or_else(|| bad_value("ownership", &ownership))?,
        access: CameraAccess::parse(&access).ok_or_else(|| bad_value("camera access", &access))?,
        online: row.get(9)?,
        route: route_at(10)?,
        local_route: route_at(16)?,
        first_seen_at: parse_ts(&row.get::<_, String>(12)?)?,
        last_seen_at: parse_ts(&row.get::<_, String>(13)?)?,
        missing_since: at(14)?,
        channel_id: row.get::<_, Option<String>>(15)?.map(ChannelId::from_raw),
    })
}

/// What a sync changed in an account's camera list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct SyncCounts {
    /// Cameras the account lists now.
    pub listed: usize,
    /// Cameras listed for the first time. They are not imported.
    pub new: usize,
    /// Cameras no longer listed since this sync. They are kept.
    pub missing: usize,
    /// Listed cameras that need the owner's permission.
    pub needs_permission: usize,
}

impl Database {
    pub fn vendor_accounts(&self) -> VmsResult<Vec<VendorAccount>> {
        let sql =
            format!("SELECT {ACCOUNT_COLS} FROM vendor_accounts ORDER BY provider, label, id");
        let mut s = self.conn().prepare(&sql).map_err(db_err)?;
        s.query_map([], account_row)
            .map_err(db_err)?
            .collect::<Result<_, _>>()
            .map_err(db_err)
    }

    pub fn vendor_account(&self, id: &VendorAccountId) -> VmsResult<VendorAccount> {
        let sql = format!("SELECT {ACCOUNT_COLS} FROM vendor_accounts WHERE id = ?1");
        self.conn()
            .query_row(&sql, [id.as_str()], account_row)
            .optional()
            .map_err(db_err)?
            .ok_or_else(|| VmsError::not_found("vendor account", id))
    }

    /// The account already linked for this vendor account, if any.
    pub fn vendor_account_by_fingerprint(
        &self,
        provider: AccountProvider,
        region: &AccountRegion,
        fingerprint: &str,
    ) -> VmsResult<Option<VendorAccount>> {
        let sql = format!(
            "SELECT {ACCOUNT_COLS} FROM vendor_accounts
             WHERE provider = ?1 AND region = ?2 AND fingerprint = ?3"
        );
        self.conn()
            .query_row(
                &sql,
                params![provider.as_str(), region.as_str(), fingerprint],
                account_row,
            )
            .optional()
            .map_err(db_err)
    }

    /// Saves a new account, or the label, status and sync time of a saved one. Its
    /// provider, region, fingerprint, site and password store entry never change.
    pub fn save_vendor_account(&self, a: &VendorAccount) -> VmsResult<()> {
        validate_name(&a.label)?;
        if a.credential_ref != CredentialRef::for_vendor_account(&a.id) {
            return Err(VmsError::Validation(
                "Invalid vendor session reference.".into(),
            ));
        }
        let sql = format!(
            "INSERT INTO vendor_accounts ({ACCOUNT_COLS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(id) DO UPDATE SET label = excluded.label, status = excluded.status,
               last_sync_at = excluded.last_sync_at"
        );
        self.conn()
            .execute(
                &sql,
                params![
                    a.id.as_str(),
                    a.provider.as_str(),
                    a.region.as_str(),
                    a.fingerprint,
                    a.label,
                    a.site_id.as_str(),
                    a.status.as_str(),
                    a.credential_ref.as_str(),
                    a.linked_by.as_ref().map(UserId::as_str),
                    ts(a.linked_at),
                    a.last_sync_at.map(ts),
                ],
            )
            .map_err(|e| unique_err(e, "this vendor account is already linked"))?;
        Ok(())
    }

    pub fn set_vendor_account_status(
        &self,
        id: &VendorAccountId,
        status: AccountStatus,
    ) -> VmsResult<()> {
        self.conn()
            .execute(
                "UPDATE vendor_accounts SET status = ?2 WHERE id = ?1",
                params![id.as_str(), status.as_str()],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Deletes the account and its camera list. Catalog cameras imported from it stay.
    pub fn delete_vendor_account(&self, id: &VendorAccountId) -> VmsResult<()> {
        self.conn()
            .execute("DELETE FROM vendor_accounts WHERE id = ?1", [id.as_str()])
            .map_err(db_err)?;
        Ok(())
    }

    /// The account's camera list as of its last sync, by device and channel.
    pub fn account_cameras(&self, id: &VendorAccountId) -> VmsResult<Vec<AccountCamera>> {
        let sql = format!(
            "SELECT {CAMERA_COLS} FROM vendor_account_cameras WHERE account_id = ?1
             ORDER BY device_key, channel_no"
        );
        let mut s = self.conn().prepare(&sql).map_err(db_err)?;
        s.query_map([id.as_str()], camera_row)
            .map_err(db_err)?
            .collect::<Result<_, _>>()
            .map_err(db_err)
    }

    /// Accounts whose lists hold catalog camera `channel`: every source of access to it.
    pub fn accounts_listing_channel(&self, channel: &ChannelId) -> VmsResult<Vec<VendorAccountId>> {
        let mut s = self
            .conn()
            .prepare(
                "SELECT DISTINCT account_id FROM vendor_account_cameras WHERE channel_id = ?1
                 ORDER BY account_id",
            )
            .map_err(db_err)?;
        s.query_map([channel.as_str()], |r| {
            r.get::<_, String>(0).map(VendorAccountId::from_raw)
        })
        .map_err(db_err)?
        .collect::<Result<_, _>>()
        .map_err(db_err)
    }

    /// Saves a complete camera list of account `id` in one write: listed cameras are added
    /// or updated, ones it no longer lists get `missing_since` (they are never deleted), and
    /// the account's sync time becomes `now`. A camera's link to the catalog is kept.
    pub fn sync_account_cameras(
        &self,
        id: &VendorAccountId,
        listed: &[AccountCamera],
        now: DateTime<Utc>,
    ) -> VmsResult<SyncCounts> {
        let stamp = ts(now);
        self.write(|db| {
            let found = db
                .conn()
                .execute(
                    "UPDATE vendor_accounts SET last_sync_at = ?2 WHERE id = ?1",
                    params![id.as_str(), stamp],
                )
                .map_err(db_err)?;
            if found == 0 {
                return Err(VmsError::not_found("vendor account", id));
            }
            let mut counts = SyncCounts::default();
            for c in listed {
                validate_account_key(&c.key.device_key)?;
                let new = db
                    .conn()
                    .execute(
                        "INSERT OR IGNORE INTO vendor_account_cameras (account_id, device_key,
                           channel_no, channel_key, device_name, name, kind, ownership, access,
                           first_seen_at, last_seen_at)
                         VALUES (?1, ?2, ?3, '', '', '', 'unknown', 'unknown', 'allowed', ?4, ?4)",
                        params![id.as_str(), c.key.device_key, c.key.channel, stamp],
                    )
                    .map_err(fk_err)?;
                db.conn()
                    .execute(
                        "UPDATE vendor_account_cameras SET channel_key = ?4, device_name = ?5,
                           name = ?6, kind = ?7, serial = ?8, ownership = ?9, access = ?10,
                           online = ?11, route_vendor = ?12, route_host = ?13,
                           last_seen_at = ?14, missing_since = NULL, local_vendor = ?15,
                           local_host = ?16
                         WHERE account_id = ?1 AND device_key = ?2 AND channel_no = ?3",
                        params![
                            id.as_str(),
                            c.key.device_key,
                            c.key.channel,
                            c.channel_key,
                            c.device_name,
                            c.name,
                            c.kind.as_str(),
                            c.serial,
                            c.ownership.as_str(),
                            c.access.as_str(),
                            c.online,
                            c.route.as_ref().map(|r| r.vendor.as_str()),
                            c.route.as_ref().map(|r| r.host.as_str()),
                            stamp,
                            c.local_route.as_ref().map(|r| r.vendor.as_str()),
                            c.local_route.as_ref().map(|r| r.host.as_str()),
                        ],
                    )
                    .map_err(db_err)?;
                counts.listed += 1;
                counts.new += new;
                counts.needs_permission += usize::from(c.access == CameraAccess::NeedsPermission);
            }
            let listed_keys: HashSet<&AccountCameraKey> = listed.iter().map(|c| &c.key).collect();
            for gone in db
                .account_cameras(id)?
                .into_iter()
                .filter(|c| c.missing_since.is_none() && !listed_keys.contains(&c.key))
            {
                db.conn()
                    .execute(
                        "UPDATE vendor_account_cameras SET missing_since = ?4
                         WHERE account_id = ?1 AND device_key = ?2 AND channel_no = ?3",
                        params![id.as_str(), gone.key.device_key, gone.key.channel, stamp],
                    )
                    .map_err(db_err)?;
                counts.missing += 1;
            }
            Ok(counts)
        })
    }

    /// Records that camera `key` of account `id` is catalog camera `channel`. Inside a
    /// [`Database::write`] together with the catalog rows it points at.
    pub fn link_account_camera(
        &self,
        id: &VendorAccountId,
        key: &AccountCameraKey,
        channel: &ChannelId,
    ) -> VmsResult<()> {
        let n = self
            .conn()
            .execute(
                "UPDATE vendor_account_cameras SET channel_id = ?4
                 WHERE account_id = ?1 AND device_key = ?2 AND channel_no = ?3",
                params![id.as_str(), key.device_key, key.channel, channel.as_str()],
            )
            .map_err(fk_err)?;
        if n == 0 {
            return Err(VmsError::not_found("account camera", &key.device_key));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MIGRATIONS;

    fn seeded() -> (Database, Site) {
        let db = Database::open_in_memory().unwrap();
        let site = Site::new("Kantor Pusat", "Asia/Jakarta").unwrap();
        db.upsert_site(&site).unwrap();
        (db, site)
    }

    fn account(site: &Site, fingerprint: char) -> VendorAccount {
        let id = VendorAccountId::new();
        VendorAccount {
            credential_ref: CredentialRef::for_vendor_account(&id),
            id,
            provider: AccountProvider::HikConnect,
            region: AccountRegion::new("ID").unwrap(),
            fingerprint: fingerprint.to_string().repeat(64),
            label: "an***@example.com".into(),
            site_id: site.id.clone(),
            status: AccountStatus::Active,
            linked_by: None,
            linked_at: Utc::now(),
            last_sync_at: None,
        }
    }

    fn camera(device_key: &str, channel: u32, access: CameraAccess) -> AccountCamera {
        let now = Utc::now();
        AccountCamera {
            key: AccountCameraKey {
                device_key: device_key.into(),
                channel,
            },
            channel_key: format!("ch-{channel}"),
            device_name: "Gudang NVR".into(),
            name: format!("Camera {channel}"),
            kind: DeviceKind::Nvr,
            serial: Some(device_key.into()),
            ownership: Ownership::Own,
            access,
            online: Some(true),
            route: Some(ImportRoute {
                vendor: Vendor::Hikvision,
                host: "192.168.1.64".into(),
            }),
            local_route: Some(ImportRoute {
                vendor: Vendor::Hikvision,
                host: "192.168.1.64".into(),
            }),
            first_seen_at: now,
            last_seen_at: now,
            missing_since: None,
            channel_id: None,
        }
    }

    #[test]
    fn a_v8_database_upgrades_with_its_catalog_and_empty_account_tables() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vms.db");
        let site = Site::new("Kantor Pusat", "Asia/Jakarta").unwrap();
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..8] {
                conn.execute_batch(sql).unwrap();
            }
            conn.pragma_update(None, "user_version", 8).unwrap();
            conn.execute(
                "INSERT INTO sites (id, name, timezone) VALUES (?1, ?2, ?3)",
                params![site.id.as_str(), site.name, site.timezone],
            )
            .unwrap();
        }
        let db = Database::open(&path).unwrap();
        assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len() as i64);
        assert_eq!(db.sites().unwrap(), vec![site]);
        assert!(db.vendor_accounts().unwrap().is_empty());
    }

    #[test]
    fn account_tables_have_no_secret_columns() {
        let (db, _) = seeded();
        for table in ["vendor_accounts", "vendor_account_cameras"] {
            let mut stmt = db
                .conn()
                .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
                .unwrap();
            let columns: Vec<String> = stmt
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert!(!columns.is_empty());
            for column in columns {
                for word in ["password", "secret", "token", "session", "code"] {
                    assert!(!column.contains(word), "{table}.{column}");
                }
            }
        }
    }

    #[test]
    fn vendor_session_references_are_bound_to_their_own_account() {
        let (db, site) = seeded();
        let original = account(&site, 'a');
        let mut other = account(&site, 'b');
        other.credential_ref = original.credential_ref.clone();
        assert!(db.save_vendor_account(&other).is_err());
        db.save_vendor_account(&original).unwrap();
        db.conn()
            .execute(
                "UPDATE vendor_accounts SET credential_ref = ?1 WHERE id = ?2",
                params![
                    CredentialRef::for_device(&DeviceId::new()).as_str(),
                    original.id.as_str()
                ],
            )
            .unwrap();
        assert!(db.vendor_account(&original.id).is_err());
        assert!(
            db.vendor_account_by_fingerprint(
                original.provider,
                &original.region,
                &original.fingerprint
            )
            .is_err()
        );
    }

    #[test]
    fn accounts_round_trip_and_stay_unique_per_vendor_account() {
        let (db, site) = seeded();
        let mut a = account(&site, 'a');
        db.save_vendor_account(&a).unwrap();
        let saved = db.vendor_account(&a.id).unwrap();
        assert_eq!(
            saved.linked_at.timestamp_millis(),
            a.linked_at.timestamp_millis()
        );
        a.linked_at = saved.linked_at;
        assert_eq!(saved, a);
        assert_eq!(
            db.vendor_account_by_fingerprint(a.provider, &a.region, &a.fingerprint)
                .unwrap(),
            Some(a.clone())
        );
        let other_region = AccountRegion::new("SG").unwrap();
        assert_eq!(
            db.vendor_account_by_fingerprint(a.provider, &other_region, &a.fingerprint)
                .unwrap(),
            None
        );

        let twin = account(&site, 'a');
        assert_eq!(
            db.save_vendor_account(&twin).unwrap_err(),
            VmsError::Validation("this vendor account is already linked".into())
        );
        db.save_vendor_account(&account(&site, 'b')).unwrap();

        // An update changes label, status and sync time only.
        let mut changed = a.clone();
        changed.label = "a***@example.com".into();
        changed.status = AccountStatus::NeedsSignIn;
        changed.site_id = SiteId::new();
        db.save_vendor_account(&changed).unwrap();
        let saved = db.vendor_account(&a.id).unwrap();
        assert_eq!(saved.label, "a***@example.com");
        assert_eq!(saved.status, AccountStatus::NeedsSignIn);
        assert_eq!(saved.site_id, site.id);
        db.set_vendor_account_status(&a.id, AccountStatus::AccessRevoked)
            .unwrap();
        assert_eq!(
            db.vendor_account(&a.id).unwrap().status,
            AccountStatus::AccessRevoked
        );
        assert_eq!(db.vendor_accounts().unwrap().len(), 2);
        assert!(matches!(
            db.vendor_account(&VendorAccountId::new()),
            Err(VmsError::NotFound { .. })
        ));
    }

    #[test]
    fn syncs_add_update_and_mark_missing_without_deleting_or_unlinking() {
        let (db, site) = seeded();
        let a = account(&site, 'a');
        db.save_vendor_account(&a).unwrap();
        let device = Device::new(site.id.clone(), "NVR", Vendor::Hikvision, "192.168.1.64");
        db.upsert_device(&device).unwrap();
        let channel = Channel::new(device.id.clone(), 1, "Pintu").unwrap();
        db.upsert_channel(&channel).unwrap();

        let first = [
            camera("Q1", 1, CameraAccess::Allowed),
            camera("Q1", 2, CameraAccess::NeedsPermission),
        ];
        let t1 = Utc::now();
        let counts = db.sync_account_cameras(&a.id, &first, t1).unwrap();
        assert_eq!(
            counts,
            SyncCounts {
                listed: 2,
                new: 2,
                missing: 0,
                needs_permission: 1
            }
        );
        db.write(|db| db.link_account_camera(&a.id, &first[0].key, &channel.id))
            .unwrap();
        assert_eq!(
            db.accounts_listing_channel(&channel.id).unwrap(),
            std::slice::from_ref(&a.id)
        );

        let mut renamed = camera("Q1", 1, CameraAccess::Allowed);
        renamed.name = "Pintu Depan".into();
        renamed.online = Some(false);
        let t2 = t1 + chrono::Duration::seconds(5);
        let counts = db.sync_account_cameras(&a.id, &[renamed], t2).unwrap();
        assert_eq!((counts.listed, counts.new, counts.missing), (1, 0, 1));
        let cameras = db.account_cameras(&a.id).unwrap();
        assert_eq!(cameras.len(), 2);
        assert_eq!(cameras[0].name, "Pintu Depan");
        assert_eq!(cameras[0].online, Some(false));
        assert_eq!(cameras[0].channel_id.as_ref(), Some(&channel.id));
        assert_eq!(
            cameras[0].first_seen_at.timestamp_millis(),
            t1.timestamp_millis()
        );
        assert!(cameras[0].missing_since.is_none());
        assert_eq!(
            cameras[1].missing_since.map(|t| t.timestamp_millis()),
            Some(t2.timestamp_millis())
        );
        assert_eq!(
            db.vendor_account(&a.id)
                .unwrap()
                .last_sync_at
                .map(|t| t.timestamp_millis()),
            Some(t2.timestamp_millis())
        );
        // Still missing on the next sync: counted once.
        let counts = db
            .sync_account_cameras(&a.id, &[camera("Q1", 1, CameraAccess::Allowed)], t2)
            .unwrap();
        assert_eq!(counts.missing, 0);

        assert!(matches!(
            db.sync_account_cameras(&VendorAccountId::new(), &first, t2),
            Err(VmsError::NotFound { .. })
        ));
        let bad = camera("has space", 1, CameraAccess::Allowed);
        assert!(db.sync_account_cameras(&a.id, &[bad], t2).is_err());
        assert_eq!(db.account_cameras(&a.id).unwrap().len(), 2);
    }

    #[test]
    fn deleting_an_account_or_its_catalog_camera_removes_only_the_links() {
        let (db, site) = seeded();
        let a = account(&site, 'a');
        db.save_vendor_account(&a).unwrap();
        let device = Device::new(site.id.clone(), "NVR", Vendor::Hikvision, "192.168.1.64");
        db.upsert_device(&device).unwrap();
        let channel = Channel::new(device.id.clone(), 1, "Pintu").unwrap();
        db.upsert_channel(&channel).unwrap();
        let cam = camera("Q1", 1, CameraAccess::Allowed);
        db.sync_account_cameras(&a.id, std::slice::from_ref(&cam), Utc::now())
            .unwrap();
        db.write(|db| db.link_account_camera(&a.id, &cam.key, &channel.id))
            .unwrap();
        assert!(matches!(
            db.write(|db| db.link_account_camera(
                &a.id,
                &camera("Q2", 1, CameraAccess::Allowed).key,
                &channel.id
            )),
            Err(VmsError::NotFound { .. })
        ));

        assert_eq!(
            db.delete_site(&site.id).unwrap_err(),
            VmsError::Validation("unlink the site's vendor accounts before deleting it".into())
        );
        db.delete_device(&device.id).unwrap();
        assert_eq!(db.account_cameras(&a.id).unwrap()[0].channel_id, None);

        db.delete_vendor_account(&a.id).unwrap();
        assert!(db.account_cameras(&a.id).unwrap().is_empty());
        db.delete_site(&site.id).unwrap();
    }

    #[test]
    fn reset_removes_accounts_and_their_cameras() {
        let (mut db, site) = seeded();
        let a = account(&site, 'a');
        db.save_vendor_account(&a).unwrap();
        db.sync_account_cameras(&a.id, &[camera("Q1", 1, CameraAccess::Allowed)], Utc::now())
            .unwrap();
        db.reset().unwrap();
        assert!(db.vendor_accounts().unwrap().is_empty());
        assert!(db.account_cameras(&a.id).unwrap().is_empty());
    }
}
