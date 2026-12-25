//! Application services (PRD §7.1): the only layer the UI talks to.
//!
//! Every operation authenticates, authorizes (deny by default), and writes an audit event
//! for security-relevant outcomes. Device credentials go to the OS secret store; SQLite only
//! keeps the opaque [`CredentialRef`].
//!
//! Locks: never hold the database lock while talking to a device or vendor service, to the OS
//! password store or while hashing a password, and take them in the order `device_passwords`,
//! `account_sessions`, `session_checked`, `session`, then `db` or `account_links`. Release
//! session and pending sign-in locks before calling the vendor or password store.
//! `audit` locks the database itself, so never call it with the database guard held.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod account_panel;
mod device_health;
mod devices;
pub mod easy_connect;
mod events;
mod setup;
#[cfg(test)]
mod test_support;
mod vendor_accounts;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use parking_lot::{Mutex, RwLock};
use vms_diagnostics::{Journal, Service};
use vms_domain::*;
use vms_security::{
    SecretStore, hash_password, redact_text, validate_password_policy, verify_password,
};
use vms_storage::{AuditEvent, AuditOutcome, Database, NewAuditEvent};
use vms_vendors::{DeviceContext, HttpClient, StreamDescriptor, adapter_for};

pub use devices::{AlarmWatch, CredentialChange};
pub use vendor_accounts::{
    AccountCapabilities, AccountImportOutcome, AccountImportReport, AccountImportRequest,
    AccountSummary, LinkProgress, LinkPrompt, LinkRequest,
};
pub use vms_storage::SyncCounts;
pub use vms_vendors::{
    AccountConnector, AccountLogin, CodePrompt, EzvizFamilyConnector, InstallationId,
    LinkedAccount, ListedChannel, ListedDevice, PendingSignIn, PromptImage, SignInStep,
};

/// How long one talk to a device lasts at most.
pub const TALK_LIMIT: Duration = Duration::from_secs(120);
pub use setup::{
    AccountOutcome, AccountRow, AddressChange, DeviceRow, ExportOptions, ExportResult,
    ImportOptions, ImportReport, MAX_SETUP_FILE_BYTES, OpenedSetup, RenamedSite, RowKind,
    SetupCounts, SetupPreview, SetupSummary, SiteCollision, SkippedRow,
};
pub use vms_domain::{DeviceProblem, LAST_VIEW, normalize_timezone};
pub use vms_security::{
    DeviceCredential, SecretString, canonical_passphrase, generate_passphrase,
    looks_like_setup_file, validate_setup_passphrase,
};
pub use vms_storage::{Counts, DeviceAddress, DroppedRefs, ImportStats, PasswordPlan, SkipReason};
pub use vms_vendors::alarms::alarms_supported;
pub use vms_vendors::talk::talk_supported;
pub use vms_vendors::{ProbeResult, ProbedChannel, PtzPreset, RtspStatus};

pub fn media_source(d: StreamDescriptor) -> vms_media::MediaSource {
    use vms_media::MediaSource;
    if d.uri.starts_with("https://") {
        return MediaSource::Uri(d.uri);
    }
    if d.onvif_replay
        && let Some(range) = d.range
    {
        return MediaSource::OnvifReplay {
            uri: d.uri,
            username: d.username,
            password: d.password,
            prefer_tcp: d.prefer_tcp,
            range,
        };
    }
    MediaSource::Rtsp {
        uri: d.uri,
        username: d.username,
        password: d.password,
        prefer_tcp: d.prefer_tcp,
    }
}

#[derive(Debug, Clone)]
pub struct Session {
    pub user: User,
    pub grants: Vec<Grant>,
}

/// Who is signed in to one [`AppService`], and which login this is.
struct SignedIn {
    login: LoginId,
    user: User,
    grants: Vec<Grant>,
    /// Whether `user` is a stored account, whose grants are re-read; the read-only owner is not.
    stored: bool,
}

/// Id and username of the read-only owner, the account a Site Link connection is served as.
/// It exists only in memory (see [`AppService::read_only_owner_session`]).
pub const READ_ONLY_OWNER: &str = "site-link-owner";

/// What the read-only owner may do on every camera: the operator ceiling of live video,
/// recordings and snapshots. Management, export, PTZ and the audit log stay denied.
pub const READ_ONLY_OWNER_ACTIONS: [Action; 3] =
    [Action::ViewLive, Action::ViewRecording, Action::Snapshot];

/// The read-only owner as a user.
pub fn read_only_owner() -> User {
    User {
        id: UserId::from_raw(READ_ONLY_OWNER),
        username: READ_ONLY_OWNER.into(),
        display_name: "Site Link owner".into(),
        role: Role::Operator,
        disabled: false,
    }
}

/// One login of one [`AppService`], equal only to its own clones. Re-reading the grants
/// keeps it; signing out or in again ends it, so work that outlives a vendor call can tell
/// whether the login that started it still holds.
#[derive(Clone, Debug)]
pub(crate) struct LoginId(Arc<()>);

impl PartialEq for LoginId {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Login credentials kept in the OS secret store for the login screen's "Remember me" option.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RememberedLogin {
    pub username: String,
    pub password: SecretString,
    pub auto_login: bool,
}

const SETTING_REMEMBER_ME: &str = "auth.remember_me";
const SETTING_AUTO_LOGIN: &str = "auth.auto_login";

/// Longest clip one export may capture (PRD §8 resource caps); RTSP capture runs in real time.
pub const MAX_EXPORT: chrono::Duration = chrono::Duration::hours(1);

pub struct AppService {
    db: Arc<Mutex<Database>>,
    diagnostics: Journal,
    secrets: Arc<dyn SecretStore>,
    http: Arc<HttpClient>,
    session: RwLock<Option<SignedIn>>,
    /// When the session's account and grants were last re-read; `None` forces a re-read.
    session_checked: Mutex<Option<Instant>>,
    /// Held by everything that saves, puts back or deletes device passwords (setup imports,
    /// adding, saving, editing and removing devices), from reading or saving a password
    /// through the database write to putting a password back or deleting it. So none of
    /// them puts back or deletes a password another one just saved, and imports run one at
    /// a time.
    device_passwords: Arc<Mutex<()>>,
    alarm_credential_versions: Arc<Mutex<HashMap<DeviceId, u64>>>,
    /// Vendor account connectors, one per provider (see `vendor_accounts`).
    account_connectors: Arc<Vec<Arc<dyn AccountConnector>>>,
    /// Held while a vendor account session is saved, renewed, marked or deleted, so an
    /// unlinked account's session never comes back and a renewal never overwrites a newer
    /// sign-in.
    account_sessions: Arc<Mutex<()>>,
    /// Held while a vendor renews an account session: each renewal works once.
    account_renewals: Arc<Mutex<()>>,
    /// Account cameras whose video just failed, so retries don't reach the vendor.
    account_video_holds: Arc<vendor_accounts::video::VideoHolds>,
    /// Account sign-ins of this session waiting for a one-time code. Never shared with
    /// another session.
    account_links: Mutex<Vec<vendor_accounts::PendingLink>>,
}

/// How long a sign-in may run on cached grants before revocations are picked up.
/// Tests re-read on every check so lock ordering is exercised.
const SESSION_REFRESH: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_secs(2)
};

impl AppService {
    pub fn new(db: Database, secrets: Arc<dyn SecretStore>) -> Self {
        if std::env::var("UVMS_ENABLE_LEGACY_P2P").as_deref() == Ok("1")
            && secrets.is_persistent()
            && !vms_vendors::p2p_available()
            && vms_vendors::load_p2p_profile(secrets.as_ref()).is_err()
        {
            tracing::warn!("P2P disabled. The host service profile is unavailable.");
        }
        let db = Arc::new(Mutex::new(db));
        let pins = Arc::clone(&db);
        let http = HttpClient::new(vms_vendors::DEFAULT_HTTP_TIMEOUT).with_certificate_pins(
            move |host, port| pins.lock().device_certificate_pin(host, port),
        );
        Self {
            db,
            diagnostics: Journal::default(),
            secrets,
            http: Arc::new(http),
            session: RwLock::new(None),
            session_checked: Mutex::new(None),
            device_passwords: Arc::new(Mutex::new(())),
            alarm_credential_versions: Arc::new(Mutex::new(HashMap::new())),
            account_connectors: Arc::new(Vec::new()),
            account_sessions: Arc::new(Mutex::new(())),
            account_renewals: Arc::new(Mutex::new(())),
            account_video_holds: Arc::default(),
            account_links: Mutex::new(Vec::new()),
        }
    }

    pub fn with_diagnostics(mut self, diagnostics: Journal) -> Self {
        self.diagnostics = diagnostics;
        self
    }

    /// Share the catalog and device resources, but start with no signed-in user.
    pub fn isolated_session(&self) -> Self {
        Self {
            db: Arc::clone(&self.db),
            diagnostics: self.diagnostics.clone(),
            secrets: Arc::clone(&self.secrets),
            http: Arc::clone(&self.http),
            session: RwLock::new(None),
            session_checked: Mutex::new(None),
            device_passwords: Arc::clone(&self.device_passwords),
            alarm_credential_versions: Arc::clone(&self.alarm_credential_versions),
            account_connectors: Arc::clone(&self.account_connectors),
            account_sessions: Arc::clone(&self.account_sessions),
            account_renewals: Arc::clone(&self.account_renewals),
            account_video_holds: Arc::clone(&self.account_video_holds),
            account_links: Mutex::new(Vec::new()),
        }
    }

    /// An isolated session signed in, with no password, as the read-only owner: an operator
    /// with a global grant for exactly the operator ceiling (live, recordings, snapshots), so
    /// management, export, PTZ and the audit log are denied. Nothing is written to the database.
    pub fn read_only_owner_session(&self) -> Self {
        let user = read_only_owner();
        let grants = READ_ONLY_OWNER_ACTIONS
            .into_iter()
            .map(|action| Grant {
                user_id: user.id.clone(),
                scope: Scope::Global,
                action,
            })
            .collect();
        let app = self.isolated_session();
        app.replace_login(Some(SignedIn {
            login: LoginId(Arc::new(())),
            user,
            grants,
            stored: false,
        }));
        app
    }

    pub fn secret_backend(&self) -> &'static str {
        self.secrets.backend_name()
    }

    fn audit(
        &self,
        user: Option<&User>,
        action: &str,
        target: &str,
        outcome: AuditOutcome,
        detail: &str,
    ) {
        let event = NewAuditEvent {
            user_id: user.map(|u| u.id.clone()),
            username: user.map(|u| u.username.clone()),
            action: action.into(),
            target: target.into(),
            outcome,
            detail: vms_security::redact_text(detail),
        };
        if let Err(e) = self.db.lock().append_audit(&event) {
            tracing::error!(error = %e, "failed to append audit event");
        }
    }

    pub fn needs_bootstrap(&self) -> VmsResult<bool> {
        Ok(self.db.lock().user_count()? == 0)
    }

    /// Create the first administrator. Only allowed while no users exist.
    pub fn bootstrap_admin(
        &self,
        username: &str,
        display: &str,
        password: &str,
    ) -> VmsResult<User> {
        validate_password_policy(password)?;
        // The installer's account owns the system so it can later assign the system-owner role.
        let user = User::new(username, display, Role::SystemOwner)?;
        let hash = hash_password(password)?;
        {
            // Check and insert under one lock so concurrent setups cannot both succeed.
            let db = self.db.lock();
            if db.user_count()? != 0 {
                return Err(VmsError::Validation(
                    "an administrator already exists".into(),
                ));
            }
            db.insert_user(&user, &hash)?;
        }
        self.audit(
            Some(&user),
            "user.bootstrap",
            "system",
            AuditOutcome::Success,
            "first administrator created",
        );
        Ok(user)
    }

    pub fn login(&self, username: &str, password: &str) -> VmsResult<Session> {
        let stored = self.db.lock().user_by_name(username.trim())?;
        let ok = stored
            .as_ref()
            .is_some_and(|s| !s.user.disabled && verify_password(password, &s.password_hash));
        // Unknown names are not recorded: they are often passwords typed into the wrong field.
        let target = if stored.is_some() {
            username.trim()
        } else {
            "<unknown user>"
        };
        let Some(stored) = stored.filter(|_| ok) else {
            self.audit(
                None,
                "auth.login",
                target,
                AuditOutcome::Failed,
                "invalid credentials or disabled",
            );
            if let Some(saved) = self.remembered_login()
                && saved.username.eq_ignore_ascii_case(username.trim())
            {
                let _ = self.set_auto_login(false);
                if saved.password.expose() == password {
                    let _ = self.clear_remembered_login();
                }
            }
            return Err(VmsError::Unauthenticated);
        };
        self.start_session(stored.user, "")
    }

    pub fn remembered_login(&self) -> Option<RememberedLogin> {
        let (user_count, remember, auto) = {
            let db = self.db.lock();
            let count = db.user_count().ok()?;
            let remember = db.setting(SETTING_REMEMBER_ME).ok()?.as_deref() == Some("1");
            let auto = db.setting(SETTING_AUTO_LOGIN).ok()?.as_deref() == Some("1");
            (count, remember, auto)
        };
        if user_count == 0 || !remember {
            return None;
        }
        let cred = self
            .secrets
            .get(&CredentialRef::remembered_login())
            .ok()
            .flatten()?;
        if cred.username.trim().is_empty() || cred.password.expose().is_empty() {
            return None;
        }
        Some(RememberedLogin {
            username: cred.username,
            password: cred.password,
            auto_login: auto,
        })
    }

    pub fn set_remembered_login(
        &self,
        username: &str,
        password: &str,
        auto_login: bool,
    ) -> VmsResult<()> {
        let username = username.trim();
        if username.is_empty() || password.is_empty() {
            return Err(VmsError::Validation(
                "username and password are required to remember sign-in".into(),
            ));
        }
        self.secrets.put(
            &CredentialRef::remembered_login(),
            &DeviceCredential::new(username, password),
        )?;
        self.db.lock().write(|db| {
            db.set_setting(SETTING_REMEMBER_ME, "1")?;
            db.set_setting(SETTING_AUTO_LOGIN, if auto_login { "1" } else { "0" })
        })
    }

    pub fn set_auto_login(&self, auto_login: bool) -> VmsResult<()> {
        self.db
            .lock()
            .set_setting(SETTING_AUTO_LOGIN, if auto_login { "1" } else { "0" })
    }

    pub fn clear_remembered_login(&self) -> VmsResult<()> {
        let result = self.secrets.delete(&CredentialRef::remembered_login());
        let _ = self.db.lock().write(|db| {
            db.set_setting(SETTING_REMEMBER_ME, "0")?;
            db.set_setting(SETTING_AUTO_LOGIN, "0")
        });
        result
    }

    /// Wipes local accounts, catalog data, settings, audit trail, and app-owned credentials in
    /// the secret store so the workstation returns to first-run setup. Allowed before sign-in
    /// (for forgotten-password recovery) or by a signed-in system owner.
    pub fn reset_workstation(&self) -> VmsResult<()> {
        if let Some(user) = self.current_user()
            && user.role != Role::SystemOwner
        {
            self.audit(
                Some(&user),
                "system.reset",
                "system",
                AuditOutcome::Denied,
                "",
            );
            return Err(VmsError::PermissionDenied {
                action: Action::ManageUsers,
                target: "system".into(),
            });
        }
        let _passwords = self.device_passwords.lock();
        let devices = self.db.lock().devices(None).unwrap_or_default();
        for d in &devices {
            let (host, port) = vms_vendors::media_endpoint(d);
            vms_media::clear_rejections(&host, port);
            let _ = self.secrets.delete(&CredentialRef::for_device(&d.id));
            if let Some(r) = &d.credential_ref {
                let _ = self.secrets.delete(r);
            }
        }
        let accounts = self.db.lock().vendor_accounts().unwrap_or_default();
        for account in &accounts {
            let _ = self.secrets.delete(&account.credential_ref);
        }
        self.secrets.clear_app_credentials()?;
        *self.session_checked.lock() = None;
        self.replace_login(None);
        self.db.lock().reset()
    }

    fn replace_login(&self, next: Option<SignedIn>) -> Option<SignedIn> {
        let (ended, pending) = {
            let mut session = self.session.write();
            let ended = std::mem::replace(&mut *session, next);
            (ended, std::mem::take(&mut *self.account_links.lock()))
        };
        for link in pending {
            self.cancel_pending(link);
        }
        ended
    }

    /// Signs `user` in: reads its grants, audits "auth.login" with `detail` and makes it the
    /// session.
    fn start_session(&self, user: User, detail: &str) -> VmsResult<Session> {
        let grants = self.db.lock().grants(&user.id)?;
        let session = Session { user, grants };
        self.audit(
            Some(&session.user),
            "auth.login",
            "system",
            AuditOutcome::Success,
            detail,
        );
        self.replace_login(Some(SignedIn {
            login: LoginId(Arc::new(())),
            user: session.user.clone(),
            grants: session.grants.clone(),
            stored: true,
        }));
        *self.session_checked.lock() = Some(Instant::now());
        Ok(session)
    }

    pub fn logout(&self) {
        if let Some(s) = self.replace_login(None) {
            self.audit(
                Some(&s.user),
                "auth.logout",
                "system",
                AuditOutcome::Success,
                "",
            );
        }
    }

    /// Re-read the signed-in account and its grants so a disabled account or revoked access
    /// takes effect in open sessions (another workstation may share the catalog).
    fn refresh_session(&self) {
        // Hold the timestamp lock for the whole reload so concurrent checks wait for fresh
        // grants instead of trusting the cache mid-refresh.
        let mut last = self.session_checked.lock();
        if last.is_some_and(|t| t.elapsed() < SESSION_REFRESH) {
            return;
        }
        let Some((login, id)) = self
            .session
            .read()
            .as_ref()
            .filter(|s| s.stored)
            .map(|s| (s.login.clone(), s.user.id.clone()))
        else {
            return;
        };
        let fresh = {
            let db = self.db.lock();
            let user = db
                .users()
                .ok()
                .and_then(|us| us.into_iter().map(|s| s.user).find(|u| u.id == id));
            match user {
                Some(user) if !user.disabled => db.grants(&user.id).ok().map(|grants| SignedIn {
                    login: login.clone(),
                    user,
                    grants,
                    stored: true,
                }),
                _ => None,
            }
        };
        let mut s = self.session.write();
        if s.as_ref().is_some_and(|x| x.login == login) {
            *s = fresh;
        }
        *last = Some(Instant::now());
    }

    pub fn current_user(&self) -> Option<User> {
        self.refresh_session();
        self.session.read().as_ref().map(|s| s.user.clone())
    }

    /// The login of this session, re-read like [`AppService::current_user`].
    pub(crate) fn current_login(&self) -> VmsResult<LoginId> {
        self.refresh_session();
        self.session
            .read()
            .as_ref()
            .map(|s| s.login.clone())
            .ok_or(VmsError::Unauthenticated)
    }

    /// Holds the original login for one local change. No network, password store
    /// or nested authorization calls while this guard is held.
    fn login_guard(
        &self,
        login: &LoginId,
    ) -> VmsResult<parking_lot::RwLockReadGuard<'_, Option<SignedIn>>> {
        self.refresh_session();
        let session = self.session.read();
        match session.as_ref() {
            Some(s) if s.login == *login => Ok(session),
            Some(_) => Err(VmsError::Cancelled),
            None => Err(VmsError::Unauthenticated),
        }
    }

    fn check_login(&self, login: &LoginId) -> VmsResult<()> {
        self.login_guard(login).map(drop)
    }

    /// Check permission for the signed-in user; denials are audited.
    pub fn authorize(&self, action: Action, target: &AccessTarget) -> VmsResult<User> {
        self.refresh_session();
        let guard = self.session.read();
        let s = guard.as_ref().ok_or(VmsError::Unauthenticated)?;
        match vms_domain::authorize(&s.user, &s.grants, action, target) {
            Ok(()) => Ok(s.user.clone()),
            Err(e) => {
                let user = s.user.clone();
                drop(guard);
                self.audit(
                    Some(&user),
                    action.as_str(),
                    &target.to_string(),
                    AuditOutcome::Denied,
                    "",
                );
                Err(e)
            }
        }
    }

    pub fn create_user(&self, user: &User, password: &str, grants: &[Grant]) -> VmsResult<()> {
        let admin = self.authorize(Action::ManageUsers, &AccessTarget::global())?;
        Self::check_role_assignment(&admin, user.role)?;
        Self::check_grants_for(&user.id, grants)?;
        validate_password_policy(password)?;
        let mut db = self.db.lock();
        db.insert_user(user, &hash_password(password)?)?;
        db.set_grants(&user.id, grants)?;
        drop(db);
        let detail = format!("role={} grants={}", user.role.as_str(), grants.len());
        self.audit(
            Some(&admin),
            "user.create",
            &user.username,
            AuditOutcome::Success,
            &detail,
        );
        Ok(())
    }

    /// Only a system owner may create, change or assign the system-owner role.
    fn check_role_assignment(admin: &User, role: Role) -> VmsResult<()> {
        if role == Role::SystemOwner && admin.role != Role::SystemOwner {
            return Err(VmsError::PermissionDenied {
                action: Action::ManageUsers,
                target: Role::SystemOwner.as_str().into(),
            });
        }
        Ok(())
    }

    fn check_grants_for(user: &UserId, grants: &[Grant]) -> VmsResult<()> {
        if grants.iter().any(|g| &g.user_id != user) {
            return Err(VmsError::Validation(
                "grants must belong to the edited user".into(),
            ));
        }
        Ok(())
    }

    pub fn users(&self) -> VmsResult<Vec<User>> {
        self.authorize(Action::ManageUsers, &AccessTarget::global())?;
        Ok(self
            .db
            .lock()
            .users()?
            .into_iter()
            .map(|s| s.user)
            .collect())
    }

    pub fn user_grants(&self, id: &UserId) -> VmsResult<Vec<Grant>> {
        self.authorize(Action::ManageUsers, &AccessTarget::global())?;
        self.db.lock().grants(id)
    }

    pub fn user_created_at(&self, id: &UserId) -> VmsResult<chrono::DateTime<chrono::Utc>> {
        self.authorize(Action::ManageUsers, &AccessTarget::global())?;
        self.db.lock().user_created_at(id)
    }

    /// Change a user's display name, role, disabled flag and grants (replacing all grants).
    pub fn update_user_access(&self, user: &User, grants: &[Grant]) -> VmsResult<()> {
        let admin = self.authorize(Action::ManageUsers, &AccessTarget::global())?;
        Self::check_grants_for(&user.id, grants)?;
        let mut db = self.db.lock();
        let existing = db
            .users()?
            .into_iter()
            .map(|s| s.user)
            .find(|u| u.id == user.id)
            .ok_or_else(|| VmsError::NotFound {
                entity: "user",
                id: user.id.to_string(),
            })?;
        Self::check_role_assignment(&admin, existing.role)?;
        Self::check_role_assignment(&admin, user.role)?;
        if existing.id == admin.id && (existing.role != user.role || user.disabled) {
            return Err(VmsError::Validation(
                "you cannot change your own role or disable your own account".into(),
            ));
        }
        let updated = User {
            username: existing.username.clone(),
            ..user.clone()
        };
        db.update_user(&updated)?;
        db.set_grants(&user.id, grants)?;
        drop(db);
        *self.session_checked.lock() = None;
        if updated.disabled
            && let Some(saved) = self.remembered_login()
            && saved.username.eq_ignore_ascii_case(&updated.username)
        {
            let _ = self.clear_remembered_login();
        }
        let detail = format!(
            "role={} disabled={} grants={}",
            updated.role.as_str(),
            updated.disabled,
            grants.len()
        );
        self.audit(
            Some(&admin),
            "user.update",
            &updated.username,
            AuditOutcome::Success,
            &detail,
        );
        Ok(())
    }

    /// Replace a user's password as an administrator or system owner. Administrators may not
    /// reset system-owner passwords.
    pub fn reset_user_password(&self, id: &UserId, new_password: &str) -> VmsResult<()> {
        let admin = self.authorize(Action::ManageUsers, &AccessTarget::global())?;
        validate_password_policy(new_password)?;
        let existing = {
            let db = self.db.lock();
            db.users()?
                .into_iter()
                .map(|s| s.user)
                .find(|u| &u.id == id)
                .ok_or_else(|| VmsError::NotFound {
                    entity: "user",
                    id: id.to_string(),
                })?
        };
        Self::check_role_assignment(&admin, existing.role)?;
        let hash = hash_password(new_password)?;
        self.db.lock().set_password_hash(id, &hash)?;
        *self.session_checked.lock() = None;
        if let Some(saved) = self.remembered_login()
            && saved.username.eq_ignore_ascii_case(&existing.username)
        {
            if admin.id == existing.id {
                let _ =
                    self.set_remembered_login(&existing.username, new_password, saved.auto_login);
            } else {
                let _ = self.clear_remembered_login();
            }
        }
        self.audit(
            Some(&admin),
            "user.password_reset",
            &existing.username,
            AuditOutcome::Success,
            "",
        );
        Ok(())
    }

    pub fn audit_events(&self, limit: usize) -> VmsResult<Vec<AuditEvent>> {
        self.authorize(Action::ViewAudit, &AccessTarget::global())?;
        self.db.lock().audit_events(limit)
    }

    pub fn export_diagnostics(&self, service: Service) -> VmsResult<Vec<u8>> {
        let user = self.authorize(Action::ManageDevice, &AccessTarget::global())?;
        let devices = self.db.lock().devices(None);
        let result = devices.and_then(|devices| {
            // Both reports are counters and fixed names; neither names the device.
            let connections = devices.iter().filter_map(|d| {
                let p2p = vms_vendors::p2p_report(d);
                let relay = vms_vendors::relay_report(&d.id);
                (p2p.is_some() || relay.is_some()).then(
                    || serde_json::json!({ "vendor": d.vendor, "p2p": p2p, "account_video": relay }),
                )
            });
            let counted = devices.iter().map(|d| (d.vendor, d.kind));
            self.diagnostics
                .bundle(service, counted, connections)
                .map_err(|_| VmsError::Internal("Could not build diagnostics bundle.".into()))
        });
        self.audit(
            Some(&user),
            "diagnostics.export",
            "system",
            if result.is_ok() {
                AuditOutcome::Success
            } else {
                AuditOutcome::Failed
            },
            "",
        );
        result
    }

    /// Recomputes every SHA-256 chain link in the audit log, returning the count of verified
    /// entries or the first broken sequence number.
    pub fn verify_audit_chain(&self) -> VmsResult<usize> {
        let user = self.authorize(Action::ViewAudit, &AccessTarget::global())?;
        let res = self.db.lock().verify_audit_chain();
        match &res {
            Ok(n) => self.audit(
                Some(&user),
                "audit.verify",
                "chain",
                AuditOutcome::Success,
                &format!("verified={n}"),
            ),
            Err(e) => self.audit(
                Some(&user),
                "audit.verify",
                "chain",
                AuditOutcome::Failed,
                &e.to_string(),
            ),
        }
        res
    }

    /// True when the signed-in user may view or manage `target`.
    fn can_view(&self, target: &AccessTarget) -> VmsResult<bool> {
        self.refresh_session();
        let guard = self.session.read();
        let s = guard.as_ref().ok_or(VmsError::Unauthenticated)?;
        Ok([
            Action::ViewLive,
            Action::ViewRecording,
            Action::ManageDevice,
        ]
        .into_iter()
        .any(|a| vms_domain::is_allowed(&s.user, &s.grants, a, target)))
    }

    /// Whether the signed-in user may do `action` everywhere (on the global target), for
    /// showing or hiding controls. A denial isn't audited; `false` without a session.
    pub fn can(&self, action: Action) -> bool {
        self.can_at(action, &AccessTarget::global())
    }

    pub fn can_on_site(&self, id: &SiteId, action: Action) -> bool {
        self.can_at(action, &AccessTarget::site(id.clone()))
    }

    fn can_at(&self, action: Action, target: &AccessTarget) -> bool {
        self.refresh_session();
        self.session
            .read()
            .as_ref()
            .is_some_and(|s| vms_domain::is_allowed(&s.user, &s.grants, action, target))
    }

    /// Whether `action` is allowed on channel `id`, without auditing a denial. `false` for a
    /// channel that doesn't exist or without a session.
    pub fn can_on_channel(&self, id: &ChannelId, action: Action) -> bool {
        let site = {
            let db = self.db.lock();
            db.channel(id).and_then(|c| db.device(&c.device_id))
        };
        let Ok(site) = site.map(|d| d.site_id) else {
            return false;
        };
        self.refresh_session();
        let guard = self.session.read();
        guard.as_ref().is_some_and(|s| {
            vms_domain::is_allowed(
                &s.user,
                &s.grants,
                action,
                &AccessTarget::channel(site, id.clone()),
            )
        })
    }

    /// Channels of `device` the user may see: all of them with a site grant, else per-channel.
    fn visible_channels(&self, device: &Device) -> VmsResult<Vec<Channel>> {
        let all = self.db.lock().channels(&device.id)?;
        if self.can_view(&AccessTarget::site(device.site_id.clone()))? {
            return Ok(all);
        }
        let mut out = Vec::new();
        for c in all {
            if self.can_view(&AccessTarget::channel(device.site_id.clone(), c.id.clone()))? {
                out.push(c);
            }
        }
        Ok(out)
    }

    pub fn sites(&self) -> VmsResult<Vec<Site>> {
        let sites = self.db.lock().sites()?;
        let devices = self.devices(None)?;
        Ok(sites
            .into_iter()
            .filter(|s| {
                devices.iter().any(|d| d.site_id == s.id)
                    || self
                        .can_view(&AccessTarget::site(s.id.clone()))
                        .unwrap_or(false)
            })
            .collect())
    }

    pub fn save_site(&self, site: &Site) -> VmsResult<()> {
        let user = self.authorize(Action::ManageDevice, &AccessTarget::site(site.id.clone()))?;
        site.validate()?;
        self.db.lock().upsert_site(site)?;
        self.audit(
            Some(&user),
            "site.save",
            site.id.as_str(),
            AuditOutcome::Success,
            &site.name,
        );
        Ok(())
    }

    pub fn devices(&self, site: Option<&SiteId>) -> VmsResult<Vec<Device>> {
        let devices = self.db.lock().devices(site)?;
        let mut out = Vec::with_capacity(devices.len());
        for d in devices {
            if !self.visible_channels(&d)?.is_empty()
                || self.can_view(&AccessTarget::site(d.site_id.clone()))?
            {
                out.push(d);
            }
        }
        Ok(out)
    }

    /// Save a device as given and (optionally) replace its credential in the OS secret store.
    ///
    /// Prefer [`AppService::add_device`] and [`AppService::update_device`]: they keep a saved
    /// password to the address it was saved for and write a device together with its
    /// cameras. Here the caller's `credential_ref` is stored as it is (only the device's own
    /// reference is ever used to read a password).
    pub fn save_device(
        &self,
        device: &mut Device,
        credential: Option<&DeviceCredential>,
    ) -> VmsResult<()> {
        let _passwords = self.device_passwords.lock();
        let user = self.authorize(
            Action::ManageDevice,
            &AccessTarget::site(device.site_id.clone()),
        )?;
        device.validate()?;
        let existed = self.db.lock().device(&device.id).is_ok();
        let key = CredentialRef::for_device(&device.id);
        if let Some(cred) = credential {
            self.secrets.put(&key, cred)?;
            device.credential_ref = Some(key.clone());
        }
        if let Err(e) = self.db.lock().upsert_device(device) {
            if credential.is_some() && !existed {
                let _ = self.secrets.delete(&key);
            }
            return Err(e);
        }
        let detail = format!(
            "vendor={} host={} credential_updated={}",
            device.vendor.as_str(),
            device.host,
            credential.is_some()
        );
        self.audit(
            Some(&user),
            "device.save",
            device.id.as_str(),
            AuditOutcome::Success,
            &detail,
        );
        Ok(())
    }

    /// Runs `f` with the device's saved password and its saved cameras, so a probe tries
    /// stream paths known to work first. The password rules of
    /// [`AppService::saved_credential`] apply before anything is sent. When `f` fails because
    /// the device refused the password (or locked the account), video stops sending it too
    /// (see [`vms_media::note_rejection`]).
    fn with_context<T>(
        &self,
        device: &Device,
        f: impl FnOnce(&DeviceContext) -> VmsResult<T>,
    ) -> VmsResult<T> {
        self.context_call(device, false, f)
    }

    /// [`AppService::with_context`] for a call that sends the saved password to the device and
    /// isn't a connection check: a password the device refused before (in video, a check or
    /// another call) fails at once without being sent, until a connection check passes or the
    /// password changes (see [`vms_media::clear_rejections`]).
    fn with_unrefused_context<T>(
        &self,
        device: &Device,
        f: impl FnOnce(&DeviceContext) -> VmsResult<T>,
    ) -> VmsResult<T> {
        self.context_call(device, true, f)
    }

    fn context_call<T>(
        &self,
        device: &Device,
        skip_refused: bool,
        f: impl FnOnce(&DeviceContext) -> VmsResult<T>,
    ) -> VmsResult<T> {
        let credential = self.saved_credential(device)?;
        self.context_with_credential(device, skip_refused, credential.as_ref(), f)
    }

    fn context_with_credential<T>(
        &self,
        device: &Device,
        skip_refused: bool,
        credential: Option<&DeviceCredential>,
        f: impl FnOnce(&DeviceContext) -> VmsResult<T>,
    ) -> VmsResult<T> {
        if skip_refused
            && let Some(credential) = credential
            && {
                let (host, port) = vms_vendors::media_endpoint(device);
                vms_media::is_rejected(
                    &host,
                    port,
                    &credential.username,
                    credential.password.expose(),
                )
            }
        {
            let refusal = vms_media::AuthRefusal::Rejected;
            return Err(VmsError::device(refusal.problem(), refusal.detail()));
        }
        let channels = self.db.lock().channels(&device.id)?;
        let source = self.account_source(device, credential);
        let ctx = DeviceContext::new(device, credential, &self.http)
            .with_channels(&channels)
            .with_account(source.as_ref().map(|s| s as _));
        let result = f(&ctx);
        if let (Err(e), Some(credential)) = (&result, credential)
            && refused_sign_in(e)
        {
            note_refused(device, credential);
        }
        result
    }

    /// The password saved for `device`, read from the OS password store.
    ///
    /// Only the device's own entry ([`CredentialRef::for_device`]) is ever read. A Hikvision,
    /// Dahua or EZVIZ device without a reference, a reference that isn't its own, and an
    /// entry missing from the store are `Device{PasswordMissing}`; a store that can't be read
    /// is `Device{SecretStoreUnavailable}`. A Generic RTSP device may have no password, and a
    /// camera of a vendor account no verification code (`Ok(None)`). Never call it with the database lock held.
    fn saved_credential(&self, device: &Device) -> VmsResult<Option<DeviceCredential>> {
        let own = CredentialRef::for_device(&device.id);
        let missing = |detail: &str| VmsError::device(DeviceProblem::PasswordMissing, detail);
        match &device.credential_ref {
            None if device.vendor == Vendor::GenericRtsp || device.vendor.uses_account() => {
                Ok(None)
            }
            None => Err(missing("no password is saved for this device")),
            Some(key) if *key != own => Err(missing(
                "the saved password reference doesn't belong to this device",
            )),
            Some(key) => match self.secrets.get(key).map_err(store_error)? {
                Some(credential) => Ok(Some(credential)),
                None => Err(missing("the password store has no entry for this device")),
            },
        }
    }

    /// The linked accounts `device` is reached through, when its vendor needs one.
    pub(crate) fn account_source<'a>(
        &'a self,
        device: &'a Device,
        credential: Option<&'a DeviceCredential>,
    ) -> Option<vendor_accounts::video::LinkedSource<'a>> {
        device
            .vendor
            .uses_account()
            .then(|| vendor_accounts::video::LinkedSource {
                app: self,
                device,
                code: credential.map(|c| &c.password),
            })
    }

    pub fn channels(&self, device: &DeviceId) -> VmsResult<Vec<Channel>> {
        let device = self.db.lock().device(device)?;
        self.visible_channels(&device)
    }

    pub fn capabilities(&self, device: &DeviceId) -> VmsResult<CapabilitySet> {
        self.db.lock().capabilities(device)
    }

    /// Resolve channel → device and authorize `action` on it.
    fn channel_access(&self, id: &ChannelId, action: Action) -> VmsResult<(User, Channel, Device)> {
        let (channel, device) = {
            let db = self.db.lock();
            let ch = db.channel(id)?;
            let dev = db.device(&ch.device_id)?;
            (ch, dev)
        };
        let user = self.authorize(
            action,
            &AccessTarget::channel(device.site_id.clone(), id.clone()),
        )?;
        Ok((user, channel, device))
    }

    pub fn live_stream(
        &self,
        id: &ChannelId,
        quality: StreamQuality,
    ) -> VmsResult<StreamDescriptor> {
        let (_, channel, device) = self.channel_access(id, Action::ViewLive)?;
        let adapter = adapter_for(device.vendor);
        if device.vendor == Vendor::Onvif {
            return self.with_unrefused_context(&device, |ctx| {
                adapter.live_stream(ctx, &channel, quality)
            });
        }
        self.with_context(&device, |ctx| adapter.live_stream(ctx, &channel, quality))
    }

    /// The recordings of camera `id` inside `range`, as the device reports them. Requires
    /// ViewRecording on the camera. Talks to the device: call it off the UI thread.
    ///
    /// A password the device refused before (in video, a check or a search) fails at once
    /// without being sent, until a connection check passes or the password changes (see
    /// [`vms_media::is_rejected`]), and one it refuses now or reports a lock for is held back
    /// the same way. Except when the device refuses the search with a plain 401 (no lock, no
    /// tries left reported) while the password worked on the device in this process (see
    /// [`vms_media::has_worked`]): Hikvision also answers an account that may not search this
    /// camera so. Then one sign-in to the device's web API tells the two apart (see
    /// [`vms_vendors::VendorAdapter::sign_in`]). The device takes the password (or answers
    /// that sign-in with 403): the search fails with `Device{AccessDenied}` ("the account may
    /// not search this camera's recordings") and nothing is held back. It refuses that sign-in
    /// too, or reports a lock: that error, and the password is held back. Anything else: that
    /// error, and nothing is held back.
    pub fn search_recordings(
        &self,
        id: &ChannelId,
        range: TimeRange,
    ) -> VmsResult<Vec<RecordingSpan>> {
        self.search_recordings_with_attempts(id, range).0
    }

    /// Like [`AppService::search_recordings`], and also returns how many wrong-password
    /// refusals (`CredentialsRejected`) reached the device (`0`, `1`, or `2`).
    pub fn search_recordings_with_attempts(
        &self,
        id: &ChannelId,
        range: TimeRange,
    ) -> (VmsResult<Vec<RecordingSpan>>, u32) {
        let (user, channel, device) = match self.channel_access(id, Action::ViewRecording) {
            Ok(found) => found,
            Err(e) => return (Err(e), 0),
        };
        let adapter = adapter_for(device.vendor);
        let mut wrong = 0u32;
        let result = self.with_unrefused_context(&device, |ctx| {
            match adapter.search_recordings(ctx, &channel, range) {
                Ok(spans) => {
                    if let Some(cred) = ctx.credential {
                        note_accepted(&device, cred);
                    }
                    Ok(spans)
                }
                Err(e) if plain_refusal(&e) && worked(&device, ctx.credential) => {
                    Err(match adapter.sign_in(ctx) {
                        Ok(()) => {
                            if let Some(cred) = ctx.credential {
                                note_accepted(&device, cred);
                            }
                            search_denied()
                        }
                        Err(e2) if e2.device_problem() == DeviceProblem::AccessDenied => {
                            if let Some(cred) = ctx.credential {
                                note_accepted(&device, cred);
                            }
                            search_denied()
                        }
                        Err(e2) => {
                            match e2.device_problem() {
                                DeviceProblem::CredentialsRejected { .. } => wrong = 2,
                                DeviceProblem::Locked { .. } => wrong = 1,
                                _ => {}
                            }
                            e2
                        }
                    })
                }
                Err(e) => {
                    if matches!(
                        e.device_problem(),
                        DeviceProblem::CredentialsRejected { .. }
                    ) {
                        wrong = 1;
                    }
                    Err(e)
                }
            }
        });
        let (outcome, detail) = match &result {
            Ok(s) => (AuditOutcome::Success, format!("spans={}", s.len())),
            Err(e) => (AuditOutcome::Failed, e.to_string()),
        };
        self.audit(
            Some(&user),
            "recording.search",
            id.as_str(),
            outcome,
            &detail,
        );
        (result, wrong)
    }

    pub fn playback_stream(&self, id: &ChannelId, range: TimeRange) -> VmsResult<StreamDescriptor> {
        let (user, channel, device) = self.channel_access(id, Action::ViewRecording)?;
        let adapter = adapter_for(device.vendor);
        let d = self.with_context(&device, |ctx| adapter.playback_stream(ctx, &channel, range))?;
        let detail = format!("{}..{}", range.start.to_rfc3339(), range.end.to_rfc3339());
        self.audit(
            Some(&user),
            "recording.playback",
            id.as_str(),
            AuditOutcome::Success,
            &detail,
        );
        Ok(d)
    }

    /// The playback stream of `range` for one still picture on the recordings timeline. Like
    /// [`Self::playback_stream`], with the same permission, but not written to the audit
    /// log: the pictures come with a search, a handful at a time, and aren't a viewing.
    pub fn preview_stream(&self, id: &ChannelId, range: TimeRange) -> VmsResult<StreamDescriptor> {
        let (_, channel, device) = self.channel_access(id, Action::ViewRecording)?;
        let adapter = adapter_for(device.vendor);
        self.with_unrefused_context(&device, |ctx| adapter.playback_stream(ctx, &channel, range))
    }

    /// Starts (`start`) or stops the move `mv` of PTZ camera `id`. Requires Ptz on the
    /// camera; a started move is written to the audit log. Talks to the device: call it off
    /// the UI thread. A password the device refused before isn't sent.
    pub fn ptz(&self, id: &ChannelId, mv: vms_domain::PtzMove, start: bool) -> VmsResult<()> {
        let (user, channel, device) = self.channel_access(id, Action::Ptz)?;
        let adapter = adapter_for(device.vendor);
        self.with_unrefused_context(&device, |ctx| adapter.ptz(ctx, &channel, mv, start))?;
        if start {
            self.audit(
                Some(&user),
                "live.ptz",
                id.as_str(),
                AuditOutcome::Success,
                mv.label(),
            );
        }
        Ok(())
    }

    pub fn ptz_presets(&self, id: &ChannelId) -> VmsResult<Vec<PtzPreset>> {
        let (_, channel, device) = self.channel_access(id, Action::Ptz)?;
        let adapter = adapter_for(device.vendor);
        self.with_unrefused_context(&device, |ctx| adapter.ptz_presets(ctx, &channel))
    }

    pub fn goto_ptz_preset(&self, id: &ChannelId, token: &str) -> VmsResult<()> {
        let (user, channel, device) = self.channel_access(id, Action::Ptz)?;
        let adapter = adapter_for(device.vendor);
        self.with_unrefused_context(&device, |ctx| adapter.goto_ptz_preset(ctx, &channel, token))?;
        self.audit(
            Some(&user),
            "live.ptz.preset",
            id.as_str(),
            AuditOutcome::Success,
            "go to saved preset",
        );
        Ok(())
    }

    /// Nudges a PTZ camera for `duration` and sends stop even if the operator signs out meanwhile.
    pub fn ptz_nudge(
        &self,
        id: &ChannelId,
        mv: vms_domain::PtzMove,
        duration: std::time::Duration,
    ) -> VmsResult<()> {
        let (user, channel, device) = self.channel_access(id, Action::Ptz)?;
        let adapter = adapter_for(device.vendor);
        self.with_unrefused_context(&device, |ctx| adapter.ptz(ctx, &channel, mv, true))?;
        self.audit(
            Some(&user),
            "live.ptz",
            id.as_str(),
            AuditOutcome::Success,
            mv.label(),
        );
        std::thread::sleep(duration);
        self.with_context(&device, |ctx| adapter.ptz(ctx, &channel, mv, false))
    }

    /// Sends the sound of this computer's microphone to the speaker of camera `id` until
    /// `stop` is set, the device stops taking it, or [`TALK_LIMIT`] has passed. Requires
    /// ViewLive on the camera and is written to the audit log. Blocking for as long as the
    /// talk lasts: run it off the UI thread. A password the device refused before isn't
    /// sent, and the password is only held while the line opens and closes.
    pub fn talk(&self, id: &ChannelId, stop: &std::sync::atomic::AtomicBool) -> VmsResult<()> {
        self.talk_with_source(id, stop, |codec| {
            let mic = vms_media::MicCapture::start(codec).map_err(VmsError::Media)?;
            Ok(move || {
                mic.pull(Duration::from_millis(200))
                    .map_err(VmsError::Media)
            })
        })
    }

    pub fn can_talk(&self, id: &ChannelId) -> VmsResult<bool> {
        let (_, _, device) = self.channel_access(id, Action::ViewLive)?;
        Ok(talk_supported(device.vendor))
    }

    /// Sends G.711 sound from a caller-supplied source instead of the local microphone.
    /// The source must return promptly so the stop flag and time limit can be observed.
    pub fn talk_with_source<P>(
        &self,
        id: &ChannelId,
        stop: &std::sync::atomic::AtomicBool,
        open_source: impl FnOnce(TalkCodec) -> VmsResult<P>,
    ) -> VmsResult<()>
    where
        P: FnMut() -> VmsResult<Option<Vec<u8>>>,
    {
        use std::sync::atomic::Ordering;
        let (user, channel, device) = self.channel_access(id, Action::ViewLive)?;
        let adapter = adapter_for(device.vendor);
        let mut line = self.with_unrefused_context(&device, |ctx| adapter.talk(ctx, &channel))?;
        self.audit(
            Some(&user),
            "live.talk",
            id.as_str(),
            AuditOutcome::Success,
            "",
        );
        let talked = (|| {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let mut pull = open_source(line.codec)?;
            let until = Instant::now() + TALK_LIMIT;
            while !stop.load(Ordering::Relaxed) && Instant::now() < until {
                if let Some(sound) = pull()?
                    && !stop.load(Ordering::Relaxed)
                {
                    line.send(&sound).map_err(|_| {
                        VmsError::device(
                            DeviceProblem::Other,
                            "the device stopped taking the sound",
                        )
                    })?;
                }
            }
            Ok(())
        })();
        // Told either way, so the device's talk channel is free for the next talk.
        let closed = self.with_unrefused_context(&device, |ctx| line.close(ctx));
        talked.and(closed)
    }

    /// Records that the signed-in user saved a snapshot of camera `id` as `file`. Requires
    /// Snapshot on the camera; ask [`AppService::can_on_channel`] before writing the file.
    pub fn snapshot_taken(&self, id: &ChannelId, file: &str) -> VmsResult<()> {
        let (user, _, _) = self.channel_access(id, Action::Snapshot)?;
        self.audit(
            Some(&user),
            "live.snapshot",
            id.as_str(),
            AuditOutcome::Success,
            file,
        );
        Ok(())
    }

    /// Authorizes a client to save its displayed frame without claiming a file was saved.
    pub fn authorize_snapshot_request(&self, id: &ChannelId, file: &str) -> VmsResult<()> {
        let (user, _, _) = self.channel_access(id, Action::Snapshot)?;
        self.audit(
            Some(&user),
            "live.snapshot.request",
            id.as_str(),
            AuditOutcome::Success,
            file,
        );
        Ok(())
    }

    /// Export a recording range to MP4 (PRD §4.8). Blocking; run it off the UI thread.
    /// The returned job reports `Completed`, `Failed` or `Cancelled`.
    pub fn export_recording(
        &self,
        id: &ChannelId,
        range: TimeRange,
        dir: &std::path::Path,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> VmsResult<vms_storage::ExportJob> {
        use vms_storage::{ExportJob, ExportState};
        let (user, channel, device) = self.channel_access(id, Action::Export)?;
        if range.duration() > MAX_EXPORT {
            return Err(VmsError::Validation(format!(
                "export is limited to {} minutes per clip; mark a shorter range",
                MAX_EXPORT.num_minutes()
            )));
        }
        let mut job = ExportJob::new(id.clone(), Some(user.id.clone()), range);
        job.state = ExportState::Running;
        self.db.lock().save_export_job(&job)?;
        let adapter = adapter_for(device.vendor);
        let result = self
            .with_context(&device, |ctx| adapter.playback_stream(ctx, &channel, range))
            .and_then(|d| {
                let src = media_source(d);
                let name: String = channel
                    .name
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .collect();
                let start = range.start.format("%Y%m%dT%H%M%SZ");
                let out = dir.join(format!("{name}_{start}_{}.mp4", job.id));
                let meta = vms_recording::ExportMetadata {
                    export_id: job.id.to_string(),
                    channel_id: channel.id.to_string(),
                    channel_name: channel.name.clone(),
                    device_name: device.name.clone(),
                    vendor: device.vendor.as_str().to_string(),
                    range_start_utc: range.start.to_rfc3339(),
                    range_end_utc: range.end.to_rfc3339(),
                    exported_by: Some(user.username.clone()),
                    exported_at_utc: Utc::now().to_rfc3339(),
                    application: concat!("unified-vms ", env!("CARGO_PKG_VERSION")).to_string(),
                };
                let max = range.duration().to_std().unwrap_or_default();
                vms_recording::export_clip(&src, &out, max, cancel, &meta)
            });
        job.finished_at = Some(Utc::now());
        let (outcome, detail) = match result {
            Ok(o) => {
                job.state = ExportState::Completed;
                job.output_path = Some(o.path.display().to_string());
                job.sha256 = Some(o.sha256.clone());
                job.bytes = Some(o.bytes);
                (
                    AuditOutcome::Success,
                    format!("sha256={} bytes={}", o.sha256, o.bytes),
                )
            }
            Err(VmsError::Cancelled) => {
                job.state = ExportState::Cancelled;
                (AuditOutcome::Failed, "cancelled".to_string())
            }
            Err(e) => {
                job.state = ExportState::Failed;
                job.error = Some(e.to_string());
                (AuditOutcome::Failed, e.to_string())
            }
        };
        self.db.lock().save_export_job(&job)?;
        self.audit(
            Some(&user),
            "recording.export",
            id.as_str(),
            outcome,
            &detail,
        );
        Ok(job)
    }

    /// Completed exports are visible only while the caller may export from that channel.
    pub fn downloadable_export(&self, id: &ExportId) -> VmsResult<Option<vms_storage::ExportJob>> {
        let job = self.db.lock().export_job(id);
        match job {
            Ok(job)
                if job.state == vms_storage::ExportState::Completed
                    && self.can_on_channel(&job.channel_id, Action::Export) =>
            {
                Ok(Some(job))
            }
            Ok(_) | Err(VmsError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Save channel settings (name, area, RTSP path overrides).
    pub fn save_channel(&self, channel: &Channel) -> VmsResult<()> {
        let device = self.db.lock().device(&channel.device_id)?;
        let user = self.authorize(
            Action::ManageDevice,
            &AccessTarget::site(device.site_id.clone()),
        )?;
        channel.validate()?;
        self.db.lock().upsert_channel(channel)?;
        self.audit(
            Some(&user),
            "channel.save",
            channel.id.as_str(),
            AuditOutcome::Success,
            &channel.name,
        );
        Ok(())
    }

    fn scope_target(site: Option<&SiteId>) -> AccessTarget {
        site.map_or_else(AccessTarget::global, |s| AccessTarget::site(s.clone()))
    }

    fn signed_in(&self) -> VmsResult<User> {
        self.current_user().ok_or(VmsError::Unauthenticated)
    }

    fn channel_visible(&self, id: &ChannelId) -> VmsResult<bool> {
        let site = {
            let db = self.db.lock();
            let ch = db.channel(id)?;
            db.device(&ch.device_id)?.site_id
        };
        self.can_view(&AccessTarget::channel(site, id.clone()))
    }

    /// Reject references to channels that are missing or hidden from the signed-in user.
    fn require_visible<'a>(
        &self,
        action: Action,
        ids: impl IntoIterator<Item = &'a ChannelId>,
    ) -> VmsResult<()> {
        for id in ids {
            if !self.channel_visible(id).unwrap_or(false) {
                return Err(VmsError::PermissionDenied {
                    action,
                    target: id.to_string(),
                });
            }
        }
        Ok(())
    }

    /// Shared layouts need `ManageDevice` on their scope; personal ones only their owner.
    fn authorize_layout(&self, layout: &SavedLayout) -> VmsResult<User> {
        let user = self.signed_in()?;
        let existing = match self.db.lock().layout(&layout.id) {
            Ok(l) => Some(l),
            Err(VmsError::NotFound { .. }) => None,
            Err(e) => return Err(e),
        };
        let denied = || VmsError::PermissionDenied {
            action: Action::ManageDevice,
            target: format!("layout:{}", layout.id),
        };
        if existing.as_ref().is_some_and(|e| e.owner != layout.owner) {
            return Err(denied());
        }
        if let Some(existing) = &existing
            && existing.owner.is_none()
            && existing.site_id != layout.site_id
        {
            self.authorize(
                Action::ManageDevice,
                &Self::scope_target(existing.site_id.as_ref()),
            )?;
        }
        match &layout.owner {
            None => self.authorize(
                Action::ManageDevice,
                &Self::scope_target(layout.site_id.as_ref()),
            ),
            Some(owner) if *owner == user.id => Ok(user),
            Some(_) => Err(denied()),
        }
    }

    fn hide_invisible_slots(&self, mut layout: SavedLayout) -> SavedLayout {
        for i in 0..layout.slots().len() {
            let hidden = layout.slots()[i]
                .as_ref()
                .is_some_and(|c| !self.channel_visible(c).unwrap_or(false));
            if hidden {
                let _ = layout.set_slot(i, None);
            }
        }
        layout
    }

    /// Shared layouts plus the user's own (excluding the auto-saved last view).
    pub fn layouts(&self) -> VmsResult<Vec<SavedLayout>> {
        let user = self.signed_in()?;
        let all = self.db.lock().layouts()?;
        Ok(all
            .into_iter()
            .filter(|l| match &l.owner {
                None => true,
                Some(o) => *o == user.id && l.name != LAST_VIEW,
            })
            .map(|l| self.hide_invisible_slots(l))
            .collect())
    }

    pub fn save_layout(&self, layout: &SavedLayout) -> VmsResult<()> {
        layout.validate()?;
        if layout.name.eq_ignore_ascii_case(LAST_VIEW) {
            return Err(VmsError::Validation(format!(
                "\"{LAST_VIEW}\" is reserved for the auto-saved view"
            )));
        }
        let user = self.authorize_layout(layout)?;
        self.require_visible(Action::ViewLive, layout.slots().iter().flatten())?;
        self.db.lock().save_layout(layout)?;
        self.audit(
            Some(&user),
            "layout.save",
            layout.id.as_str(),
            AuditOutcome::Success,
            &layout.name,
        );
        Ok(())
    }

    pub fn delete_layout(&self, id: &LayoutId) -> VmsResult<()> {
        let layout = self.db.lock().layout(id)?;
        let user = self.authorize_layout(&layout)?;
        self.db.lock().delete_layout(id)?;
        self.audit(
            Some(&user),
            "layout.delete",
            id.as_str(),
            AuditOutcome::Success,
            &layout.name,
        );
        Ok(())
    }

    /// The signed-in user's auto-saved live view, restored after sign-in.
    pub fn last_view(&self) -> VmsResult<Option<SavedLayout>> {
        let user = self.signed_in()?;
        let found = self
            .db
            .lock()
            .layouts()?
            .into_iter()
            .find(|l| l.owner.as_ref() == Some(&user.id) && l.name == LAST_VIEW);
        Ok(found.map(|l| self.hide_invisible_slots(l)))
    }

    /// Persist the current grid as the user's last view (not audited: it changes constantly).
    pub fn save_last_view(&self, grid: GridSize, slots: &[Option<ChannelId>]) -> VmsResult<()> {
        let user = self.signed_in()?;
        let mut layout = match self.last_view()? {
            Some(l) => l,
            None => {
                let mut l = SavedLayout::new(LAST_VIEW, None, grid)?;
                l.owner = Some(user.id.clone());
                l
            }
        };
        layout.resize(grid);
        layout.fill(std::iter::empty());
        for (i, c) in slots.iter().enumerate().take(grid.cells()) {
            layout.set_slot(i, c.clone())?;
        }
        self.authorize_layout(&layout)?;
        self.require_visible(Action::ViewLive, layout.slots().iter().flatten())?;
        self.db.lock().save_layout(&layout)
    }

    /// Groups whose scope the user can see, or that contain a camera visible to them;
    /// members the user cannot see are omitted.
    pub fn groups(&self) -> VmsResult<Vec<CameraGroup>> {
        let all = self.db.lock().groups()?;
        let mut out = Vec::new();
        for mut g in all {
            let scope_visible = self.can_view(&Self::scope_target(g.site_id.as_ref()))?;
            g.members
                .retain(|c| self.channel_visible(c).unwrap_or(false));
            if scope_visible || !g.members.is_empty() {
                out.push(g);
            }
        }
        Ok(out)
    }

    pub fn save_group(&self, group: &CameraGroup) -> VmsResult<()> {
        let existing = self
            .db
            .lock()
            .groups()?
            .into_iter()
            .find(|g| g.id == group.id);
        if let Some(e) = &existing {
            self.authorize(
                Action::ManageDevice,
                &Self::scope_target(e.site_id.as_ref()),
            )?;
        }
        let user = self.authorize(
            Action::ManageDevice,
            &Self::scope_target(group.site_id.as_ref()),
        )?;
        self.require_visible(Action::ManageDevice, &group.members)?;
        self.db.lock().save_group(group)?;
        self.audit(
            Some(&user),
            "group.save",
            group.id.as_str(),
            AuditOutcome::Success,
            &format!("{} ({} cameras)", group.name, group.members.len()),
        );
        Ok(())
    }

    pub fn delete_group(&self, id: &GroupId) -> VmsResult<()> {
        let group = self
            .db
            .lock()
            .groups()?
            .into_iter()
            .find(|g| &g.id == id)
            .ok_or_else(|| VmsError::not_found("group", id))?;
        let user = self.authorize(
            Action::ManageDevice,
            &Self::scope_target(group.site_id.as_ref()),
        )?;
        self.db.lock().delete_group(id)?;
        self.audit(
            Some(&user),
            "group.delete",
            id.as_str(),
            AuditOutcome::Success,
            &group.name,
        );
        Ok(())
    }

    pub fn now(&self) -> chrono::DateTime<Utc> {
        Utc::now()
    }
}

/// Whether `e` says the device refused the username and password, or locked the account
/// after too many of them.
pub(crate) fn refused_sign_in(e: &VmsError) -> bool {
    matches!(
        e.device_problem(),
        DeviceProblem::CredentialsRejected { .. } | DeviceProblem::Locked { .. }
    )
}

/// Whether the device answered with a plain 401: it refused the username and password, or
/// (Hikvision) the account may not make that request, and it reported neither a lock nor how
/// many tries are left.
fn plain_refusal(e: &VmsError) -> bool {
    e.device_problem() == DeviceProblem::CredentialsRejected { tries_left: None }
}

/// Whether `credential` worked on `device` in this process (see [`vms_media::has_worked`]).
fn worked(device: &Device, credential: Option<&DeviceCredential>) -> bool {
    credential.is_some_and(|c| {
        let (host, port) = vms_vendors::media_endpoint(device);
        vms_media::has_worked(&host, port, &c.username, c.password.expose())
    })
}

/// A recording search the device refused while it takes the password: the account may not
/// search this camera.
fn search_denied() -> VmsError {
    VmsError::device(
        DeviceProblem::AccessDenied,
        "the account may not search this camera's recordings",
    )
}

/// The device refused `credential`: live view, playback, export and recording searches stop
/// sending it to the device until a connection check passes or the password changes.
pub(crate) fn note_refused(device: &Device, credential: &DeviceCredential) {
    let (host, port) = vms_vendors::media_endpoint(device);
    vms_media::note_rejection(
        &host,
        port,
        &credential.username,
        credential.password.expose(),
    );
}

/// The device's sign-in accepted `credential`: a camera the video sign-in then refuses with
/// it fails alone first, instead of holding the password back from the device (see
/// [`vms_media::note_acceptance`]).
pub(crate) fn note_accepted(device: &Device, credential: &DeviceCredential) {
    let (host, port) = vms_vendors::media_endpoint(device);
    vms_media::note_acceptance(
        &host,
        port,
        &credential.username,
        credential.password.expose(),
    );
}

/// A failed OS password store call as the problem to explain: the store can't be used.
/// Other errors, such as a username the store refuses, pass through.
fn store_error(e: VmsError) -> VmsError {
    match e {
        VmsError::SecretStore(detail) => {
            VmsError::device(DeviceProblem::SecretStoreUnavailable, redact_text(&detail))
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{PW, service};
    use vms_security::MemorySecretStore;

    fn add_device(svc: &AppService, vendor: Vendor) -> (Site, Device) {
        let site = Site::new("Jakarta HQ", "Asia/Jakarta").unwrap();
        svc.save_site(&site).unwrap();
        let mut d = Device::new(site.id.clone(), "Gate", vendor, "192.168.1.20");
        svc.save_device(&mut d, Some(&DeviceCredential::new("viewer", "s3cret-pw")))
            .unwrap();
        (site, d)
    }

    #[test]
    fn bootstrap_only_once_and_login_audited() {
        let svc = service();
        assert!(svc.bootstrap_admin("other", "Other", PW).is_err());
        svc.logout();
        assert!(matches!(
            svc.login("admin", "wrong"),
            Err(VmsError::Unauthenticated)
        ));
        let events = svc.db.lock().audit_events(50).unwrap();
        assert!(
            events
                .iter()
                .any(|e| e.action == "auth.login" && e.outcome == "failed")
        );
        assert_eq!(svc.db.lock().verify_audit_chain().unwrap(), events.len());
    }

    #[test]
    fn device_password_never_reaches_sqlite_or_audit() {
        let svc = service();
        let (_, d) = add_device(&svc, Vendor::Hikvision);
        let stored = svc.db.lock().device(&d.id).unwrap();
        let key = stored.credential_ref.clone().unwrap();
        assert_eq!(
            svc.secrets.get(&key).unwrap().unwrap().password.expose(),
            "s3cret-pw"
        );
        let dump = format!("{stored:?} {:?}", svc.db.lock().audit_events(100).unwrap());
        assert!(!dump.contains("s3cret-pw"));
        svc.delete_device(&d.id).unwrap();
        assert!(svc.secrets.get(&key).unwrap().is_none());
    }

    #[test]
    fn generic_probe_creates_channel_and_unsupported_is_typed() {
        let svc = service();
        let (_, mut d) = add_device(&svc, Vendor::GenericRtsp);
        svc.probe_device(&d.id).unwrap();
        let mut ch = svc.channels(&d.id).unwrap().remove(0);
        assert!(svc.live_stream(&ch.id, StreamQuality::Main).is_err());
        ch.live_path_override = Some("/live/main".into());
        svc.db.lock().upsert_channel(&ch).unwrap();
        let s = svc.live_stream(&ch.id, StreamQuality::Main).unwrap();
        assert_eq!(s.uri, "rtsp://192.168.1.20:554/live/main");
        assert!(!s.uri.contains("s3cret"));
        let range = TimeRange::new(Utc::now() - chrono::Duration::hours(1), Utc::now()).unwrap();
        assert!(matches!(
            svc.search_recordings(&ch.id, range),
            Err(VmsError::UnsupportedCapability { .. })
        ));
        d.vendor = Vendor::Ezviz;
        svc.save_device(&mut d, None).unwrap();
        assert!(matches!(
            svc.playback_stream(&ch.id, range),
            Err(VmsError::UnsupportedCapability { .. })
        ));
    }

    #[test]
    fn export_without_playback_capability_fails_and_is_persisted() {
        let svc = service();
        let (_, d) = add_device(&svc, Vendor::GenericRtsp);
        svc.probe_device(&d.id).unwrap();
        let ch = svc.channels(&d.id).unwrap().remove(0);
        let range = TimeRange::new(Utc::now() - chrono::Duration::minutes(5), Utc::now()).unwrap();
        let dir = std::env::temp_dir().join("vms-export-unsupported");
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let job = svc.export_recording(&ch.id, range, &dir, &cancel).unwrap();
        assert_eq!(job.state, vms_storage::ExportState::Failed);
        let err = job.error.clone().unwrap_or_default().to_lowercase();
        assert!(err.contains("not supported"), "{err}");
        assert!(job.sha256.is_none());
        let stored = svc.db.lock().export_job(&job.id).unwrap();
        assert_eq!(stored.state, vms_storage::ExportState::Failed);
    }

    #[test]
    fn export_longer_than_cap_is_rejected_before_starting() {
        let svc = service();
        let (_, d) = add_device(&svc, Vendor::GenericRtsp);
        svc.probe_device(&d.id).unwrap();
        let ch = svc.channels(&d.id).unwrap().remove(0);
        let end = Utc::now();
        let range = TimeRange::new(end - MAX_EXPORT - chrono::Duration::seconds(1), end).unwrap();
        let dir = std::env::temp_dir().join("vms-export-too-long");
        let cancel = std::sync::atomic::AtomicBool::new(false);
        assert!(matches!(
            svc.export_recording(&ch.id, range, &dir, &cancel),
            Err(VmsError::Validation(_))
        ));
    }

    #[test]
    fn operator_scoped_to_site_is_denied_elsewhere() {
        let svc = service();
        let (site, d) = add_device(&svc, Vendor::GenericRtsp);
        svc.probe_device(&d.id).unwrap();
        let ch = svc.channels(&d.id).unwrap().remove(0);
        let other = Site::new("Bandung", "Asia/Jakarta").unwrap();
        svc.save_site(&other).unwrap();
        let op = User::new("op", "Operator", Role::Operator).unwrap();
        let grants = vec![Grant {
            user_id: op.id.clone(),
            scope: Scope::Site(other.id.clone()),
            action: Action::ViewLive,
        }];
        svc.create_user(&op, PW, &grants).unwrap();
        svc.logout();
        svc.login("op", PW).unwrap();
        assert!(matches!(
            svc.live_stream(&ch.id, StreamQuality::Main),
            Err(VmsError::PermissionDenied { .. })
        ));
        assert!(svc.save_site(&site).is_err());
        assert!(svc.audit_events(10).is_err());
    }

    #[test]
    fn catalog_follows_site_and_channel_grants() {
        let svc = service();
        let (site, d) = add_device(&svc, Vendor::GenericRtsp);
        svc.probe_device(&d.id).unwrap();
        let ch = svc.channels(&d.id).unwrap().remove(0);
        let other = Site::new("Bandung", "Asia/Jakarta").unwrap();
        svc.save_site(&other).unwrap();
        let mk = |name: &str, scope: Scope| {
            let u = User::new(name, name, Role::Operator).unwrap();
            let g = vec![Grant {
                user_id: u.id.clone(),
                scope,
                action: Action::ViewLive,
            }];
            svc.create_user(&u, PW, &g).unwrap();
        };
        mk("chop", Scope::Channel(ch.id.clone()));
        mk("otherop", Scope::Site(other.id.clone()));
        svc.logout();
        svc.login("chop", PW).unwrap();
        assert!(svc.sites().unwrap().iter().any(|s| s.id == site.id));
        assert!(svc.devices(None).unwrap().iter().any(|x| x.id == d.id));
        assert_eq!(svc.channels(&d.id).unwrap(), vec![ch.clone()]);
        svc.logout();
        svc.login("otherop", PW).unwrap();
        assert!(svc.sites().unwrap().iter().all(|s| s.id != site.id));
        assert!(svc.devices(None).unwrap().is_empty());
        assert!(svc.channels(&d.id).unwrap().is_empty());
    }

    fn sim_channels(svc: &AppService, d: &Device, n: u32) -> Vec<Channel> {
        (1..=n)
            .map(|i| {
                let ch = Channel::new(d.id.clone(), i, format!("Cam {i}")).unwrap();
                svc.save_channel(&ch).unwrap();
                ch
            })
            .collect()
    }

    #[test]
    fn names_groups_and_last_view_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vms.db");
        let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
        let (group_id, chans) = {
            let svc = AppService::new(Database::open(&path).unwrap(), secrets.clone());
            svc.bootstrap_admin("admin", "Admin", PW).unwrap();
            svc.login("admin", PW).unwrap();
            let (site, d) = add_device(&svc, Vendor::GenericRtsp);
            let mut chans = sim_channels(&svc, &d, 3);
            chans[2].name = "Kasir 1".into();
            svc.save_channel(&chans[2]).unwrap();
            let mut g = CameraGroup::new("Cabang A", Some(site.id)).unwrap();
            g.add(chans[2].id.clone());
            g.add(chans[0].id.clone());
            svc.save_group(&g).unwrap();
            let slots = [None, Some(chans[2].id.clone()), Some(chans[1].id.clone())];
            svc.save_last_view(GridSize::Nine, &slots).unwrap();
            svc.save_last_view(GridSize::Four, &slots).unwrap();
            (g.id, chans)
        };
        let svc = AppService::new(Database::open(&path).unwrap(), secrets);
        svc.login("admin", PW).unwrap();
        let g = svc.groups().unwrap().remove(0);
        assert_eq!(g.id, group_id);
        assert_eq!(g.name, "Cabang A");
        assert_eq!(g.members, vec![chans[2].id.clone(), chans[0].id.clone()]);
        assert_eq!(svc.db.lock().channel(&chans[2].id).unwrap().name, "Kasir 1");
        let v = svc.last_view().unwrap().unwrap();
        assert_eq!(v.grid, GridSize::Four);
        assert_eq!(
            v.slots(),
            &[
                None,
                Some(chans[2].id.clone()),
                Some(chans[1].id.clone()),
                None
            ]
        );
        assert!(svc.layouts().unwrap().is_empty(), "last view is not listed");
        let reserved = SavedLayout::new("last VIEW", None, GridSize::One).unwrap();
        assert!(matches!(
            svc.save_layout(&reserved),
            Err(VmsError::Validation(_))
        ));
    }

    #[test]
    fn layouts_and_groups_respect_grants() {
        let svc = service();
        let (site, d) = add_device(&svc, Vendor::GenericRtsp);
        let chans = sim_channels(&svc, &d, 2);
        let mut g = CameraGroup::new("Perimeter", Some(site.id.clone())).unwrap();
        g.add(chans[0].id.clone());
        g.add(chans[1].id.clone());
        svc.save_group(&g).unwrap();
        let mut shared = SavedLayout::new("Pagi", None, GridSize::Four).unwrap();
        shared.fill([chans[1].id.clone(), chans[0].id.clone()]);
        svc.save_layout(&shared).unwrap();
        svc.save_last_view(GridSize::One, &[Some(chans[1].id.clone())])
            .unwrap();
        let admin_view = svc.last_view().unwrap().unwrap();

        let op = User::new("op", "Op", Role::Operator).unwrap();
        let grants = vec![Grant {
            user_id: op.id.clone(),
            scope: Scope::Channel(chans[0].id.clone()),
            action: Action::ViewLive,
        }];
        svc.create_user(&op, PW, &grants).unwrap();
        svc.logout();
        svc.login("op", PW).unwrap();

        let gs = svc.groups().unwrap();
        assert_eq!(gs.len(), 1);
        assert_eq!(gs[0].members, vec![chans[0].id.clone()]);
        assert!(svc.save_group(&g).is_err());
        assert!(svc.delete_group(&g.id).is_err());

        let ls = svc.layouts().unwrap();
        assert_eq!(ls.len(), 1);
        assert_eq!(ls[0].slots()[..2], [None, Some(chans[0].id.clone())]);
        assert!(
            svc.save_layout(&shared).is_err(),
            "shared needs ManageDevice"
        );
        assert!(svc.delete_layout(&shared.id).is_err());

        assert!(svc.last_view().unwrap().is_none());
        assert!(
            svc.save_last_view(GridSize::One, &[Some(chans[1].id.clone())])
                .is_err()
        );
        svc.save_last_view(GridSize::One, &[Some(chans[0].id.clone())])
            .unwrap();
        let mut hijack = admin_view.clone();
        hijack.owner = Some(op.id.clone());
        assert!(svc.save_layout(&hijack).is_err());
        assert!(svc.save_layout(&admin_view).is_err());
        svc.logout();
        svc.login("admin", PW).unwrap();
        assert_eq!(svc.last_view().unwrap().unwrap(), admin_view);
    }

    #[test]
    fn user_access_is_managed_with_guards_and_audit() {
        let svc = service();
        let (site, _) = add_device(&svc, Vendor::GenericRtsp);
        assert_eq!(svc.current_user().unwrap().role, Role::SystemOwner);
        let adm = User::new("adm", "Adm", Role::Administrator).unwrap();
        svc.create_user(&adm, PW, &[]).unwrap();
        svc.logout();
        svc.login("adm", PW).unwrap();
        let mut op = User::new("op2", "Op", Role::Operator).unwrap();
        svc.create_user(&op, PW, &[]).unwrap();
        let owner = User::new("owner", "Owner", Role::SystemOwner).unwrap();
        assert!(matches!(
            svc.create_user(&owner, PW, &[]),
            Err(VmsError::PermissionDenied { .. })
        ));

        let grants = vec![Grant {
            user_id: op.id.clone(),
            scope: Scope::Site(site.id.clone()),
            action: Action::ViewRecording,
        }];
        op.role = Role::Supervisor;
        op.username = "renamed".into();
        svc.update_user_access(&op, &grants).unwrap();
        let users = svc.users().unwrap();
        let stored = users.iter().find(|u| u.id == op.id).unwrap();
        assert_eq!(stored.role, Role::Supervisor);
        assert_eq!(stored.username, "op2", "username is immutable");
        assert_eq!(svc.user_grants(&op.id).unwrap(), grants);

        let foreign = vec![Grant {
            user_id: UserId::new(),
            ..grants[0].clone()
        }];
        assert!(svc.update_user_access(&op, &foreign).is_err());

        let mut me = svc.current_user().unwrap();
        me.disabled = true;
        assert!(svc.update_user_access(&me, &[]).is_err());

        let events = svc.db.lock().audit_events(50).unwrap();
        assert!(events.iter().any(|e| e.action == "user.update"));

        svc.logout();
        svc.login("op2", PW).unwrap();
        assert!(svc.users().is_err(), "supervisors cannot manage users");
    }

    #[test]
    fn read_only_owner_views_every_site_and_manages_nothing() {
        let svc = service();
        let (site, _) = add_device(&svc, Vendor::GenericRtsp);
        let users = svc.users().unwrap();
        let owner = svc.read_only_owner_session();

        // Sessions re-read their account on every check in tests; this one must survive it.
        for _ in 0..2 {
            assert_eq!(owner.current_user().unwrap().username, READ_ONLY_OWNER);
        }
        assert_eq!(owner.sites().unwrap(), vec![site.clone()]);
        let target = AccessTarget::site(site.id);
        for action in [Action::ViewLive, Action::ViewRecording, Action::Snapshot] {
            owner.authorize(action, &target).unwrap();
        }
        for action in [
            Action::Export,
            Action::Ptz,
            Action::ManageDevice,
            Action::ManageUsers,
            Action::ViewAudit,
        ] {
            assert!(matches!(
                owner.authorize(action, &target),
                Err(VmsError::PermissionDenied { .. })
            ));
        }
        assert!(owner.users().is_err());
        assert_eq!(svc.users().unwrap(), users, "no account is stored");
        assert_eq!(svc.current_user().unwrap().username, "admin");
    }

    #[test]
    fn revoked_access_applies_to_open_sessions() {
        let svc = service();
        let (site, _) = add_device(&svc, Vendor::GenericRtsp);
        let op = User::new("op3", "Op", Role::Operator).unwrap();
        let grant = Grant {
            user_id: op.id.clone(),
            scope: Scope::Site(site.id.clone()),
            action: Action::ViewLive,
        };
        svc.create_user(&op, PW, std::slice::from_ref(&grant))
            .unwrap();
        svc.logout();
        svc.login("op3", PW).unwrap();
        let target = AccessTarget {
            site_id: Some(site.id.clone()),
            channel_id: None,
        };
        svc.authorize(Action::ViewLive, &target).unwrap();

        // Another workstation revokes the grant, then disables the account.
        svc.db.lock().set_grants(&op.id, &[]).unwrap();
        *svc.session_checked.lock() = None;
        assert!(svc.authorize(Action::ViewLive, &target).is_err());
        let mut disabled = op.clone();
        disabled.disabled = true;
        svc.db.lock().update_user(&disabled).unwrap();
        *svc.session_checked.lock() = None;
        assert!(svc.current_user().is_none());
        assert!(matches!(
            svc.authorize(Action::ViewLive, &target),
            Err(VmsError::Unauthenticated)
        ));
    }

    #[test]
    fn verify_audit_chain_and_password_reset_enforce_owner_guards() {
        let svc = service();
        let owner = svc.current_user().unwrap();
        let adm = User::new("adm2", "Admin", Role::Administrator).unwrap();
        svc.create_user(&adm, PW, &[]).unwrap();
        let op = User::new("op4", "Op", Role::Operator).unwrap();
        svc.create_user(&op, PW, &[]).unwrap();

        let verified = svc.verify_audit_chain().unwrap();
        assert!(verified >= 3);

        svc.logout();
        svc.login("adm2", PW).unwrap();
        // Admin can reset Operator password, but cannot reset SystemOwner password.
        assert!(matches!(
            svc.reset_user_password(&owner.id, "NewStrongPass!9"),
            Err(VmsError::PermissionDenied { .. })
        ));
        svc.reset_user_password(&op.id, "NewStrongPass!9").unwrap();
        svc.logout();
        assert!(svc.login("op4", PW).is_err());
        svc.login("op4", "NewStrongPass!9").unwrap();
    }

    #[test]
    fn remembered_login_round_trips_never_hits_sqlite_plaintext_and_clears_on_disable_or_reset() {
        let svc = service();
        let owner = svc.current_user().unwrap();
        let op = User::new("op5", "Op", Role::Operator).unwrap();
        svc.create_user(&op, PW, &[]).unwrap();

        svc.set_remembered_login("op5", PW, true).unwrap();
        let got = svc.remembered_login().unwrap();
        assert_eq!(got.username, "op5");
        assert_eq!(got.password.expose(), PW);
        assert!(got.auto_login);

        // Plaintext password never appears in SQLite settings.
        let (rem, auto) = {
            let db = svc.db.lock();
            (
                db.setting(SETTING_REMEMBER_ME).unwrap(),
                db.setting(SETTING_AUTO_LOGIN).unwrap(),
            )
        };
        let dump = format!("{rem:?} {auto:?}");
        assert!(!dump.contains(PW));

        // Failed login with stale remembered password disables auto login and clears it.
        svc.logout();
        assert!(matches!(
            svc.login("op5", "wrong-pass"),
            Err(VmsError::Unauthenticated)
        ));
        assert!(!svc.remembered_login().unwrap().auto_login);
        svc.set_remembered_login("op5", PW, true).unwrap();
        svc.db
            .lock()
            .set_password_hash(
                &op.id,
                "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHQ$RdescudvJCsgt3ubbdWRWJTm",
            )
            .unwrap();
        assert!(matches!(
            svc.login("op5", PW),
            Err(VmsError::Unauthenticated)
        ));
        assert!(svc.remembered_login().is_none());

        // Resetting another user's password clears their remembered login.
        svc.login("admin", PW).unwrap();
        svc.set_remembered_login("op5", "AnotherPass!1", true)
            .unwrap();
        svc.reset_user_password(&op.id, "ResetPass!23").unwrap();
        assert!(svc.remembered_login().is_none());

        // Resetting own password updates the remembered password and keeps auto_login.
        svc.set_remembered_login(&owner.username, PW, true).unwrap();
        svc.reset_user_password(&owner.id, "OwnerNewPass!9")
            .unwrap();
        let updated = svc.remembered_login().unwrap();
        assert_eq!(updated.password.expose(), "OwnerNewPass!9");
        assert!(updated.auto_login);

        // Disabling a remembered user clears their remembered login.
        svc.set_remembered_login("op5", "ResetPass!23", false)
            .unwrap();
        let mut disabled = op.clone();
        disabled.disabled = true;
        svc.update_user_access(&disabled, &[]).unwrap();
        assert!(svc.remembered_login().is_none());
    }

    #[test]
    fn reset_workstation_wipes_catalog_secrets_and_allows_fresh_bootstrap_while_denying_signed_in_operator()
     {
        let svc = service();
        let (_, dev) = add_device(&svc, Vendor::Hikvision);
        let dev_key = CredentialRef::for_device(&dev.id);
        svc.set_remembered_login("admin", PW, true).unwrap();

        let op = User::new("op6", "Op", Role::Operator).unwrap();
        svc.create_user(&op, PW, &[]).unwrap();
        svc.logout();
        svc.login("op6", PW).unwrap();
        assert!(matches!(
            svc.reset_workstation(),
            Err(VmsError::PermissionDenied { .. })
        ));
        assert!(!svc.needs_bootstrap().unwrap());

        // Allowed when signed out (forgot-password recovery path).
        svc.logout();
        svc.reset_workstation().unwrap();
        assert!(svc.needs_bootstrap().unwrap());
        assert!(svc.remembered_login().is_none());
        assert_eq!(svc.secrets.get(&dev_key).unwrap(), None);
        assert_eq!(
            svc.secrets.get(&CredentialRef::remembered_login()).unwrap(),
            None
        );

        let new_owner = svc
            .bootstrap_admin("fresh", "Fresh Owner", "FreshPass!2026")
            .unwrap();
        assert_eq!(new_owner.role, Role::SystemOwner);
        svc.login("fresh", "FreshPass!2026").unwrap();
        assert!(svc.sites().unwrap().is_empty());
        assert!(svc.devices(None).unwrap().is_empty());
    }
}
