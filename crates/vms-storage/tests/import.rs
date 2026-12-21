#![allow(clippy::unwrap_used)]
//! Moving a setup between computers: `snapshot`, `plan_import` and `apply_import`.

use chrono::{DateTime, TimeZone, Utc};
use std::collections::{BTreeMap, HashSet};
use vms_domain::*;
use vms_storage::*;

const HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ$aGFzaGhhc2hoYXNo";
const OTHER_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$b3RoZXJzYWx0$b3RoZXJoYXNoaGFzaA";
const SETUP_CHANGED: &str = "this computer's setup changed; open the file again";
const ACCOUNT_CREATED: &str = "an account was created meanwhile; sign in and import again";

fn at(hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 5, hour, 30, 0).unwrap()
}

fn audit() -> NewAuditEvent {
    NewAuditEvent {
        user_id: None,
        username: Some("admin".into()),
        action: "setup.import".into(),
        target: "system".into(),
        outcome: AuditOutcome::Success,
        detail: String::new(),
    }
}

fn site(name: &str) -> Site {
    Site::new(name, "Asia/Jakarta").unwrap()
}

fn device(site: &Site, name: &str, host: &str) -> Device {
    Device::new(site.id.clone(), name, Vendor::Hikvision, host)
}

fn channel(device: &Device, index: u32, name: &str) -> Channel {
    Channel::new(device.id.clone(), index, name).unwrap()
}

fn user(username: &str, role: Role) -> User {
    User::new(username, username, role).unwrap()
}

fn personal(owner: &User, name: &str) -> SavedLayout {
    let mut layout = SavedLayout::new(name, None, GridSize::One).unwrap();
    layout.owner = Some(owner.id.clone());
    layout
}

fn grant(user: &User, scope: Scope, action: Action) -> Grant {
    Grant {
        user_id: user.id.clone(),
        scope,
        action,
    }
}

fn account(user: &User, grants: Vec<Grant>) -> ImportUser {
    ImportUser {
        user: user.clone(),
        password_hash: HASH.into(),
        grants,
    }
}

fn created<Id: Clone, U>(id: &Id) -> Decision<Id, U> {
    Decision::Create { id: id.clone() }
}

fn updated<Id: Clone>(id: &Id) -> Decision<Id> {
    Decision::Update {
        local_id: id.clone(),
        change: (),
    }
}

fn skipped<Id, U>(reason: SkipReason) -> Decision<Id, U> {
    Decision::Skip { reason }
}

fn decisions<Id: Clone>(rows: &[PlanRow<Id>]) -> Vec<Decision<Id>> {
    rows.iter().map(|row| row.decision.clone()).collect()
}

fn counts(created: usize, updated: usize, skipped: usize) -> Counts {
    Counts {
        created,
        updated,
        skipped,
    }
}

fn grant_set(db: &Database, user: &UserId) -> HashSet<Grant> {
    db.grants(user).unwrap().into_iter().collect()
}

/// Plans `input` and applies the plan.
fn import(db: &Database, input: &ImportInput) -> (ImportPlan, ImportStats) {
    let plan = db.plan_import(input).unwrap();
    let stats = db.apply_import(input, &plan, &audit()).unwrap();
    assert_eq!(stats, plan.stats());
    (plan, stats)
}

#[test]
fn onvif_import_matches_source_tokens_before_local_channel_numbers() {
    let db = Database::open_in_memory().unwrap();
    let site = site("Office");
    let device = Device::new(site.id.clone(), "ONVIF", Vendor::Onvif, "192.0.2.1");
    db.upsert_site(&site).unwrap();
    db.upsert_device(&device).unwrap();
    let mut front = channel(&device, 2, "Front");
    front.onvif_source_token = Some("front".into());
    let mut back = channel(&device, 1, "Back");
    back.onvif_source_token = Some("back".into());
    db.upsert_channel(&front).unwrap();
    db.upsert_channel(&back).unwrap();

    let mut exported = channel(&device, 1, "Main entrance");
    exported.onvif_source_token = front.onvif_source_token.clone();
    let mut yard = channel(&device, 2, "Yard");
    yard.onvif_source_token = Some("yard".into());
    let mut layout = SavedLayout::new("Entrance", Some(site.id.clone()), GridSize::One).unwrap();
    layout.set_slot(0, Some(exported.id.clone())).unwrap();
    let (plan, _) = import(
        &db,
        &ImportInput {
            sites: vec![site],
            devices: vec![device.clone()],
            channels: vec![exported.clone(), yard.clone()],
            layouts: vec![layout.clone()],
            ..ImportInput::default()
        },
    );
    assert_eq!(plan.ids.channels[&exported.id], front.id);
    front.name = exported.name;
    front.sort_order = exported.sort_order;
    yard.index = 3;
    assert_eq!(
        db.channels(&device.id).unwrap(),
        [back, front.clone(), yard]
    );
    assert_eq!(db.layout(&layout.id).unwrap().slots(), &[Some(front.id)]);
}

/// A setup with a bit of everything: two sites with nested areas, devices with a saved
/// password and probe results, cameras with overrides, capabilities, accounts with grants,
/// groups, shared and personal layouts, and a "Last view".
struct Populated {
    db: Database,
    nvr: Device,
    ipc: Device,
}

fn populated() -> Populated {
    let db = Database::open_in_memory().unwrap();
    let hq = Site {
        sort_order: 1,
        ..site("Kantor Pusat")
    };
    let branch = Site {
        timezone: "Asia/Makassar".into(),
        sort_order: 2,
        ..site("Cabang Makassar")
    };
    let floor = Area::new(hq.id.clone(), None, "Lantai 1").unwrap();
    let room = Area {
        sort_order: 3,
        ..Area::new(hq.id.clone(), Some(floor.id.clone()), "Ruang Server").unwrap()
    };
    let yard = Area::new(branch.id.clone(), None, "Halaman").unwrap();
    let nvr = device(&hq, "NVR Lobby", "10.1.1.20");
    let nvr = Device {
        kind: DeviceKind::Nvr,
        http_port: 8080,
        rtsp_port: 1554,
        https: true,
        model: Some("DS-7608NI".into()),
        firmware: Some("V4.30".into()),
        serial: Some("SN-0001".into()),
        credential_ref: Some(CredentialRef::for_device(&nvr.id)),
        timezone: Some("Asia/Jakarta".into()),
        clock_offset_ms: Some(-1500),
        last_probed_at: Some(at(8)),
        ..nvr
    };
    let ipc = Device {
        kind: DeviceKind::IpCamera,
        vendor: Vendor::Dahua,
        ..device(&branch, "IPC Gerbang", "cam-gate.local")
    };
    let lobby = Channel {
        area_id: Some(room.id.clone()),
        live_path_override: Some("/Streaming/Channels/101".into()),
        sub_path_override: Some("/Streaming/Channels/102".into()),
        ..channel(&nvr, 1, "Lobby")
    };
    let parking = Channel {
        enabled: false,
        sort_order: 9,
        ..channel(&nvr, 2, "Parkiran")
    };
    let gate = Channel {
        area_id: Some(yard.id.clone()),
        ..channel(&ipc, 1, "Gerbang")
    };
    let records = vec![
        CapabilityRecord {
            firmware: Some("V4.30".into()),
            ..CapabilityRecord::new(
                CapabilityKind::Export,
                CapabilityStatus::Supported,
                "ISAPI search",
                at(8),
            )
        },
        CapabilityRecord::new(
            CapabilityKind::Ptz,
            CapabilityStatus::Unsupported,
            "no PTZ",
            at(8),
        )
        .for_channel(2),
    ];
    let operator = user("operator1", Role::Operator);
    let supervisor = User {
        disabled: true,
        ..user("supervisor1", Role::Supervisor)
    };
    let admin = user("admin", Role::Administrator);
    let mut entrances = CameraGroup::new("Pintu masuk", None).unwrap();
    entrances.add(gate.id.clone());
    entrances.add(lobby.id.clone());
    let mut office = CameraGroup::new("Kantor", Some(hq.id.clone())).unwrap();
    office.add(parking.id.clone());
    let mut morning = SavedLayout::new("Pagi", Some(hq.id.clone()), GridSize::Four).unwrap();
    morning.set_slot(0, Some(lobby.id.clone())).unwrap();
    morning.set_slot(2, Some(gate.id.clone())).unwrap();
    let mut mine = personal(&operator, "Pantauan saya");
    mine.resize(GridSize::Nine);
    mine.set_slot(4, Some(parking.id.clone())).unwrap();
    let mut last = personal(&operator, LAST_VIEW);
    last.set_slot(0, Some(gate.id.clone())).unwrap();
    db.write(|db| {
        for s in [&hq, &branch] {
            db.upsert_site(s)?;
        }
        for a in [&floor, &room, &yard] {
            db.upsert_area(a)?;
        }
        for d in [&nvr, &ipc] {
            db.upsert_device(d)?;
        }
        for c in [&lobby, &parking, &gate] {
            db.upsert_channel(c)?;
        }
        db.replace_capabilities_in(&nvr.id, &CapabilitySet::new(records))?;
        db.insert_user(&operator, HASH)?;
        db.insert_user(&supervisor, OTHER_HASH)?;
        db.insert_user(&admin, HASH)?;
        db.set_grants_in(
            &operator.id,
            &[
                grant(&operator, Scope::Site(hq.id.clone()), Action::ViewLive),
                grant(
                    &operator,
                    Scope::Channel(gate.id.clone()),
                    Action::ViewRecording,
                ),
            ],
        )?;
        db.set_grants_in(
            &supervisor.id,
            &[grant(
                &supervisor,
                Scope::Site(branch.id.clone()),
                Action::Export,
            )],
        )?;
        db.save_group_in(&entrances)?;
        db.save_group_in(&office)?;
        for l in [&morning, &mine, &last] {
            db.save_layout_in(l)?;
        }
        Ok(())
    })
    .unwrap();
    Populated { db, nvr, ipc }
}

/// What an exporter would put in a setup file: every row, each account with its grants, and
/// a password for every device that has one saved.
fn input_from(snapshot: &Snapshot) -> ImportInput {
    let users = snapshot
        .users
        .iter()
        .map(|stored| ImportUser {
            user: stored.user.clone(),
            password_hash: stored.password_hash.clone(),
            grants: snapshot
                .grants
                .iter()
                .filter(|g| g.user_id == stored.user.id)
                .cloned()
                .collect(),
        })
        .collect();
    ImportInput {
        sites: snapshot.sites.clone(),
        areas: snapshot.areas.clone(),
        devices: snapshot.devices.clone(),
        channels: snapshot.channels.clone(),
        capabilities: snapshot.capabilities.clone(),
        groups: snapshot.groups.clone(),
        layouts: snapshot.layouts.clone(),
        users: Some(users),
        with_password: snapshot
            .devices
            .iter()
            .filter(|d| d.credential_ref.is_some())
            .map(|d| d.id.clone())
            .collect(),
        merge_sites_by_name: false,
        require_no_users: true,
    }
}

/// Asserts that two snapshots hold the same rows, field by field.
fn assert_same_rows(got: &Snapshot, want: &Snapshot) {
    assert_eq!(got.sites, want.sites);
    assert_eq!(got.areas, want.areas);
    assert_eq!(got.devices, want.devices);
    assert_eq!(got.channels, want.channels);
    assert_eq!(got.capabilities, want.capabilities);
    assert_eq!(got.groups, want.groups);
    assert_eq!(got.layouts, want.layouts);
    assert_eq!(got.grants, want.grants);
    let users = |s: &Snapshot| s.users.iter().map(|u| u.user.clone()).collect::<Vec<_>>();
    assert_eq!(users(got), users(want));
    // Compared without printing them.
    let same_hashes = got
        .users
        .iter()
        .zip(&want.users)
        .all(|(a, b)| a.password_hash == b.password_hash);
    assert!(same_hashes, "password hashes differ");
}

#[test]
fn a_setup_moves_to_an_empty_computer_row_for_row() {
    let source = populated();
    let snapshot = source.db.snapshot().unwrap();
    assert_eq!(snapshot.schema_version, source.db.schema_version().unwrap());
    let sizes = |s: &Snapshot| {
        [
            s.sites.len(),
            s.areas.len(),
            s.devices.len(),
            s.channels.len(),
            s.groups.len(),
            s.layouts.len(),
            s.users.len(),
            s.grants.len(),
        ]
    };
    assert_eq!(sizes(&snapshot), [2, 3, 2, 3, 2, 3, 3, 3]);
    assert_eq!(snapshot.capabilities[&source.nvr.id].len(), 2);
    assert!(snapshot.capabilities[&source.ipc.id].is_empty());

    let input = input_from(&snapshot);
    let db = Database::open_in_memory().unwrap();
    let plan = db.plan_import(&input).unwrap();
    assert_eq!(
        sizes(&db.snapshot().unwrap()),
        [0; 8],
        "planning writes nothing"
    );
    // Nothing is here yet, so every row keeps its id; only the "Last view" stays behind.
    for row in &plan.sites {
        assert_eq!(row.decision, created(&row.file_id));
        assert!(!row.is_renamed() && row.same_name.is_none());
    }
    assert!(plan.areas.iter().all(|r| r.decision == created(&r.file_id)));
    assert!(
        plan.devices
            .iter()
            .all(|r| r.decision == created(&r.file_id))
    );
    assert!(
        plan.channels
            .iter()
            .all(|r| r.decision == created(&r.file_id))
    );
    assert!(plan.users.iter().all(|r| r.decision == created(&r.file_id)));
    assert!(
        plan.groups
            .iter()
            .all(|r| r.decision == created(&r.file_id))
    );
    assert_eq!(plan.layouts[0].name, LAST_VIEW);
    assert_eq!(plan.layouts[0].decision, skipped(SkipReason::LastView));
    assert!(
        plan.layouts[1..]
            .iter()
            .all(|r| r.decision == created(&r.file_id))
    );
    let passwords: BTreeMap<_, _> = plan
        .devices
        .iter()
        .map(|d| (d.file_id.clone(), d.password))
        .collect();
    assert_eq!(
        passwords,
        BTreeMap::from([
            (source.nvr.id.clone(), PasswordPlan::FromFile),
            (source.ipc.id.clone(), PasswordPlan::None),
        ])
    );
    assert!(plan.ids.sites.iter().all(|(file, id)| file == id));
    assert!(plan.ids.channels.iter().all(|(file, id)| file == id));
    assert_eq!(plan.ids.layouts.len(), 2);
    assert_eq!(plan.dropped, DroppedRefs::default());

    let stats = db.apply_import(&input, &plan, &audit()).unwrap();
    assert_eq!(stats, plan.stats());
    assert_eq!(
        [
            stats.sites,
            stats.areas,
            stats.devices,
            stats.channels,
            stats.users,
            stats.groups,
            stats.layouts
        ],
        [
            counts(2, 0, 0),
            counts(3, 0, 0),
            counts(2, 0, 0),
            counts(3, 0, 0),
            counts(3, 0, 0),
            counts(2, 0, 0),
            counts(2, 0, 1)
        ]
    );
    assert_eq!(stats.grants, 3);
    assert!(stats.dropped_passwords.is_empty());

    // Probe results stay with the computer that measured them, and the saved password is
    // the one the app stores from the file under the device's own reference.
    let devices = snapshot
        .devices
        .iter()
        .map(|d| Device {
            credential_ref: d
                .credential_ref
                .as_ref()
                .map(|_| CredentialRef::for_device(&d.id)),
            clock_offset_ms: None,
            last_probed_at: None,
            ..d.clone()
        })
        .collect();
    let layouts = snapshot
        .layouts
        .iter()
        .filter(|l| l.name != LAST_VIEW)
        .cloned()
        .collect();
    let want = Snapshot {
        devices,
        layouts,
        ..snapshot.clone()
    };
    assert_same_rows(&db.snapshot().unwrap(), &want);
    let events = db.audit_events(10).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].action, "setup.import");
    assert_eq!(db.verify_audit_chain().unwrap(), 1);
}

#[test]
fn importing_the_same_file_again_updates_rows_in_place() {
    let mut input = input_from(&populated().db.snapshot().unwrap());
    let db = Database::open_in_memory().unwrap();
    import(&db, &input);
    let before = db.snapshot().unwrap();

    // The accounts exist now, so a first-run import is refused.
    let plan = db.plan_import(&input).unwrap();
    assert_eq!(
        db.apply_import(&input, &plan, &audit()).unwrap_err(),
        VmsError::Validation(ACCOUNT_CREATED.into())
    );
    input.require_no_users = false;
    let (plan, stats) = import(&db, &input);
    assert_eq!(
        [
            stats.sites,
            stats.areas,
            stats.devices,
            stats.channels,
            stats.users,
            stats.groups,
            stats.layouts
        ],
        [
            counts(0, 2, 0),
            counts(0, 3, 0),
            counts(0, 2, 0),
            counts(0, 3, 0),
            counts(0, 0, 3),
            counts(0, 2, 0),
            counts(0, 1, 2)
        ]
    );
    assert_eq!(stats.grants, 0);
    for row in &plan.users {
        let kept = SkipReason::Kept {
            local_id: row.file_id.clone(),
        };
        assert_eq!(row.decision, skipped(kept));
    }
    // A personal layout comes only with a new account.
    assert_eq!(
        decisions(&plan.layouts),
        [
            skipped(SkipReason::LastView),
            updated(&plan.layouts[1].file_id),
            skipped(SkipReason::OwnerNotImported)
        ]
    );
    for row in &plan.devices {
        match &row.decision {
            Decision::Update { local_id, change } => {
                assert_eq!(local_id, &row.file_id);
                assert!(!change.name.is_changed() && !change.site.is_changed());
                assert!(!change.address.is_changed());
            }
            other => panic!("expected an update in place, got {other:?}"),
        }
    }
    assert_same_rows(&db.snapshot().unwrap(), &before);
    assert_eq!(db.verify_audit_chain().unwrap(), 2);
}

#[test]
fn a_site_whose_name_is_taken_gets_a_number_and_keeps_its_own_grants() {
    let db = Database::open_in_memory().unwrap();
    let local = site("Main site");
    let local_nvr = device(&local, "Local NVR", "10.0.0.1");
    let local_op = user("local_op", Role::Operator);
    db.write(|db| {
        db.upsert_site(&local)?;
        db.upsert_device(&local_nvr)?;
        db.insert_user(&local_op, HASH)?;
        db.set_grants_in(
            &local_op.id,
            &[grant(
                &local_op,
                Scope::Site(local.id.clone()),
                Action::ViewLive,
            )],
        )
    })
    .unwrap();

    let theirs = Site {
        timezone: "Asia/Makassar".into(),
        ..site("Main site")
    };
    let shouting = site("MAIN SITE");
    let their_nvr = device(&theirs, "Their NVR", "10.0.0.2");
    let their_op = user("their_op", Role::Operator);
    let watch_theirs = grant(&their_op, Scope::Site(theirs.id.clone()), Action::ViewLive);
    let input = ImportInput {
        sites: vec![theirs.clone(), shouting.clone()],
        devices: vec![their_nvr.clone()],
        users: Some(vec![account(&their_op, vec![watch_theirs])]),
        ..Default::default()
    };
    let (plan, stats) = import(&db, &input);
    assert_eq!(
        plan.sites,
        vec![
            SitePlan {
                file_id: theirs.id.clone(),
                file_name: "Main site".into(),
                name: "Main site (2)".into(),
                decision: created(&theirs.id),
                same_name: Some(local.id.clone()),
            },
            // The local site is already claimed by the row above.
            SitePlan {
                file_id: shouting.id.clone(),
                file_name: "MAIN SITE".into(),
                name: "MAIN SITE (3)".into(),
                decision: created(&shouting.id),
                same_name: None,
            },
        ]
    );
    assert!(plan.sites.iter().all(SitePlan::is_renamed));
    assert_eq!(stats.sites, counts(2, 0, 0));
    let names: Vec<_> = db
        .sites()
        .unwrap()
        .into_iter()
        .map(|s| (s.id, s.name))
        .collect();
    assert_eq!(
        names,
        [
            (shouting.id.clone(), "MAIN SITE (3)".to_string()),
            (local.id.clone(), "Main site".into()),
            (theirs.id.clone(), "Main site (2)".into()),
        ]
    );
    assert_eq!(db.site(&theirs.id).unwrap().timezone, "Asia/Makassar");
    assert_eq!(db.device(&their_nvr.id).unwrap().site_id, theirs.id);
    assert_eq!(db.device(&local_nvr.id).unwrap(), local_nvr);
    // Each operator still sees only their own site.
    let can_watch = |user: &User, site: &Site| {
        let grants = db.grants(&user.id).unwrap();
        is_allowed(
            user,
            &grants,
            Action::ViewLive,
            &AccessTarget::site(site.id.clone()),
        )
    };
    assert!(can_watch(&their_op, &theirs) && !can_watch(&their_op, &local));
    assert!(can_watch(&local_op, &local) && !can_watch(&local_op, &theirs));
}

#[test]
fn merging_by_name_moves_the_file_rows_into_the_local_site() {
    let db = Database::open_in_memory().unwrap();
    let main = site("Main site");
    let shouting = site("MAIN SITE");
    for s in [&main, &shouting] {
        db.upsert_site(s).unwrap();
    }

    // A name that matches exactly wins over one that differs only in letter case.
    let theirs = Site {
        timezone: "Asia/Makassar".into(),
        ..site("MAIN SITE")
    };
    let lower = site("main site");
    let their_nvr = device(&theirs, "Their NVR", "10.0.0.2");
    let hall = Area::new(lower.id.clone(), None, "Hall").unwrap();
    let doors = CameraGroup::new("Doors", Some(theirs.id.clone())).unwrap();
    let wall = SavedLayout::new("Wall", Some(lower.id.clone()), GridSize::One).unwrap();
    let op = user("op", Role::Operator);
    let input = ImportInput {
        sites: vec![theirs.clone(), lower.clone()],
        areas: vec![hall.clone()],
        devices: vec![their_nvr.clone()],
        groups: vec![doors.clone()],
        layouts: vec![wall.clone()],
        users: Some(vec![account(
            &op,
            vec![
                grant(&op, Scope::Site(theirs.id.clone()), Action::ViewLive),
                grant(&op, Scope::Site(lower.id.clone()), Action::Export),
            ],
        )]),
        merge_sites_by_name: true,
        ..Default::default()
    };
    let (plan, stats) = import(&db, &input);
    let change = |name: [&str; 2], timezone: [&str; 2]| SiteChange {
        name: Change {
            old: name[0].into(),
            new: name[1].into(),
        },
        timezone: Change {
            old: timezone[0].into(),
            new: timezone[1].into(),
        },
        latitude: Change {
            old: None,
            new: None,
        },
        longitude: Change {
            old: None,
            new: None,
        },
    };
    assert_eq!(
        plan.sites,
        vec![
            SitePlan {
                file_id: theirs.id.clone(),
                file_name: "MAIN SITE".into(),
                name: "MAIN SITE".into(),
                decision: Decision::Update {
                    local_id: shouting.id.clone(),
                    change: change(["MAIN SITE"; 2], ["Asia/Jakarta", "Asia/Makassar"]),
                },
                same_name: Some(shouting.id.clone()),
            },
            // The local site keeps its own spelling.
            SitePlan {
                file_id: lower.id.clone(),
                file_name: "main site".into(),
                name: "Main site".into(),
                decision: Decision::Update {
                    local_id: main.id.clone(),
                    change: change(["Main site"; 2], ["Asia/Jakarta"; 2]),
                },
                same_name: Some(main.id.clone()),
            },
        ]
    );
    let renamed: Vec<_> = plan.sites.iter().map(SitePlan::is_renamed).collect();
    assert_eq!(renamed, [false, true]);
    assert_eq!(
        plan.ids.sites,
        BTreeMap::from([
            (theirs.id.clone(), shouting.id.clone()),
            (lower.id.clone(), main.id.clone()),
        ])
    );
    assert_eq!(stats.sites, counts(0, 2, 0));
    assert_eq!(
        db.sites().unwrap(),
        vec![
            Site {
                timezone: "Asia/Makassar".into(),
                ..shouting.clone()
            },
            main.clone(),
        ]
    );
    // Everything that pointed at the file's sites points at the local ones.
    assert_eq!(db.device(&their_nvr.id).unwrap().site_id, shouting.id);
    assert_eq!(
        db.areas(&main.id).unwrap(),
        vec![Area {
            site_id: main.id.clone(),
            ..hall
        }]
    );
    assert_eq!(
        db.groups().unwrap(),
        vec![CameraGroup {
            site_id: Some(shouting.id.clone()),
            ..doors
        }]
    );
    assert_eq!(db.layout(&wall.id).unwrap().site_id, Some(main.id.clone()));
    assert_eq!(
        grant_set(&db, &op.id),
        HashSet::from([
            grant(&op, Scope::Site(shouting.id.clone()), Action::ViewLive),
            grant(&op, Scope::Site(main.id.clone()), Action::Export),
        ])
    );
}

#[test]
fn merging_never_renames_a_local_site() {
    let db = Database::open_in_memory().unwrap();
    let exact = site("Shop");
    let shouting = site("SHOP");
    for s in [&exact, &shouting] {
        db.upsert_site(s).unwrap();
    }
    // A crafted file with two sites of the same name: each merges into one local site,
    // and neither local site takes the other's name.
    let first = site("Shop");
    let second = Site {
        timezone: "Asia/Jayapura".into(),
        ..site("Shop")
    };
    let input = ImportInput {
        sites: vec![first.clone(), second.clone()],
        merge_sites_by_name: true,
        ..Default::default()
    };
    let (plan, stats) = import(&db, &input);
    let merged: Vec<_> = plan
        .sites
        .iter()
        .map(|s| (s.name.as_str(), s.decision.final_id().cloned()))
        .collect();
    assert_eq!(
        merged,
        [
            ("Shop", Some(exact.id.clone())),
            ("SHOP", Some(shouting.id.clone()))
        ]
    );
    assert_eq!(stats.sites, counts(0, 2, 0));
    assert_eq!(
        db.sites().unwrap(),
        vec![
            Site {
                timezone: "Asia/Jayapura".into(),
                ..shouting
            },
            exact
        ]
    );
}

#[test]
fn a_device_keeps_its_saved_password_only_while_its_address_stays_the_same() {
    let db = Database::open_in_memory().unwrap();
    let s = site("Kantor");
    let saved = |d: Device| Device {
        credential_ref: Some(CredentialRef::for_device(&d.id)),
        clock_offset_ms: Some(250),
        last_probed_at: Some(at(7)),
        ..d
    };
    let same = saved(device(&s, "Same address", "10.0.0.1"));
    let moved = saved(device(&s, "Moved", "10.0.0.2"));
    let replaced = Device {
        credential_ref: Some(CredentialRef::from_raw("legacy/nvr-3")),
        ..saved(device(&s, "Replaced", "10.0.0.3"))
    };
    let legacy = Device {
        credential_ref: Some(CredentialRef::from_raw("legacy/nvr-4")),
        ..device(&s, "Legacy", "10.0.0.4")
    };
    let bare = device(&s, "Bare", "10.0.0.5");
    db.upsert_site(&s).unwrap();
    for d in [&same, &moved, &replaced, &legacy, &bare] {
        db.upsert_device(d).unwrap();
    }

    // The file's copies bring probe results and a credential reference of their own;
    // neither is ever used.
    let from_file = |d: &Device| Device {
        credential_ref: Some(CredentialRef::for_device(&legacy.id)),
        clock_offset_ms: Some(99_000),
        last_probed_at: Some(at(1)),
        ..d.clone()
    };
    let renamed = Device {
        name: "Same address, new name".into(),
        ..from_file(&same)
    };
    let rehosted = Device {
        host: "10.0.0.20".into(),
        ..from_file(&moved)
    };
    let secured = Device {
        https: true,
        ..from_file(&bare)
    };
    let input = ImportInput {
        sites: vec![s.clone()],
        devices: vec![
            renamed.clone(),
            rehosted,
            from_file(&replaced),
            from_file(&legacy),
            secured,
        ],
        with_password: HashSet::from([replaced.id.clone()]),
        ..Default::default()
    };
    let (plan, stats) = import(&db, &input);
    let passwords: Vec<_> = plan.devices.iter().map(|d| d.password).collect();
    assert_eq!(
        passwords,
        [
            PasswordPlan::KeepLocal,
            PasswordPlan::DropLocal,
            PasswordPlan::FromFile,
            PasswordPlan::KeepLocal,
            PasswordPlan::None
        ]
    );
    assert_eq!(
        plan.devices[1].decision,
        Decision::Update {
            local_id: moved.id.clone(),
            change: DeviceChange {
                name: Change {
                    old: "Moved".into(),
                    new: "Moved".into()
                },
                site: Change {
                    old: s.id.clone(),
                    new: s.id.clone()
                },
                address: Change {
                    old: DeviceAddress::of(&moved),
                    new: DeviceAddress {
                        host: "10.0.0.20".into(),
                        ..DeviceAddress::of(&moved)
                    },
                },
                local_password: true,
            },
        }
    );
    assert_eq!(
        plan.devices[1].address,
        DeviceAddress {
            host: "10.0.0.20".into(),
            ..DeviceAddress::of(&moved)
        }
    );
    assert_eq!(stats.devices, counts(0, 5, 0));
    // The app deletes the dropped password from the keyring after the import.
    assert_eq!(stats.dropped_passwords, vec![moved.id.clone()]);
    assert_eq!(
        db.device(&same.id).unwrap(),
        Device {
            name: renamed.name,
            ..same
        }
    );
    assert_eq!(
        db.device(&moved.id).unwrap(),
        Device {
            host: "10.0.0.20".into(),
            credential_ref: None,
            ..moved
        }
    );
    assert_eq!(
        db.device(&replaced.id).unwrap(),
        Device {
            credential_ref: Some(CredentialRef::for_device(&replaced.id)),
            ..replaced.clone()
        }
    );
    assert_eq!(db.device(&legacy.id).unwrap(), legacy);
    assert_eq!(
        db.device(&bare.id).unwrap(),
        Device {
            https: true,
            ..bare
        }
    );
}

#[test]
fn a_credential_reference_in_the_file_is_never_used() {
    let db = Database::open_in_memory().unwrap();
    let s = site("Kantor");
    let victim = device(&s, "Victim", "10.0.0.1");
    let victim = Device {
        credential_ref: Some(CredentialRef::for_device(&victim.id)),
        ..victim
    };
    db.upsert_site(&s).unwrap();
    db.upsert_device(&victim).unwrap();

    // New devices that claim the victim's saved password.
    let crafted = |name: &str, host: &str| Device {
        credential_ref: victim.credential_ref.clone(),
        ..device(&s, name, host)
    };
    let plain = crafted("No password", "10.0.0.2");
    let with = crafted("With password", "10.0.0.3");
    let input = ImportInput {
        sites: vec![s.clone()],
        devices: vec![plain.clone(), with.clone()],
        // A password for a device the file doesn't hold changes nothing either.
        with_password: HashSet::from([with.id.clone(), victim.id.clone()]),
        ..Default::default()
    };
    let (plan, _) = import(&db, &input);
    let passwords: Vec<_> = plan.devices.iter().map(|d| d.password).collect();
    assert_eq!(passwords, [PasswordPlan::None, PasswordPlan::FromFile]);
    assert_eq!(db.device(&plain.id).unwrap().credential_ref, None);
    assert_eq!(
        db.device(&with.id).unwrap().credential_ref,
        Some(CredentialRef::for_device(&with.id))
    );
    assert_eq!(db.device(&victim.id).unwrap(), victim);
}

#[test]
fn a_device_at_an_address_in_use_is_skipped_with_what_hangs_off_it() {
    let db = Database::open_in_memory().unwrap();
    let s = site("Kantor");
    let local = device(&s, "Gate NVR", "cam.local");
    db.upsert_site(&s).unwrap();
    db.upsert_device(&local).unwrap();

    // The same address in other letter case, then a device the file lists twice.
    let theirs = device(&s, "Their NVR", "CAM.Local");
    let other_port = Device {
        http_port: 8080,
        ..device(&s, "Other port", "cam.local")
    };
    let first = device(&s, "First", "10.0.0.9");
    let second = device(&s, "Second", "10.0.0.9");
    let lost = channel(&theirs, 1, "Lost");
    let kept = channel(&first, 1, "Kept");
    let lost_too = channel(&second, 1, "Lost too");
    let mut group = CameraGroup::new("All", None).unwrap();
    for c in [&lost, &kept, &lost_too] {
        group.add(c.id.clone());
    }
    let mut wall = SavedLayout::new("Wall", None, GridSize::Four).unwrap();
    wall.fill([lost.id.clone(), kept.id.clone()]);
    let op = user("op", Role::Operator);
    let probe = vec![CapabilityRecord::new(
        CapabilityKind::LiveView,
        CapabilityStatus::Supported,
        "RTSP",
        at(9),
    )];
    let input = ImportInput {
        sites: vec![s.clone()],
        devices: vec![
            theirs.clone(),
            other_port.clone(),
            first.clone(),
            second.clone(),
        ],
        channels: vec![lost.clone(), kept.clone(), lost_too.clone()],
        capabilities: BTreeMap::from([
            (theirs.id.clone(), probe.clone()),
            (first.id.clone(), probe.clone()),
        ]),
        groups: vec![group],
        layouts: vec![wall.clone()],
        users: Some(vec![account(
            &op,
            vec![
                grant(&op, Scope::Channel(lost.id.clone()), Action::ViewLive),
                grant(&op, Scope::Channel(kept.id.clone()), Action::ViewLive),
            ],
        )]),
        with_password: HashSet::from([theirs.id.clone()]),
        ..Default::default()
    };
    let (plan, stats) = import(&db, &input);
    let conflict = |name: &str| -> Decision<DeviceId, DeviceChange> {
        skipped(SkipReason::Conflict { name: name.into() })
    };
    let devices: Vec<_> = plan
        .devices
        .iter()
        .map(|d| (d.decision.clone(), d.password))
        .collect();
    assert_eq!(
        devices,
        [
            (conflict("Gate NVR"), PasswordPlan::None),
            (created(&other_port.id), PasswordPlan::None),
            (created(&first.id), PasswordPlan::None),
            (conflict("First"), PasswordPlan::None),
        ]
    );
    assert_eq!(
        decisions(&plan.channels),
        [
            skipped(SkipReason::MissingReference),
            created(&kept.id),
            skipped(SkipReason::MissingReference)
        ]
    );
    assert_eq!(
        plan.dropped,
        DroppedRefs {
            group_members: 2,
            layout_slots: 1,
            grants: 1,
            capabilities: 1,
            ..Default::default()
        }
    );
    assert_eq!(stats.devices, counts(2, 0, 2));
    let names: Vec<_> = db
        .devices(None)
        .unwrap()
        .into_iter()
        .map(|d| d.name)
        .collect();
    assert_eq!(names, ["First", "Gate NVR", "Other port"]);
    assert_eq!(db.device(&local.id).unwrap(), local);
    assert_eq!(db.capabilities(&first.id).unwrap().records(), probe);
    assert_eq!(db.groups().unwrap()[0].members, vec![kept.id.clone()]);
    assert_eq!(
        db.layout(&wall.id).unwrap().slots(),
        [None, Some(kept.id.clone()), None, None]
    );
    assert_eq!(
        db.grants(&op.id).unwrap(),
        vec![grant(
            &op,
            Scope::Channel(kept.id.clone()),
            Action::ViewLive
        )]
    );
}

#[test]
fn devices_that_trade_addresses_are_both_skipped() {
    let db = Database::open_in_memory().unwrap();
    let s = site("Kantor");
    let a = device(&s, "A", "10.0.0.1");
    let b = device(&s, "B", "10.0.0.2");
    db.upsert_site(&s).unwrap();
    for d in [&a, &b] {
        db.upsert_device(d).unwrap();
    }
    let input = ImportInput {
        sites: vec![s.clone()],
        devices: vec![
            Device {
                host: b.host.clone(),
                ..a.clone()
            },
            Device {
                host: a.host.clone(),
                ..b.clone()
            },
        ],
        ..Default::default()
    };
    let (plan, _) = import(&db, &input);
    let reasons: Vec<_> = plan.devices.iter().map(|d| d.decision.clone()).collect();
    let conflict = |name: &str| SkipReason::Conflict { name: name.into() };
    assert_eq!(reasons, [skipped(conflict("B")), skipped(conflict("A"))]);
    assert_eq!(db.devices(None).unwrap(), vec![a, b]);
}

#[test]
fn cameras_match_by_device_and_number_and_references_follow_them() {
    let db = Database::open_in_memory().unwrap();
    let s = site("Kantor");
    let nvr = device(&s, "NVR", "10.0.0.1");
    let other = device(&s, "Other NVR", "10.0.0.2");
    let front = channel(&nvr, 1, "Front");
    let back = channel(&nvr, 2, "Back");
    let elsewhere = channel(&other, 1, "Elsewhere");
    db.upsert_site(&s).unwrap();
    for d in [&nvr, &other] {
        db.upsert_device(d).unwrap();
    }
    for c in [&front, &back, &elsewhere] {
        db.upsert_channel(c).unwrap();
    }

    // The file holds the same NVR. Its cameras: same id and number; same number under
    // another id and without a name; the id of a camera of another device; the id of a
    // camera with another number; a number listed twice; no name.
    let front_again = Channel {
        name: "Front door".into(),
        ..front.clone()
    };
    let back_again = Channel {
        id: ChannelId::new(),
        name: " ".into(),
        ..back.clone()
    };
    let side = Channel {
        id: elsewhere.id.clone(),
        ..channel(&nvr, 3, "Side")
    };
    let roof = Channel {
        id: back.id.clone(),
        ..channel(&nvr, 5, "Roof")
    };
    let twin = channel(&nvr, 2, "Twin");
    let unnamed = Channel {
        name: String::new(),
        ..channel(&nvr, 6, "Unnamed")
    };
    let op = user("op", Role::Operator);
    let mut group = CameraGroup::new("Doors", None).unwrap();
    for c in [&back_again, &side, &roof, &twin] {
        group.add(c.id.clone());
    }
    let mut wall = SavedLayout::new("Wall", None, GridSize::Four).unwrap();
    wall.fill([back_again.id.clone(), side.id.clone(), twin.id.clone()]);
    let input = ImportInput {
        sites: vec![s.clone()],
        devices: vec![nvr.clone()],
        channels: vec![
            front_again.clone(),
            back_again.clone(),
            side.clone(),
            roof.clone(),
            twin.clone(),
            unnamed.clone(),
        ],
        groups: vec![group],
        layouts: vec![wall.clone()],
        users: Some(vec![account(
            &op,
            vec![
                grant(&op, Scope::Channel(back_again.id.clone()), Action::ViewLive),
                grant(&op, Scope::Channel(side.id.clone()), Action::ViewLive),
            ],
        )]),
        ..Default::default()
    };
    let plan = db.plan_import(&input).unwrap();
    let side_id = plan.ids.channels[&side.id].clone();
    let roof_id = plan.ids.channels[&roof.id].clone();
    let known = [&front.id, &back.id, &elsewhere.id, &back_again.id, &twin.id];
    assert!(!known.contains(&&side_id) && !known.contains(&&roof_id));
    assert_ne!(side_id, roof_id);
    assert_eq!(
        decisions(&plan.channels),
        [
            updated(&front.id),
            updated(&back.id),
            created(&side_id),
            created(&roof_id),
            skipped(SkipReason::Duplicate),
            created(&unnamed.id),
        ]
    );
    let stats = db.apply_import(&input, &plan, &audit()).unwrap();
    assert_eq!(stats.channels, counts(3, 2, 1));
    assert_eq!(
        db.channels(&nvr.id).unwrap(),
        vec![
            front_again,
            back.clone(),
            Channel {
                id: side_id.clone(),
                ..side
            },
            Channel {
                id: roof_id.clone(),
                ..roof
            },
            Channel {
                name: "Camera 6".into(),
                ..unnamed
            },
        ]
    );
    assert_eq!(db.channel(&elsewhere.id).unwrap(), elsewhere);
    // Groups, layouts and grants point at the cameras the file meant.
    assert_eq!(
        db.groups().unwrap()[0].members,
        vec![back.id.clone(), side_id.clone(), roof_id.clone()]
    );
    assert_eq!(
        db.layout(&wall.id).unwrap().slots(),
        [Some(back.id.clone()), Some(side_id.clone()), None, None]
    );
    assert_eq!(
        grant_set(&db, &op.id),
        HashSet::from([
            grant(&op, Scope::Channel(back.id.clone()), Action::ViewLive),
            grant(&op, Scope::Channel(side_id), Action::ViewLive),
        ])
    );
    assert_eq!(
        plan.dropped,
        DroppedRefs {
            group_members: 1,
            layout_slots: 1,
            ..Default::default()
        }
    );
}

#[test]
fn a_camera_without_a_name_in_the_file_keeps_a_valid_local_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vms.db");
    let db = Database::open(&path).unwrap();
    let s = site("Kantor");
    let nvr = device(&s, "NVR", "10.0.0.1");
    let front = channel(&nvr, 1, "Front");
    let back = channel(&nvr, 2, "Back");
    db.upsert_site(&s).unwrap();
    db.upsert_device(&nvr).unwrap();
    for c in [&front, &back] {
        db.upsert_channel(c).unwrap();
    }
    // A name saved before names were checked for invisible characters.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE channels SET name = 'Ba\u{200B}ck' WHERE id = ?1",
            [back.id.as_str()],
        )
        .unwrap();

    let blank = |c: &Channel| Channel {
        name: String::new(),
        ..c.clone()
    };
    let input = ImportInput {
        sites: vec![s.clone()],
        devices: vec![nvr.clone()],
        channels: vec![blank(&front), blank(&back)],
        ..Default::default()
    };
    let (plan, _) = import(&db, &input);
    assert_eq!(
        decisions(&plan.channels),
        [updated(&front.id), updated(&back.id)]
    );
    let names: Vec<_> = db
        .channels(&nvr.id)
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(names, ["Front", "Camera 2"]);
}

#[test]
fn last_view_layouts_are_never_imported_or_overwritten() {
    let db = Database::open_in_memory().unwrap();
    let s = site("Kantor");
    let nvr = device(&s, "NVR", "10.0.0.1");
    let cam = channel(&nvr, 1, "Cam");
    let me = user("me", Role::Operator);
    let mut last = personal(&me, LAST_VIEW);
    last.set_slot(0, Some(cam.id.clone())).unwrap();
    let shared = SavedLayout::new("Shared", None, GridSize::Four).unwrap();
    db.write(|db| {
        db.upsert_site(&s)?;
        db.upsert_device(&nvr)?;
        db.upsert_channel(&cam)?;
        db.insert_user(&me, HASH)?;
        db.save_layout_in(&last)?;
        db.save_layout_in(&shared)
    })
    .unwrap();

    let newcomer = user("newcomer", Role::Operator);
    // Named like a last view, in other letter case and with spaces around it.
    let shouting = SavedLayout::from_parts(
        LayoutId::new(),
        " LAST VIEW ".into(),
        None,
        GridSize::One,
        None,
        Vec::new(),
    );
    let theirs = personal(&newcomer, LAST_VIEW);
    // Carries the id of the local last view.
    let same_id = SavedLayout::from_parts(
        last.id.clone(),
        "Lobby wall".into(),
        None,
        GridSize::Four,
        None,
        Vec::new(),
    );
    let mut renamed = shared.clone();
    renamed.name = "Shared wall".into();
    let input = ImportInput {
        sites: vec![s.clone()],
        layouts: vec![shouting, theirs, same_id.clone(), renamed.clone()],
        users: Some(vec![
            account(&me, Vec::new()),
            account(&newcomer, Vec::new()),
        ]),
        ..Default::default()
    };
    let (plan, stats) = import(&db, &input);
    let wall = plan.ids.layouts[&last.id].clone();
    assert_ne!(wall, last.id);
    assert_eq!(
        decisions(&plan.layouts),
        [
            skipped(SkipReason::LastView),
            skipped(SkipReason::LastView),
            created(&wall),
            updated(&shared.id),
        ]
    );
    assert_eq!(stats.layouts, counts(1, 1, 2));
    assert_eq!(db.layout(&last.id).unwrap(), last);
    let mut moved = same_id;
    moved.id = wall.clone();
    assert_eq!(db.layout(&wall).unwrap(), moved);
    assert_eq!(db.layout(&shared.id).unwrap(), renamed);
    assert_eq!(db.layouts().unwrap().len(), 3);
}

#[test]
fn grants_over_everything_and_references_to_nothing_are_dropped_and_counted() {
    let db = Database::open_in_memory().unwrap();
    let s = site("Kantor");
    let room = Area::new(s.id.clone(), None, "Room").unwrap();
    let nvr = device(&s, "NVR", "10.0.0.1");
    let cam = Channel {
        area_id: Some(room.id.clone()),
        ..channel(&nvr, 1, "Cam")
    };
    let lost_area = Channel {
        area_id: Some(AreaId::new()),
        ..channel(&nvr, 2, "Cam 2")
    };
    // A device whose site isn't in the file, with a camera.
    let stray = device(&site("Elsewhere"), "Stray", "10.0.0.2");
    let stray_cam = channel(&stray, 1, "Stray cam");
    let gone = ChannelId::new();
    let mut group = CameraGroup::new("Group", Some(s.id.clone())).unwrap();
    for c in [&gone, &cam.id, &stray_cam.id] {
        group.add(c.clone());
    }
    let wall = SavedLayout::from_parts(
        LayoutId::new(),
        "Wall".into(),
        Some(s.id.clone()),
        GridSize::Four,
        None,
        vec![
            Some(gone.clone()),
            Some(cam.id.clone()),
            None,
            Some(ChannelId::new()),
        ],
    );
    let orphan_group = CameraGroup::new("Orphan", Some(SiteId::new())).unwrap();
    let orphan_layout = SavedLayout::new("Orphan", Some(SiteId::new()), GridSize::One).unwrap();
    let probe = vec![CapabilityRecord::new(
        CapabilityKind::LiveView,
        CapabilityStatus::Supported,
        "RTSP",
        at(9),
    )];
    let op = user("op", Role::Supervisor);
    let grants = vec![
        grant(&op, Scope::Global, Action::ViewLive),
        grant(&op, Scope::Site(s.id.clone()), Action::ViewLive),
        grant(&op, Scope::Site(s.id.clone()), Action::ViewLive),
        grant(&op, Scope::Site(SiteId::new()), Action::Export),
        grant(&op, Scope::Channel(gone.clone()), Action::Ptz),
        Grant {
            user_id: UserId::new(),
            scope: Scope::Site(s.id.clone()),
            action: Action::Export,
        },
        grant(&op, Scope::Channel(cam.id.clone()), Action::Export),
    ];
    let input = ImportInput {
        sites: vec![s.clone()],
        areas: vec![room.clone()],
        devices: vec![nvr.clone(), stray.clone()],
        channels: vec![cam.clone(), lost_area.clone(), stray_cam],
        capabilities: BTreeMap::from([(stray.id.clone(), probe.clone()), (DeviceId::new(), probe)]),
        groups: vec![group.clone(), orphan_group],
        layouts: vec![wall.clone(), orphan_layout],
        users: Some(vec![account(&op, grants)]),
        ..Default::default()
    };
    let (plan, stats) = import(&db, &input);
    assert_eq!(
        plan.dropped,
        DroppedRefs {
            channel_areas: 1,
            group_members: 2,
            layout_slots: 2,
            grants: 3,
            global_grants: 1,
            capabilities: 2,
        }
    );
    assert_eq!(stats.dropped, plan.dropped);
    assert_eq!(plan.users[0].grants, 2);
    assert_eq!(stats.grants, 2);
    assert_eq!(
        plan.devices[1].decision,
        skipped(SkipReason::MissingReference)
    );
    assert_eq!(
        decisions(&plan.channels),
        [
            created(&cam.id),
            created(&lost_area.id),
            skipped(SkipReason::MissingReference)
        ]
    );
    assert_eq!(
        decisions(&plan.groups),
        [created(&group.id), skipped(SkipReason::MissingReference)]
    );
    assert_eq!(
        decisions(&plan.layouts),
        [created(&wall.id), skipped(SkipReason::MissingReference)]
    );
    // What's left points only at rows that came in.
    assert_eq!(
        grant_set(&db, &op.id),
        HashSet::from([
            grant(&op, Scope::Site(s.id.clone()), Action::ViewLive),
            grant(&op, Scope::Channel(cam.id.clone()), Action::Export),
        ])
    );
    let given = db.grants(&op.id).unwrap();
    let elsewhere = AccessTarget::site(SiteId::new());
    assert!(!is_allowed(&op, &given, Action::ViewLive, &elsewhere));
    assert_eq!(db.channel(&cam.id).unwrap().area_id, Some(room.id.clone()));
    assert_eq!(db.channel(&lost_area.id).unwrap().area_id, None);
    assert_eq!(
        db.groups().unwrap(),
        vec![CameraGroup {
            members: vec![cam.id.clone()],
            ..group
        }]
    );
    assert_eq!(
        db.layout(&wall.id).unwrap().slots(),
        [None, Some(cam.id.clone()), None, None]
    );
    assert!(db.device(&stray.id).is_err());
}

#[test]
fn an_account_gets_each_grant_once_however_many_the_file_lists() {
    let db = Database::open_in_memory().unwrap();
    // Accounts with as many grants as a setup file may give one, all different, and some
    // again: checking each grant against all the ones before it took seconds.
    let sites: Vec<Site> = (0..2048).map(|i| site(&format!("Site {i}"))).collect();
    let accounts: Vec<ImportUser> = (0..4)
        .map(|i| {
            let op = user(&format!("op{i}"), Role::Operator);
            let mut grants: Vec<Grant> = sites
                .iter()
                .flat_map(|s| Action::ALL.map(|a| grant(&op, Scope::Site(s.id.clone()), a)))
                .collect();
            grants.extend(grants[..100].to_vec());
            account(&op, grants)
        })
        .collect();
    assert_eq!(accounts[0].grants.len(), 16_384 + 100);
    let input = ImportInput {
        sites: sites.clone(),
        users: Some(accounts),
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let plan = db.plan_import(&input).unwrap();
    let planned_in = started.elapsed();
    assert!(plan.users.iter().all(|u| u.grants == 16_384));
    assert!(planned_in.as_secs() < 5, "planning took {planned_in:?}");

    // A few of them, imported: each once.
    let op = user("op", Role::Operator);
    let few = vec![
        grant(&op, Scope::Site(sites[1].id.clone()), Action::Export),
        grant(&op, Scope::Site(sites[0].id.clone()), Action::ViewLive),
        grant(&op, Scope::Site(sites[1].id.clone()), Action::Export),
        grant(&op, Scope::Site(sites[0].id.clone()), Action::ViewLive),
    ];
    let input = ImportInput {
        sites: sites[..2].to_vec(),
        users: Some(vec![account(&op, few.clone())]),
        ..Default::default()
    };
    let (plan, stats) = import(&db, &input);
    assert_eq!(plan.users[0].grants, 2);
    assert_eq!(stats.grants, 2);
    assert_eq!(
        grant_set(&db, &op.id),
        HashSet::from([few[0].clone(), few[1].clone()])
    );
}

#[test]
fn a_device_reached_the_same_way_keeps_its_password() {
    let db = Database::open_in_memory().unwrap();
    let s = site("Rumah");
    let saved = |d: Device| Device {
        credential_ref: Some(CredentialRef::for_device(&d.id)),
        ..d
    };
    // Saved by an older version: an EZVIZ camera with the web port of a new device, which it
    // doesn't use; the app now saves its video port there.
    let legacy = saved(Device {
        vendor: Vendor::Ezviz,
        ..device(&s, "Teras", "Teras.Local")
    });
    assert_eq!((legacy.http_port, legacy.rtsp_port), (80, 554));
    let nvr = saved(device(&s, "NVR", "10.0.0.1"));
    let moved_camera = saved(Device {
        vendor: Vendor::Ezviz,
        ..device(&s, "Garasi", "10.0.0.2")
    });
    db.upsert_site(&s).unwrap();
    for d in [&legacy, &nvr, &moved_camera] {
        db.upsert_device(d).unwrap();
    }

    let current = Device {
        host: "teras.local".into(),
        http_port: 554,
        credential_ref: None,
        ..legacy.clone()
    };
    let other_web_port = Device {
        http_port: 8080,
        credential_ref: None,
        ..nvr.clone()
    };
    let other_video_port = Device {
        http_port: 10554,
        rtsp_port: 10554,
        credential_ref: None,
        ..moved_camera.clone()
    };
    let input = ImportInput {
        sites: vec![s.clone()],
        devices: vec![current, other_web_port, other_video_port],
        ..Default::default()
    };
    let (plan, stats) = import(&db, &input);
    let passwords: Vec<_> = plan.devices.iter().map(|d| d.password).collect();
    assert_eq!(
        passwords,
        [
            PasswordPlan::KeepLocal,
            PasswordPlan::DropLocal,
            PasswordPlan::DropLocal
        ]
    );
    let moves: Vec<bool> = plan
        .devices
        .iter()
        .map(|d| match &d.decision {
            Decision::Update { change, .. } => change.moves(),
            other => panic!("expected an update, got {other:?}"),
        })
        .collect();
    assert_eq!(moves, [false, true, true]);
    assert_eq!(
        stats.dropped_passwords,
        vec![nvr.id.clone(), moved_camera.id.clone()]
    );
    let here = db.device(&legacy.id).unwrap();
    assert_eq!(here.credential_ref, legacy.credential_ref);
    assert_eq!(here.http_port, 554);

    let address = DeviceAddress::of(&legacy);
    assert!(address.same_as(&DeviceAddress {
        host: " TERAS.local ".into(),
        http_port: 554,
        ..address.clone()
    }));
    for other in [
        DeviceAddress {
            rtsp_port: 555,
            ..address.clone()
        },
        DeviceAddress {
            host: "teras.lan".into(),
            ..address.clone()
        },
        DeviceAddress {
            https: true,
            ..address.clone()
        },
        DeviceAddress {
            vendor: Vendor::Hikvision,
            ..address.clone()
        },
    ] {
        assert!(!address.same_as(&other), "{other:?}");
    }
}

#[test]
fn accounts_that_exist_here_stay_as_they_are() {
    let db = Database::open_in_memory().unwrap();
    let s = site("Kantor");
    let op = user("operator", Role::Operator);
    let watch = grant(&op, Scope::Site(s.id.clone()), Action::ViewLive);
    let mine = personal(&op, "Mine");
    db.write(|db| {
        db.upsert_site(&s)?;
        db.insert_user(&op, HASH)?;
        db.set_grants_in(&op.id, std::slice::from_ref(&watch))?;
        db.save_layout_in(&mine)
    })
    .unwrap();

    // The same account with another role, password and grants; the same username under
    // another id; a new account; and a new username the file lists twice.
    let promoted = User {
        role: Role::Administrator,
        display_name: "Promoted".into(),
        ..op.clone()
    };
    let alias = user("OPERATOR", Role::Supervisor);
    let newbie = user("newbie", Role::Operator);
    let twin = user("NewBie", Role::Operator);
    let mut their_mine = mine.clone();
    their_mine.name = "Mine, from the file".into();
    let newbie_layout = personal(&newbie, "Newbie");
    let input = ImportInput {
        sites: vec![s.clone()],
        layouts: vec![
            their_mine,
            personal(&alias, "Alias"),
            newbie_layout.clone(),
            personal(&twin, "Twin"),
        ],
        users: Some(vec![
            ImportUser {
                password_hash: OTHER_HASH.into(),
                ..account(
                    &promoted,
                    vec![grant(&promoted, Scope::Site(s.id.clone()), Action::Export)],
                )
            },
            account(&alias, Vec::new()),
            account(
                &newbie,
                vec![grant(&newbie, Scope::Site(s.id.clone()), Action::ViewLive)],
            ),
            account(&twin, Vec::new()),
        ]),
        ..Default::default()
    };
    let (plan, stats) = import(&db, &input);
    let kept = || {
        skipped(SkipReason::Kept {
            local_id: op.id.clone(),
        })
    };
    let row = |user: &User, decision: Decision<UserId>, grants: usize| UserPlan {
        file_id: user.id.clone(),
        username: user.username.clone(),
        display_name: user.display_name.clone(),
        role: user.role,
        disabled: user.disabled,
        decision,
        grants,
    };
    assert_eq!(
        plan.users,
        vec![
            row(&promoted, kept(), 0),
            row(&alias, kept(), 0),
            row(&newbie, created(&newbie.id), 1),
            row(&twin, skipped(SkipReason::Duplicate), 0),
        ]
    );
    assert_eq!(
        plan.ids.users,
        BTreeMap::from([
            (op.id.clone(), op.id.clone()),
            (alias.id.clone(), op.id.clone()),
            (newbie.id.clone(), newbie.id.clone()),
        ])
    );
    assert_eq!(stats.users, counts(1, 0, 3));
    // Personal layouts come only with the account the import creates.
    let not_imported = || skipped(SkipReason::OwnerNotImported);
    assert_eq!(
        decisions(&plan.layouts),
        [
            not_imported(),
            not_imported(),
            created(&newbie_layout.id),
            not_imported()
        ]
    );
    // The local account keeps its role, password, grants and layouts.
    let stored = db.user_by_name("operator").unwrap().unwrap();
    assert_eq!(stored.user, op);
    assert!(stored.password_hash == HASH, "the local password changed");
    assert_eq!(db.grants(&op.id).unwrap(), vec![watch]);
    assert_eq!(db.layout(&mine.id).unwrap(), mine);
    assert_eq!(db.layout(&newbie_layout.id).unwrap(), newbie_layout);
    assert_eq!(db.user_count().unwrap(), 2);

    // Without accounts in the import, accounts are left alone and personal layouts stay
    // behind.
    let without = ImportInput {
        users: None,
        layouts: vec![personal(&newbie, "Another")],
        ..input
    };
    let (plan, _) = import(&db, &without);
    assert!(plan.users.is_empty() && plan.ids.users.is_empty());
    assert_eq!(decisions(&plan.layouts), [not_imported()]);
    assert_eq!(db.user_count().unwrap(), 2);
}

#[test]
fn a_first_run_import_refuses_once_an_account_exists() {
    let db = Database::open_in_memory().unwrap();
    let s = site("Kantor");
    let owner = user("admin", Role::SystemOwner);
    let input = ImportInput {
        sites: vec![s.clone()],
        users: Some(vec![account(&owner, Vec::new())]),
        require_no_users: true,
        ..Default::default()
    };
    let plan = db.plan_import(&input).unwrap();
    // Someone finishes first-run setup here meanwhile, with the same username.
    db.insert_user(&user("ADMIN", Role::SystemOwner), HASH)
        .unwrap();
    assert_eq!(
        db.apply_import(&input, &plan, &audit()).unwrap_err(),
        VmsError::Validation(ACCOUNT_CREATED.into())
    );
    assert!(db.sites().unwrap().is_empty());
    assert_eq!(db.user_count().unwrap(), 1);
    assert!(db.audit_events(10).unwrap().is_empty());
    // Without the first-run check, the changed setup is what stops the plan.
    let later = ImportInput {
        require_no_users: false,
        ..input
    };
    assert_eq!(
        db.apply_import(&later, &plan, &audit()).unwrap_err(),
        VmsError::Validation(SETUP_CHANGED.into())
    );
    assert!(db.sites().unwrap().is_empty());
}

#[test]
fn a_plan_made_before_the_setup_here_changed_is_refused() {
    let db = Database::open_in_memory().unwrap();
    let theirs = site("Kantor");
    let nvr = device(&theirs, "NVR", "10.0.0.1");
    let input = ImportInput {
        sites: vec![theirs.clone()],
        devices: vec![nvr],
        ..Default::default()
    };
    let refused = |input: &ImportInput, plan: &ImportPlan| {
        assert_eq!(
            db.apply_import(input, plan, &audit()).unwrap_err(),
            VmsError::Validation(SETUP_CHANGED.into())
        );
    };
    let stale = db.plan_import(&input).unwrap();
    assert_eq!(stale.sites[0].name, "Kantor");

    // A site with the same name appears here, so the file's site would be "Kantor (2)".
    let local = site("Kantor");
    db.upsert_site(&local).unwrap();
    refused(&input, &stale);
    assert_eq!(db.sites().unwrap(), vec![local.clone()]);
    assert!(db.devices(None).unwrap().is_empty());

    // A device appears at the file device's address.
    let plan = db.plan_import(&input).unwrap();
    assert_eq!(plan.sites[0].name, "Kantor (2)");
    let busy = device(&local, "Busy", "10.0.0.1");
    db.upsert_device(&busy).unwrap();
    refused(&input, &plan);

    // A plan edited after planning, or applied to other input, is refused too.
    let plan = db.plan_import(&input).unwrap();
    let mut edited = plan.clone();
    edited.sites[0].name = "Kantor".into();
    refused(&input, &edited);
    let merging = ImportInput {
        merge_sites_by_name: true,
        ..input.clone()
    };
    refused(&merging, &plan);
    assert_eq!(db.sites().unwrap(), vec![local]);
    assert!(db.audit_events(10).unwrap().is_empty());

    db.apply_import(&input, &plan, &audit()).unwrap();
    assert_eq!(db.site(&theirs.id).unwrap().name, "Kantor (2)");
    assert_eq!(db.devices(None).unwrap(), vec![busy]);
    assert_eq!(db.verify_audit_chain().unwrap(), 1);
}

#[test]
fn ids_made_up_for_the_preview_are_the_ids_the_import_uses() {
    let db = Database::open_in_memory().unwrap();
    let here = site("Here");
    let lobby = Area::new(here.id.clone(), None, "Lobby").unwrap();
    let doors = CameraGroup::new("Doors", Some(here.id.clone())).unwrap();
    db.write(|db| {
        db.upsert_site(&here)?;
        db.upsert_area(&lobby)?;
        db.save_group_in(&doors)
    })
    .unwrap();

    // The file's area and group happen to have the ids of unrelated rows here.
    let there = site("There");
    let their_lobby = Area {
        site_id: there.id.clone(),
        ..lobby.clone()
    };
    let desk = Area::new(there.id.clone(), Some(lobby.id.clone()), "Desk").unwrap();
    let their_doors = CameraGroup {
        site_id: Some(there.id.clone()),
        ..doors.clone()
    };
    let input = ImportInput {
        sites: vec![there.clone()],
        areas: vec![desk.clone(), their_lobby.clone()],
        groups: vec![their_doors.clone()],
        ..Default::default()
    };
    let plan = db.plan_import(&input).unwrap();
    let lobby_id = plan.ids.areas[&lobby.id].clone();
    let doors_id = plan.ids.groups[&doors.id].clone();
    assert!(lobby_id != lobby.id && doors_id != doors.id);
    assert_eq!(
        decisions(&plan.areas),
        [created(&desk.id), created(&lobby_id)]
    );
    assert_eq!(decisions(&plan.groups), [created(&doors_id)]);

    // Every preview makes up new ids, and a plan whose made-up id is taken here is refused.
    let other = db.plan_import(&input).unwrap();
    assert_ne!(other.ids.groups[&doors.id], doors_id);
    let mut taken = plan.clone();
    taken.groups[0].decision = created(&doors.id);
    taken.ids.groups.insert(doors.id.clone(), doors.id.clone());
    assert_eq!(
        db.apply_import(&input, &taken, &audit()).unwrap_err(),
        VmsError::Validation(SETUP_CHANGED.into())
    );

    // Applying uses the ids of the plan it's given.
    db.apply_import(&input, &plan, &audit()).unwrap();
    assert_eq!(
        db.areas(&there.id).unwrap(),
        vec![
            Area {
                parent_id: Some(lobby_id.clone()),
                ..desk
            },
            Area {
                id: lobby_id,
                ..their_lobby
            },
        ]
    );
    assert_eq!(db.areas(&here.id).unwrap(), vec![lobby]);
    let groups = db.groups().unwrap();
    assert_eq!(groups.len(), 2);
    assert!(groups.contains(&doors));
    assert!(groups.contains(&CameraGroup {
        id: doors_id,
        ..their_doors
    }));
}

#[test]
fn areas_come_with_their_site_and_a_parent_in_the_same_site() {
    let db = Database::open_in_memory().unwrap();
    let here = site("Here");
    let hall = Area::new(here.id.clone(), None, "Hall").unwrap();
    let annex = Area::new(here.id.clone(), None, "Annex").unwrap();
    db.upsert_site(&here).unwrap();
    for a in [&hall, &annex] {
        db.upsert_area(a).unwrap();
    }

    let one = site("One");
    let two = site("Two");
    let area = |site: &Site, parent: Option<&Area>, name: &str| {
        Area::new(site.id.clone(), parent.map(|p| p.id.clone()), name).unwrap()
    };
    let root = area(&one, None, "Root");
    let child = area(&one, Some(&root), "Child");
    let grandchild = area(&one, Some(&child), "Grandchild");
    let mut loop_a = area(&one, None, "Loop A");
    let loop_b = area(&one, Some(&loop_a), "Loop B");
    loop_a.parent_id = Some(loop_b.id.clone());
    let under_loop = area(&one, Some(&loop_b), "Under loop");
    let across = area(&two, Some(&root), "Across");
    let orphan = Area {
        parent_id: Some(AreaId::new()),
        ..area(&one, None, "Orphan")
    };
    let homeless = area(&site("Nowhere"), None, "Homeless");
    // Its parent is here, but not in the file.
    let under_annex = area(&here, Some(&annex), "Under annex");
    let great_hall = Area {
        name: "Great hall".into(),
        ..hall.clone()
    };
    let input = ImportInput {
        sites: vec![here.clone(), one.clone(), two.clone()],
        // Children before their parents, as a file may list them.
        areas: vec![
            grandchild.clone(),
            child.clone(),
            root.clone(),
            loop_a,
            loop_b,
            under_loop,
            across,
            orphan,
            homeless,
            under_annex,
            great_hall.clone(),
        ],
        ..Default::default()
    };
    let (plan, stats) = import(&db, &input);
    let missing = || skipped(SkipReason::MissingReference);
    let invalid = || skipped(SkipReason::InvalidParent);
    assert_eq!(
        decisions(&plan.areas),
        [
            created(&grandchild.id),
            created(&child.id),
            created(&root.id),
            invalid(),
            invalid(),
            missing(),
            invalid(),
            missing(),
            missing(),
            missing(),
            updated(&hall.id),
        ]
    );
    assert_eq!(stats.areas, counts(3, 1, 7));
    assert_eq!(db.areas(&one.id).unwrap(), vec![child, grandchild, root]);
    assert!(db.areas(&two.id).unwrap().is_empty());
    assert_eq!(db.areas(&here.id).unwrap(), vec![annex, great_hall]);
}

#[test]
fn sites_can_trade_names_in_one_import() {
    let db = Database::open_in_memory().unwrap();
    let alpha = site("Alpha");
    let beta = site("Beta");
    let gamma = site("Gamma");
    let epsilon = site("Epsilon");
    for s in [&alpha, &beta, &gamma, &epsilon] {
        db.upsert_site(s).unwrap();
    }
    let delta = site("ALPHA");
    let renamed = |s: &Site, name: &str| Site {
        name: name.into(),
        ..s.clone()
    };
    let input = ImportInput {
        sites: vec![
            renamed(&alpha, "Beta"),
            renamed(&beta, "Alpha"),
            // Taken by a site the file doesn't hold.
            renamed(&epsilon, "gamma"),
            // Taken by the name the file gives another site.
            delta.clone(),
        ],
        ..Default::default()
    };
    let (plan, _) = import(&db, &input);
    let names: Vec<_> = plan
        .sites
        .iter()
        .map(|s| (s.name.as_str(), s.is_renamed()))
        .collect();
    assert_eq!(
        names,
        [
            ("Beta", false),
            ("Alpha", false),
            ("gamma (2)", true),
            ("ALPHA (2)", true)
        ]
    );
    assert_eq!(plan.sites[3].decision, created(&delta.id));
    let name = |s: &Site| db.site(&s.id).unwrap().name;
    assert_eq!(
        [&alpha, &beta, &gamma, &epsilon, &delta].map(name),
        ["Beta", "Alpha", "Gamma", "gamma (2)", "ALPHA (2)"]
    );
}

#[test]
fn a_failed_import_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vms.db");
    let db = Database::open(&path).unwrap();
    let input = input_from(&populated().db.snapshot().unwrap());
    let plan = db.plan_import(&input).unwrap();
    let raw = rusqlite::Connection::open(&path).unwrap();
    // Writing the layouts fails halfway through; then the audit event, written last, fails.
    for table in ["layouts", "audit_events"] {
        raw.execute_batch(&format!(
            "CREATE TRIGGER refuse BEFORE INSERT ON {table}
             BEGIN SELECT RAISE(ABORT, 'refused'); END;"
        ))
        .unwrap();
        let err = db.apply_import(&input, &plan, &audit()).unwrap_err();
        assert!(matches!(err, VmsError::Storage(_)), "{table}: {err:?}");
        let left = db.snapshot().unwrap();
        assert!(left.sites.is_empty() && left.areas.is_empty(), "{table}");
        assert!(
            left.devices.is_empty() && left.channels.is_empty(),
            "{table}"
        );
        assert!(
            left.capabilities.is_empty() && left.groups.is_empty(),
            "{table}"
        );
        assert!(left.layouts.is_empty() && left.users.is_empty(), "{table}");
        assert!(left.grants.is_empty(), "{table}");
        assert!(db.audit_events(10).unwrap().is_empty(), "{table}");
        raw.execute_batch("DROP TRIGGER refuse").unwrap();
    }
    db.apply_import(&input, &plan, &audit()).unwrap();
    assert_eq!(db.snapshot().unwrap().sites.len(), 2);
    assert_eq!(db.verify_audit_chain().unwrap(), 1);
}

#[test]
fn password_hashes_stay_in_their_column_and_out_of_debug_output() {
    let snapshot = populated().db.snapshot().unwrap();
    let input = input_from(&snapshot);
    let dumps = [
        format!("{snapshot:?}"),
        format!("{input:?}"),
        format!("{:?}", snapshot.users[0]),
    ];
    for dump in dumps {
        assert!(
            !dump.contains("$argon2"),
            "Debug output shows a password hash"
        );
        assert!(dump.contains("***"));
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vms.db");
    import(&Database::open(&path).unwrap(), &input);
    let raw = rusqlite::Connection::open(&path).unwrap();
    let tables: Vec<String> = raw
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut found = Vec::new();
    for table in &tables {
        let mut stmt = raw.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
        let columns: Vec<String> = stmt.column_names().map(String::from).collect();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for (i, column) in columns.iter().enumerate() {
                if let rusqlite::types::ValueRef::Text(text) = row.get_ref(i).unwrap()
                    && String::from_utf8_lossy(text).contains("$argon2")
                {
                    found.push(format!("{table}.{column}"));
                }
            }
        }
    }
    found.dedup();
    assert_eq!(found, ["users.password_hash"]);
}

#[test]
fn input_that_breaks_the_rules_is_refused_before_anything_is_written() {
    let db = Database::open_in_memory().unwrap();
    let s = site("Kantor");
    let op = user("op", Role::Operator);
    // Planning and applying refuse it alike; returns the message.
    let refused = |input: ImportInput| -> String {
        let planned = db.plan_import(&input).unwrap_err();
        let applied = db
            .apply_import(&input, &ImportPlan::default(), &audit())
            .unwrap_err();
        assert_eq!(planned, applied);
        match planned {
            VmsError::Validation(msg) => msg,
            other => panic!("expected a validation error, got {other:?}"),
        }
    };
    let twice = ImportInput {
        sites: vec![s.clone(), s.clone()],
        ..Default::default()
    };
    assert_eq!(refused(twice), "the setup file lists the same site twice");
    let twice = ImportInput {
        users: Some(vec![account(&op, Vec::new()), account(&op, Vec::new())]),
        ..Default::default()
    };
    assert_eq!(
        refused(twice),
        "the setup file lists the same account twice"
    );
    refused(ImportInput {
        sites: vec![Site {
            name: " ".into(),
            ..s.clone()
        }],
        ..Default::default()
    });
    refused(ImportInput {
        sites: vec![Site {
            timezone: "Mars/Olympus".into(),
            ..s.clone()
        }],
        ..Default::default()
    });
    let nvr = device(&s, "NVR", "10.0.0.1");
    refused(ImportInput {
        devices: vec![Device {
            host: "admin:hunter2@10.0.0.1".into(),
            ..nvr.clone()
        }],
        ..Default::default()
    });
    // Device ids name keyring entries: only canonical UUIDs get in.
    for id in ["nvr-1".to_string(), nvr.id.as_str().to_uppercase()] {
        let msg = refused(ImportInput {
            devices: vec![Device {
                id: DeviceId::from_raw(id),
                ..nvr.clone()
            }],
            ..Default::default()
        });
        assert_eq!(msg, "device id must be a UUID");
    }
    let cam = channel(&nvr, 1, "Cam");
    let mut group = CameraGroup::new("Doors", None).unwrap();
    group.members = vec![cam.id.clone(), cam.id];
    let msg = refused(ImportInput {
        groups: vec![group],
        ..Default::default()
    });
    assert_eq!(msg, "a camera is listed twice in the group");
    let plaintext = ImportUser {
        password_hash: "hunter2".into(),
        ..account(&op, Vec::new())
    };
    let msg = refused(ImportInput {
        users: Some(vec![plaintext]),
        ..Default::default()
    });
    assert_eq!(msg, "password must be stored as an Argon2 hash");
    assert!(db.sites().unwrap().is_empty());
    assert_eq!(db.user_count().unwrap(), 0);
    assert!(db.audit_events(10).unwrap().is_empty());
}
