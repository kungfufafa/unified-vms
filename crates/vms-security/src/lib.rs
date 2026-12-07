//! Credential custody, local password hashing, secret redaction and setup-file encryption
//! (PRD §4.8).
//!
//! Device passwords live only in the OS secret store (Windows Credential Manager, macOS
//! Keychain or the Linux Secret Service). SQLite stores an opaque [`vms_domain::CredentialRef`].
//! Setup files that carry them to another computer are sealed by [`setup_crypto`].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod keyring_store;
mod password;
mod random;
mod redact;
mod secret;
pub mod setup_crypto;
mod store;
#[cfg(windows)]
mod windows;

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use keyring_store::OsKeyringStore;
pub use password::{check_password_hash, hash_password, validate_password_policy, verify_password};
pub use redact::{redact_text, redact_uri};
pub use secret::{DeviceCredential, SecretString};
pub use setup_crypto::{
    canonical_passphrase, generate_passphrase, looks_like_setup_file, open as open_setup_file,
    seal as seal_setup_file, validate_setup_passphrase,
};
pub use store::{MemorySecretStore, SecretStore, platform_store};
#[cfg(windows)]
pub use windows::WindowsCredentialStore;
