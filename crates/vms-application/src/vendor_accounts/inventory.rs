//! An account's camera list as the vendor reports it, and importing its cameras into the
//! catalog.
use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use vms_domain::*;
use vms_storage::Database;
use vms_vendors::ListedDevice;

use super::{AccountImportOutcome, MAX_ACCOUNT_CAMERAS};
use crate::devices::normalize_ports;

/// The vendor's device list as account cameras, one per channel. Devices and channels
/// whose ids don't pass the rules are left out, names that don't are replaced, and a route
/// the provider may not use is dropped (the camera then needs local access).
pub(super) fn listed_cameras(
    provider: AccountProvider,
    devices: Vec<ListedDevice>,
    now: DateTime<Utc>,
) -> VmsResult<Vec<AccountCamera>> {
    let mut seen = BTreeSet::new();
    let mut cameras = Vec::new();
    for device in devices {
        if validate_account_key(&device.key).is_err() {
            continue;
        }
        let device_name = valid_name(&device.name, || "Camera".to_string());
        let valid = |r: &ImportRoute| r.validate(provider).is_ok();
        let route = device.route.filter(valid);
        let local_route = device
            .local_route
            .filter(|r| valid(r) && !r.vendor.uses_serial());
        let serial = device
            .serial
            .filter(|s| validate_device_serial(s.trim()).is_ok());
        for channel in device.channels {
            if !(1..=MAX_CHANNEL_INDEX).contains(&channel.number)
                || !seen.insert((device.key.clone(), channel.number))
            {
                continue;
            }
            if cameras.len() == MAX_ACCOUNT_CAMERAS {
                return Err(VmsError::ResourceLimit(
                    "the account lists too many cameras".into(),
                ));
            }
            cameras.push(AccountCamera {
                key: AccountCameraKey {
                    device_key: device.key.clone(),
                    channel: channel.number,
                },
                channel_key: Some(channel.key)
                    .filter(|k| validate_account_key(k).is_ok())
                    .unwrap_or_default(),
                device_name: device_name.clone(),
                name: valid_name(&channel.name, || format!("Camera {}", channel.number)),
                kind: device.kind,
                serial: serial.clone(),
                ownership: device.ownership,
                access: channel.access,
                online: channel.online,
                route: route.clone(),
                local_route: local_route.clone(),
                first_seen_at: now,
                last_seen_at: now,
                missing_since: None,
                channel_id: None,
            });
        }
    }
    Ok(cameras)
}

fn valid_name(name: &str, fallback: impl FnOnce() -> String) -> String {
    let name = name.trim();
    if validate_name(name).is_ok() {
        name.to_string()
    } else {
        fallback()
    }
}

/// Imports one listed camera that has a route, inside a [`Database::write`]: the camera it
/// was imported as before; a camera of the device this account's import created; the same
/// device by serial number (the account becomes another source of its camera); or a new
/// device with no password and unchecked video.
pub(super) fn import_camera(
    db: &Database,
    account: &VendorAccount,
    site: &SiteId,
    camera: &AccountCamera,
) -> VmsResult<AccountImportOutcome> {
    let Some(route) = &camera.route else {
        return Ok(AccountImportOutcome::NeedsCameraAccess);
    };
    let listed = db.account_cameras(&account.id)?;
    let channel_of = |c: &AccountCamera| c.channel_id.as_ref().and_then(|id| db.channel(id).ok());
    if let Some(channel) = listed
        .iter()
        .find(|c| c.key == camera.key)
        .and_then(channel_of)
    {
        return Ok(AccountImportOutcome::AlreadyAdded {
            channel: channel.id,
        });
    }
    let imported_device = listed
        .iter()
        .filter(|c| c.key.device_key == camera.key.device_key)
        .filter_map(channel_of)
        .find_map(|c| db.device(&c.device_id).ok());
    let device = match imported_device {
        Some(device) => device,
        None => {
            let serial = camera
                .serial
                .clone()
                .or_else(|| route.vendor.uses_serial().then(|| route.host.clone()));
            let catalog = db.devices(None)?;
            let same_serial = |d: &Device| {
                account.provider.device_vendors().contains(&d.vendor)
                    && serial.as_deref().is_some_and(|s| {
                        d.serial
                            .as_deref()
                            .is_some_and(|x| x.trim().eq_ignore_ascii_case(s))
                            || (d.vendor.uses_serial() && d.host.trim().eq_ignore_ascii_case(s))
                    })
            };
            if let Some(existing) = catalog.iter().find(|d| same_serial(d)) {
                return link_existing(db, account, site, camera, existing);
            }
            let mut device =
                Device::new(site.clone(), &camera.device_name, route.vendor, &route.host);
            device.kind = camera.kind;
            device.serial = serial;
            normalize_ports(&mut device);
            device.validate()?;
            if catalog.iter().any(|d| {
                d.host.trim().eq_ignore_ascii_case(device.host.trim())
                    && d.http_port == device.http_port
            }) {
                return Ok(AccountImportOutcome::NeedsReview);
            }
            db.upsert_device(&device)?;
            let evidence = format!(
                "Listed by a {} account; video not checked",
                account.provider.label()
            );
            db.replace_capabilities_in(
                &device.id,
                &CapabilitySet::new(vec![CapabilityRecord::new(
                    CapabilityKind::LiveView,
                    CapabilityStatus::Unknown,
                    evidence,
                    Utc::now(),
                )]),
            )?;
            device
        }
    };
    if device.site_id != *site {
        return Ok(AccountImportOutcome::NeedsReview);
    }
    if let Some(existing) = db
        .channels(&device.id)?
        .into_iter()
        .find(|c| c.index == camera.key.channel)
    {
        db.link_account_camera(&account.id, &camera.key, &existing.id)?;
        return Ok(AccountImportOutcome::AlreadyAdded {
            channel: existing.id,
        });
    }
    let channel = Channel::new(device.id.clone(), camera.key.channel, &camera.name)?;
    db.upsert_channel(&channel)?;
    db.link_account_camera(&account.id, &camera.key, &channel.id)?;
    Ok(AccountImportOutcome::Saved {
        channel: channel.id,
    })
}

/// The camera's device is already in the catalog by serial number: link the account to
/// its camera with the same channel number when the device is at `site`.
fn link_existing(
    db: &Database,
    account: &VendorAccount,
    site: &SiteId,
    camera: &AccountCamera,
    existing: &Device,
) -> VmsResult<AccountImportOutcome> {
    let channel = db
        .channels(&existing.id)?
        .into_iter()
        .find(|c| c.index == camera.key.channel);
    match channel {
        Some(channel) if existing.site_id == *site => {
            db.link_account_camera(&account.id, &camera.key, &channel.id)?;
            Ok(AccountImportOutcome::AlreadyAdded {
                channel: channel.id,
            })
        }
        _ => Ok(AccountImportOutcome::NeedsReview),
    }
}
