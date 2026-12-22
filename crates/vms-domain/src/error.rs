use crate::{AccountProblem, Action, CapabilityKind, TimeRange, Vendor};
use chrono::{DateTime, Utc};
use thiserror::Error;

/// Why talking to a device failed, in terms a person can act on.
///
/// Vendor adapters and the application classify failures into these; the desktop turns
/// them into friendly text. Never carries credentials.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeviceProblem {
    /// No answer from the device: timeout, no route or host down.
    Unreachable,
    /// The host name doesn't resolve.
    NameNotFound,
    /// The device refused the connection on its web port.
    Refused,
    /// HTTPS couldn't be set up (certificate or handshake failure).
    Tls,
    /// The device rejected the username or password.
    CredentialsRejected {
        /// Attempts left before the device locks, when the device reports it.
        tries_left: Option<u32>,
    },
    /// Too many wrong passwords: the device blocks this computer or the account.
    Locked {
        /// Seconds until the device unlocks, when the device reports it.
        unlock_in_s: Option<u32>,
    },
    /// The account signed in but may not use this function.
    AccessDenied,
    /// The device doesn't offer the expected API (wrong brand or port, or the API is off).
    ApiUnavailable,
    /// The device answered like another brand. No credentials were sent.
    WrongBrand {
        /// The brand the device looks like, when it can be told.
        detected: Option<Vendor>,
    },
    /// The device only accepts HTTPS.
    HttpsRequired,
    /// The device only offers a sign-in method this app doesn't support.
    UnsupportedAuth,
    /// The video (RTSP) port refused the connection.
    RtspUnavailable,
    /// The video (RTSP) port didn't answer in time.
    RtspTimeout,
    /// The device has no stream at the requested channel or path.
    StreamNotFound,
    /// The device is out of video sessions or temporarily unavailable.
    DeviceBusy,
    /// There is no usable saved password for the device.
    PasswordMissing,
    /// The OS password store can't be used.
    SecretStoreUnavailable,
    /// The signed-in session ended.
    NotSignedIn,
    /// The signed-in account may not do this.
    NotAllowed,
    /// Anything else; the error detail explains it.
    Other,
}

impl DeviceProblem {
    /// Stable snake_case name for audit details and logs (for example `credentials_rejected`).
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::NameNotFound => "name_not_found",
            Self::Refused => "refused",
            Self::Tls => "tls",
            Self::CredentialsRejected { .. } => "credentials_rejected",
            Self::Locked { .. } => "locked",
            Self::AccessDenied => "access_denied",
            Self::ApiUnavailable => "api_unavailable",
            Self::WrongBrand { .. } => "wrong_brand",
            Self::HttpsRequired => "https_required",
            Self::UnsupportedAuth => "unsupported_auth",
            Self::RtspUnavailable => "rtsp_unavailable",
            Self::RtspTimeout => "rtsp_timeout",
            Self::StreamNotFound => "stream_not_found",
            Self::DeviceBusy => "device_busy",
            Self::PasswordMissing => "password_missing",
            Self::SecretStoreUnavailable => "secret_store_unavailable",
            Self::NotSignedIn => "not_signed_in",
            Self::NotAllowed => "not_allowed",
            Self::Other => "other",
        }
    }
}

/// Errors crossing layer boundaries. Messages never contain credentials or raw stream URIs.
#[derive(Debug, Clone, Error, PartialEq)]
pub enum VmsError {
    /// The device/channel/access path does not provide this capability (PRD §4.4).
    #[error("{capability} is not supported: {reason}")]
    UnsupportedCapability {
        capability: CapabilityKind,
        reason: String,
    },
    #[error("{entity} not found: {id}")]
    NotFound { entity: &'static str, id: String },
    #[error("permission denied: {action} on {target}")]
    PermissionDenied { action: Action, target: String },
    #[error("not signed in or session expired")]
    Unauthenticated,
    #[error("invalid input: {0}")]
    Validation(String),
    #[error("device rejected credentials")]
    AuthenticationFailed,
    #[error("network error: {0}")]
    Network(String),
    #[error("timed out: {0}")]
    Timeout(String),
    #[error("device protocol error: {0}")]
    Protocol(String),
    #[error("HTTPS certificate needs trust. SHA-256: {fingerprint}")]
    CertificateUntrusted { fingerprint: String },
    #[error("HTTPS certificate needs trust. SHA-256: {fingerprint}. System verification: {reason}")]
    CertificateTrustRequired { fingerprint: String, reason: String },
    #[error(
        "HTTPS certificate changed. Pinned SHA-256: {expected}; presented SHA-256: {presented}"
    )]
    CertificateMismatch { expected: String, presented: String },
    #[error("no recording at requested time")]
    RecordingGap {
        requested: DateTime<Utc>,
        nearest: Option<TimeRange>,
    },
    #[error("resource limit reached: {0}")]
    ResourceLimit(String),
    #[error("media error: {0}")]
    Media(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("secret store error: {0}")]
    SecretStore(String),
    #[error("cancelled")]
    Cancelled,
    #[error("internal error: {0}")]
    Internal(String),
    /// A classified device failure. `detail` is short, already redacted text for logs and
    /// the details line of an error; it never holds credentials.
    #[error("{detail}")]
    Device {
        problem: DeviceProblem,
        detail: String,
    },
    /// A vendor account step failed. Carries no vendor text, account name or secret.
    #[error("{}", .0.message())]
    VendorAccount(AccountProblem),
}

pub type VmsResult<T> = Result<T, VmsError>;

impl VmsError {
    pub fn unsupported(capability: CapabilityKind, reason: impl Into<String>) -> Self {
        Self::UnsupportedCapability {
            capability,
            reason: reason.into(),
        }
    }

    pub fn not_found(entity: &'static str, id: impl ToString) -> Self {
        Self::NotFound {
            entity,
            id: id.to_string(),
        }
    }

    /// A [`VmsError::Device`]. `detail` must already be redacted.
    pub fn device(problem: DeviceProblem, detail: impl Into<String>) -> Self {
        Self::Device {
            problem,
            detail: detail.into(),
        }
    }

    /// The [`DeviceProblem`] this error stands for, so callers can explain any failure of a
    /// device call. Unclassified errors are [`DeviceProblem::Other`].
    pub fn device_problem(&self) -> DeviceProblem {
        match self {
            Self::Device { problem, .. } => problem.clone(),
            Self::CertificateUntrusted { .. }
            | Self::CertificateTrustRequired { .. }
            | Self::CertificateMismatch { .. } => DeviceProblem::Tls,
            Self::AuthenticationFailed => DeviceProblem::CredentialsRejected { tries_left: None },
            Self::Timeout(_) | Self::Network(_) => DeviceProblem::Unreachable,
            Self::SecretStore(_) => DeviceProblem::SecretStoreUnavailable,
            Self::Unauthenticated => DeviceProblem::NotSignedIn,
            Self::PermissionDenied { .. } => DeviceProblem::NotAllowed,
            Self::VendorAccount(problem) => match problem {
                AccountProblem::CredentialsRejected => {
                    DeviceProblem::CredentialsRejected { tries_left: None }
                }
                AccountProblem::Locked => DeviceProblem::Locked { unlock_in_s: None },
                AccountProblem::AccessRevoked => DeviceProblem::AccessDenied,
                AccountProblem::Unreachable => DeviceProblem::Unreachable,
                _ => DeviceProblem::Other,
            },
            Self::UnsupportedCapability { .. }
            | Self::NotFound { .. }
            | Self::Validation(_)
            | Self::Protocol(_)
            | Self::RecordingGap { .. }
            | Self::ResourceLimit(_)
            | Self::Media(_)
            | Self::Storage(_)
            | Self::Cancelled
            | Self::Internal(_) => DeviceProblem::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_PROBLEMS: [DeviceProblem; 20] = [
        DeviceProblem::Unreachable,
        DeviceProblem::NameNotFound,
        DeviceProblem::Refused,
        DeviceProblem::Tls,
        DeviceProblem::CredentialsRejected {
            tries_left: Some(3),
        },
        DeviceProblem::Locked {
            unlock_in_s: Some(1800),
        },
        DeviceProblem::AccessDenied,
        DeviceProblem::ApiUnavailable,
        DeviceProblem::WrongBrand {
            detected: Some(Vendor::Dahua),
        },
        DeviceProblem::HttpsRequired,
        DeviceProblem::UnsupportedAuth,
        DeviceProblem::RtspUnavailable,
        DeviceProblem::RtspTimeout,
        DeviceProblem::StreamNotFound,
        DeviceProblem::DeviceBusy,
        DeviceProblem::PasswordMissing,
        DeviceProblem::SecretStoreUnavailable,
        DeviceProblem::NotSignedIn,
        DeviceProblem::NotAllowed,
        DeviceProblem::Other,
    ];

    #[test]
    fn device_errors_keep_their_problem_and_show_only_the_detail() {
        for problem in ALL_PROBLEMS {
            let e = VmsError::device(problem.clone(), "connection refused (10.0.0.5:80)");
            assert_eq!(e.device_problem(), problem);
            assert_eq!(e.to_string(), "connection refused (10.0.0.5:80)");
        }
    }

    #[test]
    fn other_errors_map_to_problems() {
        let cases = [
            (
                VmsError::AuthenticationFailed,
                DeviceProblem::CredentialsRejected { tries_left: None },
            ),
            (VmsError::Timeout("GET".into()), DeviceProblem::Unreachable),
            (
                VmsError::Network("reset".into()),
                DeviceProblem::Unreachable,
            ),
            (
                VmsError::SecretStore("locked".into()),
                DeviceProblem::SecretStoreUnavailable,
            ),
            (VmsError::Unauthenticated, DeviceProblem::NotSignedIn),
            (
                VmsError::PermissionDenied {
                    action: Action::ManageDevice,
                    target: "system".into(),
                },
                DeviceProblem::NotAllowed,
            ),
            (VmsError::Validation("x".into()), DeviceProblem::Other),
            (VmsError::Protocol("bad XML".into()), DeviceProblem::Other),
            (VmsError::not_found("device", "d1"), DeviceProblem::Other),
            (
                VmsError::unsupported(CapabilityKind::Ptz, "no PTZ"),
                DeviceProblem::Other,
            ),
            (VmsError::Storage("busy".into()), DeviceProblem::Other),
            (VmsError::Media("decoder".into()), DeviceProblem::Other),
            (
                VmsError::ResourceLimit("tiles".into()),
                DeviceProblem::Other,
            ),
            (VmsError::Cancelled, DeviceProblem::Other),
            (VmsError::Internal("bug".into()), DeviceProblem::Other),
            (
                VmsError::VendorAccount(AccountProblem::CredentialsRejected),
                DeviceProblem::CredentialsRejected { tries_left: None },
            ),
            (
                VmsError::VendorAccount(AccountProblem::AccessRevoked),
                DeviceProblem::AccessDenied,
            ),
            (
                VmsError::VendorAccount(AccountProblem::LinkExpired),
                DeviceProblem::Other,
            ),
        ];
        for (error, problem) in cases {
            assert_eq!(error.device_problem(), problem, "{error:?}");
        }
    }

    #[test]
    fn problem_codes_are_stable_unique_snake_case() {
        assert_eq!(DeviceProblem::Unreachable.code(), "unreachable");
        assert_eq!(
            DeviceProblem::CredentialsRejected { tries_left: None }.code(),
            "credentials_rejected"
        );
        assert_eq!(DeviceProblem::Locked { unlock_in_s: None }.code(), "locked");
        assert_eq!(
            DeviceProblem::WrongBrand { detected: None }.code(),
            "wrong_brand"
        );
        assert_eq!(
            DeviceProblem::SecretStoreUnavailable.code(),
            "secret_store_unavailable"
        );
        assert_eq!(DeviceProblem::Other.code(), "other");
        let mut codes: Vec<_> = ALL_PROBLEMS.iter().map(DeviceProblem::code).collect();
        for code in &codes {
            assert!(
                !code.is_empty() && code.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "{code}"
            );
        }
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), ALL_PROBLEMS.len());
    }
}
