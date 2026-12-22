//! Existing consumer accounts of camera vendors (Hik-Connect, DMSS, EZVIZ, Imou Life) linked
//! to import their camera lists.
//!
//! An account is only offered where real-device tests proved the vendor's sign-in and camera
//! list ([`AccountAvailability`]); everything else points people at a method that works
//! without the account. SQLite keeps the metadata below and an opaque [`CredentialRef`]; the
//! vendor session itself lives in the OS password store.
use crate::{
    ChannelId, CredentialRef, DeviceKind, SiteId, UserId, Vendor, VendorAccountId, VmsError,
    VmsResult,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;

/// A vendor's consumer account service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountProvider {
    HikConnect,
    Dmss,
    Ezviz,
    ImouLife,
}

impl AccountProvider {
    pub const ALL: [AccountProvider; 4] =
        [Self::HikConnect, Self::Dmss, Self::Ezviz, Self::ImouLife];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::HikConnect => "hik_connect",
            Self::Dmss => "dmss",
            Self::Ezviz => "ezviz",
            Self::ImouLife => "imou_life",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::HikConnect => "Hik-Connect",
            Self::Dmss => "DMSS",
            Self::Ezviz => "EZVIZ",
            Self::ImouLife => "Imou Life",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == s)
    }

    /// Catalog vendors a camera of this account may be saved as. Never the cloud vendors
    /// that need an access token.
    pub fn device_vendors(self) -> &'static [Vendor] {
        match self {
            Self::HikConnect => &[Vendor::HikConnectAccount, Vendor::Hikvision],
            Self::Dmss => &[Vendor::Dahua, Vendor::DahuaEasy4ip],
            Self::Ezviz => &[Vendor::EzvizAccount, Vendor::Ezviz],
            Self::ImouLife => &[Vendor::Imou],
        }
    }

    /// Whether cameras of this account are watched through the account itself.
    pub fn relays_video(self) -> bool {
        self.device_vendors().iter().any(|v| v.uses_account())
    }

    /// The account whose sign-in carries the video of cameras saved as `vendor`.
    pub fn of_relay_vendor(vendor: Vendor) -> Option<Self> {
        match vendor {
            Vendor::HikConnectAccount => Some(Self::HikConnect),
            Vendor::EzvizAccount => Some(Self::Ezviz),
            _ => None,
        }
    }

    /// The way to add this vendor's cameras that works without the account.
    pub fn alternative(self) -> AccountAlternative {
        match self {
            Self::HikConnect | Self::Ezviz => AccountAlternative::SearchNetwork,
            Self::Dmss | Self::ImouLife => AccountAlternative::SerialNumber,
        }
    }
}

impl fmt::Display for AccountProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// The add-device method to offer instead of an account sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountAlternative {
    /// Search the local network (SADP, ONVIF), with a typed IP address as fallback.
    SearchNetwork,
    /// Scan the label QR code or type the serial number (vendor P2P).
    SerialNumber,
}

/// Region code of a vendor account, such as `ID` or `SG`: 2 to 16 ASCII letters, digits or
/// hyphens, kept in uppercase.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AccountRegion(String);

impl AccountRegion {
    pub fn new(code: &str) -> VmsResult<Self> {
        let code = code.trim().to_ascii_uppercase();
        if !(2..=16).contains(&code.len())
            || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(VmsError::Validation(
                "account region must be 2-16 letters, digits or '-'".into(),
            ));
        }
        Ok(Self(code))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for AccountRegion {
    type Error = VmsError;

    fn try_from(value: String) -> VmsResult<Self> {
        Self::new(&value)
    }
}

impl From<AccountRegion> for String {
    fn from(value: AccountRegion) -> Self {
        value.0
    }
}

impl fmt::Display for AccountRegion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// How the region of an account is found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "regions", rename_all = "snake_case")]
pub enum RegionRule {
    /// The vendor reports the account's region after sign-in; none needs to be chosen.
    Detected,
    /// The person chooses one of these before signing in.
    Choose(Vec<AccountRegion>),
}

/// What real-device testing showed for one part of a connector: "proven", "blocked" or
/// "not tested" in the verification matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    Proven,
    Blocked,
    Untested,
}

/// Verification evidence of a connector, per capability. Only [`Evidence::Proven`] parts are
/// offered to people (see [`ConnectorEvidence::availability`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorEvidence {
    pub login: Evidence,
    pub one_time_code: Evidence,
    pub device_list: Evidence,
    pub live_local: Evidence,
    pub live_remote: Evidence,
    pub refresh: Evidence,
    pub sync: Evidence,
}

impl ConnectorEvidence {
    /// Evidence of a vendor without a connector: nothing tested.
    pub const NONE: Self = Self {
        login: Evidence::Untested,
        one_time_code: Evidence::Untested,
        device_list: Evidence::Untested,
        live_local: Evidence::Untested,
        live_remote: Evidence::Untested,
        refresh: Evidence::Untested,
        sync: Evidence::Untested,
    };

    /// Section 1.3 of the Easy Connect plan: account import is offered only once sign-in and
    /// the camera list are both proven; a sign-in that can't read the camera list stays in
    /// test reports. A connector nobody has tried with a real account yet can be tried where
    /// an administrator turned its trial on (`trial`), so its evidence can be gathered.
    pub fn availability(self, provider: AccountProvider, trial: bool) -> AccountAvailability {
        let reason = match (self.login, self.device_list) {
            (Evidence::Proven, Evidence::Proven) => return AccountAvailability::ImportCameraList,
            (Evidence::Blocked, _) | (_, Evidence::Blocked) => UnavailableReason::NoVerifiedMethod,
            _ if trial => return AccountAvailability::Trial,
            _ => UnavailableReason::TrialOff,
        };
        AccountAvailability::Unavailable {
            reason,
            alternative: provider.alternative(),
        }
    }
}

/// Whether a vendor card may offer the account option.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AccountAvailability {
    /// Show “Account login isn't available yet” with `alternative`, and no sign-in form.
    Unavailable {
        reason: UnavailableReason,
        alternative: AccountAlternative,
    },
    /// Offer “Import camera list”, explaining before saving that video may still need the
    /// local network, the owner's permission or the device password.
    ImportCameraList,
    /// The same, marked experimental: an administrator turned on a sign-in no real account
    /// has proven yet.
    Trial,
}

impl AccountAvailability {
    /// Whether people may sign in, and the vendor may be contacted with an account.
    pub fn offers_sign_in(self) -> bool {
        matches!(self, Self::ImportCameraList | Self::Trial)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableReason {
    /// No sign-in method for this vendor passed real-device testing.
    NoVerifiedMethod,
    /// A sign-in exists that no real account has proven yet, and its trial is off here.
    TrialOff,
    /// An administrator turned the vendor's account connection off.
    TurnedOff,
}

/// Why a vendor account step failed, in terms a person can act on. Never holds vendor text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountProblem {
    /// Linking this vendor's accounts isn't available here (see [`AccountAvailability`]).
    NotAvailable,
    /// The vendor refused the username or password.
    CredentialsRejected,
    /// The one-time code was wrong.
    CodeRejected,
    /// The sign-in step expired, was cancelled, was already used or belongs to another
    /// session.
    LinkExpired,
    /// Too many attempts: the vendor blocks sign-in for a while.
    Locked,
    /// The vendor wants this sign-in confirmed in its own app or website first.
    VerifyInApp,
    /// The account is signed in on as many apps as the vendor allows.
    DeviceLimit,
    /// The vendor ended the saved session: sign in to the account again.
    SignInRequired,
    /// The account owner withdrew this app's access, such as Imou's third-party client
    /// authorization.
    AccessRevoked,
    /// The account belongs to another region.
    WrongRegion,
    /// The vendor service can't be reached or is busy; trying later may work.
    Unreachable,
    /// The vendor answered in a way this app doesn't understand.
    UnexpectedResponse,
}

impl AccountProblem {
    /// Stable snake_case name for audit details and logs.
    pub fn code(self) -> &'static str {
        match self {
            Self::NotAvailable => "not_available",
            Self::CredentialsRejected => "credentials_rejected",
            Self::CodeRejected => "code_rejected",
            Self::LinkExpired => "link_expired",
            Self::Locked => "locked",
            Self::VerifyInApp => "verify_in_app",
            Self::DeviceLimit => "device_limit",
            Self::SignInRequired => "sign_in_required",
            Self::AccessRevoked => "access_revoked",
            Self::WrongRegion => "wrong_region",
            Self::Unreachable => "unreachable",
            Self::UnexpectedResponse => "unexpected_response",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::NotAvailable => "account login isn't available for this vendor yet",
            Self::CredentialsRejected => "the vendor rejected the username or password",
            Self::CodeRejected => "the verification code is wrong",
            Self::LinkExpired => "this sign-in expired or was cancelled; start again",
            Self::Locked => "the vendor blocked sign-in for now after too many attempts",
            Self::VerifyInApp => {
                "the vendor wants this sign-in confirmed in its own app; sign in there first"
            }
            Self::DeviceLimit => {
                "the account is signed in on too many devices; remove one in the vendor's app"
            }
            Self::SignInRequired => "the vendor session ended; sign in to the account again",
            Self::AccessRevoked => "the account owner turned off access for this app",
            Self::WrongRegion => "the account belongs to another region",
            Self::Unreachable => "the vendor service can't be reached right now",
            Self::UnexpectedResponse => "the vendor service sent an unexpected response",
        }
    }

    /// Whether the account must be signed in again before the vendor is contacted with it.
    pub fn ends_session(self) -> bool {
        matches!(
            self,
            Self::SignInRequired | Self::AccessRevoked | Self::CredentialsRejected | Self::Locked
        )
    }
}

/// State of a linked account's vendor session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
    Active,
    /// The session ended or was refused; nothing contacts the vendor until it is linked again.
    NeedsSignIn,
    /// The owner withdrew access; nothing contacts the vendor until it is linked again.
    AccessRevoked,
}

impl AccountStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::NeedsSignIn => "needs_sign_in",
            Self::AccessRevoked => "access_revoked",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Self::Active, Self::NeedsSignIn, Self::AccessRevoked]
            .into_iter()
            .find(|v| v.as_str() == s)
    }

    /// The status a failed vendor call leaves, or `None` when the session stays usable.
    pub fn after(problem: AccountProblem) -> Option<Self> {
        match problem {
            AccountProblem::AccessRevoked => Some(Self::AccessRevoked),
            p if p.ends_session() => Some(Self::NeedsSignIn),
            _ => None,
        }
    }
}

/// A linked vendor account. Holds no secret: `credential_ref` names the OS password store
/// entry of the vendor session, and `fingerprint` is a SHA-256 of the vendor's stable account
/// id, never the id itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VendorAccount {
    pub id: VendorAccountId,
    pub provider: AccountProvider,
    pub region: AccountRegion,
    pub fingerprint: String,
    /// Masked account name for display, such as `an***@example.com`.
    pub label: String,
    /// The site the account was linked for; managing it requires ManageDevice there.
    pub site_id: SiteId,
    pub status: AccountStatus,
    pub credential_ref: CredentialRef,
    pub linked_by: Option<UserId>,
    pub linked_at: DateTime<Utc>,
    pub last_sync_at: Option<DateTime<Utc>>,
}

/// Whether the camera is the account's own or shared with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ownership {
    Own,
    Shared,
    Unknown,
}

impl Ownership {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Own => "own",
            Self::Shared => "shared",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Self::Own, Self::Shared, Self::Unknown]
            .into_iter()
            .find(|v| v.as_str() == s)
    }
}

/// Whether the account may import the camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraAccess {
    Allowed,
    /// The owner has to grant permission first (for example a share or Imou third-party
    /// authorization).
    NeedsPermission,
}

impl CameraAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::NeedsPermission => "needs_permission",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Self::Allowed, Self::NeedsPermission]
            .into_iter()
            .find(|v| v.as_str() == s)
    }
}

/// How the catalog would reach a listed device: one of the provider's
/// [`AccountProvider::device_vendors`] and its address (a serial number for P2P vendors).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportRoute {
    pub vendor: Vendor,
    pub host: String,
}

impl ImportRoute {
    /// Checks the vendor is one `provider` may use and the address suits it.
    pub fn validate(&self, provider: AccountProvider) -> VmsResult<()> {
        if !provider.device_vendors().contains(&self.vendor) {
            return Err(VmsError::Validation(
                "the camera's connection type doesn't belong to this account".into(),
            ));
        }
        if self.vendor.uses_serial() {
            crate::validate_device_serial(&self.host)
        } else {
            crate::validate_host(&self.host)
        }
    }
}

/// Identifies one camera in an account's list: the vendor's device id and channel number.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AccountCameraKey {
    pub device_key: String,
    pub channel: u32,
}

/// One camera (channel) of a device in a linked account's list, as of its last sync.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountCamera {
    pub key: AccountCameraKey,
    /// The vendor's id of the channel.
    pub channel_key: String,
    pub device_name: String,
    pub name: String,
    pub kind: DeviceKind,
    pub serial: Option<String>,
    pub ownership: Ownership,
    pub access: CameraAccess,
    pub online: Option<bool>,
    /// `None` when only the camera's listing is known: it needs local or gateway access.
    pub route: Option<ImportRoute>,
    /// The camera's address on its own network, for a direct connection there.
    pub local_route: Option<ImportRoute>,
    pub first_seen_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    /// Set when a complete sync stopped listing the camera. It is kept, never deleted.
    pub missing_since: Option<DateTime<Utc>>,
    /// The catalog camera it was imported as or matched to.
    pub channel_id: Option<ChannelId>,
}

/// Longest vendor device or channel id accepted.
pub const MAX_ACCOUNT_KEY_CHARS: usize = 128;

/// Checks a vendor id of a device or channel: 1-128 printable ASCII characters.
pub fn validate_account_key(key: &str) -> VmsResult<()> {
    if key.is_empty()
        || key.len() > MAX_ACCOUNT_KEY_CHARS
        || !key.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(VmsError::Validation(
            "vendor ids must be 1-128 printable characters".into(),
        ));
    }
    Ok(())
}

/// An account name or delivery address (email, phone number or nickname) as it may be shown:
/// the start of it and, for an email address, its domain; at most three digits of a phone
/// number. Returns `None` when nothing is left to show.
pub fn mask_account_label(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    let lead = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    let masked = if let Some((local, domain)) = raw.rsplit_once('@') {
        let keep = if local.chars().count() > 4 { 2 } else { 1 };
        format!("{}***@{domain}", lead(local, keep))
    } else if raw.chars().filter(char::is_ascii_digit).count() >= 6
        && raw
            .chars()
            .all(|c| c.is_ascii_digit() || " +-().".contains(c))
    {
        let digits: Vec<char> = raw.chars().filter(char::is_ascii_digit).collect();
        format!(
            "***{}",
            digits[digits.len() - 3..].iter().collect::<String>()
        )
    } else {
        let keep = if raw.chars().count() > 4 { 2 } else { 1 };
        format!("{}***", lead(raw, keep))
    };
    crate::validate_name(&masked).ok().map(|()| masked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evidence(login: Evidence, device_list: Evidence) -> ConnectorEvidence {
        ConnectorEvidence {
            login,
            device_list,
            ..ConnectorEvidence::NONE
        }
    }

    #[test]
    fn availability_follows_section_1_3() {
        use Evidence::*;
        for provider in AccountProvider::ALL {
            assert_eq!(
                ConnectorEvidence::NONE.availability(provider, false),
                AccountAvailability::Unavailable {
                    reason: UnavailableReason::TrialOff,
                    alternative: provider.alternative(),
                }
            );
            // A trial gathers missing evidence. It never overrides evidence against.
            for trial in [false, true] {
                for (login, list) in [(Blocked, Proven), (Proven, Blocked), (Blocked, Untested)] {
                    assert!(matches!(
                        evidence(login, list).availability(provider, trial),
                        AccountAvailability::Unavailable {
                            reason: UnavailableReason::NoVerifiedMethod,
                            ..
                        }
                    ));
                }
                assert_eq!(
                    evidence(Proven, Proven).availability(provider, trial),
                    AccountAvailability::ImportCameraList
                );
            }
            for (login, list) in [(Untested, Untested), (Proven, Untested), (Untested, Proven)] {
                let e = evidence(login, list);
                assert!(!e.availability(provider, false).offers_sign_in());
                assert_eq!(e.availability(provider, true), AccountAvailability::Trial);
            }
        }
    }

    #[test]
    fn providers_never_import_as_token_cloud_vendors() {
        for provider in AccountProvider::ALL {
            assert_eq!(AccountProvider::parse(provider.as_str()), Some(provider));
            for vendor in provider
                .device_vendors()
                .iter()
                .filter(|v| v.uses_account())
            {
                assert_eq!(AccountProvider::of_relay_vendor(*vendor), Some(provider));
            }
            for vendor in provider.device_vendors() {
                assert!(!matches!(vendor, Vendor::HikConnect | Vendor::EzvizCloud));
            }
        }
        let route = ImportRoute {
            vendor: Vendor::Imou,
            host: "7F0A1B2C3D".into(),
        };
        route.validate(AccountProvider::ImouLife).unwrap();
        assert!(route.validate(AccountProvider::Dmss).is_err());
        let lan = ImportRoute {
            vendor: Vendor::Ezviz,
            host: "admin:pw@10.0.0.2".into(),
        };
        assert!(lan.validate(AccountProvider::Ezviz).is_err());
    }

    #[test]
    fn regions_are_short_codes_in_uppercase() {
        assert_eq!(AccountRegion::new(" id ").unwrap().as_str(), "ID");
        assert_eq!(AccountRegion::new("eu-west").unwrap().as_str(), "EU-WEST");
        for bad in ["", "x", "has space", "a.b", &"A".repeat(17)] {
            assert!(AccountRegion::new(bad).is_err(), "{bad:?}");
        }
        // Deserializing goes through the same check.
        assert_eq!(
            AccountRegion::try_from("sg".to_string()).unwrap().as_str(),
            "SG"
        );
        assert!(AccountRegion::try_from("s g".to_string()).is_err());
    }

    #[test]
    fn labels_are_masked() {
        assert_eq!(
            mask_account_label("andi.wijaya@example.com").unwrap(),
            "an***@example.com"
        );
        assert_eq!(mask_account_label("bo@x.id").unwrap(), "b***@x.id");
        assert_eq!(mask_account_label("+62 812-3456-7890").unwrap(), "***890");
        assert_eq!(mask_account_label("Kantor Pusat").unwrap(), "Ka***");
        assert_eq!(mask_account_label("ab").unwrap(), "a***");
        assert_eq!(mask_account_label("  "), None);
        assert_eq!(mask_account_label("a\u{7}b"), None);
    }

    #[test]
    fn problems_that_end_a_session_stop_vendor_calls() {
        assert_eq!(
            AccountStatus::after(AccountProblem::AccessRevoked),
            Some(AccountStatus::AccessRevoked)
        );
        assert_eq!(
            AccountStatus::after(AccountProblem::SignInRequired),
            Some(AccountStatus::NeedsSignIn)
        );
        assert_eq!(AccountStatus::after(AccountProblem::Unreachable), None);
        assert_eq!(
            AccountStatus::after(AccountProblem::UnexpectedResponse),
            None
        );
        for status in [
            AccountStatus::Active,
            AccountStatus::NeedsSignIn,
            AccountStatus::AccessRevoked,
        ] {
            assert_eq!(AccountStatus::parse(status.as_str()), Some(status));
        }
    }

    #[test]
    fn account_keys_are_printable_and_bounded() {
        validate_account_key("DS-7608NI-K2/16").unwrap();
        for bad in ["", "a b", "a\nb", &"k".repeat(129)] {
            assert!(validate_account_key(bad).is_err(), "{bad:?}");
        }
    }
}
