#![allow(clippy::unwrap_used)]
use chrono::{Duration, TimeZone, Utc};
use vms_domain::*;
use vms_storage::*;

const HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ$aGFzaGhhc2hoYXNo";

#[test]
fn device_certificate_pin_persists_and_must_be_reset_before_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.sqlite");
    let first = "a".repeat(64);
    let next = "b".repeat(64);
    {
        let db = Database::open(&path).unwrap();
        assert!(db.device_certificate_pin("camera", 443).unwrap().is_none());
        db.trust_device_certificate("camera", 443, &first).unwrap();
    }
    let db = Database::open(&path).unwrap();
    assert_eq!(
        db.device_certificate_pin("camera", 443).unwrap(),
        Some(first.clone())
    );
    assert!(db.device_certificate_pin("camera", 8443).unwrap().is_none());
    db.trust_device_certificate("camera", 443, &first).unwrap();
    assert!(db.trust_device_certificate("camera", 443, &next).is_err());
    db.reset_device_certificate("camera", 443).unwrap();
    db.trust_device_certificate("camera", 443, &next).unwrap();
    assert_eq!(
        db.device_certificate_pin("camera", 443).unwrap(),
        Some(next)
    );
}

#[test]
fn endpoint_pin_survives_shared_use_and_can_only_be_retired_when_orphaned() {
    let db = Database::open_in_memory().unwrap();
    let (site, mut first, _) = seed(&db);
    first.https = true;
    first.http_port = 443;
    first.host = "Camera".into();
    db.upsert_device(&first).unwrap();
    let mut second = Device::new(site.id, "ONVIF", Vendor::Onvif, "camera");
    second.https = true;
    second.http_port = 443;
    db.upsert_device(&second).unwrap();
    let pin = "a".repeat(64);
    db.trust_device_certificate("camera", 443, &pin).unwrap();
    db.trust_device_certificate("cancelled", 443, &pin).unwrap();
    assert_eq!(
        db.orphan_certificate_pins().unwrap(),
        [("cancelled".into(), 443, pin.clone())]
    );
    assert!(
        db.retire_orphan_certificate_pin("camera", 443, &pin)
            .is_err()
    );
    assert!(
        db.retire_orphan_certificate_pin("cancelled", 443, &"b".repeat(64))
            .is_err()
    );
    db.retire_orphan_certificate_pin("cancelled", 443, &pin)
        .unwrap();
    db.delete_device(&second.id).unwrap();
    assert_eq!(db.device_certificate_pin("camera", 443).unwrap(), Some(pin));
    first.http_port = 8443;
    db.upsert_device(&first).unwrap();
    assert!(db.device_certificate_pin("camera", 443).unwrap().is_none());
    assert!(db.orphan_certificate_pins().unwrap().is_empty());
}

fn seed(db: &Database) -> (Site, Device, Vec<Channel>) {
    let site = Site::new("Kantor Pusat", "Asia/Jakarta").unwrap();
    db.upsert_site(&site).unwrap();
    let mut nvr = Device::new(site.id.clone(), "NVR Lobby", Vendor::Hikvision, "10.1.1.20");
    nvr.kind = DeviceKind::Nvr;
    nvr.credential_ref = Some(CredentialRef::for_device(&nvr.id));
    db.upsert_device(&nvr).unwrap();
    let chans: Vec<_> = ["Pintu Masuk", "Parkiran", "Gudang 50%"]
        .iter()
        .enumerate()
        .map(|(i, n)| Channel::new(nvr.id.clone(), i as u32 + 1, *n).unwrap())
        .collect();
    for c in &chans {
        db.upsert_channel(c).unwrap();
    }
    (site, nvr, chans)
}

#[test]
fn catalog_round_trip_and_constraints() {
    let db = Database::open_in_memory().unwrap();
    let (site, nvr, chans) = seed(&db);
    assert_eq!(db.device(&nvr.id).unwrap(), nvr);
    assert_eq!(db.channels(&nvr.id).unwrap(), chans);
    assert_eq!(db.devices(Some(&site.id)).unwrap().len(), 1);

    let dup = Channel::new(nvr.id.clone(), 1, "Duplicate").unwrap();
    assert!(matches!(
        db.upsert_channel(&dup),
        Err(VmsError::Validation(_))
    ));
    let dup_dev = Device::new(site.id.clone(), "Other", Vendor::Dahua, "10.1.1.20");
    assert!(matches!(
        db.upsert_device(&dup_dev),
        Err(VmsError::Validation(_))
    ));

    assert!(
        db.delete_site(&site.id).is_err(),
        "site with devices must not be deleted"
    );
    db.delete_device(&nvr.id).unwrap();
    assert!(db.channels(&nvr.id).unwrap().is_empty());
    db.delete_site(&site.id).unwrap();
}

#[test]
fn search_matches_channel_device_and_site_and_escapes_wildcards() {
    let db = Database::open_in_memory().unwrap();
    let (_, _, chans) = seed(&db);
    assert_eq!(
        db.search_channels("parkir").unwrap(),
        vec![chans[1].clone()]
    );
    assert_eq!(db.search_channels("lobby").unwrap().len(), 3);
    assert_eq!(db.search_channels("50%").unwrap(), vec![chans[2].clone()]);
    assert_eq!(db.search_channels("%").unwrap().len(), 1);
}

#[test]
fn capabilities_round_trip_with_channel_override() {
    let mut db = Database::open_in_memory().unwrap();
    let (_, nvr, _) = seed(&db);
    let now = Utc::now();
    let set = CapabilitySet::new(vec![
        CapabilityRecord::new(
            CapabilityKind::Export,
            CapabilityStatus::Supported,
            "ISAPI",
            now,
        ),
        CapabilityRecord::new(
            CapabilityKind::Export,
            CapabilityStatus::Unsupported,
            "no HDD",
            now,
        )
        .for_channel(2),
    ]);
    db.replace_capabilities(&nvr.id, &set).unwrap();
    let got = db.capabilities(&nvr.id).unwrap();
    assert_eq!(
        got.status(CapabilityKind::Export, Some(1)),
        CapabilityStatus::Supported
    );
    assert_eq!(
        got.status(CapabilityKind::Export, Some(2)),
        CapabilityStatus::Unsupported
    );
    assert_eq!(
        got.status(CapabilityKind::Ptz, None),
        CapabilityStatus::Unknown
    );
}

#[test]
fn layouts_and_groups_persist_order() {
    let mut db = Database::open_in_memory().unwrap();
    let (site, _, chans) = seed(&db);
    let mut layout = SavedLayout::new("Pagi", Some(site.id.clone()), GridSize::Four).unwrap();
    layout.set_slot(0, Some(chans[2].id.clone())).unwrap();
    layout.set_slot(3, Some(chans[0].id.clone())).unwrap();
    db.save_layout(&layout).unwrap();
    assert_eq!(db.layout(&layout.id).unwrap(), layout);

    let mut g = CameraGroup::new("Perimeter", None).unwrap();
    g.add(chans[1].id.clone());
    g.add(chans[0].id.clone());
    db.save_group(&g).unwrap();
    assert_eq!(db.groups().unwrap(), vec![g]);
}

#[test]
fn users_require_hashes_and_grants_round_trip() {
    let mut db = Database::open_in_memory().unwrap();
    let (site, _, _) = seed(&db);
    let op = User::new("operator1", "Operator Satu", Role::Operator).unwrap();
    assert!(db.insert_user(&op, "plaintext").is_err());
    db.insert_user(&op, HASH).unwrap();
    assert!(
        db.insert_user(
            &User {
                id: UserId::new(),
                ..op.clone()
            },
            HASH
        )
        .is_err()
    );
    let grants = vec![Grant {
        user_id: op.id.clone(),
        scope: Scope::Site(site.id),
        action: Action::ViewLive,
    }];
    db.set_grants(&op.id, &grants).unwrap();
    assert_eq!(db.grants(&op.id).unwrap(), grants);
    assert_eq!(db.user_by_name("OPERATOR1").unwrap().unwrap().user, op);
}

#[test]
fn audit_log_is_append_only_and_chain_verifies() {
    let mut db = Database::open_in_memory().unwrap();
    for i in 0..3 {
        db.append_audit(&NewAuditEvent {
            user_id: None,
            username: Some("admin".into()),
            action: "export".into(),
            target: format!("channel {i}"),
            outcome: AuditOutcome::Success,
            detail: "{}".into(),
        })
        .unwrap();
    }
    assert_eq!(db.verify_audit_chain().unwrap(), 3);
    assert_eq!(db.audit_events(10).unwrap()[0].target, "channel 2");
}

#[test]
fn audit_tamper_is_rejected_by_triggers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.db");
    let mut db = Database::open(&path).unwrap();
    db.append_audit(&NewAuditEvent {
        user_id: None,
        username: None,
        action: "login".into(),
        target: "system".into(),
        outcome: AuditOutcome::Denied,
        detail: String::new(),
    })
    .unwrap();
    drop(db);
    let raw = rusqlite_conn(&path);
    assert!(
        raw.execute("UPDATE audit_events SET outcome = 'success'", [])
            .is_err()
    );
    assert!(raw.execute("DELETE FROM audit_events", []).is_err());
}

fn rusqlite_conn(path: &std::path::Path) -> rusqlite::Connection {
    rusqlite::Connection::open(path).unwrap()
}

#[test]
fn interrupted_exports_are_failed_on_startup() {
    let db = Database::open_in_memory().unwrap();
    let now = Utc::now();
    let range = TimeRange::new(now - Duration::minutes(5), now).unwrap();
    let mut job = ExportJob::new(ChannelId::new(), None, range);
    job.state = ExportState::Running;
    db.save_export_job(&job).unwrap();
    assert_eq!(db.fail_interrupted_exports().unwrap(), 1);
    assert_eq!(db.export_job(&job.id).unwrap().state, ExportState::Failed);
}

fn event(action: &str) -> NewAuditEvent {
    NewAuditEvent {
        user_id: None,
        username: Some("admin".into()),
        action: action.into(),
        target: "system".into(),
        outcome: AuditOutcome::Success,
        detail: String::new(),
    }
}

#[test]
fn write_commits_on_ok_and_rolls_back_on_err_and_panic() {
    let db = Database::open_in_memory().unwrap();
    let a = Site::new("Kantor Pusat", "Asia/Jakarta").unwrap();
    db.write(|db| db.upsert_site(&a)).unwrap();
    assert_eq!(db.sites().unwrap(), vec![a.clone()]);

    let b = Site::new("Cabang A", "Asia/Jakarta").unwrap();
    let err = db
        .write(|db| {
            db.upsert_site(&b)?;
            Err::<(), _>(VmsError::Validation("stop".into()))
        })
        .unwrap_err();
    assert_eq!(err, VmsError::Validation("stop".into()));
    assert_eq!(db.sites().unwrap(), vec![a.clone()]);

    let c = Site::new("Cabang B", "Asia/Jakarta").unwrap();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        db.write(|db| -> VmsResult<()> {
            db.upsert_site(&c)?;
            panic!("closure panicked on purpose");
        })
    }));
    assert!(panicked.is_err());
    assert_eq!(db.sites().unwrap(), vec![a.clone()]);
    // The connection isn't left inside a transaction.
    db.write(|db| db.upsert_site(&c)).unwrap();
    assert_eq!(db.sites().unwrap().len(), 2);
}

#[test]
fn nested_transaction_calls_fail_cleanly() {
    let db = Database::open_in_memory().unwrap();
    let outer = Site::new("Outer", "Asia/Jakarta").unwrap();
    let inner = Site::new("Inner", "Asia/Jakarta").unwrap();
    let input = ImportInput {
        sites: vec![inner.clone()],
        ..Default::default()
    };
    let plan = db.plan_import(&input).unwrap();
    db.write(|db| {
        db.upsert_site(&outer)?;
        // Everything that opens its own transaction fails here and writes nothing.
        let nested = db.write(|db| db.upsert_site(&inner));
        assert!(matches!(nested, Err(VmsError::Storage(_))), "{nested:?}");
        let applied = db.apply_import(&input, &plan, &event("setup.import"));
        assert!(matches!(applied, Err(VmsError::Storage(_))), "{applied:?}");
        assert!(matches!(db.plan_import(&input), Err(VmsError::Storage(_))));
        assert!(matches!(db.snapshot(), Err(VmsError::Storage(_))));
        // The outer transaction carries on and commits.
        db.append_audit_in(&event("site.save"))?;
        Ok(())
    })
    .unwrap();
    assert_eq!(db.sites().unwrap(), vec![outer]);
    let events = db.audit_events(10).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].action, "site.save");
    assert_eq!(db.verify_audit_chain().unwrap(), 1);

    // When the closure passes the nested failure on, the whole write rolls back.
    let other = Site::new("Other", "Asia/Jakarta").unwrap();
    let err = db
        .write(|db| {
            db.upsert_site(&other)?;
            db.write(|_| Ok(()))
        })
        .unwrap_err();
    assert!(matches!(err, VmsError::Storage(_)));
    assert_eq!(db.sites().unwrap().len(), 1);
}

#[test]
fn in_helpers_only_run_inside_write() {
    let db = Database::open_in_memory().unwrap();
    let (site, nvr, chans) = seed(&db);
    let op = User::new("operator1", "Operator Satu", Role::Operator).unwrap();
    db.insert_user(&op, HASH).unwrap();
    let mut layout = SavedLayout::new("Pagi", Some(site.id.clone()), GridSize::One).unwrap();
    layout.set_slot(0, Some(chans[0].id.clone())).unwrap();
    let mut group = CameraGroup::new("Perimeter", None).unwrap();
    group.add(chans[1].id.clone());
    let grants = [Grant {
        user_id: op.id.clone(),
        scope: Scope::Site(site.id.clone()),
        action: Action::ViewLive,
    }];
    // Storage keeps timestamps to the millisecond.
    let probed_at = Utc.with_ymd_and_hms(2026, 12, 5, 8, 30, 0).unwrap();
    let caps = CapabilitySet::new(vec![CapabilityRecord::new(
        CapabilityKind::Ptz,
        CapabilityStatus::Unsupported,
        "no PTZ",
        probed_at,
    )]);
    let outside = [
        db.save_layout_in(&layout),
        db.save_group_in(&group),
        db.set_grants_in(&op.id, &grants),
        db.replace_capabilities_in(&nvr.id, &caps),
        db.append_audit_in(&event("site.save")).map(|_| ()),
    ];
    for result in outside {
        assert!(matches!(result, Err(VmsError::Internal(_))), "{result:?}");
    }
    assert!(db.layouts().unwrap().is_empty());
    assert!(db.audit_events(10).unwrap().is_empty());

    db.write(|db| {
        db.save_layout_in(&layout)?;
        db.save_group_in(&group)?;
        db.set_grants_in(&op.id, &grants)?;
        db.replace_capabilities_in(&nvr.id, &caps)?;
        db.append_audit_in(&event("setup.import"))
    })
    .unwrap();
    assert_eq!(db.layouts().unwrap(), vec![layout]);
    assert_eq!(db.groups().unwrap(), vec![group]);
    assert_eq!(db.grants(&op.id).unwrap(), grants);
    assert_eq!(db.capabilities(&nvr.id).unwrap().records(), caps.records());
    assert_eq!(db.verify_audit_chain().unwrap(), 1);
}

#[test]
fn constraint_failures_are_told_apart() {
    let mut db = Database::open_in_memory().unwrap();
    let (site, nvr, _) = seed(&db);
    let gone = |what: &str| VmsError::Validation(what.to_string());
    // UNIQUE
    let twin = Site {
        id: SiteId::new(),
        ..site.clone()
    };
    assert_eq!(
        db.upsert_site(&twin).unwrap_err(),
        gone("a site with this name already exists")
    );
    let same_address = Device::new(site.id.clone(), "Twin", Vendor::Dahua, &nvr.host);
    assert_eq!(
        db.upsert_device(&same_address).unwrap_err(),
        gone("a device with this host and port already exists")
    );
    // FOREIGN KEY: what the row points at isn't there.
    let orphan = Device::new(SiteId::new(), "Orphan", Vendor::Dahua, "10.9.9.9");
    assert_eq!(
        db.upsert_device(&orphan).unwrap_err(),
        gone("referenced item no longer exists")
    );
    let lost = Channel::new(DeviceId::new(), 1, "Lost").unwrap();
    assert_eq!(
        db.upsert_channel(&lost).unwrap_err(),
        gone("referenced item no longer exists")
    );
    let mut group = CameraGroup::new("Perimeter", None).unwrap();
    group.add(ChannelId::new());
    assert_eq!(
        db.save_group(&group).unwrap_err(),
        gone("referenced item no longer exists")
    );
    assert!(db.groups().unwrap().is_empty(), "the group row rolled back");
    let area = Area::new(SiteId::new(), None, "Lantai 2").unwrap();
    assert_eq!(
        db.upsert_area(&area).unwrap_err(),
        gone("referenced item no longer exists")
    );
    // ON DELETE RESTRICT
    assert_eq!(
        db.delete_site(&site.id).unwrap_err(),
        gone("remove the site's devices before deleting it")
    );
}

#[test]
fn stored_user_debug_hides_the_hash() {
    let db = Database::open_in_memory().unwrap();
    let op = User::new("operator1", "Operator Satu", Role::Operator).unwrap();
    db.insert_user(&op, HASH).unwrap();
    let stored = db.user_by_name("operator1").unwrap().unwrap();
    let dump = format!("{stored:?} {:?}", db.users().unwrap());
    assert!(!dump.contains(HASH) && !dump.contains("argon2"));
    assert!(dump.contains("***") && dump.contains("operator1"));
}

#[test]
fn migration_v3_preserves_layouts_and_supports_16_cells() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v2.sqlite3");
    let site = Site::new("Parkiran", "Asia/Jakarta").unwrap();
    let dev = Device::new(site.id.clone(), "NVR", Vendor::Hikvision, "10.0.0.1");
    let ch = Channel::new(dev.id.clone(), 1, "Gate").unwrap();
    let mut old_layout = SavedLayout::new("Old 4", Some(site.id.clone()), GridSize::Four).unwrap();
    old_layout.set_slot(0, Some(ch.id.clone())).unwrap();
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(include_str!("../migrations/0001_initial.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../migrations/0002_layout_owner.sql"))
            .unwrap();
        conn.pragma_update(None, "user_version", 2_i64).unwrap();
        conn.execute(
            "INSERT INTO sites (id, name, timezone, sort_order) VALUES (?1, ?2, ?3, 0)",
            rusqlite::params![site.id.as_str(), site.name, site.timezone],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO devices (id, site_id, name, vendor, kind, host, http_port, rtsp_port)
             VALUES (?1, ?2, ?3, 'hikvision', 'nvr', '10.0.0.1', 80, 554)",
            rusqlite::params![dev.id.as_str(), site.id.as_str(), dev.name],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO channels (id, device_id, channel_index, name) VALUES (?1, ?2, 1, ?3)",
            rusqlite::params![ch.id.as_str(), dev.id.as_str(), ch.name],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO layouts (id, name, site_id, grid_cells, updated_at, owner_id)
             VALUES (?1, ?2, ?3, 4, '2026-01-01T00:00:00Z', NULL)",
            rusqlite::params![old_layout.id.as_str(), old_layout.name, site.id.as_str()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO layout_slots (layout_id, slot, channel_id) VALUES (?1, 0, ?2)",
            rusqlite::params![old_layout.id.as_str(), ch.id.as_str()],
        )
        .unwrap();
    }

    let mut db = Database::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), 10);
    let kept = db.layout(&old_layout.id).unwrap();
    assert_eq!(kept.grid, GridSize::Four);
    assert_eq!(kept.slots()[0], Some(ch.id.clone()));

    let mut big = SavedLayout::new("All 16", Some(site.id), GridSize::Sixteen).unwrap();
    big.set_slot(15, Some(ch.id.clone())).unwrap();
    db.save_layout(&big).unwrap();
    let loaded = db.layout(&big.id).unwrap();
    assert_eq!(loaded.grid, GridSize::Sixteen);
    assert_eq!(loaded.slots().len(), 16);
    assert_eq!(loaded.slots()[15], Some(ch.id));
    db.delete_layout(&big.id).unwrap();
}

#[test]
fn migration_v4_backfills_no_coordinates_and_stores_pins() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    for migration in [
        include_str!("../migrations/0001_initial.sql"),
        include_str!("../migrations/0002_layout_owner.sql"),
        include_str!("../migrations/0003_grid_16.sql"),
    ] {
        conn.execute_batch(migration).unwrap();
    }
    conn.execute(
        "INSERT INTO sites (id, name, timezone) VALUES ('hq', 'HQ', 'UTC')",
        [],
    )
    .unwrap();
    conn.execute_batch(include_str!("../migrations/0004_site_coordinates.sql"))
        .unwrap();
    let coordinates: (Option<f64>, Option<f64>) = conn
        .query_row(
            "SELECT latitude, longitude FROM sites WHERE id = 'hq'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(coordinates, (None, None));
    assert!(
        conn.execute("UPDATE sites SET latitude = -6.2 WHERE id = 'hq'", [])
            .is_err()
    );

    let db = Database::open_in_memory().unwrap();
    let mut site = Site::new("Jakarta", "Asia/Jakarta").unwrap();
    site.set_coordinates(Some(-6.2), Some(106.84)).unwrap();
    db.upsert_site(&site).unwrap();
    assert_eq!(db.site(&site.id).unwrap(), site);
    assert_eq!(db.sites().unwrap(), [site.clone()]);
    site.set_coordinates(None, None).unwrap();
    db.upsert_site(&site).unwrap();
    assert_eq!(db.site(&site.id).unwrap(), site);
}

#[test]
fn migration_v8_adds_alarms_without_changing_v7_site_coordinates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v7.sqlite3");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        for migration in [
            include_str!("../migrations/0001_initial.sql"),
            include_str!("../migrations/0002_layout_owner.sql"),
            include_str!("../migrations/0003_grid_16.sql"),
            include_str!("../migrations/0004_site_coordinates.sql"),
            include_str!("../migrations/0005_device_certificate_pins.sql"),
            include_str!("../migrations/0006_onvif_source_identity.sql"),
            include_str!("../migrations/0007_device_certificate_pin_lifecycle.sql"),
        ] {
            conn.execute_batch(migration).unwrap();
        }
        conn.execute(
            "INSERT INTO sites (id, name, timezone, latitude, longitude)
             VALUES ('hq', 'HQ', 'UTC', -6.2, 106.84)",
            [],
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 7).unwrap();
    }
    let db = Database::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), 10);
    let site = db.site(&SiteId::from_raw("hq")).unwrap();
    assert_eq!((site.latitude, site.longitude), (Some(-6.2), Some(106.84)));
    let (_, dev, channels) = seed(&db);
    db.record_alarm(&dev, &channels[0], AlarmKind::Motion, Utc::now())
        .unwrap();
}

#[test]
fn reset_wipes_catalog_users_settings_and_restarts_audit_chain() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("reset.sqlite3");
    let mut db = Database::open(&path).unwrap();
    let (site, nvr, chans) = seed(&db);
    let area = Area::new(site.id.clone(), None, "Floor 1").unwrap();
    db.upsert_area(&area).unwrap();
    let op = User::new("operator1", "Operator Satu", Role::Operator).unwrap();
    db.insert_user(&op, HASH).unwrap();
    db.set_grants(
        &op.id,
        &[Grant {
            user_id: op.id.clone(),
            scope: Scope::Site(site.id.clone()),
            action: Action::ViewLive,
        }],
    )
    .unwrap();
    let now = Utc::now();
    db.replace_capabilities(
        &nvr.id,
        &CapabilitySet::new(vec![CapabilityRecord::new(
            CapabilityKind::Ptz,
            CapabilityStatus::Supported,
            "ISAPI",
            now,
        )]),
    )
    .unwrap();
    let mut group = CameraGroup::new("Lobby", Some(site.id.clone())).unwrap();
    group.add(chans[0].id.clone());
    db.save_group(&group).unwrap();
    let mut layout = SavedLayout::new("Main", Some(site.id.clone()), GridSize::Four).unwrap();
    layout.owner = Some(op.id.clone());
    layout.set_slot(0, Some(chans[0].id.clone())).unwrap();
    db.save_layout(&layout).unwrap();
    let range = TimeRange::new(now - Duration::minutes(5), now).unwrap();
    let job = ExportJob::new(chans[0].id.clone(), Some(op.id.clone()), range);
    db.save_export_job(&job).unwrap();
    db.set_setting("auth.remember_me", "1").unwrap();
    db.append_audit(&event("site.save")).unwrap();

    db.reset().unwrap();

    assert_eq!(db.user_count().unwrap(), 0);
    assert!(db.sites().unwrap().is_empty());
    assert!(db.devices(None).unwrap().is_empty());
    assert!(db.groups().unwrap().is_empty());
    assert!(db.layouts().unwrap().is_empty());
    assert_eq!(db.setting("auth.remember_me").unwrap(), None);
    assert_eq!(db.verify_audit_chain().unwrap(), 1);
    let events = db.audit_events(10).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].action, "system.reset");
    assert_eq!(events[0].seq, 1);

    drop(db);
    let raw = rusqlite_conn(&path);
    assert!(
        raw.execute("UPDATE audit_events SET outcome = 'failed'", [])
            .is_err()
    );
    assert!(raw.execute("DELETE FROM audit_events", []).is_err());
}
