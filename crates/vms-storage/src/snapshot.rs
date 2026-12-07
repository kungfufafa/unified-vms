use crate::{Database, StoredUser};
use std::collections::BTreeMap;
use vms_domain::{
    Area, CameraGroup, CapabilityRecord, Channel, Device, DeviceId, Grant, SavedLayout, Site,
    VmsResult,
};

/// Everything a setup file can carry, read in one transaction so the parts agree.
///
/// It holds every row as stored, including each device's `credential_ref`, personal layouts
/// and every account's "Last view"; the exporter decides what leaves the computer. Lists
/// come in a fixed order, so the same setup always gives the same snapshot. Debug output
/// hides password hashes.
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// Schema version of the database it was read from.
    pub schema_version: i64,
    /// Every site, by sort order and name.
    pub sites: Vec<Site>,
    /// Every area, by site, sort order and name.
    pub areas: Vec<Area>,
    /// Every device, by name, with its credential reference, clock offset and last check.
    pub devices: Vec<Device>,
    /// Every camera, by device and channel number.
    pub channels: Vec<Channel>,
    /// Capability records of each device (an empty list when it has none).
    pub capabilities: BTreeMap<DeviceId, Vec<CapabilityRecord>>,
    /// Every camera group with its members in order.
    pub groups: Vec<CameraGroup>,
    /// Every layout with its owner and slots: shared, personal and "Last view" ones.
    pub layouts: Vec<SavedLayout>,
    /// Every account with its password hash, by username.
    pub users: Vec<StoredUser>,
    /// Grants of every account; each names its account in `user_id`.
    pub grants: Vec<Grant>,
}

impl Database {
    /// Reads the whole setup in one read transaction.
    ///
    /// Opens its own transaction, so it can't run inside [`Database::write`].
    pub fn snapshot(&self) -> VmsResult<Snapshot> {
        self.read(|db| {
            let devices = db.devices(None)?;
            let capabilities = devices
                .iter()
                .map(|d| Ok((d.id.clone(), db.capabilities(&d.id)?.records().to_vec())))
                .collect::<VmsResult<_>>()?;
            Ok(Snapshot {
                schema_version: db.schema_version()?,
                sites: db.sites()?,
                areas: db.all_areas()?,
                channels: db.all_channels()?,
                devices,
                capabilities,
                groups: db.groups()?,
                layouts: db.layouts()?,
                users: db.users()?,
                grants: db.all_grants()?,
            })
        })
    }
}
