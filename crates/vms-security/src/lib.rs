//! Credential custody, local password hashing and secret redaction (PRD §4.8).
//!
//! Device passwords live only in the OS secret store (Windows Credential Manager on the
//! pilot platform). SQLite stores an opaque [`vms_domain::CredentialRef`].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod password;
mod redact;
mod secret;
mod store;
#[cfg(windows)]
mod windows;

pub use password::{hash_password, validate_password_policy, verify_password};
pub use redact::{redact_text, redact_uri};
pub use secret::{DeviceCredential, SecretString};
pub use store::{MemorySecretStore, SecretStore, platform_store};
#[cfg(windows)]
pub use windows::WindowsCredentialStore;
