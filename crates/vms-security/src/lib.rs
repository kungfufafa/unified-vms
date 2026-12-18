//! Credential custody, local password hashing, secret redaction and setup-file encryption
//! (PRD §4.8).
//!
//! Device passwords live in Windows Credential Manager on Windows and in a local
//! AES-256-GCM encrypted vault (`credentials.vault`) on macOS and Linux. SQLite stores an
//! opaque [`vms_domain::CredentialRef`]. Setup files that carry them to another computer are
//! sealed by [`setup_crypto`].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod password;
mod random;
mod redact;
mod secret;
pub mod setup_crypto;
mod store;
mod vault_store;
#[cfg(windows)]
mod windows;

pub use password::{check_password_hash, hash_password, validate_password_policy, verify_password};
pub use redact::{redact_text, redact_uri};
pub use secret::{DeviceCredential, SecretString};
pub use setup_crypto::{
    canonical_passphrase, generate_passphrase, looks_like_setup_file, open as open_setup_file,
    seal as seal_setup_file, validate_setup_passphrase,
};
pub use store::{MemorySecretStore, SecretStore, default_data_dir, platform_store};
pub use vault_store::VaultSecretStore;
#[cfg(windows)]
pub use windows::WindowsCredentialStore;
