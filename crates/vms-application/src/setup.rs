//! Setup files: moving a setup to another computer.
//!
//! [`AppService::export_setup`] writes the sites, areas, devices, cameras, capability
//! evidence, camera groups and shared layouts into JSON sealed with a passphrase
//! (`vms_security::setup_crypto`). A system owner may add the saved device passwords, and
//! the accounts with their password hashes, grants and personal layouts. Paths, audit
//! events, export jobs, settings and each account's "Last view" never go in, and nothing is
//! written to disk here: the caller saves the returned bytes.
//!
//! [`AppService::open_setup`] decrypts a file, checks it against the limits below and the
//! domain rules, and works out what importing it would do here ([`OpenedSetup::preview`])
//! without writing anything. [`AppService::import_setup`] then imports it as previewed:
//! device passwords go to the OS password store first, everything else follows in one
//! database transaction, and the password store is put back as it was if that fails.
//!
//! A file is only ever read through the wire types of this module, never straight into
//! domain types, and every value goes through the domain's checks. Problems with a file are
//! reported with fixed texts that never repeat what it holds. Device passwords and password
//! hashes never reach the database (except the hashes of imported accounts), logs, audit
//! details, error messages or Debug output.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::io::{self, Write};
use std::marker::PhantomData;

use chrono::{DateTime, Utc};
use serde::de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use vms_domain::*;
use vms_security::{
    DeviceCredential, SecretString, canonical_passphrase, check_password_hash, open_setup_file,
    redact_text, setup_crypto, validate_setup_passphrase, verify_password,
};
use vms_storage::{
    AuditOutcome, Counts, Decision, DeviceAddress, DevicePlan, ImportInput, ImportPlan,
    ImportStats, ImportUser, NewAuditEvent, PasswordPlan, PlanRow, SkipReason, Snapshot,
};
use zeroize::Zeroizing;

use crate::devices::normalize_ports;
use crate::{AppService, store_error};

/// Largest setup file accepted, in bytes. Check a file's size before reading it whole.
pub const MAX_SETUP_FILE_BYTES: usize = 32 * 1024 * 1024;

/// The file's `format` member.
const FORMAT: &str = "unified-vms-setup";
/// Version of the JSON this build writes and reads.
const VERSION: u32 = 1;
/// The app version written into files.
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Most sites, devices, accounts, groups, layouts, device passwords and capability lists
/// in a file.
const MAX_ROWS: usize = 1000;
/// Most cameras, and most areas, in a file.
const MAX_CHANNELS: usize = 16_384;
/// Most cameras in one group.
const MAX_MEMBERS: usize = 1024;
/// Most capability records of one device: each kind, for the device and for each camera.
const MAX_RECORDS: usize = CapabilityKind::ALL.len() * (MAX_CHANNEL_INDEX as usize + 1);
/// Most grants of one account.
const MAX_GRANTS: usize = 16_384;
/// Most tiles of a layout.
const MAX_SLOTS: usize = 9;
/// Longest text value, in characters (names have their own, shorter limit).
const MAX_TEXT_CHARS: usize = 256;
/// Longest capability evidence, in bytes.
const MAX_EVIDENCE_BYTES: usize = 1024;
/// Longest device username, in characters.
const MAX_DEVICE_USERNAME_CHARS: usize = 64;
/// Longest device password, in bytes.
const MAX_DEVICE_PASSWORD_BYTES: usize = 1024;

/// Argon2id parameters of the files unit tests seal: the export ones cost 64 MiB a time.
const TEST_KDF: setup_crypto::KdfParams = setup_crypto::KdfParams {
    m_cost_kib: 64,
    t_cost: 1,
    p_cost: 1,
};

const WRONG_ACCOUNT_PASSWORD: &str = "your account password is wrong";
const OWNER_ONLY: &str = "only the system owner can export passwords or accounts";
const NEWER: &str = "This file was made by a newer version of Unified VMS";
const TOO_LARGE: &str = "This file is too large to be a setup file";
const PROOF_NEEDED: &str =
    "enter the username and password of an administrator account from the file";
const NO_LASTING_STORE: &str = "this computer can't store device passwords";
const SETUP_CHANGED: &str = "this computer's setup changed; open the file again";
const ACCOUNT_CREATED: &str = "an account was created meanwhile; sign in and import again";

/// What an export includes besides the setup itself. Each needs the system-owner role.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportOptions {
    /// Include the saved device passwords.
    pub include_passwords: bool,
    /// Include the accounts, with their password hashes, grants and personal layouts.
    pub include_users: bool,
}

/// How many rows of each kind a setup file holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupCounts {
    /// Sites.
    pub sites: usize,
    /// Areas.
    pub areas: usize,
    /// Devices.
    pub devices: usize,
    /// Cameras.
    pub channels: usize,
    /// Camera groups.
    pub groups: usize,
    /// Layouts: the shared ones, and the personal ones of the accounts in the file.
    pub layouts: usize,
    /// Devices whose password is in the file.
    pub passwords: usize,
    /// Accounts.
    pub users: usize,
}

/// A device, by id and name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRow {
    /// Its id, which is the same in the file and here.
    pub id: DeviceId,
    /// Its name.
    pub name: String,
}

/// A finished export. Nothing is written to disk: the caller saves `bytes`.
pub struct ExportResult {
    /// The encrypted setup file.
    pub bytes: Vec<u8>,
    /// What the file holds.
    pub counts: SetupCounts,
    /// The first 16 hex digits of the SHA-256 of `bytes`. Opening the file shows the same
    /// ([`SetupSummary::sha256_prefix`]), so people can tell they have the right file.
    pub sha256_prefix: String,
    /// With passwords included: the devices that went without one, because none could be
    /// read here (none saved, the entry is gone, or the password store failed) or it is
    /// longer than a file holds. Their password must be entered after an import. Generic
    /// RTSP devices without a password aren't listed.
    pub missing_passwords: Vec<DeviceRow>,
}

impl fmt::Debug for ExportResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExportResult")
            .field("bytes", &self.bytes.len())
            .field("counts", &self.counts)
            .field("sha256_prefix", &self.sha256_prefix)
            .field("missing_passwords", &self.missing_passwords)
            .finish()
    }
}

/// What a setup file says about itself, for the top of the preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupSummary {
    /// When it was exported.
    pub exported_at: DateTime<Utc>,
    /// The version of Unified VMS that exported it.
    pub app_version: String,
    /// What it holds: "Device passwords included for {passwords} of {devices} devices".
    pub counts: SetupCounts,
    /// Whether the exporter included device passwords.
    pub includes_passwords: bool,
    /// Whether the exporter included accounts.
    pub includes_users: bool,
    /// The first 16 hex digits of the file's SHA-256, as the export showed them.
    pub sha256_prefix: String,
    /// Usernames of the enabled administrators and system owners in the file: the accounts
    /// a first-run import can sign in with.
    pub admin_usernames: Vec<String>,
}

/// What importing an opened file does here, worked out when it was opened with sites kept
/// apart, saved passwords kept and the file's accounts included (which only matters when
/// the import includes them). The import itself is checked against this preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupPreview {
    /// Rows created, updated and skipped per kind, grants the new accounts get, references
    /// left out, and devices whose saved password is dropped.
    pub stats: ImportStats,
    /// Rows left out, with why. Accounts that already exist here are in `accounts`.
    pub skipped: Vec<SkippedRow>,
    /// Sites of the file whose name a site here already has (letter case ignored). They
    /// are added under a new name, or merged with [`ImportOptions::merge_sites_by_name`].
    pub site_collisions: Vec<SiteCollision>,
    /// Devices here whose address the file changes.
    pub address_changes: Vec<AddressChange>,
    /// Devices here with a saved password whose address stays and which the file has a
    /// password for: [`ImportOptions::replace_saved_passwords`] gives them the file's.
    pub replaceable_passwords: Vec<DeviceRow>,
    /// The accounts in the file.
    pub accounts: Vec<AccountRow>,
}

impl SetupPreview {
    /// Whether the import as previewed changes anything already here: it updates rows here
    /// or drops a saved password. Merging sites and replacing saved passwords change more.
    pub fn overwrites(&self) -> bool {
        let s = &self.stats;
        [s.sites, s.areas, s.devices, s.channels, s.groups, s.layouts]
            .iter()
            .any(|c| c.updated > 0)
            || !s.dropped_passwords.is_empty()
    }
}

/// A site of the file whose name a site here already has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteCollision {
    /// Its name in the file.
    pub file_name: String,
    /// The site here with that name.
    pub local_id: SiteId,
    /// That site's name, which can differ in letter case.
    pub local_name: String,
    /// The name it is added under when it isn't merged, such as "Shop (2)".
    pub new_name: String,
}

/// A device here that the file moves to another address. Shown as "{name}: {old} → {new}".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressChange {
    /// The device.
    pub id: DeviceId,
    /// Its name in the file.
    pub name: String,
    /// Its address here.
    pub old: DeviceAddress,
    /// Its address in the file.
    pub new: DeviceAddress,
    /// Its password afterwards: the file's (`FromFile`), or none (`DropLocal` or `None`),
    /// when it must be entered again. A saved password never goes to the new address.
    pub password: PasswordPlan,
}

impl fmt::Display for AddressChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {} → {}",
            self.name,
            Address(&self.old, &self.new),
            Address(&self.new, &self.old)
        )
    }
}

/// An address in an address change: host and web port, plus what else differs from the
/// other side.
struct Address<'a>(&'a DeviceAddress, &'a DeviceAddress);

impl fmt::Display for Address<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (this, other) = (self.0, self.1);
        if this.host.contains(':') {
            write!(f, "[{}]:{}", this.host, this.http_port)?;
        } else {
            write!(f, "{}:{}", this.host, this.http_port)?;
        }
        if this.rtsp_port != other.rtsp_port {
            write!(f, ", video port {}", this.rtsp_port)?;
        }
        if this.https != other.https {
            f.write_str(if this.https { ", HTTPS" } else { ", HTTP" })?;
        }
        if this.vendor != other.vendor {
            write!(f, ", {}", this.vendor.label())?;
        }
        Ok(())
    }
}

/// An account of the file, as the preview lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRow {
    /// Its username.
    pub username: String,
    /// Its display name.
    pub display_name: String,
    /// Its role in the file. Administrators and system owners can manage this computer.
    pub role: Role,
    /// Whether a system owner of the file would be created as an administrator, because
    /// the person importing isn't a system owner.
    pub demoted: bool,
    /// Whether the file has it disabled.
    pub disabled: bool,
    /// Grants it would get here.
    pub grants: usize,
    /// What importing accounts does with it.
    pub outcome: AccountOutcome,
}

/// What importing accounts does with an account of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AccountOutcome {
    /// It is created.
    New,
    /// An account with its id or username (letter case ignored) exists here and stays as
    /// it is: role, password, grants and personal layouts.
    Kept,
    /// The file lists its username twice; only the first is created.
    Duplicate,
}

/// The kinds of rows an import can leave out (sites always come in).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RowKind {
    /// An area of a site.
    Area,
    /// A device.
    Device,
    /// A camera.
    Camera,
    /// An account.
    Account,
    /// A camera group.
    Group,
    /// A layout.
    Layout,
}

/// A row of the file that the import leaves out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedRow {
    /// What it is.
    pub kind: RowKind,
    /// Its name (an account's username) in the file. A camera's name can be blank.
    pub name: String,
    /// Why it is left out.
    pub reason: SkipReason,
}

/// A site that ends up with another name than the file gives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenamedSite {
    /// Its name in the file.
    pub file_name: String,
    /// Its name here: numbered ("Shop (2)"), or the name of the site it merged into.
    pub name: String,
}

/// How to import an opened setup file.
#[derive(Debug, Clone, Default)]
pub struct ImportOptions {
    /// Create the file's accounts that don't exist here. Signed in, this needs
    /// ManageUsers; on a computer without accounts it needs `admin_proof`.
    pub import_users: bool,
    /// Merge each file site into the site here with the same name (letter case ignored)
    /// instead of adding it under a new name. The site here keeps its name and takes the
    /// file's time zone.
    pub merge_sites_by_name: bool,
    /// Give devices already here the file's password in place of the one saved here.
    pub replace_saved_passwords: bool,
    /// On a computer without accounts, when importing them: the username and password of
    /// an enabled administrator or system owner in the file, who is signed in afterwards.
    pub admin_proof: Option<(String, SecretString)>,
}

/// What an import did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportReport {
    /// Rows created, updated and skipped per kind, grants given, references left out, and
    /// devices whose saved password was dropped because their address changed.
    pub stats: ImportStats,
    /// Accounts created, as created.
    pub created_users: Vec<User>,
    /// Usernames of the file's accounts that already exist here and were left as they are.
    pub kept_users: Vec<String>,
    /// Usernames of system owners of the file created as administrators, because the person
    /// importing isn't a system owner.
    pub demoted_users: Vec<String>,
    /// Sites that ended up with another name than the file's.
    pub renamed_sites: Vec<RenamedSite>,
    /// Rows left out, with why (kept accounts are in `kept_users`).
    pub skipped: Vec<SkippedRow>,
    /// Devices whose password came from the file: the ones to check connections for.
    pub devices_with_file_password: Vec<DeviceId>,
    /// Devices imported without a password, which needs to be entered (Generic RTSP
    /// devices, which may not need one, aren't listed).
    pub devices_needing_password: Vec<DeviceRow>,
    /// The account a first-run import signed in.
    pub signed_in: Option<User>,
}

/// A decrypted and checked setup file with the preview of importing it here. Holds the
/// file's device passwords (wiped when dropped) and password hashes; Debug shows neither.
/// Keep it while the preview is shown and hand it to [`AppService::import_setup`]; only the
/// account that opened it (nobody, on a computer without accounts) can import it.
pub struct OpenedSetup {
    contents: Contents,
    /// Who opened it: `None` on a computer without accounts.
    opener: Option<UserId>,
    /// The input the preview was planned with, and its plan.
    shown: ImportInput,
    plan: ImportPlan,
    summary: SetupSummary,
    preview: SetupPreview,
}

impl OpenedSetup {
    /// What the file says about itself.
    pub fn summary(&self) -> &SetupSummary {
        &self.summary
    }

    /// What importing it does here.
    pub fn preview(&self) -> &SetupPreview {
        &self.preview
    }
}

impl fmt::Debug for OpenedSetup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenedSetup")
            .field("summary", &self.summary)
            .field("preview", &self.preview)
            .finish_non_exhaustive()
    }
}

impl AppService {
    /// Writes this computer's setup into an encrypted setup file and returns it; the caller
    /// saves the bytes. Runs Argon2 twice and reads the password store: call it off the UI
    /// thread.
    ///
    /// Requires ManageDevice, the signed-in account's own password (`account_password`;
    /// wrong is Validation("your account password is wrong")) and a passphrase that passes
    /// [`crate::validate_setup_passphrase`] in canonical form. Device passwords and
    /// accounts need the system-owner role (Validation("only the system owner can export
    /// passwords or accounts")). Each account's "Last view" never goes in, and personal
    /// layouts only with the accounts. A setup a file can't hold (more than the limits, or
    /// a row today's rules refuse) is refused with what to change. Audited as
    /// "setup.export", failures too.
    pub fn export_setup(
        &self,
        opts: ExportOptions,
        account_password: &str,
        passphrase: &str,
    ) -> VmsResult<ExportResult> {
        let user = self.authorize(Action::ManageDevice, &AccessTarget::global())?;
        let result = self.export_as(&user, opts, account_password, passphrase);
        let chosen = format!(
            "passwords={} users={}",
            opts.include_passwords, opts.include_users
        );
        let (outcome, detail) = match &result {
            Ok(r) => (
                AuditOutcome::Success,
                format!(
                    "{chosen} sites={} devices={} cameras={} groups={} layouts={} secrets={} \
                     accounts={} missing_passwords={} sha256={}",
                    r.counts.sites,
                    r.counts.devices,
                    r.counts.channels,
                    r.counts.groups,
                    r.counts.layouts,
                    r.counts.passwords,
                    r.counts.users,
                    r.missing_passwords.len(),
                    r.sha256_prefix
                ),
            ),
            Err(e) => (AuditOutcome::Failed, format!("{chosen} error={e}")),
        };
        self.audit(Some(&user), "setup.export", "system", outcome, &detail);
        result
    }

    fn export_as(
        &self,
        user: &User,
        opts: ExportOptions,
        account_password: &str,
        passphrase: &str,
    ) -> VmsResult<ExportResult> {
        if (opts.include_passwords || opts.include_users) && user.role != Role::SystemOwner {
            return Err(VmsError::Validation(OWNER_ONLY.into()));
        }
        let passphrase = Zeroizing::new(canonical_passphrase(passphrase));
        validate_setup_passphrase(&passphrase)?;
        let stored = self.db.lock().user_by_name(&user.username)?;
        let verified = stored
            .filter(|s| s.user.id == user.id)
            .is_some_and(|s| verify_password(account_password, &s.password_hash));
        if !verified {
            return Err(VmsError::Validation(WRONG_ACCOUNT_PASSWORD.into()));
        }
        let snapshot = self.db.lock().snapshot()?;
        let (credentials, missing_passwords) = if opts.include_passwords {
            self.exported_passwords(&snapshot.devices)
        } else {
            (Vec::new(), Vec::new())
        };
        let file = SetupFileDto::new(&snapshot, opts, credentials);
        check_size(&file)?;
        // Only write what an import takes, so every file this app writes can be imported.
        Contents::check(&file).map_err(unexportable)?;
        let json = to_json(&file)?;
        let bytes = seal(&passphrase, &json)?;
        Ok(ExportResult {
            counts: file.counts(),
            sha256_prefix: fingerprint(&bytes),
            bytes,
            missing_passwords,
        })
    }

    /// The saved password of each device that has one, read with no lock held, and the
    /// devices whose password can't be read or doesn't fit in a file.
    fn exported_passwords(&self, devices: &[Device]) -> (Vec<CredentialDto>, Vec<DeviceRow>) {
        let mut found = Vec::new();
        let mut missing = Vec::new();
        for device in devices {
            let exported = match self.saved_credential(device) {
                Ok(None) => continue,
                Ok(Some(credential)) => CredentialDto::new(&device.id, credential),
                Err(_) => None,
            };
            match exported {
                Some(dto) => found.push(dto),
                None => missing.push(DeviceRow {
                    id: device.id.clone(),
                    name: device.name.clone(),
                }),
            }
        }
        (found, missing)
    }

    /// Decrypts and checks a setup file, and works out what importing it would do here
    /// without writing anything. Runs Argon2: call it off the UI thread.
    ///
    /// Allowed on a computer without accounts (first run) and otherwise with ManageDevice.
    /// Errors: Validation("This file is too large to be a setup file") over
    /// [`MAX_SETUP_FILE_BYTES`]; the decryption errors (Validation("not a Unified VMS setup
    /// file"), Validation("wrong passphrase or damaged file"), a newer envelope version);
    /// Validation("This file was made by a newer version of Unified VMS"); and
    /// Validation("The setup file is damaged ({part})") for anything the file holds that
    /// breaks the format, the limits or the domain rules, never repeating it. Failures are
    /// audited as "setup.import" when someone is signed in.
    pub fn open_setup(&self, file: &[u8], passphrase: &str) -> VmsResult<OpenedSetup> {
        let opener = self.importer(false)?;
        let sha256 = (file.len() <= MAX_SETUP_FILE_BYTES).then(|| fingerprint(file));
        let result = match &sha256 {
            Some(sha256) => self.open_as(opener.as_ref(), file, passphrase, sha256),
            None => Err(VmsError::Validation(TOO_LARGE.into())),
        };
        if let (Err(e), Some(user)) = (&result, &opener) {
            let detail = format!(
                "step=open sha256={} error={e}",
                sha256.as_deref().unwrap_or("-")
            );
            self.audit(
                Some(user),
                "setup.import",
                "system",
                AuditOutcome::Failed,
                &detail,
            );
        }
        result
    }

    fn open_as(
        &self,
        opener: Option<&User>,
        file: &[u8],
        passphrase: &str,
        sha256: &str,
    ) -> VmsResult<OpenedSetup> {
        let json = open_setup_file(passphrase, file)?;
        let schema_here = self.db.lock().schema_version()?;
        let dto = read_file(&json, schema_here)?;
        drop(json);
        let contents = Contents::check(&dto).map_err(damaged)?;
        let choice = Choice {
            users: contents.has_users(),
            demote: demotes(opener),
            merge: false,
            replace: false,
            first_run: opener.is_none(),
        };
        let (shown, plan, sites_here) = {
            let db = self.db.lock();
            // Which devices are new or matched decides who takes the file's password; no
            // choice changes that, so planning without passwords first tells.
            let matched = db.plan_import(&contents.input(choice, &[]))?;
            let shown = contents.input(choice, &matched.devices);
            let plan = db.plan_import(&shown)?;
            (shown, plan, db.sites()?)
        };
        let summary = SetupSummary {
            exported_at: dto.exported_at,
            app_version: dto.app_version.clone(),
            counts: contents.counts(),
            includes_passwords: dto.includes_passwords,
            includes_users: dto.includes_users,
            sha256_prefix: sha256.to_string(),
            admin_usernames: contents.admin_usernames(),
        };
        let preview = contents.preview(&plan, &sites_here, choice.demote);
        Ok(OpenedSetup {
            contents,
            opener: opener.map(|u| u.id.clone()),
            shown,
            plan,
            summary,
            preview,
        })
    }

    /// Imports an opened setup file with `opts`, as its preview showed. Runs Argon2 for a
    /// first-run sign-in and writes to the password store: call it off the UI thread.
    ///
    /// On a computer without accounts (first run) no session is needed. Importing accounts
    /// there needs [`ImportOptions::admin_proof`] to match an enabled administrator or
    /// system owner in the file (else Validation("enter the username and password of an
    /// administrator account from the file")), checked before anything is written, who is
    /// signed in afterwards as [`AppService::login`] does; without accounts the computer
    /// stays without any. When an account appears meanwhile, nothing happens
    /// (Validation("an account was created meanwhile; sign in and import again")).
    /// Signed in, it needs ManageDevice, and ManageUsers to bring accounts; a person who
    /// isn't a system owner brings system owners as administrators. Only the account that
    /// opened the file can import it.
    ///
    /// Device passwords from the file are saved first, keyed by the device ids after the
    /// import: for new devices, devices here without one, devices whose address changes,
    /// and the others only with [`ImportOptions::replace_saved_passwords`]. A password
    /// store that loses passwords on restart refuses them (Validation("this computer can't
    /// store device passwords")). Everything else follows in one transaction with the
    /// "setup.import" audit row; when anything fails, the password store is put back as it
    /// was. When this computer changed since the file was opened, or someone else signed
    /// in, nothing happens (Validation("this computer's setup changed; open the file
    /// again")). Afterwards the saved passwords of devices whose address changed are
    /// deleted, and each new account is audited as "user.create". Failures are audited as
    /// "setup.import" when someone is signed in. Imports run one at a time, and never while
    /// a device is added, saved, edited or removed.
    pub fn import_setup(
        &self,
        opened: &OpenedSetup,
        opts: &ImportOptions,
    ) -> VmsResult<ImportReport> {
        let _one_at_a_time = self.device_passwords.lock();
        let with_users = opts.import_users && opened.contents.has_users();
        let importer = match self.importer(with_users) {
            // Opened on a computer without accounts, which has one now.
            Err(VmsError::Unauthenticated) if opened.opener.is_none() => {
                return Err(VmsError::Validation(ACCOUNT_CREATED.into()));
            }
            importer => importer?,
        };
        let result = self.import_as(importer.as_ref(), opened, opts);
        if let (Err(e), Some(user)) = (&result, &importer) {
            let detail = format!(
                "step=import sha256={} error={e}",
                opened.summary.sha256_prefix
            );
            self.audit(
                Some(user),
                "setup.import",
                "system",
                AuditOutcome::Failed,
                &detail,
            );
        }
        result
    }

    fn import_as(
        &self,
        importer: Option<&User>,
        opened: &OpenedSetup,
        opts: &ImportOptions,
    ) -> VmsResult<ImportReport> {
        // Who imports decided what the preview showed (a first run, system owners brought
        // as administrators), so anyone else opens the file again.
        if importer.map(|u| &u.id) != opened.opener.as_ref() {
            return Err(VmsError::Validation(SETUP_CHANGED.into()));
        }
        let contents = &opened.contents;
        let choice = Choice {
            users: opts.import_users && contents.has_users(),
            demote: demotes(importer),
            merge: opts.merge_sites_by_name,
            replace: opts.replace_saved_passwords,
            first_run: importer.is_none(),
        };
        let proof = if choice.first_run && choice.users {
            Some(contents.proof(opts.admin_proof.as_ref())?)
        } else {
            None
        };
        let input = contents.input(choice, &opened.plan.devices);
        if !input.with_password.is_empty() {
            if !self.secrets.is_persistent() {
                return Err(VmsError::Validation(NO_LASTING_STORE.into()));
            }
            self.secrets.check().map_err(store_error)?;
        }
        let plan = {
            let db = self.db.lock();
            if !same_outcome(&db.plan_import(&opened.shown)?, &opened.plan) {
                return Err(VmsError::Validation(SETUP_CHANGED.into()));
            }
            db.plan_import(&input)?
        };
        if let Some(account) = &proof
            && !plan
                .users
                .iter()
                .any(|r| r.file_id == account.id && matches!(r.decision, Decision::Create { .. }))
        {
            return Err(VmsError::Validation(PROOF_NEEDED.into()));
        }
        let actor = importer.or(proof.as_ref());
        let written = self.save_file_passwords(&plan, &contents.credentials)?;
        let event = NewAuditEvent {
            user_id: actor.map(|u| u.id.clone()),
            username: actor.map(|u| u.username.clone()),
            action: "setup.import".into(),
            target: "system".into(),
            outcome: AuditOutcome::Success,
            detail: redact_text(&import_detail(&opened.summary.sha256_prefix, choice, &plan)),
        };
        let applied = self.db.lock().apply_import(&input, &plan, &event);
        let stats = match applied {
            Ok(stats) => stats,
            Err(e) => {
                self.undo_passwords(written);
                return Err(e);
            }
        };
        for id in &stats.dropped_passwords {
            self.forget_secret(&CredentialRef::for_device(id));
        }
        let created = created_users(&plan, &input);
        for user in &created {
            let grants = plan
                .users
                .iter()
                .find(|r| r.file_id == user.id)
                .map_or(0, |r| r.grants);
            let detail = format!(
                "source=setup-import role={} grants={grants}",
                user.role.as_str()
            );
            self.audit(
                actor,
                "user.create",
                &user.username,
                AuditOutcome::Success,
                &detail,
            );
        }
        let signed_in = proof.and_then(|account| self.sign_in_imported(&account));
        Ok(ImportReport {
            kept_users: plan
                .users
                .iter()
                .filter(|r| {
                    matches!(
                        r.decision,
                        Decision::Skip {
                            reason: SkipReason::Kept { .. }
                        }
                    )
                })
                .map(|r| r.username.clone())
                .collect(),
            demoted_users: created
                .iter()
                .filter(|u| {
                    u.role != Role::SystemOwner
                        && contents.file_role(&u.id) == Some(Role::SystemOwner)
                })
                .map(|u| u.username.clone())
                .collect(),
            renamed_sites: plan
                .sites
                .iter()
                .filter(|r| r.is_renamed())
                .map(|r| RenamedSite {
                    file_name: r.file_name.clone(),
                    name: r.name.clone(),
                })
                .collect(),
            skipped: skipped_rows(&plan),
            devices_with_file_password: plan
                .devices
                .iter()
                .filter(|r| r.password == PasswordPlan::FromFile)
                .filter_map(|r| r.decision.final_id().cloned())
                .collect(),
            devices_needing_password: needing_password(&plan),
            created_users: created,
            signed_in,
            stats,
        })
    }

    /// Who imports: nobody on a computer without accounts (first run), else the signed-in
    /// account, which needs ManageDevice, and ManageUsers to bring accounts.
    fn importer(&self, with_users: bool) -> VmsResult<Option<User>> {
        if self.needs_bootstrap()? {
            return Ok(None);
        }
        let user = self.authorize(Action::ManageDevice, &AccessTarget::global())?;
        if with_users {
            self.authorize(Action::ManageUsers, &AccessTarget::global())?;
        }
        Ok(Some(user))
    }

    /// Saves the file's password of each device planned to take it, after reading what
    /// each entry holds now, and returns what to put back. A failed read stops before
    /// anything is written; a failed write puts back what was written so far.
    fn save_file_passwords(
        &self,
        plan: &ImportPlan,
        credentials: &BTreeMap<DeviceId, DeviceCredential>,
    ) -> VmsResult<Vec<Undo>> {
        let mut pending = Vec::new();
        for row in plan
            .devices
            .iter()
            .filter(|r| r.password == PasswordPlan::FromFile)
        {
            let (Some(id), Some(credential)) =
                (row.decision.final_id(), credentials.get(&row.file_id))
            else {
                continue;
            };
            let key = CredentialRef::for_device(id);
            let previous = self.secrets.get(&key).map_err(store_error)?;
            pending.push((key, previous, credential));
        }
        let mut written = Vec::with_capacity(pending.len());
        for (key, previous, credential) in pending {
            if let Err(e) = self.secrets.put(&key, credential) {
                self.undo_passwords(written);
                return Err(store_error(e));
            }
            written.push((key, previous));
        }
        Ok(written)
    }

    /// Puts back what each written entry held before the import, last written first.
    fn undo_passwords(&self, written: Vec<Undo>) {
        for (key, previous) in written.into_iter().rev() {
            self.restore_secret(&key, previous.as_ref());
        }
    }

    /// Signs in the account a first-run import was proven with, from its stored row as
    /// [`AppService::login`] does. A failure is logged: the import has committed, and the
    /// account can sign in as usual.
    fn sign_in_imported(&self, account: &User) -> Option<User> {
        let stored = self.db.lock().user_by_name(&account.username);
        let session = match stored {
            Ok(Some(stored)) if stored.user.id == account.id && !stored.user.disabled => {
                self.start_session(stored.user, "source=setup-import")
            }
            Ok(_) => Err(VmsError::not_found("user", &account.id)),
            Err(e) => Err(e),
        };
        match session {
            Ok(session) => Some(session.user),
            Err(e) => {
                tracing::error!(error = %e, "couldn't sign in after a setup import");
                None
            }
        }
    }
}

/// A password store entry an import wrote, and what it held before.
type Undo = (CredentialRef, Option<DeviceCredential>);

/// Whether accounts imported by `importer` lose the system-owner role.
fn demotes(importer: Option<&User>) -> bool {
    importer.is_some_and(|u| u.role != Role::SystemOwner)
}

/// The choices that change how an opened file is planned.
#[derive(Debug, Clone, Copy)]
struct Choice {
    /// Bring the file's accounts.
    users: bool,
    /// Bring system owners as administrators.
    demote: bool,
    /// [`ImportInput::merge_sites_by_name`].
    merge: bool,
    /// Give devices here the file's password in place of their saved one.
    replace: bool,
    /// [`ImportInput::require_no_users`]: nobody is signed in on a computer without
    /// accounts.
    first_run: bool,
}

/// What an opened file holds, checked, before the import's choices.
struct Contents {
    /// The rows as domain values; `users` is `None` when the file has no accounts.
    input: ImportInput,
    /// The file's device passwords, by id of a device in the file.
    credentials: BTreeMap<DeviceId, DeviceCredential>,
}

impl Contents {
    /// Checks every row of `file` against the limits and the domain rules. The error names
    /// the part with the first row that fails.
    fn check(file: &SetupFileDto) -> Result<Self, Part> {
        if !file.includes_passwords && !file.credentials.is_empty() {
            return Err(Part::Credentials);
        }
        if !file.includes_users && !file.users.is_empty() {
            return Err(Part::Users);
        }
        let sites = rows(&file.sites, MAX_ROWS, Part::Sites, site)?;
        let areas = rows(&file.areas, MAX_CHANNELS, Part::Areas, area)?;
        let devices = rows(&file.devices, MAX_ROWS, Part::Devices, device)?;
        let channels = rows(&file.channels, MAX_CHANNELS, Part::Channels, channel)?;
        let groups = rows(&file.groups, MAX_ROWS, Part::Groups, group)?;
        let layouts = rows(&file.layouts, MAX_ROWS, Part::Layouts, layout)?;
        let users = rows(&file.users, MAX_ROWS, Part::Users, account)?;
        unique(sites.iter().map(|s| s.id.as_str()), Part::Sites)?;
        unique(areas.iter().map(|a| a.id.as_str()), Part::Areas)?;
        unique(devices.iter().map(|d| d.id.as_str()), Part::Devices)?;
        unique(channels.iter().map(|c| c.id.as_str()), Part::Channels)?;
        unique(groups.iter().map(|g| g.id.as_str()), Part::Groups)?;
        unique(layouts.iter().map(|l| l.id.as_str()), Part::Layouts)?;
        unique(users.iter().map(|u| u.user.id.as_str()), Part::Users)?;
        let capabilities = capabilities(&file.capabilities).ok_or(Part::Capabilities)?;
        let credentials = credentials(&file.credentials, &devices).ok_or(Part::Credentials)?;
        Ok(Self {
            input: ImportInput {
                sites,
                areas,
                devices,
                channels,
                capabilities,
                groups,
                layouts,
                users: (!users.is_empty()).then_some(users),
                ..ImportInput::default()
            },
            credentials,
        })
    }

    fn has_users(&self) -> bool {
        self.input.users.is_some()
    }

    fn accounts(&self) -> &[ImportUser] {
        self.input.users.as_deref().unwrap_or_default()
    }

    fn counts(&self) -> SetupCounts {
        let input = &self.input;
        SetupCounts {
            sites: input.sites.len(),
            areas: input.areas.len(),
            devices: input.devices.len(),
            channels: input.channels.len(),
            groups: input.groups.len(),
            layouts: input.layouts.len(),
            passwords: self.credentials.len(),
            users: self.accounts().len(),
        }
    }

    fn admin_usernames(&self) -> Vec<String> {
        self.accounts()
            .iter()
            .filter(|a| !a.user.disabled && a.user.role.implicit_global())
            .map(|a| a.user.username.clone())
            .collect()
    }

    /// The role account `id` has in the file.
    fn file_role(&self, id: &UserId) -> Option<Role> {
        self.accounts()
            .iter()
            .find(|a| &a.user.id == id)
            .map(|a| a.user.role)
    }

    /// The import input for `choice`. `devices` are the plan's device rows, which say
    /// whether each device is new or matched (no choice changes that); without them no
    /// device takes the file's password.
    fn input(&self, choice: Choice, devices: &[DevicePlan]) -> ImportInput {
        let mut input = self.input.clone();
        if !choice.users {
            input.users = None;
        }
        if choice.demote {
            for account in input.users.iter_mut().flatten() {
                if account.user.role == Role::SystemOwner {
                    account.user.role = Role::Administrator;
                }
            }
        }
        input.merge_sites_by_name = choice.merge;
        input.require_no_users = choice.first_run;
        input.with_password = devices
            .iter()
            .filter(|row| self.credentials.contains_key(&row.file_id))
            .filter(|row| takes_file_password(row, choice.replace))
            .map(|row| row.file_id.clone())
            .collect();
        input
    }

    /// The account of the file that `proof` names, when its password matches and it may
    /// run this computer: enabled, administrator or system owner.
    fn proof(&self, proof: Option<&(String, SecretString)>) -> VmsResult<User> {
        let refused = || VmsError::Validation(PROOF_NEEDED.into());
        let (username, password) = proof.ok_or_else(refused)?;
        let account = self
            .accounts()
            .iter()
            .find(|a| a.user.username.eq_ignore_ascii_case(username.trim()))
            .ok_or_else(refused)?;
        let allowed = !account.user.disabled
            && account.user.role.implicit_global()
            && verify_password(password.expose(), &account.password_hash);
        if !allowed {
            return Err(refused());
        }
        Ok(account.user.clone())
    }

    /// The preview of importing with the choices it was planned with.
    fn preview(&self, plan: &ImportPlan, sites_here: &[Site], demote: bool) -> SetupPreview {
        let site_collisions = plan
            .sites
            .iter()
            .filter_map(|row| {
                let here = sites_here
                    .iter()
                    .find(|s| Some(&s.id) == row.same_name.as_ref())?;
                Some(SiteCollision {
                    file_name: row.file_name.clone(),
                    local_id: here.id.clone(),
                    local_name: here.name.clone(),
                    new_name: row.name.clone(),
                })
            })
            .collect();
        let address_changes = plan
            .devices
            .iter()
            .filter_map(|row| match &row.decision {
                Decision::Update { local_id, change } if change.moves() => Some(AddressChange {
                    id: local_id.clone(),
                    name: row.name.clone(),
                    old: change.address.old.clone(),
                    new: change.address.new.clone(),
                    password: row.password,
                }),
                _ => None,
            })
            .collect();
        let replaceable_passwords = plan
            .devices
            .iter()
            .filter(|row| self.credentials.contains_key(&row.file_id))
            .filter_map(|row| match &row.decision {
                Decision::Update { local_id, change }
                    if change.local_password && !change.moves() =>
                {
                    Some(DeviceRow {
                        id: local_id.clone(),
                        name: row.name.clone(),
                    })
                }
                _ => None,
            })
            .collect();
        let accounts = plan
            .users
            .iter()
            .map(|row| {
                let role = self.file_role(&row.file_id).unwrap_or(row.role);
                let outcome = match &row.decision {
                    Decision::Skip {
                        reason: SkipReason::Kept { .. },
                    } => AccountOutcome::Kept,
                    Decision::Skip { .. } => AccountOutcome::Duplicate,
                    _ => AccountOutcome::New,
                };
                AccountRow {
                    username: row.username.clone(),
                    display_name: row.display_name.clone(),
                    role,
                    demoted: demote && role == Role::SystemOwner && outcome == AccountOutcome::New,
                    disabled: row.disabled,
                    grants: row.grants,
                    outcome,
                }
            })
            .collect();
        SetupPreview {
            stats: plan.stats(),
            skipped: skipped_rows(plan),
            site_collisions,
            address_changes,
            replaceable_passwords,
            accounts,
        }
    }
}

/// Whether a device of the file takes the file's password (when the file has one for it):
/// new devices and devices here without a saved password do, and so do devices whose
/// address changes, whose saved password is dropped anyway; the others only when asked to
/// replace saved passwords.
fn takes_file_password(row: &DevicePlan, replace: bool) -> bool {
    match &row.decision {
        Decision::Create { .. } => true,
        Decision::Update { change, .. } => !change.local_password || change.moves() || replace,
        Decision::Skip { .. } => false,
    }
}

/// Whether two plans of the same input do the same here. Rows whose own id belongs to an
/// unrelated row here get a new id each time they're planned, so those ids don't count;
/// the id map follows from the rows.
fn same_outcome(a: &ImportPlan, b: &ImportPlan) -> bool {
    fn rows<Id: Clone + PartialEq>(rows: &[PlanRow<Id>]) -> Vec<PlanRow<Id>> {
        rows.iter()
            .map(|row| match &row.decision {
                Decision::Create { .. } => PlanRow {
                    decision: Decision::Create {
                        id: row.file_id.clone(),
                    },
                    ..row.clone()
                },
                _ => row.clone(),
            })
            .collect()
    }
    a.sites == b.sites
        && a.devices == b.devices
        && a.users == b.users
        && a.dropped == b.dropped
        && rows(&a.areas) == rows(&b.areas)
        && rows(&a.channels) == rows(&b.channels)
        && rows(&a.groups) == rows(&b.groups)
        && rows(&a.layouts) == rows(&b.layouts)
}

/// Rows of the plan left out, except accounts that exist here.
fn skipped_rows(plan: &ImportPlan) -> Vec<SkippedRow> {
    fn skips<'a, Id: 'a, U: 'a>(
        kind: RowKind,
        rows: impl Iterator<Item = (&'a String, &'a Decision<Id, U>)>,
    ) -> impl Iterator<Item = SkippedRow> {
        rows.filter_map(move |(name, decision)| match decision {
            Decision::Skip { reason } if !matches!(reason, SkipReason::Kept { .. }) => {
                Some(SkippedRow {
                    kind,
                    name: name.clone(),
                    reason: reason.clone(),
                })
            }
            _ => None,
        })
    }
    skips(
        RowKind::Area,
        plan.areas.iter().map(|r| (&r.name, &r.decision)),
    )
    .chain(skips(
        RowKind::Device,
        plan.devices.iter().map(|r| (&r.name, &r.decision)),
    ))
    .chain(skips(
        RowKind::Camera,
        plan.channels.iter().map(|r| (&r.name, &r.decision)),
    ))
    .chain(skips(
        RowKind::Account,
        plan.users.iter().map(|r| (&r.username, &r.decision)),
    ))
    .chain(skips(
        RowKind::Group,
        plan.groups.iter().map(|r| (&r.name, &r.decision)),
    ))
    .chain(skips(
        RowKind::Layout,
        plan.layouts.iter().map(|r| (&r.name, &r.decision)),
    ))
    .collect()
}

/// Accounts the plan creates, as created.
fn created_users(plan: &ImportPlan, input: &ImportInput) -> Vec<User> {
    let accounts = input.users.as_deref().unwrap_or_default();
    plan.users
        .iter()
        .filter_map(|row| match &row.decision {
            Decision::Create { id } => accounts
                .iter()
                .find(|a| &a.user.id == id)
                .map(|a| a.user.clone()),
            _ => None,
        })
        .collect()
}

/// Devices the plan brings without a password, except Generic RTSP ones.
fn needing_password(plan: &ImportPlan) -> Vec<DeviceRow> {
    plan.devices
        .iter()
        .filter(|r| matches!(r.password, PasswordPlan::None | PasswordPlan::DropLocal))
        .filter(|r| r.address.vendor != Vendor::GenericRtsp)
        .filter_map(|r| {
            Some(DeviceRow {
                id: r.decision.final_id()?.clone(),
                name: r.name.clone(),
            })
        })
        .collect()
}

/// Audit detail of an import: the file, the choices and what the plan does (counts are
/// created/updated/skipped).
fn import_detail(sha256: &str, choice: Choice, plan: &ImportPlan) -> String {
    let s = plan.stats();
    let n = |c: Counts| format!("{}/{}/{}", c.created, c.updated, c.skipped);
    let from_file = plan
        .devices
        .iter()
        .filter(|d| d.password == PasswordPlan::FromFile)
        .count();
    format!(
        "sha256={sha256} with_accounts={} merge_sites={} replace_passwords={} \
         owners_as_administrators={} sites={} areas={} devices={} cameras={} accounts={} \
         groups={} layouts={} grants={} passwords_from_file={from_file} dropped_passwords={}",
        choice.users,
        choice.merge,
        choice.replace,
        choice.demote,
        n(s.sites),
        n(s.areas),
        n(s.devices),
        n(s.channels),
        n(s.users),
        n(s.groups),
        n(s.layouts),
        s.grants,
        s.dropped_passwords.len()
    )
}

/// A part of the file, as "The setup file is damaged ({part})" names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    /// The JSON itself is broken.
    Contents,
    /// Format, version and the members that describe the file.
    Header,
    Sites,
    Areas,
    Devices,
    Channels,
    Capabilities,
    Groups,
    Layouts,
    Credentials,
    Users,
}

impl Part {
    /// Its name: for a list, the file's member that holds it.
    fn name(self) -> &'static str {
        match self {
            Self::Contents => "contents",
            Self::Header => "header",
            Self::Sites => "sites",
            Self::Areas => "areas",
            Self::Devices => "devices",
            Self::Channels => "channels",
            Self::Capabilities => "capabilities",
            Self::Groups => "groups",
            Self::Layouts => "layouts",
            Self::Credentials => "credentials",
            Self::Users => "users",
        }
    }

    /// One row of the part, for export errors.
    fn row(self) -> &'static str {
        match self {
            Self::Contents | Self::Header => "the setup",
            Self::Sites => "a site",
            Self::Areas => "an area",
            Self::Devices => "a device",
            Self::Channels => "a camera",
            Self::Capabilities => "a device's capability record",
            Self::Groups => "a camera group",
            Self::Layouts => "a layout",
            Self::Credentials => "a device password",
            Self::Users => "an account",
        }
    }
}

fn damaged(part: Part) -> VmsError {
    VmsError::Validation(format!("The setup file is damaged ({})", part.name()))
}

/// An export whose rows an import would refuse: kept from before today's rules.
fn unexportable(part: Part) -> VmsError {
    VmsError::Validation(format!(
        "{} here can't go into a setup file; check its name and settings, then try again",
        part.row()
    ))
}

/// Refuses an export larger than a file may be, saying which limit.
fn check_size(file: &SetupFileDto) -> VmsResult<()> {
    let lists = [
        (file.sites.len(), MAX_ROWS, "sites"),
        (file.areas.len(), MAX_CHANNELS, "areas"),
        (file.devices.len(), MAX_ROWS, "devices"),
        (file.channels.len(), MAX_CHANNELS, "cameras"),
        (file.groups.len(), MAX_ROWS, "camera groups"),
        (file.layouts.len(), MAX_ROWS, "layouts"),
        (file.users.len(), MAX_ROWS, "accounts"),
        (
            file.groups
                .iter()
                .map(|g| g.members.0.len())
                .max()
                .unwrap_or(0),
            MAX_MEMBERS,
            "cameras in a group",
        ),
        (
            file.users
                .iter()
                .map(|u| u.grants.0.len())
                .max()
                .unwrap_or(0),
            MAX_GRANTS,
            "grants of an account",
        ),
        (
            file.capabilities
                .iter()
                .map(|c| c.records.0.len())
                .max()
                .unwrap_or(0),
            MAX_RECORDS,
            "capability records of a device",
        ),
    ];
    match lists.iter().find(|(len, max, _)| len > max) {
        Some((_, max, what)) => Err(VmsError::Validation(format!(
            "a setup file holds at most {max} {what}"
        ))),
        None => Ok(()),
    }
}

/// The file's JSON, written into a buffer sized up front and wiped when dropped, so no
/// partial copy of the passwords is left in freed memory.
fn to_json(file: &SetupFileDto) -> VmsResult<Zeroizing<Vec<u8>>> {
    let failed = |_: serde_json::Error| VmsError::Internal("couldn't write the setup file".into());
    let mut size = ByteCount(0);
    serde_json::to_writer(&mut size, file).map_err(failed)?;
    let mut json = Zeroizing::new(Vec::with_capacity(size.0));
    serde_json::to_writer(&mut *json, file).map_err(failed)?;
    Ok(json)
}

/// A writer that only counts what is written to it.
struct ByteCount(usize);

impl Write for ByteCount {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Seals a file with the export's Argon2id parameters (cheap ones in unit tests).
fn seal(passphrase: &str, plaintext: &[u8]) -> VmsResult<Vec<u8>> {
    if cfg!(test) {
        setup_crypto::seal_with(passphrase, plaintext, TEST_KDF)
    } else {
        vms_security::seal_setup_file(passphrase, plaintext)
    }
}

/// The first 16 hex digits of the SHA-256 of a setup file.
fn fingerprint(file: &[u8]) -> String {
    hex::encode(&Sha256::digest(file)[..8])
}

/// Reads a file's JSON member by member, so a problem names the part it is in.
fn read_file(json: &[u8], schema_here: i64) -> VmsResult<SetupFileDto> {
    let envelope: Envelope = whole(json)?;
    if envelope.format != FORMAT {
        return Err(damaged(Part::Header));
    }
    match envelope.version.cmp(&u64::from(VERSION)) {
        std::cmp::Ordering::Greater => return Err(VmsError::Validation(NEWER.into())),
        std::cmp::Ordering::Less => return Err(damaged(Part::Header)),
        std::cmp::Ordering::Equal => {}
    }
    let header: Header = whole(json)?;
    if header.schema_version > schema_here {
        return Err(VmsError::Validation(NEWER.into()));
    }
    if text(&header.app_version).is_none() {
        return Err(damaged(Part::Header));
    }
    Ok(SetupFileDto {
        format: FORMAT.into(),
        version: VERSION,
        app_version: header.app_version,
        schema_version: header.schema_version,
        exported_at: header.exported_at,
        includes_passwords: header.includes_passwords,
        includes_users: header.includes_users,
        sites: list::<_, MAX_ROWS>(json, Part::Sites)?,
        areas: list::<_, MAX_CHANNELS>(json, Part::Areas)?,
        devices: list::<_, MAX_ROWS>(json, Part::Devices)?,
        channels: list::<_, MAX_CHANNELS>(json, Part::Channels)?,
        capabilities: list::<_, MAX_ROWS>(json, Part::Capabilities)?,
        groups: list::<_, MAX_ROWS>(json, Part::Groups)?,
        layouts: list::<_, MAX_ROWS>(json, Part::Layouts)?,
        credentials: list::<_, MAX_ROWS>(json, Part::Credentials)?,
        users: list::<_, MAX_ROWS>(json, Part::Users)?,
    })
}

/// The file's top-level object read as `T`, which takes the members it names.
fn whole<'de, T: Deserialize<'de>>(json: &'de [u8]) -> VmsResult<T> {
    serde_json::from_slice(json).map_err(|e| unreadable(&e, Part::Header))
}

/// The list in member `part` of the file's top-level object, other members skipped;
/// empty when there's none. Reading stops at item `N + 1`.
fn list<'de, T: Deserialize<'de>, const N: usize>(
    json: &'de [u8],
    part: Part,
) -> VmsResult<Vec<T>> {
    let mut de = serde_json::Deserializer::from_slice(json);
    let found = (&mut de)
        .deserialize_map(Member::<Bounded<T, N>> {
            name: part.name(),
            value: PhantomData,
        })
        .and_then(|found| de.end().map(|()| found))
        .map_err(|e| unreadable(&e, part))?;
    Ok(found.map_or_else(Vec::new, |list| list.0))
}

/// A JSON error as the part it is in; JSON that is broken anywhere is the contents.
fn unreadable(e: &serde_json::Error, part: Part) -> VmsError {
    damaged(if e.is_syntax() || e.is_eof() {
        Part::Contents
    } else {
        part
    })
}

/// Reads member `name` of an object, skipping the others; refuses it twice.
struct Member<T> {
    name: &'static str,
    value: PhantomData<T>,
}

impl<'de, T: Deserialize<'de>> Visitor<'de> for Member<T> {
    type Value = Option<T>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a setup file")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Option<T>, A::Error> {
        let mut found = None;
        while let Some(key) = map.next_key::<String>()? {
            if key != self.name {
                map.next_value::<IgnoredAny>()?;
            } else if found.is_some() {
                return Err(de::Error::custom("listed twice"));
            } else {
                found = Some(map.next_value()?);
            }
        }
        Ok(found)
    }
}

/// A list of at most `N` items. Reading a longer one fails at the first extra item, so a
/// crafted file can't make it grow further.
#[derive(Debug)]
struct Bounded<T, const N: usize>(Vec<T>);

impl<T: Serialize, const N: usize> Serialize for Bounded<T, N> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

impl<'de, T: Deserialize<'de>, const N: usize> Deserialize<'de> for Bounded<T, N> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_seq(BoundedVisitor(PhantomData))
    }
}

struct BoundedVisitor<T, const N: usize>(PhantomData<T>);

impl<'de, T: Deserialize<'de>, const N: usize> Visitor<'de> for BoundedVisitor<T, N> {
    type Value = Bounded<T, N>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a list of at most {N} items")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            if items.len() == N {
                return Err(de::Error::custom("too many items"));
            }
            items.push(item);
        }
        Ok(Bounded(items))
    }
}

/// A device password in the file: written from the saved secret and read straight into a
/// [`SecretString`], so no plain copy is kept. Debug never shows it.
struct WirePassword(SecretString);

impl fmt::Debug for WirePassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

impl Serialize for WirePassword {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.0.expose())
    }
}

impl<'de> Deserialize<'de> for WirePassword {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Password;

        impl Visitor<'_> for Password {
            type Value = WirePassword;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a password")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<WirePassword, E> {
                Ok(WirePassword(SecretString::new(v)))
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<WirePassword, E> {
                Ok(WirePassword(SecretString::new(v)))
            }
        }

        d.deserialize_str(Password)
    }
}

/// An account's password hash in the file. Debug never shows it.
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct WireHash(String);

impl fmt::Debug for WireHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// The whole file as written. Reading takes it apart member by member ([`read_file`]).
#[derive(Debug, Serialize)]
struct SetupFileDto {
    format: String,
    version: u32,
    app_version: String,
    schema_version: i64,
    exported_at: DateTime<Utc>,
    includes_passwords: bool,
    includes_users: bool,
    sites: Vec<SiteDto>,
    areas: Vec<AreaDto>,
    devices: Vec<DeviceDto>,
    channels: Vec<ChannelDto>,
    capabilities: Vec<CapabilitiesDto>,
    groups: Vec<GroupDto>,
    layouts: Vec<LayoutDto>,
    credentials: Vec<CredentialDto>,
    users: Vec<UserDto>,
}

impl SetupFileDto {
    /// The file for `snapshot`, with `credentials` (none unless passwords are included).
    fn new(snapshot: &Snapshot, opts: ExportOptions, credentials: Vec<CredentialDto>) -> Self {
        let users = if opts.include_users {
            UserDto::all(snapshot)
        } else {
            Vec::new()
        };
        Self {
            format: FORMAT.into(),
            version: VERSION,
            app_version: APP_VERSION.into(),
            schema_version: snapshot.schema_version,
            exported_at: Utc::now(),
            includes_passwords: opts.include_passwords,
            includes_users: opts.include_users,
            sites: snapshot.sites.iter().map(SiteDto::from).collect(),
            areas: snapshot.areas.iter().map(AreaDto::from).collect(),
            devices: snapshot.devices.iter().map(DeviceDto::from).collect(),
            channels: snapshot.channels.iter().map(ChannelDto::from).collect(),
            capabilities: snapshot
                .capabilities
                .iter()
                .filter(|(_, records)| !records.is_empty())
                .map(|(device, records)| CapabilitiesDto {
                    device_id: device.to_string(),
                    records: Bounded(records.iter().filter_map(CapabilityDto::exported).collect()),
                })
                .collect(),
            groups: snapshot.groups.iter().map(GroupDto::from).collect(),
            layouts: snapshot
                .layouts
                .iter()
                .filter(|l| !is_last_view(&l.name) && (opts.include_users || l.owner.is_none()))
                .map(LayoutDto::from)
                .collect(),
            credentials,
            users,
        }
    }

    fn counts(&self) -> SetupCounts {
        SetupCounts {
            sites: self.sites.len(),
            areas: self.areas.len(),
            devices: self.devices.len(),
            channels: self.channels.len(),
            groups: self.groups.len(),
            layouts: self.layouts.len(),
            passwords: self.credentials.len(),
            users: self.users.len(),
        }
    }
}

/// The members that say what format a file is in, read before anything else.
#[derive(Deserialize)]
struct Envelope {
    format: String,
    version: u64,
}

/// The members that describe a file.
#[derive(Deserialize)]
struct Header {
    app_version: String,
    schema_version: i64,
    exported_at: DateTime<Utc>,
    includes_passwords: bool,
    includes_users: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct SiteDto {
    id: String,
    name: String,
    timezone: String,
    sort_order: i64,
    latitude: Option<f64>,
    longitude: Option<f64>,
}

impl From<&Site> for SiteDto {
    fn from(s: &Site) -> Self {
        Self {
            id: s.id.to_string(),
            name: s.name.clone(),
            timezone: s.timezone.clone(),
            sort_order: s.sort_order,
            latitude: s.latitude,
            longitude: s.longitude,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct AreaDto {
    id: String,
    site_id: String,
    parent_id: Option<String>,
    name: String,
    sort_order: i64,
}

impl From<&Area> for AreaDto {
    fn from(a: &Area) -> Self {
        Self {
            id: a.id.to_string(),
            site_id: a.site_id.to_string(),
            parent_id: a.parent_id.as_ref().map(ToString::to_string),
            name: a.name.clone(),
            sort_order: a.sort_order,
        }
    }
}

/// A device without its credential reference, clock offset and time of the last check,
/// which belong to the computer it was checked from.
#[derive(Debug, Serialize, Deserialize)]
struct DeviceDto {
    id: String,
    site_id: String,
    name: String,
    vendor: String,
    kind: String,
    host: String,
    http_port: u16,
    rtsp_port: u16,
    https: bool,
    model: Option<String>,
    firmware: Option<String>,
    serial: Option<String>,
    timezone: Option<String>,
}

impl From<&Device> for DeviceDto {
    fn from(d: &Device) -> Self {
        Self {
            id: d.id.to_string(),
            site_id: d.site_id.to_string(),
            name: d.name.clone(),
            vendor: d.vendor.as_str().into(),
            kind: d.kind.as_str().into(),
            host: d.host.clone(),
            http_port: d.http_port,
            rtsp_port: d.rtsp_port,
            https: d.https,
            model: fitting(d.model.as_deref()),
            firmware: fitting(d.firmware.as_deref()),
            serial: fitting(d.serial.as_deref()),
            timezone: d.timezone.clone(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct ChannelDto {
    id: String,
    device_id: String,
    index: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    onvif_source_token: Option<String>,
    name: String,
    area_id: Option<String>,
    sort_order: i64,
    enabled: bool,
    live_path_override: Option<String>,
    sub_path_override: Option<String>,
}

impl From<&Channel> for ChannelDto {
    fn from(c: &Channel) -> Self {
        Self {
            id: c.id.to_string(),
            device_id: c.device_id.to_string(),
            index: c.index,
            onvif_source_token: c.onvif_source_token.clone(),
            // A name today's rules refuse goes blank: the other computer keeps its own name
            // for the camera or calls it "Camera {n}".
            name: if validate_name(&c.name).is_ok() {
                c.name.clone()
            } else {
                String::new()
            },
            area_id: c.area_id.as_ref().map(ToString::to_string),
            sort_order: c.sort_order,
            enabled: c.enabled,
            live_path_override: path_fitting(c.live_path_override.as_deref()),
            sub_path_override: path_fitting(c.sub_path_override.as_deref()),
        }
    }
}

/// The capability records of one device.
#[derive(Debug, Serialize, Deserialize)]
struct CapabilitiesDto {
    device_id: String,
    records: Bounded<CapabilityDto, MAX_RECORDS>,
}

#[derive(Debug, Serialize, Deserialize)]
struct CapabilityDto {
    kind: String,
    status: String,
    channel_index: Option<u32>,
    evidence: String,
    firmware: Option<String>,
    probed_at: DateTime<Utc>,
}

impl CapabilityDto {
    /// `record` as exported, with long evidence cut short; `None` when it names a camera
    /// number no camera can have.
    fn exported(record: &CapabilityRecord) -> Option<Self> {
        if record
            .channel_index
            .is_some_and(|i| !(1..=MAX_CHANNEL_INDEX).contains(&i))
        {
            return None;
        }
        Some(Self {
            kind: record.kind.as_str().into(),
            status: record.status.as_str().into(),
            channel_index: record.channel_index,
            evidence: cut(&record.evidence, MAX_EVIDENCE_BYTES),
            firmware: fitting(record.firmware.as_deref()),
            probed_at: record.probed_at,
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct GroupDto {
    id: String,
    name: String,
    site_id: Option<String>,
    members: Bounded<String, MAX_MEMBERS>,
}

impl From<&CameraGroup> for GroupDto {
    fn from(g: &CameraGroup) -> Self {
        Self {
            id: g.id.to_string(),
            name: g.name.clone(),
            site_id: g.site_id.as_ref().map(ToString::to_string),
            members: Bounded(g.members.iter().map(ToString::to_string).collect()),
        }
    }
}

/// A layout; `slots` holds one camera id or `null` per tile.
#[derive(Debug, Serialize, Deserialize)]
struct LayoutDto {
    id: String,
    name: String,
    site_id: Option<String>,
    grid_cells: usize,
    owner_id: Option<String>,
    slots: Bounded<Option<String>, MAX_SLOTS>,
}

impl From<&SavedLayout> for LayoutDto {
    fn from(l: &SavedLayout) -> Self {
        Self {
            id: l.id.to_string(),
            name: l.name.clone(),
            site_id: l.site_id.as_ref().map(ToString::to_string),
            grid_cells: l.grid.cells(),
            owner_id: l.owner.as_ref().map(ToString::to_string),
            slots: Bounded(
                l.slots()
                    .iter()
                    .map(|s| s.as_ref().map(ToString::to_string))
                    .collect(),
            ),
        }
    }
}

/// An account with its password hash and grants. A grant belongs to the account it is
/// listed with.
#[derive(Debug, Serialize, Deserialize)]
struct UserDto {
    user: AccountDto,
    password_hash: WireHash,
    grants: Bounded<GrantDto, MAX_GRANTS>,
}

impl UserDto {
    /// Every account of `snapshot`, with its grants.
    fn all(snapshot: &Snapshot) -> Vec<Self> {
        let mut grants: HashMap<&UserId, Vec<GrantDto>> = HashMap::new();
        for grant in &snapshot.grants {
            grants
                .entry(&grant.user_id)
                .or_default()
                .push(GrantDto::from(grant));
        }
        snapshot
            .users
            .iter()
            .map(|stored| Self {
                user: AccountDto::from(&stored.user),
                password_hash: WireHash(stored.password_hash.clone()),
                grants: Bounded(grants.remove(&stored.user.id).unwrap_or_default()),
            })
            .collect()
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct AccountDto {
    id: String,
    username: String,
    display_name: String,
    role: String,
    disabled: bool,
}

impl From<&User> for AccountDto {
    fn from(u: &User) -> Self {
        Self {
            id: u.id.to_string(),
            username: u.username.clone(),
            display_name: u.display_name.clone(),
            role: u.role.as_str().into(),
            disabled: u.disabled,
        }
    }
}

/// A grant: `scope` is "global", "site" or "channel", and `id` names the site or camera.
#[derive(Debug, Serialize, Deserialize)]
struct GrantDto {
    scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    action: String,
}

impl From<&Grant> for GrantDto {
    fn from(g: &Grant) -> Self {
        let (scope, id) = match &g.scope {
            Scope::Global => ("global", None),
            Scope::Site(site) => ("site", Some(site.to_string())),
            Scope::Channel(channel) => ("channel", Some(channel.to_string())),
        };
        Self {
            scope: scope.into(),
            id,
            action: g.action.as_str().into(),
        }
    }
}

/// A device's saved username and password.
#[derive(Debug, Serialize, Deserialize)]
struct CredentialDto {
    device_id: String,
    username: String,
    password: WirePassword,
}

impl CredentialDto {
    /// The saved credential of device `id`, unless it is longer than a file holds.
    fn new(id: &DeviceId, credential: DeviceCredential) -> Option<Self> {
        let DeviceCredential { username, password } = credential;
        let fits =
            device_username_fits(&username) && password.expose().len() <= MAX_DEVICE_PASSWORD_BYTES;
        fits.then(|| Self {
            device_id: id.to_string(),
            username,
            password: WirePassword(password),
        })
    }
}

/// Each row checked by `check`; more than `max` rows, or one that fails, is `part`.
fn rows<D, T>(
    dtos: &[D],
    max: usize,
    part: Part,
    check: fn(&D) -> Option<T>,
) -> Result<Vec<T>, Part> {
    if dtos.len() > max {
        return Err(part);
    }
    dtos.iter().map(|dto| check(dto).ok_or(part)).collect()
}

/// Refuses an id listed twice in `part`.
fn unique<'a>(ids: impl Iterator<Item = &'a str>, part: Part) -> Result<(), Part> {
    let mut seen = HashSet::new();
    for id in ids {
        if !seen.insert(id) {
            return Err(part);
        }
    }
    Ok(())
}

/// `value` trimmed, when it has at most [`MAX_TEXT_CHARS`] characters and no control
/// characters.
fn text(value: &str) -> Option<&str> {
    let value = value.trim();
    (value.chars().count() <= MAX_TEXT_CHARS && !value.chars().any(char::is_control))
        .then_some(value)
}

/// An optional text value from a file: `Some(None)` when it is missing or blank, `None`
/// when [`text`] refuses it.
fn optional(value: Option<&str>) -> Option<Option<String>> {
    match value.map(str::trim) {
        None | Some("") => Some(None),
        Some(value) => text(value).map(|v| Some(v.to_string())),
    }
}

/// A descriptive value as exported: left out when a file can't hold it.
fn fitting(value: Option<&str>) -> Option<String> {
    value.and_then(text).map(str::to_string)
}

/// A stream path as exported: left out when today's rules refuse it.
fn path_fitting(path: Option<&str>) -> Option<String> {
    path.and_then(text)
        .filter(|p| validate_rtsp_path(p).is_ok())
        .map(str::to_string)
}

/// At most `max_bytes` of `value`, cut at a character boundary.
fn cut(value: &str, max_bytes: usize) -> String {
    let mut end = value.len().min(max_bytes);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_string()
}

/// Whether a layout is an account's auto-saved "Last view" (any letter case).
fn is_last_view(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case(LAST_VIEW)
}

fn device_username_fits(username: &str) -> bool {
    username.chars().count() <= MAX_DEVICE_USERNAME_CHARS && !username.chars().any(char::is_control)
}

/// An optional id from a file: `Some(None)` when missing, `None` when it isn't a UUID.
fn optional_id<T>(raw: Option<&str>, parse: fn(&str) -> VmsResult<T>) -> Option<Option<T>> {
    raw.map(parse).transpose().ok()
}

fn site(d: &SiteDto) -> Option<Site> {
    let site = Site {
        id: SiteId::parse(&d.id).ok()?,
        name: d.name.trim().to_string(),
        timezone: text(&d.timezone)?.to_string(),
        sort_order: d.sort_order,
        latitude: d.latitude,
        longitude: d.longitude,
    };
    site.validate().ok()?;
    Some(site)
}

fn area(d: &AreaDto) -> Option<Area> {
    let area = Area {
        id: AreaId::parse(&d.id).ok()?,
        site_id: SiteId::parse(&d.site_id).ok()?,
        parent_id: optional_id(d.parent_id.as_deref(), AreaId::parse)?,
        name: d.name.trim().to_string(),
        sort_order: d.sort_order,
    };
    area.validate().ok()?;
    Some(area)
}

fn device(d: &DeviceDto) -> Option<Device> {
    let mut device = Device {
        id: DeviceId::parse(&d.id).ok()?,
        site_id: SiteId::parse(&d.site_id).ok()?,
        name: d.name.trim().to_string(),
        vendor: Vendor::parse(&d.vendor)?,
        kind: DeviceKind::parse(&d.kind)?,
        host: d.host.trim().to_string(),
        http_port: d.http_port,
        rtsp_port: d.rtsp_port,
        https: d.https,
        model: optional(d.model.as_deref())?,
        firmware: optional(d.firmware.as_deref())?,
        serial: optional(d.serial.as_deref())?,
        credential_ref: None,
        timezone: optional(d.timezone.as_deref())?,
        clock_offset_ms: None,
        last_probed_at: None,
    };
    // Saved the way the app saves it: older files hold an EZVIZ camera's unused web port.
    normalize_ports(&mut device);
    device.validate().ok()?;
    Some(device)
}

fn channel(d: &ChannelDto) -> Option<Channel> {
    let channel = Channel {
        id: ChannelId::parse(&d.id).ok()?,
        device_id: DeviceId::parse(&d.device_id).ok()?,
        index: d.index,
        onvif_source_token: d
            .onvif_source_token
            .clone()
            .filter(|token| !token.is_empty()),
        name: d.name.trim().to_string(),
        area_id: optional_id(d.area_id.as_deref(), AreaId::parse)?,
        sort_order: d.sort_order,
        enabled: d.enabled,
        live_path_override: optional(d.live_path_override.as_deref())?,
        sub_path_override: optional(d.sub_path_override.as_deref())?,
    };
    // A blank name is allowed: the camera keeps its name here, or becomes "Camera {n}".
    let checked = if channel.name.is_empty() {
        Channel {
            name: format!("Camera {}", channel.index),
            ..channel.clone()
        }
        .validate()
    } else {
        channel.validate()
    };
    checked.ok()?;
    Some(channel)
}

fn capabilities(dtos: &[CapabilitiesDto]) -> Option<BTreeMap<DeviceId, Vec<CapabilityRecord>>> {
    if dtos.len() > MAX_ROWS {
        return None;
    }
    let mut all = BTreeMap::new();
    for d in dtos {
        if d.records.0.len() > MAX_RECORDS {
            return None;
        }
        let records = d.records.0.iter().map(record).collect::<Option<Vec<_>>>()?;
        if all
            .insert(DeviceId::parse(&d.device_id).ok()?, records)
            .is_some()
        {
            return None;
        }
    }
    Some(all)
}

fn record(d: &CapabilityDto) -> Option<CapabilityRecord> {
    let index_ok = d
        .channel_index
        .is_none_or(|i| (1..=MAX_CHANNEL_INDEX).contains(&i));
    if !index_ok || d.evidence.len() > MAX_EVIDENCE_BYTES {
        return None;
    }
    Some(CapabilityRecord {
        kind: CapabilityKind::parse(&d.kind)?,
        status: CapabilityStatus::parse(&d.status)?,
        channel_index: d.channel_index,
        evidence: d.evidence.clone(),
        firmware: optional(d.firmware.as_deref())?,
        probed_at: d.probed_at,
    })
}

fn group(d: &GroupDto) -> Option<CameraGroup> {
    if d.members.0.len() > MAX_MEMBERS {
        return None;
    }
    let group = CameraGroup {
        id: GroupId::parse(&d.id).ok()?,
        name: d.name.trim().to_string(),
        site_id: optional_id(d.site_id.as_deref(), SiteId::parse)?,
        members: d
            .members
            .0
            .iter()
            .map(|m| ChannelId::parse(m).ok())
            .collect::<Option<_>>()?,
    };
    group.validate().ok()?;
    Some(group)
}

fn layout(d: &LayoutDto) -> Option<SavedLayout> {
    let grid = GridSize::from_cells(d.grid_cells)?;
    if d.slots.0.len() != d.grid_cells {
        return None;
    }
    let slots = d
        .slots
        .0
        .iter()
        .map(|slot| optional_id(slot.as_deref(), ChannelId::parse))
        .collect::<Option<Vec<_>>>()?;
    let layout = SavedLayout::from_parts(
        LayoutId::parse(&d.id).ok()?,
        d.name.trim().to_string(),
        optional_id(d.site_id.as_deref(), SiteId::parse)?,
        grid,
        optional_id(d.owner_id.as_deref(), UserId::parse)?,
        slots,
    );
    layout.validate().ok()?;
    Some(layout)
}

fn account(d: &UserDto) -> Option<ImportUser> {
    let user = User {
        id: UserId::parse(&d.user.id).ok()?,
        username: d.user.username.trim().to_string(),
        display_name: d.user.display_name.trim().to_string(),
        role: Role::parse(&d.user.role)?,
        disabled: d.user.disabled,
    };
    user.validate().ok()?;
    let hash = &d.password_hash.0;
    if hash.len() > MAX_TEXT_CHARS || check_password_hash(hash).is_err() {
        return None;
    }
    if d.grants.0.len() > MAX_GRANTS {
        return None;
    }
    let grants = d
        .grants
        .0
        .iter()
        .map(|g| grant(g, &user.id))
        .collect::<Option<_>>()?;
    Some(ImportUser {
        user,
        password_hash: hash.clone(),
        grants,
    })
}

fn grant(d: &GrantDto, user: &UserId) -> Option<Grant> {
    let scope = match (d.scope.as_str(), d.id.as_deref()) {
        ("global", None) => Scope::Global,
        ("site", Some(id)) => Scope::Site(SiteId::parse(id).ok()?),
        ("channel", Some(id)) => Scope::Channel(ChannelId::parse(id).ok()?),
        _ => return None,
    };
    Some(Grant {
        user_id: user.clone(),
        scope,
        action: Action::parse(&d.action)?,
    })
}

/// The file's device passwords, by device id; passwords of devices the file doesn't hold
/// are left out.
fn credentials(
    dtos: &[CredentialDto],
    devices: &[Device],
) -> Option<BTreeMap<DeviceId, DeviceCredential>> {
    if dtos.len() > MAX_ROWS {
        return None;
    }
    let in_file: HashSet<&DeviceId> = devices.iter().map(|d| &d.id).collect();
    let mut seen = HashSet::new();
    let mut found = BTreeMap::new();
    for d in dtos {
        let id = DeviceId::parse(&d.device_id).ok()?;
        let fits = device_username_fits(&d.username)
            && d.password.0.expose().len() <= MAX_DEVICE_PASSWORD_BYTES;
        if !fits || !seen.insert(id.clone()) {
            return None;
        }
        if in_file.contains(&id) {
            let credential = DeviceCredential {
                username: d.username.clone(),
                password: d.password.0.clone(),
            };
            found.insert(id, credential);
        }
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{PW, TestStore};
    use crate::{CredentialChange, ProbeResult, ProbedChannel};
    use serde_json::{Value, json};
    use std::collections::BTreeSet;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;
    use vms_security::{MemorySecretStore, SecretStore};
    use vms_storage::{AuditEvent, Database};

    const PASSPHRASE: &str = "Kopi susu gula aren 2026";
    const OTHER_PASSPHRASE: &str = "Teh manis pakai es 2026";
    const NVR_PW: &str = "Nvr-device-pw-1";
    const DVR_PW: &str = "Dvr-device-pw-2";
    const MOVED_PW: &str = "Moved-device-pw-3";
    const LOCAL_PW: &str = "Local-device-pw-4";
    const EDITED_PW: &str = "Edited-device-pw-5";
    const SARI_PW: &str = "Sari-Passw0rd!";
    const DEWI_PW: &str = "Dewi-Passw0rd!";
    const BUDI_PW: &str = "Budi-Passw0rd!";
    const WRONG_PW: &str = "Wrong-Passw0rd!";
    const EVERYTHING: ExportOptions = ExportOptions {
        include_passwords: true,
        include_users: true,
    };

    /// The computer setup files come from: the system owner `admin` (signed in), the
    /// administrators `sari` and `dewi` (disabled) and the operator `budi`; the site
    /// "Jakarta HQ" with an area; a Hikvision recorder (cameras Lobby and Gate) and a Dahua
    /// recorder (camera Yard) with saved passwords, and a Generic RTSP camera without one;
    /// a camera group, the shared layout "Morning", budi's own layout and admin's last view.
    struct Source {
        svc: AppService,
        store: Arc<TestStore>,
        site: Site,
        nvr: Device,
        dvr: Device,
        cam: Device,
        lobby: Channel,
        budi: User,
    }

    impl Source {
        fn new() -> Self {
            Self::on(Database::open_in_memory().unwrap())
        }

        fn on(db: Database) -> Self {
            let store = Arc::new(TestStore::default());
            let svc = AppService::new(db, store.clone());
            svc.bootstrap_admin("admin", "Admin", PW).unwrap();
            svc.login("admin", PW).unwrap();
            let site = Site::new("Jakarta HQ", "Asia/Jakarta").unwrap();
            let mut nvr = Device::new(
                site.id.clone(),
                "NVR Lobby",
                Vendor::Hikvision,
                "192.168.1.10",
            );
            let cameras = svc
                .add_device(
                    Some(&site),
                    &mut nvr,
                    Some(&DeviceCredential::new("admin", NVR_PW)),
                    &probe(DeviceKind::Nvr, &[(1, "Lobby"), (2, "Gate")]),
                )
                .unwrap();
            let area = Area::new(site.id.clone(), None, "Lantai 1").unwrap();
            svc.db.lock().upsert_area(&area).unwrap();
            let lobby = Channel {
                area_id: Some(area.id.clone()),
                ..cameras[0].clone()
            };
            svc.save_channel(&lobby).unwrap();
            let gate = cameras[1].clone();
            let mut dvr = Device::new(site.id.clone(), "DVR Gudang", Vendor::Dahua, "192.168.1.11");
            svc.add_device(
                None,
                &mut dvr,
                Some(&DeviceCredential::new("viewer", DVR_PW)),
                &probe(DeviceKind::Dvr, &[(1, "Yard")]),
            )
            .unwrap();
            let mut cam = Device::new(
                site.id.clone(),
                "Kamera Parkir",
                Vendor::GenericRtsp,
                "192.168.1.12",
            );
            svc.add_device(
                None,
                &mut cam,
                None,
                &probe(DeviceKind::IpCamera, &[(1, "Parkir")]),
            )
            .unwrap();

            let sari = User::new("sari", "Sari", Role::Administrator).unwrap();
            svc.create_user(&sari, SARI_PW, &[]).unwrap();
            let dewi = User {
                disabled: true,
                ..User::new("dewi", "Dewi", Role::Administrator).unwrap()
            };
            svc.create_user(&dewi, DEWI_PW, &[]).unwrap();
            let budi = User::new("budi", "Budi", Role::Operator).unwrap();
            let grant = |scope, action| Grant {
                user_id: budi.id.clone(),
                scope,
                action,
            };
            let grants = [
                grant(Scope::Site(site.id.clone()), Action::ViewLive),
                grant(Scope::Channel(lobby.id.clone()), Action::ViewRecording),
                grant(Scope::Global, Action::Snapshot),
            ];
            svc.create_user(&budi, BUDI_PW, &grants).unwrap();

            let mut group = CameraGroup::new("Pintu", Some(site.id.clone())).unwrap();
            group.members = vec![lobby.id.clone(), gate.id.clone()];
            svc.save_group(&group).unwrap();
            let mut morning =
                SavedLayout::new("Morning", Some(site.id.clone()), GridSize::Four).unwrap();
            morning.fill([lobby.id.clone(), gate.id.clone()]);
            svc.save_layout(&morning).unwrap();
            let mut own = SavedLayout::new("Budi view", None, GridSize::One).unwrap();
            own.owner = Some(budi.id.clone());
            own.fill([lobby.id.clone()]);
            svc.db.lock().save_layout(&own).unwrap();
            svc.save_last_view(GridSize::Four, &[Some(gate.id.clone())])
                .unwrap();
            Self {
                svc,
                store,
                site,
                nvr,
                dvr,
                cam,
                lobby,
                budi,
            }
        }

        /// The setup, exported by `admin` with `opts`.
        fn export(&self, opts: ExportOptions) -> ExportResult {
            self.svc.export_setup(opts, PW, PASSPHRASE).unwrap()
        }
    }

    fn probe(kind: DeviceKind, cameras: &[(u32, &str)]) -> ProbeResult {
        let now = Utc::now();
        let mut probe = ProbeResult::new(kind, now);
        for (index, name) in cameras {
            probe = probe.with_channel(ProbedChannel::new(*index, *name));
        }
        probe.capabilities = CapabilitySet::new(vec![CapabilityRecord::new(
            CapabilityKind::LiveView,
            CapabilityStatus::Supported,
            "RTSP answered",
            now,
        )]);
        probe
    }

    /// A computer without accounts, with a password store that lists its entries.
    fn first_run() -> (AppService, Arc<TestStore>) {
        let store = Arc::new(TestStore::default());
        let svc = AppService::new(Database::open_in_memory().unwrap(), store.clone());
        (svc, store)
    }

    /// A computer whose system owner `owner` is signed in.
    fn signed_in() -> (AppService, Arc<TestStore>) {
        let (svc, store) = first_run();
        svc.bootstrap_admin("owner", "Owner", PW).unwrap();
        svc.login("owner", PW).unwrap();
        (svc, store)
    }

    /// A signed-in computer that imported `src`'s setup with its device passwords.
    fn imported(src: &Source) -> (AppService, Arc<TestStore>) {
        let (dst, store) = signed_in();
        let opened = dst
            .open_setup(&src.export(EVERYTHING).bytes, PASSPHRASE)
            .unwrap();
        dst.import_setup(&opened, &ImportOptions::default())
            .unwrap();
        (dst, store)
    }

    /// Importing the accounts, signing in as `username`.
    fn proof(username: &str, password: &str) -> ImportOptions {
        ImportOptions {
            import_users: true,
            admin_proof: Some((username.into(), SecretString::new(password))),
            ..ImportOptions::default()
        }
    }

    fn key(device: &Device) -> CredentialRef {
        CredentialRef::for_device(&device.id)
    }

    fn validation(e: VmsError) -> String {
        match e {
            VmsError::Validation(text) => text,
            other => panic!("expected a validation error, got {other:?}"),
        }
    }

    fn open_error(svc: &AppService, file: &[u8]) -> String {
        validation(svc.open_setup(file, PASSPHRASE).unwrap_err())
    }

    fn damaged_text(part: &str) -> String {
        format!("The setup file is damaged ({part})")
    }

    /// Audit events of `action`, newest first.
    fn audited(svc: &AppService, action: &str) -> Vec<AuditEvent> {
        let events = svc.db.lock().audit_events(1000).unwrap();
        events.into_iter().filter(|e| e.action == action).collect()
    }

    /// `json` sealed with [`PASSPHRASE`].
    fn sealed(json: &[u8]) -> Vec<u8> {
        setup_crypto::seal_with(PASSPHRASE, json, TEST_KDF).unwrap()
    }

    /// `file` with its JSON changed by `edit`, sealed again.
    fn crafted(file: &[u8], edit: impl FnOnce(&mut Value)) -> Vec<u8> {
        let json = open_setup_file(PASSPHRASE, file).unwrap();
        let mut value: Value = serde_json::from_slice(&json).unwrap();
        edit(&mut value);
        sealed(&serde_json::to_vec(&value).unwrap())
    }

    fn file_json(file: &[u8]) -> Value {
        serde_json::from_slice(&open_setup_file(PASSPHRASE, file).unwrap()).unwrap()
    }

    #[test]
    fn an_export_needs_the_account_password_a_passphrase_and_the_owner_for_secrets() {
        let src = Source::new();
        let plain = ExportOptions::default();
        let err = src.svc.export_setup(plain, WRONG_PW, PASSPHRASE);
        assert_eq!(validation(err.unwrap_err()), WRONG_ACCOUNT_PASSWORD);
        let err = src.svc.export_setup(plain, PW, "  too short   ");
        assert_eq!(
            validation(err.unwrap_err()),
            "passphrase must be at least 16 characters"
        );

        src.svc.login("sari", SARI_PW).unwrap();
        for opts in [
            ExportOptions {
                include_passwords: true,
                ..plain
            },
            ExportOptions {
                include_users: true,
                ..plain
            },
        ] {
            let err = src.svc.export_setup(opts, SARI_PW, PASSPHRASE).unwrap_err();
            assert_eq!(validation(err), OWNER_ONLY);
        }
        let export = src.svc.export_setup(plain, SARI_PW, PASSPHRASE).unwrap();
        assert_eq!((export.counts.passwords, export.counts.users), (0, 0));
        assert_eq!(export.counts.devices, 3);
        src.svc.login("budi", BUDI_PW).unwrap();
        let err = src
            .svc
            .export_setup(plain, BUDI_PW, PASSPHRASE)
            .unwrap_err();
        assert!(matches!(err, VmsError::PermissionDenied { .. }), "{err:?}");

        let exports = audited(&src.svc, "setup.export");
        let failed: Vec<_> = exports
            .iter()
            .filter(|e| e.outcome == "failed")
            .map(|e| e.detail.as_str())
            .collect();
        assert_eq!(
            failed,
            [
                format!("passwords=false users=true error=invalid input: {OWNER_ONLY}"),
                format!("passwords=true users=false error=invalid input: {OWNER_ONLY}"),
                "passwords=false users=false error=invalid input: passphrase must be at least \
                 16 characters"
                    .to_string(),
                format!(
                    "passwords=false users=false error=invalid input: {WRONG_ACCOUNT_PASSWORD}"
                ),
            ]
        );
        assert_eq!(exports.len(), 5, "budi was turned away before the export");
        for e in &exports {
            for secret in [WRONG_PW, PW, SARI_PW, BUDI_PW, PASSPHRASE, "too short"] {
                assert!(!e.detail.contains(secret), "{}", e.detail);
            }
        }
    }

    #[test]
    fn an_export_without_accounts_leaves_out_personal_layouts_last_views_and_local_state() {
        let src = Source::new();
        let export = src.export(ExportOptions::default());
        assert_eq!(
            export.counts,
            SetupCounts {
                sites: 1,
                areas: 1,
                devices: 3,
                channels: 4,
                groups: 1,
                layouts: 1,
                passwords: 0,
                users: 0,
            }
        );
        let value = file_json(&export.bytes);
        let members: BTreeSet<_> = value.as_object().unwrap().keys().cloned().collect();
        let expected = [
            "format",
            "version",
            "app_version",
            "schema_version",
            "exported_at",
            "includes_passwords",
            "includes_users",
            "sites",
            "areas",
            "devices",
            "channels",
            "capabilities",
            "groups",
            "layouts",
            "credentials",
            "users",
        ];
        assert_eq!(members, expected.into_iter().map(String::from).collect());
        assert_eq!(value["format"], "unified-vms-setup");
        assert_eq!(value["version"], 1);
        assert_eq!(value["layouts"][0]["name"], "Morning");
        assert_eq!(value["credentials"], json!([]));
        assert_eq!(value["users"], json!([]));
        for device in value["devices"].as_array().unwrap() {
            for local in ["credential_ref", "clock_offset_ms", "last_probed_at"] {
                assert!(device.get(local).is_none(), "{device}");
            }
        }
        assert_eq!(value["capabilities"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn a_whole_setup_moves_to_a_new_computer_and_signs_in_the_proven_administrator() {
        let src = Source::new();
        let export = src.export(EVERYTHING);
        assert_eq!(
            export.counts,
            SetupCounts {
                sites: 1,
                areas: 1,
                devices: 3,
                channels: 4,
                groups: 1,
                layouts: 2,
                passwords: 2,
                users: 4,
            }
        );
        assert!(export.missing_passwords.is_empty(), "{export:?}");
        assert_eq!(export.sha256_prefix.len(), 16);
        assert!(export.sha256_prefix.bytes().all(|b| b.is_ascii_hexdigit()));
        let exported = &audited(&src.svc, "setup.export")[0];
        assert_eq!(
            exported.detail,
            format!(
                "passwords=true users=true sites=1 devices=3 cameras=4 groups=1 layouts=2 \
                 secrets=2 accounts=4 missing_passwords=0 sha256={}",
                export.sha256_prefix
            )
        );

        let store = Arc::new(MemorySecretStore::persistent_for_tests());
        let dst = AppService::new(Database::open_in_memory().unwrap(), store.clone());
        let opened = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        let summary = opened.summary();
        assert_eq!(summary.counts, export.counts);
        assert_eq!(summary.sha256_prefix, export.sha256_prefix);
        assert_eq!(summary.app_version, APP_VERSION);
        assert!(summary.includes_passwords && summary.includes_users);
        assert_eq!(summary.admin_usernames, ["admin", "sari"]);
        let preview = opened.preview();
        let created = |n| Counts {
            created: n,
            ..Counts::default()
        };
        assert_eq!(preview.stats.sites, created(1));
        assert_eq!(preview.stats.devices, created(3));
        assert_eq!(preview.stats.channels, created(4));
        assert_eq!(preview.stats.users, created(4));
        assert_eq!(preview.stats.layouts, created(2));
        assert_eq!(preview.stats.dropped.global_grants, 1);
        assert!(!preview.overwrites());
        assert!(preview.skipped.is_empty(), "{preview:?}");
        let accounts: Vec<_> = preview
            .accounts
            .iter()
            .map(|a| (a.username.as_str(), a.role, a.disabled, a.grants, a.outcome))
            .collect();
        assert_eq!(
            accounts,
            [
                ("admin", Role::SystemOwner, false, 0, AccountOutcome::New),
                ("budi", Role::Operator, false, 2, AccountOutcome::New),
                ("dewi", Role::Administrator, true, 0, AccountOutcome::New),
                ("sari", Role::Administrator, false, 0, AccountOutcome::New),
            ]
        );
        assert!(preview.accounts.iter().all(|a| !a.demoted));

        let report = dst
            .import_setup(&opened, &proof(" Sari ", SARI_PW))
            .unwrap();
        assert_eq!(report.stats, preview.stats);
        let created: Vec<_> = report
            .created_users
            .iter()
            .map(|u| u.username.as_str())
            .collect();
        assert_eq!(created, ["admin", "budi", "dewi", "sari"]);
        assert_eq!(
            report.signed_in.as_ref().map(|u| u.username.as_str()),
            Some("sari")
        );
        assert_eq!(dst.current_user().unwrap().username, "sari");
        assert!(report.kept_users.is_empty() && report.demoted_users.is_empty());
        assert!(report.renamed_sites.is_empty() && report.skipped.is_empty());
        let with_file: BTreeSet<_> = report.devices_with_file_password.iter().cloned().collect();
        assert_eq!(
            with_file,
            BTreeSet::from([src.nvr.id.clone(), src.dvr.id.clone()])
        );
        assert!(report.devices_needing_password.is_empty(), "{report:?}");

        for (device, password) in [(&src.nvr, NVR_PW), (&src.dvr, DVR_PW)] {
            let saved = store.get(&key(device)).unwrap().unwrap();
            assert_eq!(saved.password.expose(), password);
            let here = dst.db.lock().device(&device.id).unwrap();
            assert_eq!(here.credential_ref, Some(key(device)));
        }
        let cam = dst.db.lock().device(&src.cam.id).unwrap();
        assert_eq!(cam.credential_ref, None);
        let nvr = dst.db.lock().device(&src.nvr.id).unwrap();
        assert_eq!((nvr.kind, nvr.last_probed_at), (DeviceKind::Nvr, None));
        let evidence = dst.db.lock().capabilities(&src.nvr.id).unwrap();
        assert_eq!(evidence.records().len(), 1);
        let lobby = dst.db.lock().channel(&src.lobby.id).unwrap();
        assert_eq!(lobby.area_id, src.lobby.area_id);
        let layouts = dst.db.lock().layouts().unwrap();
        let names: BTreeSet<_> = layouts
            .iter()
            .map(|l| (l.name.as_str(), l.owner.clone()))
            .collect();
        assert_eq!(
            names,
            BTreeSet::from([("Budi view", Some(src.budi.id.clone())), ("Morning", None)])
        );
        let morning = layouts.iter().find(|l| l.name == "Morning").unwrap();
        assert_eq!(morning.slots()[0].as_ref(), Some(&src.lobby.id));
        assert_eq!(dst.db.lock().groups().unwrap()[0].members.len(), 2);
        let grants = dst.db.lock().grants(&src.budi.id).unwrap();
        assert_eq!(grants.len(), 2);
        assert!(
            grants.iter().all(|g| g.scope != Scope::Global),
            "{grants:?}"
        );

        let import = &audited(&dst, "setup.import")[0];
        assert_eq!(import.outcome, "success");
        assert_eq!(import.username.as_deref(), Some("sari"));
        assert!(
            import.detail.contains("with_accounts=true")
                && import.detail.contains("devices=3/0/0")
                && import
                    .detail
                    .contains("passwords_from_file=2 dropped_passwords=0"),
            "{}",
            import.detail
        );
        let creates = audited(&dst, "user.create");
        assert_eq!(creates.len(), 4);
        assert!(creates.iter().any(
            |e| e.target == "budi" && e.detail == "source=setup-import role=operator grants=2"
        ));
        let logins = audited(&dst, "auth.login");
        assert_eq!(logins[0].detail, "source=setup-import");

        // The others sign in with the passwords they had on the other computer.
        dst.logout();
        dst.login("budi", BUDI_PW).unwrap();
        assert!(dst.login("dewi", DEWI_PW).is_err(), "still disabled");
    }

    #[test]
    fn setup_restore_preserves_onvif_source_identity() {
        let src = Source::new();
        let mut device = Device::new(
            src.site.id.clone(),
            "ONVIF Camera",
            Vendor::Onvif,
            "192.0.2.2",
        );
        let mut probe = ProbeResult::new(DeviceKind::IpCamera, Utc::now());
        let mut found = ProbedChannel::new(1, "Entrance");
        found.onvif_source_token = Some("source 1 ".into());
        probe.channels.push(found);
        let cameras = src.svc.add_device(None, &mut device, None, &probe).unwrap();
        let (dst, _) = imported(&src);
        let restored = dst.db.lock().channels(&device.id).unwrap();
        assert_eq!(restored, cameras);
    }

    #[test]
    fn a_first_run_import_without_accounts_leaves_the_computer_without_any() {
        let src = Source::new();
        let (dst, store) = first_run();
        let opened = dst
            .open_setup(&src.export(EVERYTHING).bytes, PASSPHRASE)
            .unwrap();
        let report = dst
            .import_setup(&opened, &ImportOptions::default())
            .unwrap();
        assert_eq!(report.signed_in, None);
        assert!(report.created_users.is_empty());
        assert_eq!(
            report.skipped,
            [SkippedRow {
                kind: RowKind::Layout,
                name: "Budi view".into(),
                reason: SkipReason::OwnerNotImported,
            }]
        );
        assert_eq!(report.stats.users, Counts::default());
        assert!(dst.needs_bootstrap().unwrap());
        assert_eq!(dst.current_user(), None);
        assert!(store.has(&key(&src.nvr)) && store.has(&key(&src.dvr)));
        let import = &audited(&dst, "setup.import")[0];
        assert_eq!(
            (import.user_id.as_ref(), import.outcome.as_str()),
            (None, "success")
        );
        assert!(
            import.detail.contains("with_accounts=false"),
            "{}",
            import.detail
        );
        dst.bootstrap_admin("owner", "Owner", PW).unwrap();
    }

    #[test]
    fn a_first_run_import_of_accounts_needs_an_enabled_administrator_from_the_file() {
        let src = Source::new();
        let (dst, store) = first_run();
        let opened = dst
            .open_setup(&src.export(EVERYTHING).bytes, PASSPHRASE)
            .unwrap();
        let attempts = [
            ImportOptions {
                import_users: true,
                ..ImportOptions::default()
            },
            proof("sari", WRONG_PW),
            proof("budi", BUDI_PW),
            proof("nobody", PW),
            proof("dewi", DEWI_PW),
        ];
        for opts in attempts {
            let err = dst.import_setup(&opened, &opts).unwrap_err();
            assert_eq!(validation(err), PROOF_NEEDED, "{opts:?}");
        }
        assert!(dst.needs_bootstrap().unwrap());
        assert!(dst.db.lock().sites().unwrap().is_empty());
        assert_eq!(store.puts.load(Ordering::SeqCst), 0);
        assert!(dst.db.lock().audit_events(100).unwrap().is_empty());
    }

    #[test]
    fn a_signed_in_import_keeps_saved_passwords_unless_asked_to_replace_them() {
        let src = Source::new();
        let export = src.export(EVERYTHING);
        let (dst, store) = signed_in();
        let first = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        assert!(first.preview().replaceable_passwords.is_empty());
        let report = dst.import_setup(&first, &ImportOptions::default()).unwrap();
        assert!(report.created_users.is_empty(), "accounts only when asked");
        let nvr = dst.db.lock().device(&src.nvr.id).unwrap();
        let local = CredentialChange::Replace(DeviceCredential::new("admin", LOCAL_PW));
        dst.update_device(&nvr, local, None).unwrap();

        let again = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        let preview = again.preview();
        let names: Vec<_> = preview
            .replaceable_passwords
            .iter()
            .map(|d| d.name.as_str())
            .collect();
        assert_eq!(names, ["DVR Gudang", "NVR Lobby"]);
        assert!(preview.overwrites());
        let kept = dst.import_setup(&again, &ImportOptions::default()).unwrap();
        assert_eq!(kept.stats.devices.updated, 3);
        assert!(kept.devices_with_file_password.is_empty());
        assert_eq!(store.password(&key(&src.nvr)).as_deref(), Some(LOCAL_PW));

        let third = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        let replace = ImportOptions {
            replace_saved_passwords: true,
            ..ImportOptions::default()
        };
        let replaced = dst.import_setup(&third, &replace).unwrap();
        assert_eq!(replaced.devices_with_file_password.len(), 2);
        assert_eq!(store.password(&key(&src.nvr)).as_deref(), Some(NVR_PW));
        assert!(audited(&dst, "user.create").is_empty());
    }

    #[test]
    fn a_changed_address_drops_the_saved_password_unless_the_file_has_one() {
        let src = Source::new();
        let (dst, store) = imported(&src);
        let (other, other_store) = imported(&src);
        let mut moved = src.nvr.clone();
        moved.host = "192.168.1.20".into();
        let new_password = CredentialChange::Replace(DeviceCredential::new("admin", MOVED_PW));
        src.svc.update_device(&moved, new_password, None).unwrap();

        let without = src.export(ExportOptions::default()).bytes;
        let opened = dst.open_setup(&without, PASSPHRASE).unwrap();
        let changes = &opened.preview().address_changes;
        assert_eq!(changes.len(), 1);
        assert_eq!(
            changes[0].to_string(),
            "NVR Lobby: 192.168.1.10:80 → 192.168.1.20:80"
        );
        assert_eq!(changes[0].password, PasswordPlan::DropLocal);
        let report = dst
            .import_setup(&opened, &ImportOptions::default())
            .unwrap();
        assert_eq!(
            report.stats.dropped_passwords,
            std::slice::from_ref(&src.nvr.id)
        );
        assert!(!store.has(&key(&src.nvr)), "never sent to the new address");
        let nvr = DeviceRow {
            id: src.nvr.id.clone(),
            name: "NVR Lobby".into(),
        };
        assert_eq!(report.devices_needing_password, [nvr]);
        let here = dst.db.lock().device(&src.nvr.id).unwrap();
        assert_eq!(
            (here.host.as_str(), here.credential_ref),
            ("192.168.1.20", None)
        );

        // A file with passwords brings the one saved for the new address.
        let with = src.export(EVERYTHING).bytes;
        let opened = other.open_setup(&with, PASSPHRASE).unwrap();
        assert_eq!(
            opened.preview().address_changes[0].password,
            PasswordPlan::FromFile
        );
        let report = other
            .import_setup(&opened, &ImportOptions::default())
            .unwrap();
        assert_eq!(
            report.devices_with_file_password,
            std::slice::from_ref(&src.nvr.id)
        );
        assert!(report.stats.dropped_passwords.is_empty());
        assert_eq!(
            other_store.password(&key(&src.nvr)).as_deref(),
            Some(MOVED_PW)
        );

        // A device here without a password takes the file's without asking.
        let opened = dst.open_setup(&with, PASSPHRASE).unwrap();
        let report = dst
            .import_setup(&opened, &ImportOptions::default())
            .unwrap();
        assert_eq!(
            report.devices_with_file_password,
            std::slice::from_ref(&src.nvr.id)
        );
        assert_eq!(store.password(&key(&src.nvr)).as_deref(), Some(MOVED_PW));
        assert_eq!(store.password(&key(&src.dvr)).as_deref(), Some(DVR_PW));
    }

    #[test]
    fn an_ezviz_camera_saved_by_an_older_version_keeps_its_password() {
        let code = DeviceCredential::new("admin", "ABCDEF");
        // Older versions saved an EZVIZ camera with the web port of a new device, which it
        // doesn't use (save_device still does); the app now saves its video port there.
        let legacy = |svc: &AppService, camera: &Device| {
            let mut camera = camera.clone();
            svc.save_device(&mut camera, Some(&code)).unwrap();
            assert_eq!((camera.http_port, camera.rtsp_port), (80, 554));
        };
        let current = |svc: &AppService, camera: &Device| {
            let mut camera = camera.clone();
            let found = probe(DeviceKind::IpCamera, &[(1, "Teras")]);
            svc.add_device(None, &mut camera, Some(&code), &found)
                .unwrap();
            assert_eq!((camera.http_port, camera.rtsp_port), (554, 554));
        };
        for legacy_here in [true, false] {
            let src = Source::new();
            let (dst, store) = imported(&src);
            let camera = Device::new(src.site.id.clone(), "Teras", Vendor::Ezviz, "192.168.1.13");
            if legacy_here {
                legacy(&dst, &camera);
                current(&src.svc, &camera);
            } else {
                current(&dst, &camera);
                legacy(&src.svc, &camera);
            }
            let without = src.export(ExportOptions::default()).bytes;
            let opened = dst.open_setup(&without, PASSPHRASE).unwrap();
            let changes = &opened.preview().address_changes;
            assert!(changes.is_empty(), "{legacy_here}: {changes:?}");
            let report = dst
                .import_setup(&opened, &ImportOptions::default())
                .unwrap();
            assert!(report.stats.dropped_passwords.is_empty(), "{legacy_here}");
            assert_eq!(store.password(&key(&camera)).as_deref(), Some("ABCDEF"));
            let here = dst.db.lock().device(&camera.id).unwrap();
            assert_eq!(here.credential_ref, Some(key(&camera)));
            assert_eq!(
                (here.http_port, here.rtsp_port),
                (554, 554),
                "{legacy_here}"
            );
        }
    }

    #[test]
    fn a_site_whose_name_is_taken_here_gets_a_new_name_or_merges() {
        let src = Source::new();
        let export = src.export(ExportOptions::default());
        for merge in [false, true] {
            let (dst, _) = signed_in();
            let here = Site::new("jakarta HQ", "Asia/Makassar").unwrap();
            dst.save_site(&here).unwrap();
            let opened = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
            assert_eq!(
                opened.preview().site_collisions,
                [SiteCollision {
                    file_name: "Jakarta HQ".into(),
                    local_id: here.id.clone(),
                    local_name: "jakarta HQ".into(),
                    new_name: "Jakarta HQ (2)".into(),
                }]
            );
            let opts = ImportOptions {
                merge_sites_by_name: merge,
                ..ImportOptions::default()
            };
            let report = dst.import_setup(&opened, &opts).unwrap();
            let sites = dst.sites().unwrap();
            let nvr = dst.db.lock().device(&src.nvr.id).unwrap();
            let (count, site_id, name) = if merge {
                (1, &here.id, "jakarta HQ")
            } else {
                (2, &src.site.id, "Jakarta HQ (2)")
            };
            assert_eq!(sites.len(), count, "merge={merge}");
            assert_eq!(&nvr.site_id, site_id, "merge={merge}");
            assert_eq!(
                report.renamed_sites,
                [RenamedSite {
                    file_name: "Jakarta HQ".into(),
                    name: name.into(),
                }]
            );
            let site = dst.db.lock().site(site_id).unwrap();
            assert_eq!(site.timezone, "Asia/Jakarta", "merge={merge}");
        }
    }

    #[test]
    fn files_that_dont_open_are_refused_and_audited_without_secrets() {
        let src = Source::new();
        let export = src.export(EVERYTHING);
        let (dst, store) = signed_in();
        let err = dst.open_setup(&export.bytes, OTHER_PASSPHRASE).unwrap_err();
        assert_eq!(validation(err), "wrong passphrase or damaged file");
        let large = vec![0u8; MAX_SETUP_FILE_BYTES + 1];
        assert_eq!(open_error(&dst, &large), TOO_LARGE);
        let not_a_file = br#"{"format":"unified-vms-setup"}"#;
        assert_eq!(open_error(&dst, not_a_file), "not a Unified VMS setup file");

        let opens = audited(&dst, "setup.import");
        let details: Vec<_> = opens.iter().map(|e| e.detail.as_str()).collect();
        assert_eq!(
            details,
            [
                format!(
                    "step=open sha256={} error=invalid input: not a Unified VMS setup file",
                    fingerprint(not_a_file)
                ),
                format!("step=open sha256=- error=invalid input: {TOO_LARGE}"),
                format!(
                    "step=open sha256={} error=invalid input: wrong passphrase or damaged file",
                    export.sha256_prefix
                ),
            ]
        );
        assert!(opens.iter().all(|e| e.outcome == "failed"));
        assert!(store.refs().is_empty());

        // On a computer without accounts there is nobody to audit.
        let (fresh, _) = first_run();
        assert_eq!(open_error(&fresh, b"nope"), "not a Unified VMS setup file");
        assert!(fresh.db.lock().audit_events(10).unwrap().is_empty());
    }

    #[test]
    fn crafted_files_are_refused_without_repeating_what_they_hold() {
        type Edit = Box<dyn Fn(&mut Value)>;
        let src = Source::new();
        let file = src.export(EVERYTHING).bytes;
        let (dst, store) = signed_in();
        let many = |list: &'static str, n: usize| -> Edit {
            Box::new(move |v: &mut Value| {
                let first = v[list][0].clone();
                v[list] = (0..n)
                    .map(|_| {
                        let mut row = first.clone();
                        row["id"] = json!(SiteId::new().to_string());
                        row
                    })
                    .collect();
            })
        };
        let cases: Vec<(&str, Edit, String)> = vec![
            (
                "a password hash that isn't Argon2id",
                Box::new(|v| v["users"][0]["password_hash"] = json!("Secret-Hash-Value")),
                damaged_text("users"),
            ),
            ("1001 sites", many("sites", 1001), damaged_text("sites")),
            (
                "1001 layouts",
                many("layouts", 1001),
                damaged_text("layouts"),
            ),
            (
                "1025 cameras in a group",
                Box::new(|v| {
                    v["groups"][0]["members"] = (0..1025)
                        .map(|_| json!(ChannelId::new().to_string()))
                        .collect();
                }),
                damaged_text("groups"),
            ),
            (
                "an id that isn't a UUID",
                Box::new(|v| v["sites"][0]["id"] = json!("site-hunter2")),
                damaged_text("sites"),
            ),
            (
                "an id in braces",
                Box::new(|v| {
                    let id = format!("{{{}}}", v["areas"][0]["id"].as_str().unwrap());
                    v["areas"][0]["id"] = json!(id);
                }),
                damaged_text("areas"),
            ),
            (
                "a device listed twice",
                Box::new(|v| v["devices"][1]["id"] = v["devices"][0]["id"].clone()),
                damaged_text("devices"),
            ),
            (
                "an account listed twice",
                Box::new(|v| v["users"][1]["user"]["id"] = v["users"][0]["user"]["id"].clone()),
                damaged_text("users"),
            ),
            (
                "more tiles than the grid has",
                Box::new(|v| {
                    v["layouts"][0]["slots"]
                        .as_array_mut()
                        .unwrap()
                        .push(Value::Null)
                }),
                damaged_text("layouts"),
            ),
            (
                "a grid that doesn't exist",
                Box::new(|v| v["layouts"][0]["grid_cells"] = json!(5)),
                damaged_text("layouts"),
            ),
            (
                "a value of the wrong type",
                Box::new(|v| v["devices"][0]["http_port"] = json!("hunter2-secret")),
                damaged_text("devices"),
            ),
            (
                "a host that is too long",
                Box::new(|v| v["devices"][0]["host"] = json!("h".repeat(254))),
                damaged_text("devices"),
            ),
            (
                "a brand that doesn't exist",
                Box::new(|v| v["devices"][0]["vendor"] = json!("acme")),
                damaged_text("devices"),
            ),
            (
                "a stream path with a password",
                Box::new(|v| {
                    v["channels"][0]["live_path_override"] = json!("rtsp://admin:hunter2@x/1");
                }),
                damaged_text("channels"),
            ),
            (
                "a camera number out of range",
                Box::new(|v| v["channels"][0]["index"] = json!(0)),
                damaged_text("channels"),
            ),
            (
                "a name that reads backwards",
                Box::new(|v| v["sites"][0]["name"] = json!("Jakarta\u{202E}QH")),
                damaged_text("sites"),
            ),
            (
                "an area that is its own parent",
                Box::new(|v| v["areas"][0]["parent_id"] = v["areas"][0]["id"].clone()),
                damaged_text("areas"),
            ),
            (
                "a camera listed twice in a group",
                Box::new(|v| v["groups"][0]["members"][1] = v["groups"][0]["members"][0].clone()),
                damaged_text("groups"),
            ),
            (
                "evidence over 1 KiB",
                Box::new(|v| {
                    v["capabilities"][0]["records"][0]["evidence"] = json!("e".repeat(1025));
                }),
                damaged_text("capabilities"),
            ),
            (
                "a grant of an unknown kind",
                Box::new(|v| v["users"][1]["grants"][0]["scope"] = json!("planet")),
                damaged_text("users"),
            ),
            (
                "a blank display name",
                Box::new(|v| v["users"][0]["user"]["display_name"] = json!("  ")),
                damaged_text("users"),
            ),
            (
                "passwords the file says it doesn't have",
                Box::new(|v| v["includes_passwords"] = json!(false)),
                damaged_text("credentials"),
            ),
            (
                "accounts the file says it doesn't have",
                Box::new(|v| v["includes_users"] = json!(false)),
                damaged_text("users"),
            ),
            (
                "a device username with a line break",
                Box::new(|v| v["credentials"][0]["username"] = json!("admin\nroot")),
                damaged_text("credentials"),
            ),
            (
                "a device password over 1024 bytes",
                Box::new(|v| v["credentials"][0]["password"] = json!("p".repeat(1025))),
                damaged_text("credentials"),
            ),
            (
                "a list that isn't one",
                Box::new(|v| v["sites"] = json!({ "hunter2": 1 })),
                damaged_text("sites"),
            ),
            (
                "another format",
                Box::new(|v| v["format"] = json!("other-app")),
                damaged_text("header"),
            ),
            (
                "a version as text",
                Box::new(|v| v["version"] = json!("1")),
                damaged_text("header"),
            ),
            (
                "an export time that isn't one",
                Box::new(|v| v["exported_at"] = json!("yesterday")),
                damaged_text("header"),
            ),
            (
                "a newer file version",
                Box::new(|v| v["version"] = json!(2)),
                NEWER.to_string(),
            ),
            (
                "a newer database",
                Box::new(|v| v["schema_version"] = json!(99)),
                NEWER.to_string(),
            ),
        ];
        let leaks = [
            "hunter2",
            "Secret-Hash",
            "acme",
            "planet",
            "admin\nroot",
            "other-app",
        ];
        for (what, edit, expected) in cases {
            let err = open_error(&dst, &crafted(&file, |v| edit(v)));
            assert_eq!(err, expected, "{what}");
            assert!(
                !leaks.iter().any(|leak| err.contains(leak)),
                "{what}: {err}"
            );
        }

        let json = open_setup_file(PASSPHRASE, &file).unwrap();
        let broken: [(&[u8], &str); 4] = [
            (&json[..json.len() / 2], "contents"),
            (&[json.as_slice(), b"}"].concat(), "contents"),
            (b"\x00\x01 hunter2", "contents"),
            (b"[1, 2, 3]", "header"),
        ];
        for (json, part) in broken {
            assert_eq!(open_error(&dst, &sealed(json)), damaged_text(part));
        }
        assert_eq!(dst.sites().unwrap().len(), 0);
        assert!(store.refs().is_empty());
        let failed = audited(&dst, "setup.import");
        assert!(failed.iter().all(|e| e.outcome == "failed"));
        assert!(failed.iter().all(|e| !e.detail.contains("hunter2")));
    }

    /// Replaces every string in `value` that is exactly `from` with `to`.
    fn replace_strings(value: &mut Value, from: &str, to: &str) {
        match value {
            Value::String(s) if s == from => *s = to.to_string(),
            Value::Array(items) => items.iter_mut().for_each(|v| replace_strings(v, from, to)),
            Value::Object(members) => members
                .values_mut()
                .for_each(|v| replace_strings(v, from, to)),
            _ => {}
        }
    }

    #[test]
    fn unknown_members_and_local_state_in_a_file_are_ignored() {
        let src = Source::new();
        let stray = DeviceId::new();
        let file = crafted(&src.export(EVERYTHING).bytes, |v| {
            // A UUID in capitals is the same id: it comes in, and names its password entry,
            // in the lowercase form.
            let nvr = src.nvr.id.as_str();
            replace_strings(v, nvr, &nvr.to_uppercase());
            v["paths"] = json!({ "recordings": "/srv/video" });
            v.as_object_mut().unwrap().remove("areas");
            for device in v["devices"].as_array_mut().unwrap() {
                // Every device points at the recorder's password, as if it were its own.
                device["credential_ref"] = json!(format!("unified-vms/device/{}", src.nvr.id));
                device["clock_offset_ms"] = json!(3_600_000);
                device["last_probed_at"] = json!("2026-01-01T00:00:00Z");
                device["notes"] = json!("unknown member");
            }
            v["credentials"].as_array_mut().unwrap().push(json!({
                "device_id": stray.to_string(),
                "username": "admin",
                "password": "Stray-device-pw",
            }));
        });
        let (dst, store) = first_run();
        let opened = dst.open_setup(&file, PASSPHRASE).unwrap();
        assert_eq!(opened.summary().counts.passwords, 2);
        assert_eq!(opened.summary().counts.areas, 0);
        let report = dst
            .import_setup(&opened, &ImportOptions::default())
            .unwrap();
        assert_eq!(report.stats.dropped.channel_areas, 1);
        for device in dst.db.lock().devices(None).unwrap() {
            assert_eq!(device.clock_offset_ms, None, "{}", device.name);
            assert_eq!(device.last_probed_at, None, "{}", device.name);
            let own = (device.vendor != Vendor::GenericRtsp)
                .then(|| CredentialRef::for_device(&device.id));
            assert_eq!(device.credential_ref, own, "{}", device.name);
        }
        assert!(!store.has(&CredentialRef::for_device(&stray)));
        assert_eq!(store.refs().len(), 2);
        assert_eq!(store.password(&key(&src.nvr)).as_deref(), Some(NVR_PW));
        let lobby = dst.db.lock().channel(&src.lobby.id).unwrap();
        assert_eq!(lobby.device_id, src.nvr.id);
        assert_eq!(
            dst.db
                .lock()
                .capabilities(&src.nvr.id)
                .unwrap()
                .records()
                .len(),
            1
        );
    }

    #[test]
    fn passwords_passphrases_and_hashes_never_reach_the_database_audit_or_debug_output() {
        let dir = tempfile::tempdir().unwrap();
        let src = Source::on(Database::open(dir.path().join("source.db")).unwrap());
        let export = src.export(EVERYTHING);
        assert!(
            src.svc
                .export_setup(EVERYTHING, WRONG_PW, PASSPHRASE)
                .is_err()
        );
        let store = Arc::new(TestStore::default());
        let dst = AppService::new(Database::open(dir.path().join("dest.db")).unwrap(), store);
        assert!(dst.open_setup(&export.bytes, OTHER_PASSPHRASE).is_err());
        let opened = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        assert!(
            dst.import_setup(&opened, &proof("admin", WRONG_PW))
                .is_err()
        );
        let opts = proof("admin", PW);
        let report = dst.import_setup(&opened, &opts).unwrap();
        let bad_hash = crafted(&export.bytes, |v| {
            v["users"][0]["password_hash"] = json!("x")
        });
        assert!(dst.open_setup(&bad_hash, PASSPHRASE).is_err());
        // The first import changed this computer, and a first-run preview no longer holds.
        let again = dst.import_setup(&opened, &ImportOptions::default());
        assert_eq!(validation(again.unwrap_err()), SETUP_CHANGED);
        let reopened = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        let replace = ImportOptions {
            replace_saved_passwords: true,
            ..ImportOptions::default()
        };
        assert!(dst.import_setup(&reopened, &replace).is_ok());
        let outcomes: Vec<_> = audited(&dst, "setup.import")
            .into_iter()
            .map(|e| e.outcome)
            .collect();
        assert_eq!(outcomes, ["success", "failed", "failed", "success"]);

        let snapshot = src.svc.db.lock().snapshot().unwrap();
        let (credentials, _) = src.svc.exported_passwords(&snapshot.devices);
        let dto = SetupFileDto::new(&snapshot, EVERYTHING, credentials);
        assert_eq!((dto.credentials.len(), dto.users.len()), (2, 4));
        let debug = format!("{opened:?} {report:?} {opts:?} {export:?} {dto:?} {snapshot:?}");
        let mut texts = vec![debug];
        for svc in [&src.svc, &dst] {
            let events = svc.db.lock().audit_events(1000).unwrap();
            texts.extend(events.into_iter().map(|e| e.detail));
        }
        let hashes: Vec<_> = snapshot
            .users
            .iter()
            .map(|u| u.password_hash.as_str())
            .collect();
        let secrets = [
            NVR_PW,
            DVR_PW,
            PASSPHRASE,
            OTHER_PASSPHRASE,
            PW,
            SARI_PW,
            DEWI_PW,
            BUDI_PW,
            WRONG_PW,
        ];
        for text in &texts {
            for secret in secrets.iter().chain(&hashes) {
                assert!(!text.contains(secret), "a secret reached: {text}");
            }
            assert!(!text.contains("$argon2"), "a password hash reached: {text}");
        }

        drop((src, dst, opened));
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let path = entry.unwrap().path();
            let bytes = std::fs::read(&path).unwrap();
            for secret in secrets {
                assert!(
                    !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
                    "a password or passphrase reached {}",
                    path.display()
                );
            }
        }
    }

    #[test]
    fn password_store_writes_are_put_back_when_the_import_fails() {
        let src = Source::new();
        let export = src.export(EVERYTHING);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vms.db");
        let store = Arc::new(TestStore::default());
        let dst = AppService::new(Database::open(&path).unwrap(), store.clone());
        dst.bootstrap_admin("owner", "Owner", PW).unwrap();
        dst.login("owner", PW).unwrap();
        let first = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        dst.import_setup(&first, &ImportOptions::default()).unwrap();
        let nvr = dst.db.lock().device(&src.nvr.id).unwrap();
        let local = CredentialChange::Replace(DeviceCredential::new("admin", LOCAL_PW));
        dst.update_device(&nvr, local, None).unwrap();
        dst.delete_device(&src.dvr.id).unwrap();
        assert!(!store.has(&key(&src.dvr)));

        let opened = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        // While the passwords are saved, the site is renamed from another workstation.
        let (other_path, site_id) = (path.clone(), src.site.id.clone());
        store.on_put(move |key| {
            if key.as_str().starts_with("unified-vms/device/") {
                let other = Database::open(&other_path)?;
                let mut site = other.site(&site_id)?;
                site.name = "Kantor Pusat".into();
                other.upsert_site(&site)?;
            }
            Ok(())
        });
        let replace = ImportOptions {
            replace_saved_passwords: true,
            ..ImportOptions::default()
        };
        let err = dst.import_setup(&opened, &replace).unwrap_err();
        assert_eq!(validation(err), SETUP_CHANGED);
        assert_eq!(store.password(&key(&src.nvr)).as_deref(), Some(LOCAL_PW));
        assert!(!store.has(&key(&src.dvr)), "{:?}", store.refs());
        assert!(dst.db.lock().device(&src.dvr.id).is_err());
        assert_eq!(
            dst.db.lock().site(&src.site.id).unwrap().name,
            "Kantor Pusat"
        );
        let failed = &audited(&dst, "setup.import")[0];
        assert_eq!(failed.outcome, "failed");
        assert_eq!(
            failed.detail,
            format!(
                "step=import sha256={} error=invalid input: {SETUP_CHANGED}",
                export.sha256_prefix
            )
        );
    }

    #[test]
    fn a_device_edit_during_an_import_keeps_its_new_password() {
        let src = Source::new();
        let export = src.export(EVERYTHING);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vms.db");
        let store = Arc::new(TestStore::default());
        let dst = Arc::new(AppService::new(
            Database::open(&path).unwrap(),
            store.clone(),
        ));
        dst.bootstrap_admin("owner", "Owner", PW).unwrap();
        dst.login("owner", PW).unwrap();
        let first = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        dst.import_setup(&first, &ImportOptions::default()).unwrap();
        let nvr = dst.db.lock().device(&src.nvr.id).unwrap();
        let local = CredentialChange::Replace(DeviceCredential::new("admin", LOCAL_PW));
        dst.update_device(&nvr, local, None).unwrap();

        // The import stops at its first device password while the NVR gets a new password
        // here. Then the site is renamed from another workstation, so the import fails and
        // puts back what it wrote.
        let opened = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        let (paused_tx, paused) = mpsc::channel();
        let (resume, resume_rx) = mpsc::channel::<()>();
        let (other_path, site_id) = (path.clone(), src.site.id.clone());
        let mut first_write = true;
        store.on_put(move |key| {
            if key.as_str().starts_with("unified-vms/device/") && std::mem::take(&mut first_write) {
                paused_tx.send(()).unwrap();
                let _ = resume_rx.recv_timeout(Duration::from_millis(200));
                let other = Database::open(&other_path)?;
                let mut site = other.site(&site_id)?;
                site.name = "Kantor Pusat".into();
                other.upsert_site(&site)?;
            }
            Ok(())
        });
        let import = {
            let dst = dst.clone();
            let replace = ImportOptions {
                replace_saved_passwords: true,
                ..ImportOptions::default()
            };
            std::thread::spawn(move || dst.import_setup(&opened, &replace))
        };
        paused.recv_timeout(Duration::from_secs(10)).unwrap();
        let edit = {
            let dst = dst.clone();
            let edited = CredentialChange::Replace(DeviceCredential::new("admin", EDITED_PW));
            std::thread::spawn(move || dst.update_device(&nvr, edited, None))
        };
        let edited = edit.join().unwrap();
        let _ = resume.send(());
        assert_eq!(
            validation(import.join().unwrap().unwrap_err()),
            SETUP_CHANGED
        );
        edited.unwrap();
        assert_eq!(store.password(&key(&src.nvr)).as_deref(), Some(EDITED_PW));
        assert_eq!(
            dst.db.lock().device(&src.nvr.id).unwrap().credential_ref,
            Some(key(&src.nvr))
        );
    }

    #[test]
    fn a_password_store_that_fails_midway_leaves_nothing_behind() {
        let src = Source::new();
        let export = src.export(EVERYTHING);
        let device_key = |key: &CredentialRef| key.as_str().starts_with("unified-vms/device/");

        let (dst, store) = first_run();
        let opened = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        let writes = AtomicUsize::new(0);
        store.on_put(move |key| {
            if device_key(key) && writes.fetch_add(1, Ordering::SeqCst) == 1 {
                return Err(VmsError::SecretStore("OS keyring write failed".into()));
            }
            Ok(())
        });
        let err = dst
            .import_setup(&opened, &ImportOptions::default())
            .unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::SecretStoreUnavailable);
        assert!(store.refs().is_empty(), "{:?}", store.refs());
        assert!(dst.db.lock().sites().unwrap().is_empty());

        // A saved password that can't be read first stops the import before any write.
        let (dst, store) = first_run();
        let opened = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        store.on_get(move |key| {
            if device_key(key) {
                return Err(VmsError::SecretStore("OS keyring read failed".into()));
            }
            Ok(())
        });
        let err = dst
            .import_setup(&opened, &ImportOptions::default())
            .unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::SecretStoreUnavailable);
        assert_eq!(store.puts.load(Ordering::SeqCst), 1, "only the store check");
        assert!(store.refs().is_empty());
        assert!(dst.db.lock().sites().unwrap().is_empty());
    }

    #[test]
    fn a_store_that_forgets_on_restart_takes_no_device_passwords() {
        let src = Source::new();
        let store = Arc::new(MemorySecretStore::default());
        let dst = AppService::new(Database::open_in_memory().unwrap(), store);
        let with = dst
            .open_setup(&src.export(EVERYTHING).bytes, PASSPHRASE)
            .unwrap();
        let err = dst.import_setup(&with, &ImportOptions::default());
        assert_eq!(validation(err.unwrap_err()), NO_LASTING_STORE);
        assert!(dst.db.lock().sites().unwrap().is_empty());

        let without = dst
            .open_setup(&src.export(ExportOptions::default()).bytes, PASSPHRASE)
            .unwrap();
        let report = dst
            .import_setup(&without, &ImportOptions::default())
            .unwrap();
        assert_eq!(report.stats.devices.created, 3);
        let needing: Vec<_> = report
            .devices_needing_password
            .iter()
            .map(|d| d.name.as_str())
            .collect();
        assert_eq!(needing, ["DVR Gudang", "NVR Lobby"]);
    }

    #[test]
    fn an_import_is_refused_when_this_computer_changed_after_the_file_was_opened() {
        let src = Source::new();
        let export = src.export(EVERYTHING);
        let (dst, store) = signed_in();
        let site = Site::new("Bandung", "Asia/Jakarta").unwrap();
        dst.save_site(&site).unwrap();
        let opened = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        // Another recorder takes the first one's address meanwhile.
        let other = Device::new(
            site.id.clone(),
            "Other NVR",
            Vendor::Hikvision,
            "192.168.1.10",
        );
        dst.db.lock().upsert_device(&other).unwrap();

        let err = dst
            .import_setup(&opened, &ImportOptions::default())
            .unwrap_err();
        assert_eq!(validation(err), SETUP_CHANGED);
        assert_eq!(store.puts.load(Ordering::SeqCst), 1, "only the store check");
        assert!(store.refs().is_empty());
        assert_eq!(dst.sites().unwrap().len(), 1);

        let again = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        let conflict = SkippedRow {
            kind: RowKind::Device,
            name: "NVR Lobby".into(),
            reason: SkipReason::Conflict {
                name: "Other NVR".into(),
            },
        };
        assert!(again.preview().skipped.contains(&conflict), "{again:?}");
        let report = dst.import_setup(&again, &ImportOptions::default()).unwrap();
        assert!(report.skipped.contains(&conflict));
        assert!(!store.has(&key(&src.nvr)) && store.has(&key(&src.dvr)));
    }

    #[test]
    fn an_import_is_refused_when_a_site_pin_moves_after_preview() {
        let src = Source::new();
        let mut site = src.site.clone();
        site.set_coordinates(Some(-6.2), Some(106.8)).unwrap();
        src.svc.save_site(&site).unwrap();
        let export = src.export(ExportOptions::default());

        let (dst, _) = signed_in();
        dst.save_site(&site).unwrap();
        let opened = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        site.set_coordinates(Some(-6.3), Some(106.9)).unwrap();
        dst.save_site(&site).unwrap();

        let err = dst
            .import_setup(&opened, &ImportOptions::default())
            .unwrap_err();
        assert_eq!(validation(err), SETUP_CHANGED);
        assert_eq!(dst.sites().unwrap(), vec![site]);
    }

    #[test]
    fn only_whoever_opened_the_file_can_import_it() {
        let src = Source::new();
        let export = src.export(EVERYTHING);
        let (dst, store) = signed_in();
        let adm = User::new("adm", "Adm", Role::Administrator).unwrap();
        dst.create_user(&adm, SARI_PW, &[]).unwrap();
        let opened = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        dst.login("adm", SARI_PW).unwrap();
        let err = dst
            .import_setup(&opened, &ImportOptions::default())
            .unwrap_err();
        assert_eq!(validation(err), SETUP_CHANGED);
        assert_eq!(store.puts.load(Ordering::SeqCst), 0);
        assert!(dst.db.lock().sites().unwrap().is_empty());
        let failed = &audited(&dst, "setup.import")[0];
        assert_eq!(
            (failed.username.as_deref(), failed.outcome.as_str()),
            (Some("adm"), "failed")
        );

        // A computer without accounts that has one now: its first-run preview no longer
        // holds, and the new account signs in first.
        let (dst, store) = first_run();
        let opened = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        dst.bootstrap_admin("owner", "Owner", PW).unwrap();
        let err = dst.import_setup(&opened, &proof("admin", PW)).unwrap_err();
        assert_eq!(validation(err), ACCOUNT_CREATED);
        assert_eq!(store.puts.load(Ordering::SeqCst), 0);
        assert!(dst.db.lock().sites().unwrap().is_empty());
        assert_eq!(dst.current_user(), None);
    }

    #[test]
    fn an_account_made_while_a_first_run_import_saves_passwords_stops_it() {
        let src = Source::new();
        let export = src.export(EVERYTHING);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vms.db");
        let store = Arc::new(TestStore::default());
        let dst = AppService::new(Database::open(&path).unwrap(), store.clone());
        let opened = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        // While the passwords are saved, an account is made from another workstation.
        let owner = User::new("owner", "Owner", Role::SystemOwner).unwrap();
        let hash = vms_security::hash_password(PW).unwrap();
        store.on_put(move |key| {
            if key.as_str().starts_with("unified-vms/device/") {
                let other = Database::open(&path)?;
                if other.user_count()? == 0 {
                    other.insert_user(&owner, &hash)?;
                }
            }
            Ok(())
        });
        let err = dst.import_setup(&opened, &proof("admin", PW)).unwrap_err();
        assert_eq!(validation(err), ACCOUNT_CREATED);
        assert!(store.refs().is_empty(), "{:?}", store.refs());
        assert!(dst.db.lock().sites().unwrap().is_empty());
        assert_eq!(dst.db.lock().user_count().unwrap(), 1);
        assert_eq!(dst.current_user(), None);
        assert!(audited(&dst, "setup.import").is_empty());
    }

    #[test]
    fn an_administrator_brings_system_owners_as_administrators_and_keeps_accounts_here() {
        let src = Source::new();
        let export = src.export(EVERYTHING);
        let (dst, _) = signed_in();
        let adm = User::new("adm", "Adm", Role::Administrator).unwrap();
        dst.create_user(&adm, SARI_PW, &[]).unwrap();
        let local_sari = User::new("SARI", "Sari here", Role::Operator).unwrap();
        dst.create_user(&local_sari, DEWI_PW, &[]).unwrap();
        dst.login("adm", SARI_PW).unwrap();

        let opened = dst.open_setup(&export.bytes, PASSPHRASE).unwrap();
        let accounts = &opened.preview().accounts;
        let row = |name: &str| accounts.iter().find(|a| a.username == name).unwrap();
        assert_eq!(
            (row("admin").role, row("admin").demoted),
            (Role::SystemOwner, true)
        );
        assert_eq!(row("sari").outcome, AccountOutcome::Kept);
        assert!(!row("sari").demoted);
        let opts = ImportOptions {
            import_users: true,
            ..ImportOptions::default()
        };
        let report = dst.import_setup(&opened, &opts).unwrap();
        assert_eq!(report.demoted_users, ["admin"]);
        assert_eq!(report.kept_users, ["sari"]);
        assert_eq!(report.signed_in, None);
        let admin = dst.db.lock().user_by_name("admin").unwrap().unwrap();
        assert_eq!(admin.user.role, Role::Administrator);
        let sari = dst.db.lock().user_by_name("sari").unwrap().unwrap();
        assert_eq!(
            (sari.user.id, sari.user.role),
            (local_sari.id, Role::Operator)
        );
        assert_eq!(dst.current_user().unwrap().username, "adm");
        let creates = audited(&dst, "user.create");
        assert!(creates.iter().any(|e| e.target == "admin"
            && e.username.as_deref() == Some("adm")
            && e.detail == "source=setup-import role=administrator grants=0"));
    }

    #[test]
    fn importing_accounts_needs_the_right_to_manage_them() {
        let src = Source::new();
        let export = src.export(EVERYTHING);
        let (dst, _) = signed_in();
        let viewer = User::new("viewer", "Viewer", Role::Operator).unwrap();
        dst.create_user(&viewer, SARI_PW, &[]).unwrap();
        dst.login("viewer", SARI_PW).unwrap();
        let err = dst.open_setup(&export.bytes, PASSPHRASE).unwrap_err();
        assert!(matches!(err, VmsError::PermissionDenied { .. }), "{err:?}");
    }

    #[test]
    fn an_export_lists_the_devices_whose_password_cant_be_read() {
        let src = Source::new();
        src.store.delete(&key(&src.nvr)).unwrap();
        let export = src.export(EVERYTHING);
        let nvr = DeviceRow {
            id: src.nvr.id.clone(),
            name: "NVR Lobby".into(),
        };
        assert_eq!(export.missing_passwords, [nvr]);
        assert_eq!(export.counts.passwords, 1);
        src.store.fail_get.store(true, Ordering::SeqCst);
        let export = src.export(EVERYTHING);
        assert_eq!(export.missing_passwords.len(), 2);
        assert_eq!(export.counts.passwords, 0);
        let detail = &audited(&src.svc, "setup.export")[0].detail;
        assert!(
            detail.contains("secrets=0") && detail.contains("missing_passwords=2"),
            "{detail}"
        );
    }

    #[test]
    fn an_export_too_big_for_a_file_says_which_limit() {
        let src = Source::new();
        for i in 0..MAX_ROWS {
            let site = Site::new(format!("Site {i}"), "Asia/Jakarta").unwrap();
            src.svc.db.lock().upsert_site(&site).unwrap();
        }
        let err = src
            .svc
            .export_setup(ExportOptions::default(), PW, PASSPHRASE)
            .unwrap_err();
        assert_eq!(validation(err), "a setup file holds at most 1000 sites");
    }

    #[test]
    fn an_address_change_reads_from_old_to_new() {
        let old = DeviceAddress {
            vendor: Vendor::Hikvision,
            host: "192.168.1.10".into(),
            http_port: 80,
            rtsp_port: 554,
            https: false,
        };
        let new = DeviceAddress {
            host: "fd00::10".into(),
            http_port: 8443,
            rtsp_port: 1554,
            https: true,
            ..old.clone()
        };
        let change = AddressChange {
            id: DeviceId::new(),
            name: "NVR".into(),
            old,
            new,
            password: PasswordPlan::DropLocal,
        };
        assert_eq!(
            change.to_string(),
            "NVR: 192.168.1.10:80, video port 554, HTTP → [fd00::10]:8443, video port 1554, HTTPS"
        );
    }

    #[test]
    fn an_opened_file_can_be_shared_between_threads() {
        fn shareable<T: Send + Sync>() {}
        shareable::<OpenedSetup>();
        shareable::<ImportReport>();
    }

    #[test]
    fn imports_are_audited_with_counts_but_no_secrets_and_unused_paths_stay_out() {
        let src = Source::new();
        let (dst, _) = first_run();
        let path: PathBuf = std::env::temp_dir();
        let opened = dst
            .open_setup(&src.export(EVERYTHING).bytes, PASSPHRASE)
            .unwrap();
        dst.import_setup(&opened, &proof("admin", PW)).unwrap();
        let import = &audited(&dst, "setup.import")[0];
        assert!(!import.detail.contains(path.to_str().unwrap()));
        assert!(import.detail.starts_with("sha256="), "{}", import.detail);
    }
}
