use crate::{Action, CapabilityKind, TimeRange};
use chrono::{DateTime, Utc};
use thiserror::Error;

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
}
