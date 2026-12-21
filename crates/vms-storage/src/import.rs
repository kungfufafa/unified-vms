//! Bringing a setup from another computer in: what the file holds, the plan the preview
//! shows, and what applying it did.

use crate::{Database, NewAuditEvent};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use vms_domain::{
    Area, AreaId, CameraGroup, CapabilityRecord, Channel, ChannelId, Device, DeviceId, Grant,
    GroupId, LayoutId, Role, SavedLayout, Site, SiteId, User, UserId, Vendor, VmsError, VmsResult,
};

/// Error text when the setup here changed between planning and applying an import.
const SETUP_CHANGED: &str = "this computer's setup changed; open the file again";
/// Error text when a first-run import finds that an account appeared in the meantime.
const ACCOUNT_CREATED: &str = "an account was created meanwhile; sign in and import again";

/// A setup to import, as domain values the app has already checked (domain validators,
/// limits, unique ids, password hashes). Rows refer to each other by their ids in the file;
/// a reference to anything the file doesn't hold resolves to nothing, even when a row here
/// has that id.
///
/// Storage never takes a device's `credential_ref`, `clock_offset_ms` or `last_probed_at`
/// from here: see [`ImportInput::with_password`] and [`PasswordPlan`]. Ids must be UUIDs in
/// the form `vms_domain` ids parse to (lowercase, hyphenated), each listed once.
///
/// [`Database::plan_import`] and [`Database::apply_import`] must get the same input,
/// options included: plan again whenever an option changes.
#[derive(Debug, Clone, Default)]
pub struct ImportInput {
    /// Sites of the file.
    pub sites: Vec<Site>,
    /// Areas of the file, in any order (parents need not come first).
    pub areas: Vec<Area>,
    /// Devices of the file.
    pub devices: Vec<Device>,
    /// Cameras of the file. A blank name keeps the name of the camera here, or becomes
    /// "Camera {n}" for a new one.
    pub channels: Vec<Channel>,
    /// Capability records of each device in the file. A device that is created or updated
    /// ends up with exactly these records (none when it has no entry).
    pub capabilities: BTreeMap<DeviceId, Vec<CapabilityRecord>>,
    /// Camera groups of the file.
    pub groups: Vec<CameraGroup>,
    /// Layouts of the file, shared and personal. "Last view" layouts are never imported.
    pub layouts: Vec<SavedLayout>,
    /// Accounts to import. `None` leaves accounts alone, and personal layouts are skipped.
    pub users: Option<Vec<ImportUser>>,
    /// Devices whose password from the file the app saves in the keyring under
    /// `CredentialRef::for_device(id)` before [`Database::apply_import`]. An import never
    /// changes a device's id, so these file ids are also the ids after the import.
    ///
    /// Only [`DevicePlan::password`] depends on this set, never a decision, so the app can
    /// plan once to see which devices are new or matched, choose the set, and plan again.
    /// It then writes keyring entries for exactly the devices planned as
    /// [`PasswordPlan::FromFile`]; ids of skipped devices or of devices not in the file are
    /// ignored. A matched device that moves ([`DeviceChange::moves`]) loses its local
    /// password unless it is in this set.
    pub with_password: HashSet<DeviceId>,
    /// Merge a file site into a local site with the same name (letter case ignored) and
    /// another id, instead of adding it as "{name} (2)". The local site keeps its name and
    /// takes the file's time zone.
    pub merge_sites_by_name: bool,
    /// First-run import: [`Database::apply_import`] refuses once any account exists.
    pub require_no_users: bool,
}

/// An account from a setup file. Debug output hides the password hash.
#[derive(Clone)]
pub struct ImportUser {
    /// The account as the file has it; a new account keeps its id.
    pub user: User,
    /// Argon2id PHC string, already checked by the app (`vms_security::check_password_hash`).
    /// Storage only checks that it is an Argon2 PHC string.
    pub password_hash: String,
    /// The account's grants; each must name the account in `user_id`. Grants over
    /// everything (`Scope::Global`) are never imported.
    pub grants: Vec<Grant>,
}

impl fmt::Debug for ImportUser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportUser")
            .field("user", &self.user)
            .field("password_hash", &"***")
            .field("grants", &self.grants)
            .finish()
    }
}

/// What an import does, row by row, for the preview. Rows of each list are in the file's
/// order.
///
/// [`Database::plan_import`] makes it. Hand it unchanged to [`Database::apply_import`], which
/// plans again inside its transaction (keeping the ids this plan made up) and refuses when
/// the result differs in any way.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ImportPlan {
    /// One row per site of the file.
    pub sites: Vec<SitePlan>,
    /// One row per area of the file.
    pub areas: Vec<PlanRow<AreaId>>,
    /// One row per device of the file.
    pub devices: Vec<DevicePlan>,
    /// One row per camera of the file.
    pub channels: Vec<PlanRow<ChannelId>>,
    /// One row per account of the file; empty when [`ImportInput::users`] is `None`.
    pub users: Vec<UserPlan>,
    /// One row per camera group of the file.
    pub groups: Vec<PlanRow<GroupId>>,
    /// One row per layout of the file.
    pub layouts: Vec<PlanRow<LayoutId>>,
    /// File id -> id after the import, for every row that isn't skipped.
    pub ids: IdMap,
    /// References in imported rows that point at nothing imported; they are left out.
    pub dropped: DroppedRefs,
}

impl ImportPlan {
    /// The import in numbers; [`Database::apply_import`] returns the same.
    pub fn stats(&self) -> ImportStats {
        fn count<'a, Id: 'a, U: 'a>(rows: impl Iterator<Item = &'a Decision<Id, U>>) -> Counts {
            rows.fold(Counts::default(), |mut c, d| {
                match d {
                    Decision::Create { .. } => c.created += 1,
                    Decision::Update { .. } => c.updated += 1,
                    Decision::Skip { .. } => c.skipped += 1,
                }
                c
            })
        }
        ImportStats {
            sites: count(self.sites.iter().map(|r| &r.decision)),
            areas: count(self.areas.iter().map(|r| &r.decision)),
            devices: count(self.devices.iter().map(|r| &r.decision)),
            channels: count(self.channels.iter().map(|r| &r.decision)),
            users: count(self.users.iter().map(|r| &r.decision)),
            groups: count(self.groups.iter().map(|r| &r.decision)),
            layouts: count(self.layouts.iter().map(|r| &r.decision)),
            grants: self.users.iter().map(|u| u.grants).sum(),
            dropped: self.dropped,
            dropped_passwords: self
                .devices
                .iter()
                .filter(|d| d.password == PasswordPlan::DropLocal)
                .filter_map(|d| d.decision.final_id().cloned())
                .collect(),
        }
    }
}

/// What happens to one row of the file.
///
/// `U` is what an update changes, where the preview shows it (sites and devices); `()`
/// elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision<Id, U = ()> {
    /// Added with `id`: the file's id, or a new one when that id belongs to an unrelated
    /// row here.
    Create { id: Id },
    /// Overwrites the local row `local_id`.
    Update { local_id: Id, change: U },
    /// Left out.
    Skip { reason: SkipReason },
}

impl<Id, U> Decision<Id, U> {
    /// The row's id after the import, or `None` when it is skipped.
    pub fn final_id(&self) -> Option<&Id> {
        match self {
            Self::Create { id } => Some(id),
            Self::Update { local_id, .. } => Some(local_id),
            Self::Skip { .. } => None,
        }
    }
}

/// Why a row of the file is left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SkipReason {
    /// Another device already uses this address (host, letter case ignored, and web port):
    /// a local device with another id, or a device listed earlier in the file. `name` is
    /// that device's name.
    Conflict { name: String },
    /// The account already exists here (same id, or same username in any letter case) and
    /// stays as it is: role, password, grants and personal layouts.
    Kept { local_id: UserId },
    /// It belongs to a site, device, parent area or account that isn't imported.
    MissingReference,
    /// The file lists it twice: the same channel number of a device, or the same username.
    Duplicate,
    /// A "Last view" layout; each account's last view stays on its own computer.
    LastView,
    /// A personal layout whose owner isn't imported as a new account.
    OwnerNotImported,
    /// An area whose parents go round in a loop, or whose parent is in another site.
    InvalidParent,
}

/// A value before and after the import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change<T> {
    /// The value here now.
    pub old: T,
    /// The value after the import.
    pub new: T,
}

impl<T: PartialEq> Change<T> {
    /// Whether the import changes the value.
    pub fn is_changed(&self) -> bool {
        self.old != self.new
    }
}

/// One row of the file that has nothing more to show than its decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanRow<Id> {
    /// The row's id in the file.
    pub file_id: Id,
    /// The row's name in the file, for the preview.
    pub name: String,
    /// What the import does with the row.
    pub decision: Decision<Id>,
}

/// A site of the file.
#[derive(Debug, Clone, PartialEq)]
pub struct SitePlan {
    /// The site's id in the file.
    pub file_id: SiteId,
    /// Its name in the file.
    pub file_name: String,
    /// Its name after the import: `file_name`, or `file_name` with " (2)", " (3)", ...
    /// added when another site already has that name (letter case ignored). A site merged
    /// into a local one keeps the local name, which can differ in letter case.
    pub name: String,
    /// `Create` with the file's id, or `Update` of the local site with the file's id or,
    /// when merging, with the same name. Sites are never skipped.
    pub decision: Decision<SiteId, SiteChange>,
    /// A local site with another id and the same name (letter case ignored), which
    /// [`ImportInput::merge_sites_by_name`] merges this one into. The preview offers the
    /// merge option when any site has one.
    pub same_name: Option<SiteId>,
}

impl SitePlan {
    /// Whether the site ends up with another name than the file's ("Shop" -> "Shop (2)").
    pub fn is_renamed(&self) -> bool {
        self.name != self.file_name
    }
}

/// What an update changes on a local site. Its sort order stays as it is here.
#[derive(Debug, Clone, PartialEq)]
pub struct SiteChange {
    /// Its name, which becomes [`SitePlan::name`]; never changes on a merge.
    pub name: Change<String>,
    /// Its IANA time zone, which becomes the file's.
    pub timezone: Change<String>,
    /// Its latitude, taking the file's value when set.
    pub latitude: Change<Option<f64>>,
    /// Its longitude, taking the file's value when set.
    pub longitude: Change<Option<f64>>,
}

/// A device of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevicePlan {
    /// The device's id in the file, which it keeps: devices are never given a new id, so
    /// this is also its id after the import (unless it is skipped).
    pub file_id: DeviceId,
    /// Its name in the file.
    pub name: String,
    /// Its address in the file, which a created or updated device gets.
    pub address: DeviceAddress,
    /// `Create` with the file's id, `Update` of the local device with that id, or `Skip`
    /// with [`SkipReason::Conflict`] or [`SkipReason::MissingReference`].
    pub decision: Decision<DeviceId, DeviceChange>,
    /// What the device's saved password is after the import.
    pub password: PasswordPlan,
}

/// What an update changes on a local device. Kind, model, firmware, serial and time zone
/// also come from the file; the clock offset and the time of the last check stay as they
/// are here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceChange {
    /// Its name.
    pub name: Change<String>,
    /// Its site, as ids after the import.
    pub site: Change<SiteId>,
    /// Where it is reached; a move ([`DeviceChange::moves`]) drops the local password
    /// ([`PasswordPlan`]).
    pub address: Change<DeviceAddress>,
    /// The local device has a saved password (a credential reference).
    pub local_password: bool,
}

impl DeviceChange {
    /// Whether the device is reached another way after the import
    /// ([`DeviceAddress::same_as`]). Letter case of the host, and the web port an EZVIZ
    /// camera saved before its video port stood in for it, don't count.
    pub fn moves(&self) -> bool {
        !self.address.old.same_as(&self.address.new)
    }
}

/// Where a device is reached. A saved password stays with a device only while it is
/// reached the same way ([`DeviceAddress::same_as`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceAddress {
    /// The brand, which decides how the device is spoken to.
    pub vendor: Vendor,
    /// Host name or IP address.
    pub host: String,
    /// Web (HTTP or HTTPS) port.
    pub http_port: u16,
    /// Video (RTSP) port.
    pub rtsp_port: u16,
    /// Whether the web API is reached over HTTPS.
    pub https: bool,
}

impl DeviceAddress {
    /// The address of `device`.
    pub fn of(device: &Device) -> Self {
        Self {
            vendor: device.vendor,
            host: device.host.clone(),
            http_port: device.http_port,
            rtsp_port: device.rtsp_port,
            https: device.https,
        }
    }

    /// Whether both reach a device the same way: the same brand, host (surrounding space
    /// and letter case ignored), web port, video port and HTTPS. An EZVIZ camera has no web
    /// port of its own: its video port stands in for it, also for cameras saved before the
    /// app stored it that way.
    pub fn same_as(&self, other: &Self) -> bool {
        self.vendor == other.vendor
            && self.host.trim().eq_ignore_ascii_case(other.host.trim())
            && self.web_port() == other.web_port()
            && self.rtsp_port == other.rtsp_port
            && self.https == other.https
    }

    /// The port that identifies the device at its host.
    fn web_port(&self) -> u16 {
        if self.vendor == Vendor::Ezviz {
            self.rtsp_port
        } else {
            self.http_port
        }
    }
}

/// A device's saved password after the import. The file's `credential_ref` is never used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PasswordPlan {
    /// No saved password (the device needs its password entered again), or the device is
    /// skipped.
    None,
    /// `CredentialRef::for_device(id)`: the password the app saves from the file before
    /// applying ([`ImportInput::with_password`]). It replaces a password saved here.
    FromFile,
    /// The device keeps the credential reference it has here, since its address doesn't
    /// change.
    KeepLocal,
    /// The password saved here is dropped because the address changes, so it is never
    /// sent to the new address. The app deletes it from the keyring once the import has
    /// committed ([`ImportStats::dropped_passwords`]).
    DropLocal,
}

/// An account of the file, with what the preview lists about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserPlan {
    /// The account's id in the file, which a new account keeps.
    pub file_id: UserId,
    /// Its username in the file.
    pub username: String,
    /// Its display name in the file.
    pub display_name: String,
    /// Its role in the file, which a new account gets.
    pub role: Role,
    /// Whether the file has it disabled.
    pub disabled: bool,
    /// `Create`, or `Skip` with [`SkipReason::Kept`] or [`SkipReason::Duplicate`].
    pub decision: Decision<UserId>,
    /// Grants the new account gets; 0 when it isn't created.
    pub grants: usize,
}

/// File id -> id after the import, per kind of row. Skipped rows have no entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdMap {
    /// Created sites keep their id; updated and merged ones map to the local site.
    pub sites: BTreeMap<SiteId, SiteId>,
    /// Areas whose id belongs to an area of another site here get a new id.
    pub areas: BTreeMap<AreaId, AreaId>,
    /// Always the identity: devices keep their id.
    pub devices: BTreeMap<DeviceId, DeviceId>,
    /// Cameras map to the camera here with the same device and number, or get a new id
    /// when theirs belongs to another camera here.
    pub channels: BTreeMap<ChannelId, ChannelId>,
    /// New accounts, and the local accounts kept in place of file accounts.
    pub users: BTreeMap<UserId, UserId>,
    /// Groups whose id belongs to a group of another site here get a new id.
    pub groups: BTreeMap<GroupId, GroupId>,
    /// Layouts whose id belongs to a layout of another owner, or to a "Last view", get a
    /// new id.
    pub layouts: BTreeMap<LayoutId, LayoutId>,
}

/// References the import leaves out because what they point at isn't imported. Only
/// imported rows count; references of skipped rows go with them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedRefs {
    /// Cameras placed in an area that isn't imported; they get no area.
    pub channel_areas: usize,
    /// Group members whose camera isn't imported.
    pub group_members: usize,
    /// Layout tiles whose camera isn't imported; the tile is left empty.
    pub layout_slots: usize,
    /// Grants of new accounts whose site or camera isn't imported, or that name another
    /// account.
    pub grants: usize,
    /// Grants over everything (`Scope::Global`), which an import never gives.
    pub global_grants: usize,
    /// Capability lists of devices that aren't imported.
    pub capabilities: usize,
}

/// How many rows of one kind an import adds, updates and leaves out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    /// Rows added.
    pub created: usize,
    /// Local rows overwritten.
    pub updated: usize,
    /// Rows left out.
    pub skipped: usize,
}

/// What an import did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportStats {
    /// Sites; merged sites count as updated.
    pub sites: Counts,
    /// Areas.
    pub areas: Counts,
    /// Devices.
    pub devices: Counts,
    /// Cameras.
    pub channels: Counts,
    /// Accounts; kept accounts count as skipped.
    pub users: Counts,
    /// Camera groups.
    pub groups: Counts,
    /// Layouts.
    pub layouts: Counts,
    /// Grants given to new accounts.
    pub grants: usize,
    /// References left out.
    pub dropped: DroppedRefs,
    /// Devices whose saved password was dropped because their address changed. After the
    /// import commits, the app deletes `CredentialRef::for_device(id)` of each from the
    /// keyring.
    pub dropped_passwords: Vec<DeviceId>,
}

impl Database {
    /// Works out what importing `input` would do here, without writing anything.
    ///
    /// Matching, briefly: rows match local rows by id. A site whose name is taken gets
    /// " (2)", " (3)", ... or merges ([`ImportInput::merge_sites_by_name`]); a device whose
    /// address another device uses is skipped; a channel matches by device and channel
    /// number; groups, layouts and areas whose id is taken by an unrelated row get a new id;
    /// accounts that exist are kept as they are; personal layouts come only with new
    /// accounts; "Last view" layouts and grants over everything never come in. References
    /// resolve only through the file's own rows.
    ///
    /// Errors: `Validation` when the input breaks the domain rules, has an id that isn't a
    /// UUID or lists an id twice, or has a password hash that isn't an Argon2 PHC string.
    /// Opens its own transaction, so it can't run inside [`Database::write`].
    pub fn plan_import(&self, input: &ImportInput) -> VmsResult<ImportPlan> {
        self.read(|db| db.plan_in(input, None).map(|planned| planned.plan))
    }

    /// Imports `input` as `plan` says, in one write transaction, and appends `audit` to the
    /// audit log in the same transaction.
    ///
    /// Inside the transaction it first checks [`ImportInput::require_no_users`], then plans
    /// again (keeping the ids `plan` made up) and refuses unless the result equals `plan`,
    /// so nothing the preview didn't show can happen. On any error nothing is written.
    ///
    /// Errors: `Validation("an account was created meanwhile; sign in and import again")`,
    /// `Validation("this computer's setup changed; open the file again")`, the errors of
    /// [`Database::plan_import`], and storage errors. Opens its own transaction, so it
    /// can't run inside [`Database::write`].
    pub fn apply_import(
        &self,
        input: &ImportInput,
        plan: &ImportPlan,
        audit: &NewAuditEvent,
    ) -> VmsResult<ImportStats> {
        self.write(|db| {
            if input.require_no_users && db.user_count()? != 0 {
                return Err(VmsError::Validation(ACCOUNT_CREATED.into()));
            }
            let planned = db.plan_in(input, Some(plan))?;
            if planned.plan != *plan {
                return Err(VmsError::Validation(SETUP_CHANGED.into()));
            }
            planned.work.apply(db)?;
            db.append_audit_in(audit)?;
            Ok(planned.plan.stats())
        })
    }
}
