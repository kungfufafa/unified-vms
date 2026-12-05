#![allow(clippy::unwrap_used)]
use chrono::{Duration, Utc};
use vms_domain::*;
use vms_storage::*;

const HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ$aGFzaGhhc2hoYXNo";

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
