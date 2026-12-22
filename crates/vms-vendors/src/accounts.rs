//! Connectors that sign in to an existing vendor consumer account (Hik-Connect, DMSS, EZVIZ,
//! Imou Life) and read its camera list.
//!
//! [`EzvizFamilyConnector`] signs in to EZVIZ and Hik-Connect. No real account has proven it
//! yet (see [`vms_domain::ConnectorEvidence`]), so an administrator has to turn its trial on.
//! DMSS and Imou Life have none: `docs/ACCOUNT_CONNECTORS.md` tells why. A connector must
//! work without keys taken from vendor apps, copied cookies or developer projects people
//! would have to register, and must hand every check the vendor makes to the person.
//!
//! Every secret (account password, one-time code, pending sign-in state, vendor session)
//! travels as [`SecretString`]: zeroed on drop and printed as `***`. Errors are an
//! [`AccountProblem`], never vendor text, so nothing a vendor sends reaches logs or people.
use std::fmt;
use std::time::Duration;

mod ezviz_family;

pub use ezviz_family::EzvizFamilyConnector;

use crate::relay::RelayTicket;
use vms_domain::{
    AccountProblem, AccountProvider, AccountRegion, CameraAccess, ConnectorEvidence, DeviceKind,
    ImportRoute, Ownership, RegionRule, VmsError, VmsResult,
};
use vms_security::SecretString;

/// Username and password of the vendor account, typed by the person linking it.
#[derive(Clone)]
pub struct AccountLogin {
    pub username: SecretString,
    pub password: SecretString,
}

impl fmt::Debug for AccountLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccountLogin(***)")
    }
}

/// How a vendor tells this installation from others: 32 hexadecimal digits that stay the same,
/// so signing in again adds no device to the account. A vendor that confirmed it with a
/// one-time code may not ask for one again, so it is kept like a secret.
#[derive(Clone)]
pub struct InstallationId(SecretString);

impl InstallationId {
    pub fn random() -> Self {
        Self(SecretString::new(uuid::Uuid::new_v4().simple().to_string()))
    }

    /// `None` unless `id` is exactly 32 hexadecimal digits.
    pub fn parse(id: &str) -> Option<Self> {
        (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| Self(SecretString::new(id.to_ascii_lowercase())))
    }

    pub fn expose(&self) -> &str {
        self.0.expose()
    }
}

impl fmt::Debug for InstallationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("InstallationId(***)")
    }
}

/// A connector's state between asking for a one-time code and receiving it. Opaque to the
/// application, kept only in memory and handed back once.
pub struct PendingSignIn(SecretString);

impl PendingSignIn {
    pub fn new(state: impl Into<String>) -> Self {
        Self(SecretString::new(state))
    }

    pub fn expose(&self) -> &str {
        self.0.expose()
    }
}

impl fmt::Debug for PendingSignIn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PendingSignIn(***)")
    }
}

/// A signed-in account.
pub struct LinkedAccount {
    /// The vendor's stable id of the account. Only a hash of it is saved.
    pub account_key: SecretString,
    /// The account's name, email address or phone number; only a masked form is saved.
    pub display: SecretString,
    /// The region the account belongs to.
    pub region: AccountRegion,
    /// Everything the connector needs to call the vendor again (such as a refresh token),
    /// saved in the OS password store.
    pub session: SecretString,
}

impl fmt::Debug for LinkedAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkedAccount")
            .field("region", &self.region)
            .finish_non_exhaustive()
    }
}

/// The result of a sign-in step.
#[derive(Debug)]
pub enum SignInStep {
    Linked(LinkedAccount),
    /// The vendor wants the person to answer `prompt` first.
    NeedsCode {
        pending: PendingSignIn,
        prompt: CodePrompt,
        /// The previous answer was wrong and the vendor allows another try.
        wrong: bool,
        expires_in: Duration,
    },
}

/// What the person has to answer to go on signing in.
#[derive(Debug)]
pub enum CodePrompt {
    /// A one-time code the vendor sent to `to` (an email address or phone number), masked
    /// before it is shown.
    Sent { to: Option<SecretString> },
    /// The characters in an image. Only ever read by the person.
    Image(PromptImage),
}

/// A PNG, JPEG or GIF image a vendor sent.
#[derive(Clone, PartialEq, Eq)]
pub struct PromptImage {
    bytes: Vec<u8>,
    media_type: &'static str,
}

impl PromptImage {
    /// `None` for anything else, or more than 256 KiB.
    pub fn new(bytes: Vec<u8>) -> Option<Self> {
        let media_type = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            "image/png"
        } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            "image/jpeg"
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            "image/gif"
        } else {
            return None;
        };
        (bytes.len() <= 256 * 1024).then_some(Self { bytes, media_type })
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn media_type(&self) -> &'static str {
        self.media_type
    }
}

impl fmt::Debug for PromptImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "PromptImage({}, {} bytes)",
            self.media_type,
            self.bytes.len()
        )
    }
}

/// One channel of a listed device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedChannel {
    /// 1-based channel number.
    pub number: u32,
    /// The vendor's id of the channel.
    pub key: String,
    pub name: String,
    pub access: CameraAccess,
    pub online: Option<bool>,
}

/// One device of the account's camera list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedDevice {
    /// The vendor's id of the device (usually its serial number).
    pub key: String,
    pub name: String,
    pub kind: DeviceKind,
    pub serial: Option<String>,
    pub ownership: Ownership,
    /// How the catalog can reach the device, when the listing says; `None` for a camera only
    /// known by its listing.
    pub route: Option<ImportRoute>,
    /// The device's address on its own network, when the listing says.
    pub local_route: Option<ImportRoute>,
    pub channels: Vec<ListedChannel>,
}

/// Sign-in, session upkeep and camera list of one vendor's accounts.
///
/// Calls may block on the network; the application never holds a lock around them. A call
/// that fails returns the [`AccountProblem`] that explains it and must not retry a refused
/// password, code or session by itself.
pub trait AccountConnector: Send + Sync {
    fn provider(&self) -> AccountProvider;

    /// What real-device testing proved for this connector. Parts that aren't
    /// [`vms_domain::Evidence::Proven`] stay off for people.
    fn evidence(&self) -> ConnectorEvidence;

    fn regions(&self) -> RegionRule;

    /// Signs in with the account's username and password. `region` is the region chosen
    /// under [`RegionRule::Choose`], `None` under [`RegionRule::Detected`].
    fn sign_in(
        &self,
        installation: &InstallationId,
        region: Option<&AccountRegion>,
        login: &AccountLogin,
    ) -> Result<SignInStep, AccountProblem>;

    /// Goes on with the answer to a [`CodePrompt`]. A wrong one is
    /// [`AccountProblem::CodeRejected`], or a new [`SignInStep::NeedsCode`] when the vendor
    /// allows another try.
    fn submit_code(
        &self,
        pending: PendingSignIn,
        code: &SecretString,
    ) -> Result<SignInStep, AccountProblem>;

    /// Ends a sign-in that won't be finished, when the vendor offers a way to. Best-effort.
    fn cancel(&self, pending: PendingSignIn) {
        drop(pending);
    }

    /// A renewed session. [`AccountProblem::SignInRequired`] when the vendor won't renew it.
    fn refresh(
        &self,
        region: &AccountRegion,
        session: &SecretString,
    ) -> Result<SecretString, AccountProblem>;

    /// Every device and channel the account can see, from all pages: an error when any page
    /// fails, never a partial list. [`AccountProblem::SignInRequired`] when the session has
    /// expired.
    fn devices(
        &self,
        region: &AccountRegion,
        session: &SecretString,
    ) -> Result<Vec<ListedDevice>, AccountProblem>;

    /// Where to get live video of channel `channel` of a listed device now, whatever network
    /// this computer is on. [`AccountProblem::SignInRequired`] when the session has expired.
    fn video(
        &self,
        region: &AccountRegion,
        session: &SecretString,
        device_key: &str,
        channel: u32,
    ) -> VmsResult<RelayTicket> {
        let _ = (region, session, device_key, channel);
        Err(VmsError::VendorAccount(AccountProblem::NotAvailable))
    }

    /// Ends the session at the vendor when the account is unlinked. Best-effort.
    fn sign_out(&self, region: &AccountRegion, session: &SecretString) {
        let _ = (region, session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_hides_every_secret() {
        let login = AccountLogin {
            username: SecretString::new("andi@example.com"),
            password: SecretString::new("hunter2!"),
        };
        let linked = LinkedAccount {
            account_key: SecretString::new("acct-991"),
            display: SecretString::new("andi@example.com"),
            region: AccountRegion::new("ID").unwrap(),
            session: SecretString::new("refresh-token-xyz"),
        };
        let step = SignInStep::NeedsCode {
            pending: PendingSignIn::new("nonce-123"),
            prompt: CodePrompt::Sent {
                to: Some(SecretString::new("+62812345678")),
            },
            wrong: false,
            expires_in: Duration::from_secs(300),
        };
        let shown = format!("{login:?} {linked:?} {step:?}");
        for secret in [
            "andi",
            "hunter2",
            "acct-991",
            "refresh-token",
            "nonce-123",
            "62812",
        ] {
            assert!(!shown.contains(secret), "{secret} in {shown}");
        }
        assert!(shown.contains("ID"));
    }
}
