use crate::{VmsError, VmsResult};
use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! id_type {
    ($($name:ident => $what:literal),* $(,)?) => {$(
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new() -> Self {
                Self(uuid::Uuid::new_v4().to_string())
            }

            pub fn from_raw(raw: impl Into<String>) -> Self {
                Self(raw.into())
            }

            /// Id from untrusted input such as a setup file. Only a UUID in canonical
            /// hyphenated form (8-4-4-4-12 hex digits) is accepted; it is normalised to
            /// lowercase.
            pub fn parse(s: &str) -> VmsResult<Self> {
                canonical_uuid(s).map(Self).ok_or_else(|| {
                    VmsError::Validation(concat!($what, " id must be a UUID").into())
                })
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    )*};
}

id_type!(
    SiteId => "site",
    AreaId => "area",
    DeviceId => "device",
    ChannelId => "channel",
    GroupId => "group",
    LayoutId => "layout",
    UserId => "user",
    AuditId => "audit event",
    ExportId => "export",
    AlarmId => "alarm event",
    VendorAccountId => "vendor account",
    AccountLinkId => "account sign-in",
);

/// Lowercase hyphenated UUID, or `None` unless `s` is exactly 8-4-4-4-12 hex digits
/// (no braces, `urn:uuid:` prefix, simple form or surrounding whitespace).
fn canonical_uuid(s: &str) -> Option<String> {
    // uuid accepts other forms too; at 36 bytes it only accepts the hyphenated one.
    if s.len() != 36 {
        return None;
    }
    uuid::Uuid::try_parse(s).ok().map(|u| u.to_string())
}

/// Opaque handle to a secret held by the OS secret store. Never the secret itself.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CredentialRef(String);

impl CredentialRef {
    pub const DEVICE_PREFIX: &'static str = "unified-vms/device/";
    pub const AUTH_PREFIX: &'static str = "unified-vms/auth/";
    pub const VENDOR_ACCOUNT_PREFIX: &'static str = "unified-vms/vendor-account/";
    /// Prefixes of every entry the app owns; a workstation reset deletes them all.
    pub const APP_PREFIXES: [&'static str; 3] = [
        Self::DEVICE_PREFIX,
        Self::AUTH_PREFIX,
        Self::VENDOR_ACCOUNT_PREFIX,
    ];

    pub fn for_device(device: &DeviceId) -> Self {
        Self(format!("{}{device}", Self::DEVICE_PREFIX))
    }

    /// The entry holding the vendor session of a linked vendor account.
    pub fn for_vendor_account(account: &VendorAccountId) -> Self {
        Self(format!("{}{account}", Self::VENDOR_ACCOUNT_PREFIX))
    }

    /// The entry holding the id vendors know this installation by.
    pub fn vendor_installation() -> Self {
        Self(format!("{}vendor-installation", Self::AUTH_PREFIX))
    }

    pub fn remembered_login() -> Self {
        Self(format!("{}remembered", Self::AUTH_PREFIX))
    }

    pub fn is_app_credential(&self) -> bool {
        Self::APP_PREFIXES.iter().any(|p| self.0.starts_with(p))
    }

    pub fn from_raw(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for CredentialRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CredentialRef({})", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_canonical_uuids_and_lowercases_them() {
        let id = DeviceId::parse("0f8fad5b-d9cb-469f-a165-70867728950e").unwrap();
        assert_eq!(id.as_str(), "0f8fad5b-d9cb-469f-a165-70867728950e");
        let upper = SiteId::parse("0F8FAD5B-D9CB-469F-A165-70867728950E").unwrap();
        assert_eq!(upper.as_str(), "0f8fad5b-d9cb-469f-a165-70867728950e");
        let fresh = ChannelId::new();
        assert_eq!(ChannelId::parse(fresh.as_str()).unwrap(), fresh);
        UserId::parse("00000000-0000-0000-0000-000000000000").unwrap();
    }

    #[test]
    fn parse_rejects_everything_else() {
        for bad in [
            "",
            "site-1",
            "0f8fad5bd9cb469fa16570867728950e",
            "{0f8fad5b-d9cb-469f-a165-70867728950e}",
            "urn:uuid:0f8fad5b-d9cb-469f-a165-70867728950e",
            " 0f8fad5b-d9cb-469f-a165-70867728950e",
            "0f8fad5b-d9cb-469f-a165-70867728950e ",
            "0f8fad5b-d9cb-469f-a165-70867728950g",
            "0f8fad5bd-9cb-469f-a165-70867728950e",
            "0f8fad5b-d9cb-469f-a165-70867728950e\n",
            "../../unified-vms/device/0f8fad5b-d9cb",
        ] {
            assert!(DeviceId::parse(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            LayoutId::parse("x").unwrap_err(),
            VmsError::Validation("layout id must be a UUID".into())
        );
        assert_eq!(
            AuditId::parse("x").unwrap_err(),
            VmsError::Validation("audit event id must be a UUID".into())
        );
    }

    #[test]
    fn credential_ref_classifies_app_credentials() {
        let dev = CredentialRef::for_device(&DeviceId::new());
        let remembered = CredentialRef::remembered_login();
        let account = CredentialRef::for_vendor_account(&VendorAccountId::new());
        assert!(account.is_app_credential());
        assert!(account.as_str().starts_with("unified-vms/vendor-account/"));
        assert!(dev.is_app_credential());
        assert!(remembered.is_app_credential());
        assert_eq!(remembered.as_str(), "unified-vms/auth/remembered");
        assert!(!CredentialRef::from_raw("unified-vms/check/abc").is_app_credential());
        assert!(!CredentialRef::from_raw("unified-vms/test/123").is_app_credential());
        assert!(!CredentialRef::from_raw("other-app/device/1").is_app_credential());
    }
}
