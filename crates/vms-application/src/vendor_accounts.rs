//! Existing vendor accounts (Hik-Connect, DMSS, EZVIZ, Imou Life): link one, sync its camera
//! list, import chosen cameras into a site, keep its session fresh and unlink it.
//!
//! Section 1.3 of the Easy Connect plan gates everything: a vendor is offered, and contacted,
//! only through a bound [`AccountConnector`] whose sign-in and camera list are proven by
//! real-device tests and that an administrator hasn't turned off. EZVIZ and Hik-Connect have
//! a connector no real account has proven yet: an administrator can turn its trial on here
//! ([`AppService::set_account_trial`]). Every other vendor reports
//! [`AccountAvailability::Unavailable`] with the method that works instead.
//!
//! Managing accounts takes ManageDevice on the account's site; operators never see accounts
//! or vendor sessions. Vendor sessions live in the OS password store under
//! [`CredentialRef::for_vendor_account`]; SQLite keeps a hash of the vendor's account id, a
//! masked label and the camera list. Sign-ins waiting for a one-time code stay in the memory
//! of the session that started them, for one use.
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use vms_domain::*;
use vms_security::{DeviceCredential, SecretString, redact_text};
use vms_storage::{AuditOutcome, SyncCounts};
use vms_vendors::{
    AccountConnector, AccountLogin, CodePrompt, EzvizFamilyConnector, InstallationId,
    LinkedAccount, ProbedChannel, SignInStep, close_relays,
};

use crate::{AppService, LoginId, store_error};
use inventory::{import_camera, listed_cameras};

mod inventory;
#[cfg(test)]
mod sim;
#[cfg(test)]
mod tests;
pub(crate) mod video;

/// Longest a sign-in may wait for its one-time code, whatever the vendor allows.
const MAX_LINK_WAIT: Duration = Duration::from_secs(10 * 60);
/// Sign-ins one session may have waiting for a code; starting another drops the oldest.
const MAX_PENDING_LINKS: usize = 4;
/// Largest vendor session the OS password stores all keep (Windows allows 2560 bytes).
const MAX_SESSION_BYTES: usize = 2048;
/// Most cameras one account list or one import may hold.
const MAX_ACCOUNT_CAMERAS: usize = 4096;
/// Username of the password store entry; the vendor session is its password.
const SESSION_ENTRY_USER: &str = "vendor-session";

/// What the Add connection screen may offer for one vendor.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AccountCapabilities {
    pub provider: AccountProvider,
    pub availability: AccountAvailability,
    /// Sign-in, one-time code, camera list, local and remote live view, refresh and sync,
    /// each as real-device testing left it.
    pub evidence: ConnectorEvidence,
    /// How the account's region is found; `None` while the vendor isn't available.
    pub regions: Option<RegionRule>,
    /// Whether vendor sessions survive a restart. `false` means each one lasts until the app
    /// stops (the password store keeps nothing on disk).
    pub persistent_sessions: bool,
}

/// A request to link an existing vendor account for a site.
#[derive(Debug)]
pub struct LinkRequest {
    pub provider: AccountProvider,
    pub site: SiteId,
    /// Required when the vendor's [`RegionRule`] is `Choose`.
    pub region: Option<AccountRegion>,
    pub login: AccountLogin,
}

/// Where a sign-in stands.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LinkProgress {
    Linked {
        account: AccountSummary,
    },
    /// Answer `prompt` with [`AppService::resume_account_link`] before `expires_at`. `link`
    /// works once, in this session only.
    NeedsCode {
        link: AccountLinkId,
        prompt: LinkPrompt,
        /// The answer before this one was wrong.
        wrong: bool,
        expires_at: DateTime<Utc>,
    },
}

/// What a vendor wants answered before it signs the account in.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LinkPrompt {
    /// A code it sent to `to` (masked).
    Sent { to: Option<String> },
    /// The characters in this image, a `data:` URL.
    Image { url: String },
}

impl LinkPrompt {
    fn new(prompt: CodePrompt) -> Self {
        match prompt {
            CodePrompt::Sent { to } => Self::Sent {
                to: to.and_then(|to| mask_account_label(to.expose())),
            },
            CodePrompt::Image(image) => Self::Image {
                url: format!(
                    "data:{};base64,{}",
                    image.media_type(),
                    STANDARD.encode(image.bytes())
                ),
            },
        }
    }
}

/// A linked account as the Manage connections screen shows it. Holds no secret.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AccountSummary {
    pub id: VendorAccountId,
    pub provider: AccountProvider,
    pub region: AccountRegion,
    /// Masked, such as `an***@example.com`.
    pub label: String,
    pub site_id: SiteId,
    pub status: AccountStatus,
    pub linked_at: DateTime<Utc>,
    pub last_sync_at: Option<DateTime<Utc>>,
    /// Cameras the account listed at its last sync.
    pub cameras: usize,
    /// Catalog cameras imported from or matched to the account. Unlinking keeps them.
    pub imported: usize,
}

/// Cameras of an account to save into a site.
#[derive(Debug, Clone)]
pub struct AccountImportRequest {
    pub account: VendorAccountId,
    pub site: SiteId,
    pub cameras: Vec<AccountCameraKey>,
    /// The person agreed to save cameras whose video hasn't been checked. Required: an
    /// imported camera's video is never claimed until a frame proves it.
    pub save_without_video_check: bool,
}

/// What happened to one camera of an import.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AccountImportOutcome {
    /// Saved as a new catalog camera. Its video isn't checked yet.
    Saved { channel: ChannelId },
    /// Already in the catalog (imported before, or the same device by serial number); the
    /// account is recorded as one more source of it.
    AlreadyAdded { channel: ChannelId },
    /// Its device is in the catalog at another site or without this camera, or another
    /// device holds its address: check it by hand.
    NeedsReview,
    /// The owner has to grant permission first.
    NeedsPermission,
    /// Only its listing is known: reach it on its local network or through a gateway there.
    NeedsCameraAccess,
    /// The account doesn't list it now.
    NotListed,
    /// Saving failed; importing it again may work.
    Failed,
}

/// Outcome of an import, per camera in the order asked.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct AccountImportReport {
    pub items: Vec<(AccountCameraKey, AccountImportOutcome)>,
}

impl AccountImportReport {
    /// How many cameras ended with an outcome `matches` accepts.
    pub fn count(&self, matches: impl Fn(&AccountImportOutcome) -> bool) -> usize {
        self.items.iter().filter(|(_, o)| matches(o)).count()
    }

    /// The cameras whose import failed, to retry.
    pub fn failed(&self) -> Vec<AccountCameraKey> {
        self.items
            .iter()
            .filter(|(_, o)| *o == AccountImportOutcome::Failed)
            .map(|(k, _)| k.clone())
            .collect()
    }
}

/// A sign-in waiting for its one-time code. Lives only in the login that started it.
pub(crate) struct PendingLink {
    id: AccountLinkId,
    login: LoginId,
    provider: AccountProvider,
    site: SiteId,
    region: Option<AccountRegion>,
    pending: vms_vendors::PendingSignIn,
    expires: Instant,
}

impl AppService {
    /// Binds `connector` for its provider, replacing any bound before. It is offered only as
    /// far as its [`ConnectorEvidence`] allows. Sessions made later with
    /// [`AppService::isolated_session`] share it.
    pub fn with_account_connector(mut self, connector: Arc<dyn AccountConnector>) -> Self {
        let connectors = Arc::make_mut(&mut self.account_connectors);
        connectors.retain(|c| c.provider() != connector.provider());
        connectors.push(connector);
        self
    }

    /// Binds the connectors this app ships: EZVIZ and Hik-Connect.
    pub fn with_vendor_accounts(self) -> Self {
        [AccountProvider::Ezviz, AccountProvider::HikConnect]
            .into_iter()
            .fold(self, |app, provider| {
                app.with_account_connector(Arc::new(EzvizFamilyConnector::new(provider)))
            })
    }

    /// The id vendors know this installation by, made for the first sign-in and kept in the OS
    /// password store. The caller holds no session lock.
    fn installation_id(&self) -> VmsResult<InstallationId> {
        let key = CredentialRef::vendor_installation();
        let _sessions = self.account_sessions.lock();
        let saved = self.secrets.get(&key).map_err(store_error)?;
        if let Some(id) = saved.and_then(|e| InstallationId::parse(e.password.expose())) {
            return Ok(id);
        }
        let made = InstallationId::random();
        self.secrets
            .put(&key, &DeviceCredential::new("installation", made.expose()))
            .map_err(store_error)?;
        Ok(made)
    }

    /// What each of the four vendors may offer here. Requires a signed-in user.
    pub fn account_capabilities(&self) -> VmsResult<Vec<AccountCapabilities>> {
        self.signed_in()?;
        Ok(AccountProvider::ALL
            .into_iter()
            .map(|provider| {
                let (availability, connector) = self.availability(provider);
                AccountCapabilities {
                    provider,
                    availability,
                    evidence: connector
                        .as_ref()
                        .map_or(ConnectorEvidence::NONE, |c| c.evidence()),
                    regions: connector
                        .filter(|_| availability.offers_sign_in())
                        .map(|c| c.regions()),
                    persistent_sessions: self.secrets.is_persistent(),
                }
            })
            .collect())
    }

    /// Turns a vendor's account connection off or back on, without touching linked accounts,
    /// imported cameras or devices added directly. Off, nothing contacts that vendor through
    /// an account. Requires ManageDevice everywhere.
    pub fn set_account_provider_enabled(
        &self,
        provider: AccountProvider,
        enabled: bool,
    ) -> VmsResult<()> {
        let user = self.authorize(Action::ManageDevice, &AccessTarget::global())?;
        self.db
            .lock()
            .set_setting(&turned_off_key(provider), if enabled { "0" } else { "1" })?;
        if !enabled {
            self.close_provider_video(provider);
        }
        self.audit(
            Some(&user),
            "vendor_account.provider",
            provider.as_str(),
            AuditOutcome::Success,
            &format!("enabled={enabled}"),
        );
        Ok(())
    }

    /// Lets this installation try a sign-in no real account has proven yet, or stops that
    /// again without touching linked accounts and imported cameras. A vendor without a
    /// connector can't be tried. Requires ManageDevice everywhere.
    pub fn set_account_trial(&self, provider: AccountProvider, enabled: bool) -> VmsResult<()> {
        let user = self.authorize(Action::ManageDevice, &AccessTarget::global())?;
        if !self
            .account_connectors
            .iter()
            .any(|c| c.provider() == provider)
        {
            return Err(VmsError::VendorAccount(AccountProblem::NotAvailable));
        }
        self.db
            .lock()
            .set_setting(&trial_key(provider), if enabled { "1" } else { "0" })?;
        if !enabled && !self.availability(provider).0.offers_sign_in() {
            self.close_provider_video(provider);
        }
        self.audit(
            Some(&user),
            "vendor_account.trial",
            provider.as_str(),
            AuditOutcome::Success,
            &format!("enabled={enabled}"),
        );
        Ok(())
    }

    /// Starts linking an existing vendor account for `request.site`. Requires ManageDevice on
    /// the site and a vendor that [`AppService::account_capabilities`] offers.
    pub fn begin_account_link(&self, request: LinkRequest) -> VmsResult<LinkProgress> {
        let login = self.current_login()?;
        self.authorize(
            Action::ManageDevice,
            &AccessTarget::site(request.site.clone()),
        )?;
        self.db.lock().site(&request.site)?;
        let connector = self.account_connector(request.provider)?;
        let region = match (connector.regions(), request.region) {
            (RegionRule::Detected, _) => None,
            (RegionRule::Choose(offered), Some(region)) if offered.contains(&region) => {
                Some(region)
            }
            (RegionRule::Choose(_), _) => {
                return Err(VmsError::Validation(
                    "choose one of the regions this vendor offers".into(),
                ));
            }
        };
        let installation = self.installation_id()?;
        let step = connector.sign_in(&installation, region.as_ref(), &request.login);
        drop(request.login);
        self.after_sign_in(&login, request.provider, &request.site, region, step)
    }

    /// Finishes a sign-in with the one-time code the vendor sent. `link` works once and only
    /// in the login that started it; an expired, cancelled, used or foreign one is
    /// [`AccountProblem::LinkExpired`]. ManageDevice on its site is checked again.
    pub fn resume_account_link(
        &self,
        link: &AccountLinkId,
        code: SecretString,
    ) -> VmsResult<LinkProgress> {
        let login = self.current_login()?;
        let code = SecretString::new(code.expose().trim());
        if code.is_empty()
            || code.expose().len() > 32
            || code.expose().chars().any(char::is_control)
        {
            return Err(VmsError::Validation(
                "enter the verification code the vendor sent".into(),
            ));
        }
        let taken = {
            let mut links = self.account_links.lock();
            links
                .iter()
                .position(|p| &p.id == link)
                .map(|i| links.remove(i))
        };
        let expired = VmsError::VendorAccount(AccountProblem::LinkExpired);
        let Some(link) = taken else {
            return Err(expired);
        };
        if link.login != login || link.expires <= Instant::now() {
            self.cancel_pending(link);
            return Err(expired);
        }
        let authorized = self
            .authorize(Action::ManageDevice, &AccessTarget::site(link.site.clone()))
            .and_then(|_| self.account_connector(link.provider));
        let connector = match authorized {
            Ok(connector) => connector,
            Err(e) => {
                self.cancel_pending(link);
                return Err(e);
            }
        };
        let step = connector.submit_code(link.pending, &code);
        self.after_sign_in(&login, link.provider, &link.site, link.region, step)
    }

    /// Drops a sign-in that waits for its code. Nothing happens for an unknown one.
    pub fn cancel_account_link(&self, link: &AccountLinkId) {
        let taken = {
            let mut links = self.account_links.lock();
            links
                .iter()
                .position(|p| &p.id == link)
                .map(|i| links.remove(i))
        };
        if let Some(link) = taken {
            self.cancel_pending(link);
        }
    }

    /// Linked accounts on sites where the user has ManageDevice.
    pub fn vendor_accounts(&self) -> VmsResult<Vec<AccountSummary>> {
        self.signed_in()?;
        let accounts = self.db.lock().vendor_accounts()?;
        accounts
            .into_iter()
            .filter(|a| self.can_on_site(&a.site_id, Action::ManageDevice))
            .map(|a| self.summary(a))
            .collect()
    }

    /// The account's camera list as of its last sync. Requires ManageDevice on its site.
    pub fn account_cameras(&self, id: &VendorAccountId) -> VmsResult<Vec<AccountCamera>> {
        let (_, account) = self.managed_account(id)?;
        self.db.lock().account_cameras(&account.id)
    }

    /// Reads the account's whole camera list from the vendor and saves it: new cameras are
    /// added unimported, ones no longer listed are kept and marked missing, and a failed
    /// read changes nothing. An expired session is renewed once. A refused session or
    /// withdrawn access stops every vendor call with the account until it is linked again.
    /// Requires ManageDevice on its site. Talks to the vendor: call it off the UI thread.
    pub fn sync_vendor_account(&self, id: &VendorAccountId) -> VmsResult<SyncCounts> {
        let login = self.current_login()?;
        let (user, account) = self.managed_account(id)?;
        let connector = self.account_connector(account.provider)?;
        let mut session = self.account_session(Some(&user), &account)?;
        self.check_login(&login)?;
        let mut listed = connector.devices(&account.region, &session);
        self.check_login(&login)?;
        if matches!(listed, Err(AccountProblem::SignInRequired)) {
            session = self
                .renew_session(&account, connector.as_ref(), &session)
                .map_err(|problem| self.account_failed(Some(&user), &account, &session, problem))?;
            self.check_login(&login)?;
            listed = connector.devices(&account.region, &session);
            self.check_login(&login)?;
        }
        let listed = match listed {
            Ok(listed) => listed,
            Err(problem) => {
                return Err(self.account_failed(Some(&user), &account, &session, problem));
            }
        };
        let now = Utc::now();
        let cameras = listed_cameras(account.provider, listed, now)?;
        let _sessions = self.account_sessions.lock();
        let (current, active) = self.managed_account(id)?;
        if current.id != user.id || self.account_session(Some(&current), &active)? != session {
            return Err(VmsError::Cancelled);
        }
        self.account_connector(active.provider)?;
        let counts = {
            let _login = self.login_guard(&login)?;
            self.db
                .lock()
                .sync_account_cameras(&account.id, &cameras, now)?
        };
        self.close_unlisted_video(&account.id);
        self.audit(
            Some(&user),
            "vendor_account.sync",
            account.id.as_str(),
            AuditOutcome::Success,
            &format!(
                "provider={} listed={} new={} missing={} needs_permission={}",
                account.provider.as_str(),
                counts.listed,
                counts.new,
                counts.missing,
                counts.needs_permission
            ),
        );
        Ok(counts)
    }

    /// Renews the account's vendor session now. A refusal marks the account as needing
    /// sign-in. Requires ManageDevice on its site. Talks to the vendor.
    pub fn refresh_vendor_account(&self, id: &VendorAccountId) -> VmsResult<()> {
        let login = self.current_login()?;
        let (user, account) = self.managed_account(id)?;
        let connector = self.account_connector(account.provider)?;
        let session = self.account_session(Some(&user), &account)?;
        self.check_login(&login)?;
        // A vendor may have invalidated the previous credential during rotation.
        // Keep the replacement for the linked account even if its operator left.
        let refreshed = self.renew_session(&account, connector.as_ref(), &session);
        self.check_login(&login)?;
        match refreshed {
            Ok(_) => {
                self.audit(
                    Some(&user),
                    "vendor_account.refresh",
                    account.id.as_str(),
                    AuditOutcome::Success,
                    &format!("provider={}", account.provider.as_str()),
                );
                Ok(())
            }
            Err(problem) => Err(self.account_failed(Some(&user), &account, &session, problem)),
        }
    }

    /// Saves the chosen cameras of an account into `request.site`, each on its own, after a
    /// fresh sync proves the account still may see them. Importing a camera again is
    /// harmless: it reports [`AccountImportOutcome::AlreadyAdded`]. No grant changes, no password
    /// is saved and no video is claimed: imported devices have no password, and their live
    /// view evidence stays unknown until a frame is shown. Requires ManageDevice on the
    /// account's site and on `request.site`. Talks to the vendor.
    pub fn import_account_cameras(
        &self,
        request: &AccountImportRequest,
    ) -> VmsResult<AccountImportReport> {
        if !request.save_without_video_check {
            return Err(VmsError::Validation(
                "confirm saving cameras whose video hasn't been checked".into(),
            ));
        }
        if request.cameras.len() > MAX_ACCOUNT_CAMERAS {
            return Err(VmsError::ResourceLimit(
                "too many cameras in one import".into(),
            ));
        }
        let login = self.current_login()?;
        let (_, account) = self.managed_account(&request.account)?;
        let user = self.authorize(
            Action::ManageDevice,
            &AccessTarget::site(request.site.clone()),
        )?;
        self.db.lock().site(&request.site)?;
        self.sync_vendor_account(&account.id)?;
        let _passwords = self.device_passwords.lock();
        let _sessions = self.account_sessions.lock();
        self.check_login(&login)?;
        let (current, active) = self.managed_account(&account.id)?;
        if current.id != user.id || active.status != AccountStatus::Active {
            return Err(VmsError::Cancelled);
        }
        self.authorize(
            Action::ManageDevice,
            &AccessTarget::site(request.site.clone()),
        )?;
        self.account_connector(active.provider)?;
        let listed = self.db.lock().account_cameras(&account.id)?;
        let mut report = AccountImportReport::default();
        let mut asked = BTreeSet::new();
        for key in &request.cameras {
            if !asked.insert(key) {
                continue;
            }
            let camera = listed
                .iter()
                .find(|c| &c.key == key && c.missing_since.is_none());
            let outcome = match camera {
                None => AccountImportOutcome::NotListed,
                Some(c) if c.access == CameraAccess::NeedsPermission => {
                    AccountImportOutcome::NeedsPermission
                }
                Some(AccountCamera { route: None, .. }) => AccountImportOutcome::NeedsCameraAccess,
                Some(c) => {
                    let _login = self.login_guard(&login)?;
                    let saved = self
                        .db
                        .lock()
                        .write(|db| import_camera(db, &account, &request.site, c));
                    saved.unwrap_or_else(|e| {
                        tracing::warn!(
                            error = %redact_text(&e.to_string()),
                            "couldn't import a camera from a vendor account"
                        );
                        AccountImportOutcome::Failed
                    })
                }
            };
            report.items.push((key.clone(), outcome));
        }
        let count = |f: fn(&AccountImportOutcome) -> bool| report.count(f);
        let detail = format!(
            "provider={} site={} selected={} saved={} already_added={} needs_permission={} needs_access={} needs_review={} not_listed={} failed={}",
            account.provider.as_str(),
            request.site,
            report.items.len(),
            count(|o| matches!(o, AccountImportOutcome::Saved { .. })),
            count(|o| matches!(o, AccountImportOutcome::AlreadyAdded { .. })),
            count(|o| *o == AccountImportOutcome::NeedsPermission),
            count(|o| *o == AccountImportOutcome::NeedsCameraAccess),
            count(|o| *o == AccountImportOutcome::NeedsReview),
            count(|o| *o == AccountImportOutcome::NotListed),
            count(|o| *o == AccountImportOutcome::Failed),
        );
        self.audit(
            Some(&user),
            "vendor_account.import",
            account.id.as_str(),
            AuditOutcome::Success,
            &detail,
        );
        Ok(report)
    }

    /// Catalog cameras stay. If the host cannot delete the session, the disabled
    /// account retains its credential reference so the administrator can retry.
    pub fn unlink_vendor_account(&self, id: &VendorAccountId) -> VmsResult<()> {
        let (user, account, saved, result) = {
            let _sessions = self.account_sessions.lock();
            let (user, account) = self.managed_account(id)?;
            let saved = if account.status == AccountStatus::Active {
                self.db
                    .lock()
                    .set_vendor_account_status(id, AccountStatus::NeedsSignIn)?;
                self.secrets.get(&account.credential_ref).ok().flatten()
            } else {
                None
            };
            let result = self
                .secrets
                .delete(&account.credential_ref)
                .map_err(|_| {
                    VmsError::device(
                        DeviceProblem::SecretStoreUnavailable,
                        "Unlock the credential store and retry unlinking this account.",
                    )
                })
                .and_then(|()| self.db.lock().delete_vendor_account(id));
            (user, account, saved, result)
        };
        close_relays(|k| k.account == account.id);
        // Also while the vendor is turned off: the session would stay valid there and keep
        // one of the account's device slots.
        if let Some(saved) = saved
            && let (_, Some(connector)) = self.availability(account.provider)
        {
            connector.sign_out(&account.region, &saved.password);
        }
        self.audit(
            Some(&user),
            "vendor_account.unlink",
            account.id.as_str(),
            if result.is_ok() {
                AuditOutcome::Success
            } else {
                AuditOutcome::Failed
            },
            &format!(
                "provider={} cleanup={}",
                account.provider.as_str(),
                if result.is_ok() { "done" } else { "retry" }
            ),
        );
        result
    }

    /// Whether `provider` is offered here, and its connector when one is bound.
    fn availability(
        &self,
        provider: AccountProvider,
    ) -> (AccountAvailability, Option<Arc<dyn AccountConnector>>) {
        let connector = self
            .account_connectors
            .iter()
            .find(|c| c.provider() == provider)
            .cloned();
        let unavailable = |reason| AccountAvailability::Unavailable {
            reason,
            alternative: provider.alternative(),
        };
        let Some(evidence) = connector.as_ref().map(|c| c.evidence()) else {
            return (unavailable(UnavailableReason::NoVerifiedMethod), None);
        };
        let set = |key: String| {
            self.db
                .lock()
                .setting(&key)
                .map(|v| v.as_deref() == Some("1"))
        };
        let trial = set(trial_key(provider)).unwrap_or(false);
        let mut availability = evidence.availability(provider, trial);
        if availability.offers_sign_in() && set(turned_off_key(provider)).unwrap_or(true) {
            availability = unavailable(UnavailableReason::TurnedOff);
        }
        (availability, connector)
    }

    /// The connector of `provider`, unless the vendor isn't offered here.
    fn account_connector(&self, provider: AccountProvider) -> VmsResult<Arc<dyn AccountConnector>> {
        match self.availability(provider) {
            (availability, Some(connector)) if availability.offers_sign_in() => Ok(connector),
            _ => Err(VmsError::VendorAccount(AccountProblem::NotAvailable)),
        }
    }

    /// Keeps what the vendor answered to a sign-in started under `login`. When that login
    /// ended, its user lost ManageDevice on `site` or the provider was turned off meanwhile,
    /// nothing is kept and what the vendor started for it is ended.
    fn after_sign_in(
        &self,
        login: &LoginId,
        provider: AccountProvider,
        site: &SiteId,
        region: Option<AccountRegion>,
        step: Result<SignInStep, AccountProblem>,
    ) -> VmsResult<LinkProgress> {
        let current = self.check_login(login).and_then(|()| {
            let user = self.authorize(Action::ManageDevice, &AccessTarget::site(site.clone()))?;
            self.account_connector(provider)?;
            Ok(user)
        });
        let user = match current {
            Ok(user) => user,
            Err(e) => {
                match step {
                    Ok(SignInStep::Linked(linked)) => self.end_unused_session(provider, &linked),
                    Ok(SignInStep::NeedsCode { pending, .. }) => {
                        self.cancel_sign_in(provider, pending);
                    }
                    Err(_) => {}
                }
                return Err(e);
            }
        };
        match step {
            Ok(SignInStep::Linked(linked)) => {
                match self.save_linked(login, &user, provider, site, region.as_ref(), &linked) {
                    Ok(account) => Ok(LinkProgress::Linked {
                        account: self.summary(account)?,
                    }),
                    Err(e) => {
                        self.end_unused_session(provider, &linked);
                        Err(e)
                    }
                }
            }
            Ok(SignInStep::NeedsCode {
                pending,
                prompt,
                wrong,
                expires_in,
            }) => {
                let wait = expires_in.min(MAX_LINK_WAIT);
                let id = AccountLinkId::new();
                let link = PendingLink {
                    id: id.clone(),
                    login: login.clone(),
                    provider,
                    site: site.clone(),
                    region,
                    pending,
                    expires: Instant::now() + wait,
                };
                let dropped = {
                    let _login = match self.login_guard(login) {
                        Ok(guard) => guard,
                        Err(error) => {
                            self.cancel_pending(link);
                            return Err(error);
                        }
                    };
                    let mut links = self.account_links.lock();
                    let now = Instant::now();
                    let (mut gone, mut kept): (Vec<_>, Vec<_>) =
                        links.drain(..).partition(|p| p.expires <= now);
                    if kept.len() >= MAX_PENDING_LINKS {
                        gone.extend(kept.drain(..=kept.len() - MAX_PENDING_LINKS));
                    }
                    kept.push(link);
                    *links = kept;
                    gone
                };
                for link in dropped {
                    self.cancel_pending(link);
                }
                self.check_login(login)?;
                Ok(LinkProgress::NeedsCode {
                    link: id,
                    prompt: LinkPrompt::new(prompt),
                    wrong,
                    expires_at: Utc::now()
                        + chrono::Duration::from_std(wait).unwrap_or(chrono::Duration::zero()),
                })
            }
            Err(problem) => {
                self.audit(
                    Some(&user),
                    "vendor_account.link",
                    provider.as_str(),
                    AuditOutcome::Failed,
                    &format!("site={site} problem={}", problem.code()),
                );
                Err(VmsError::VendorAccount(problem))
            }
        }
    }

    /// Saves a signed-in account while `login` holds: its session goes to the OS password
    /// store, then its row to SQLite. Signing in again to an account already linked for the
    /// site replaces its session and makes it active; another account never touches it. If
    /// the row can't be saved, the session entry is put back as it was.
    fn save_linked(
        &self,
        login: &LoginId,
        user: &User,
        provider: AccountProvider,
        site: &SiteId,
        asked: Option<&AccountRegion>,
        linked: &LinkedAccount,
    ) -> VmsResult<VendorAccount> {
        let unexpected = || VmsError::VendorAccount(AccountProblem::UnexpectedResponse);
        if asked.is_some_and(|r| *r != linked.region) {
            return Err(VmsError::VendorAccount(AccountProblem::WrongRegion));
        }
        let key = linked.account_key.expose().trim();
        let session = &linked.session;
        if key.is_empty()
            || key.len() > 256
            || session.is_empty()
            || session.expose().len() > MAX_SESSION_BYTES
        {
            return Err(unexpected());
        }
        let fingerprint =
            account_fingerprint(&self.installation_id()?, provider, &linked.region, key);
        let label = mask_account_label(linked.display.expose())
            .unwrap_or_else(|| provider.label().to_string());
        let entry = DeviceCredential {
            username: SESSION_ENTRY_USER.into(),
            password: session.clone(),
        };
        let _sessions = self.account_sessions.lock();
        self.check_login(login)?;
        let existing =
            self.db
                .lock()
                .vendor_account_by_fingerprint(provider, &linked.region, &fingerprint)?;
        let relinked = existing.is_some();
        let (account, previous) = match existing {
            Some(mut account) => {
                if account.site_id != *site
                    || !self.can_on_site(&account.site_id, Action::ManageDevice)
                {
                    return Err(VmsError::Validation(
                        "this vendor account is already linked for another site".into(),
                    ));
                }
                let previous = self
                    .secrets
                    .get(&account.credential_ref)
                    .map_err(store_error)?;
                account.label = label;
                account.status = AccountStatus::Active;
                (account, previous)
            }
            None => {
                let id = VendorAccountId::new();
                let account = VendorAccount {
                    credential_ref: CredentialRef::for_vendor_account(&id),
                    id,
                    provider,
                    region: linked.region.clone(),
                    fingerprint,
                    label,
                    site_id: site.clone(),
                    status: AccountStatus::Active,
                    linked_by: Some(user.id.clone()),
                    linked_at: Utc::now(),
                    last_sync_at: None,
                };
                (account, None)
            }
        };
        self.check_login(login)?;
        self.secrets
            .put(&account.credential_ref, &entry)
            .map_err(store_error)?;
        let saved = self
            .login_guard(login)
            .and_then(|_login| self.db.lock().save_vendor_account(&account));
        if let Err(error) = saved {
            self.restore_account_session(&account.credential_ref, previous.as_ref());
            return Err(error);
        }
        self.audit(
            Some(user),
            "vendor_account.link",
            account.id.as_str(),
            AuditOutcome::Success,
            &format!(
                "provider={} region={} site={} relinked={relinked}",
                provider.as_str(),
                account.region,
                account.site_id
            ),
        );
        Ok(account)
    }

    /// The account's saved vendor session. Fails without contacting the vendor when the
    /// account needs a new sign-in or its access was withdrawn; a session missing from the
    /// password store (such as after a restart with a store that keeps nothing) marks it as
    /// needing sign-in.
    fn account_session(
        &self,
        user: Option<&User>,
        account: &VendorAccount,
    ) -> VmsResult<SecretString> {
        video::signed_in(account)?;
        let own = CredentialRef::for_vendor_account(&account.id);
        let saved = if account.credential_ref == own {
            self.secrets.get(&own).map_err(store_error)?
        } else {
            None
        };
        match saved {
            Some(entry) if !entry.password.is_empty() => Ok(entry.password),
            _ => {
                self.db
                    .lock()
                    .set_vendor_account_status(&account.id, AccountStatus::NeedsSignIn)?;
                self.audit(
                    user,
                    "vendor_account.session",
                    account.id.as_str(),
                    AuditOutcome::Failed,
                    "problem=session_missing",
                );
                Err(VmsError::VendorAccount(AccountProblem::SignInRequired))
            }
        }
    }

    /// A renewed vendor session, saved over `used` unless the account was unlinked or
    /// signed in again meanwhile (then the renewal is signed out and the saved session used).
    /// A vendor takes each renewal once, so callers that find the same session expired wait
    /// here and get what the first of them renewed.
    fn renew_session(
        &self,
        account: &VendorAccount,
        connector: &dyn AccountConnector,
        used: &SecretString,
    ) -> Result<SecretString, AccountProblem> {
        let _renewals = self.account_renewals.lock();
        if let Ok(Some(current)) = self.secrets.get(&account.credential_ref)
            && current.password != *used
            && !current.password.is_empty()
        {
            return Ok(current.password);
        }
        let renewed = connector.refresh(&account.region, used)?;
        if renewed.is_empty() || renewed.expose().len() > MAX_SESSION_BYTES {
            return Err(AccountProblem::UnexpectedResponse);
        }
        let saved = self.keep_renewed(account, used, &renewed);
        if !saved.as_ref().is_ok_and(|saved| *saved == renewed) {
            connector.sign_out(&account.region, &renewed);
        }
        saved
    }

    /// Saves `renewed` over `used` and returns the session the account has now.
    fn keep_renewed(
        &self,
        account: &VendorAccount,
        used: &SecretString,
        renewed: &SecretString,
    ) -> Result<SecretString, AccountProblem> {
        let _sessions = self.account_sessions.lock();
        let gone = || AccountProblem::SignInRequired;
        let active = self
            .db
            .lock()
            .vendor_account(&account.id)
            .map_err(|_| gone())?;
        if active.status != AccountStatus::Active {
            return Err(gone());
        }
        let current = self
            .secrets
            .get(&account.credential_ref)
            .map_err(|_| AccountProblem::UnexpectedResponse)?
            .ok_or_else(gone)?;
        if current.password != *used {
            return Ok(current.password);
        }
        let entry = DeviceCredential {
            username: SESSION_ENTRY_USER.into(),
            password: renewed.clone(),
        };
        self.secrets
            .put(&account.credential_ref, &entry)
            .map_err(|_| AccountProblem::UnexpectedResponse)?;
        Ok(entry.password)
    }

    /// Records a failed vendor call: a problem that ends the session sets the account's
    /// status, unless it was signed in again since `used` was read.
    fn account_failed(
        &self,
        user: Option<&User>,
        account: &VendorAccount,
        used: &SecretString,
        problem: AccountProblem,
    ) -> VmsError {
        if let Some(status) = AccountStatus::after(problem) {
            let _sessions = self.account_sessions.lock();
            let current = self.secrets.get(&account.credential_ref).ok().flatten();
            if current.is_none_or(|c| c.password == *used)
                && let Err(e) = self
                    .db
                    .lock()
                    .set_vendor_account_status(&account.id, status)
            {
                tracing::warn!(error = %e, "couldn't save a vendor account's status");
            }
            close_relays(|k| k.account == account.id);
        }
        self.audit(
            user,
            "vendor_account.call",
            account.id.as_str(),
            AuditOutcome::Failed,
            &format!(
                "provider={} problem={}",
                account.provider.as_str(),
                problem.code()
            ),
        );
        VmsError::VendorAccount(problem)
    }

    /// Authorizes ManageDevice on the site of account `id`. When it can't be read, only
    /// someone allowed ManageDevice everywhere learns why, so ids can't be probed.
    fn managed_account(&self, id: &VendorAccountId) -> VmsResult<(User, VendorAccount)> {
        let found = self.db.lock().vendor_account(id);
        match found {
            Ok(account) => {
                let user = self.authorize(
                    Action::ManageDevice,
                    &AccessTarget::site(account.site_id.clone()),
                )?;
                Ok((user, account))
            }
            Err(e) => {
                self.authorize(Action::ManageDevice, &AccessTarget::global())?;
                Err(e)
            }
        }
    }

    fn summary(&self, account: VendorAccount) -> VmsResult<AccountSummary> {
        let cameras = self.db.lock().account_cameras(&account.id)?;
        Ok(AccountSummary {
            cameras: cameras.iter().filter(|c| c.missing_since.is_none()).count(),
            imported: cameras.iter().filter(|c| c.channel_id.is_some()).count(),
            id: account.id,
            provider: account.provider,
            region: account.region,
            label: account.label,
            site_id: account.site_id,
            status: account.status,
            linked_at: account.linked_at,
            last_sync_at: account.last_sync_at,
        })
    }

    pub(super) fn cancel_pending(&self, link: PendingLink) {
        self.cancel_sign_in(link.provider, link.pending);
    }

    fn cancel_sign_in(&self, provider: AccountProvider, pending: vms_vendors::PendingSignIn) {
        if let Some(connector) = self
            .account_connectors
            .iter()
            .find(|c| c.provider() == provider)
        {
            connector.cancel(pending);
        }
    }

    /// Ends at the vendor a session that wasn't saved, also when the provider was turned off
    /// meanwhile. One that a linked account keeps stays (a vendor may hand one out again).
    fn end_unused_session(&self, provider: AccountProvider, linked: &LinkedAccount) {
        let (_, Some(connector)) = self.availability(provider) else {
            return;
        };
        let key = linked.account_key.expose().trim();
        let kept = self.installation_id().is_ok_and(|installation| {
            let fingerprint = account_fingerprint(&installation, provider, &linked.region, key);
            let _sessions = self.account_sessions.lock();
            let account = self.db.lock().vendor_account_by_fingerprint(
                provider,
                &linked.region,
                &fingerprint,
            );
            match account {
                Ok(None) => false,
                Ok(Some(account)) => match self.secrets.get(&account.credential_ref) {
                    Ok(saved) => saved.is_some_and(|saved| saved.password == linked.session),
                    Err(_) => true,
                },
                Err(_) => true,
            }
        });
        if !kept {
            connector.sign_out(&linked.region, &linked.session);
        }
    }

    fn restore_account_session(&self, key: &CredentialRef, previous: Option<&DeviceCredential>) {
        let restored = match previous {
            Some(entry) => self.secrets.put(key, entry),
            None => self.secrets.delete(key),
        };
        if let Err(e) = restored {
            tracing::error!(
                entry = key.as_str(),
                error = %redact_text(&e.to_string()),
                "couldn't put a vendor account session back after a failed change"
            );
        }
    }
}

fn turned_off_key(provider: AccountProvider) -> String {
    format!("vendor_accounts.{}.off", provider.as_str())
}

fn trial_key(provider: AccountProvider) -> String {
    format!("vendor_accounts.{}.trial", provider.as_str())
}

/// SHA-256 of the vendor's stable account id with its provider and region: tells accounts
/// apart without saving the id. That id can be a phone number, so the installation id, which
/// the database doesn't hold, keeps it from being guessed.
fn account_fingerprint(
    installation: &InstallationId,
    provider: AccountProvider,
    region: &AccountRegion,
    key: &str,
) -> String {
    let mut hash = Sha256::new();
    for part in [
        installation.expose(),
        provider.as_str(),
        region.as_str(),
        key,
    ] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    hex::encode(hash.finalize())
}
