//! macOS Keychain / Linux Secret Service backend through the `keyring` crate.

use crate::{DeviceCredential, SecretStore, SecretString};
use vms_domain::{CredentialRef, VmsError, VmsResult};
use zeroize::Zeroize;

const SERVICE: &str = "unified-vms";

/// Stores each device credential as one OS keyring entry named by its `CredentialRef`.
/// The secret is `username\npassword`; usernames containing a newline are refused.
pub struct OsKeyringStore;

fn entry(key: &CredentialRef) -> VmsResult<keyring::Entry> {
    keyring::Entry::new(SERVICE, key.as_str()).map_err(|e| err("open", &e))
}

fn err(op: &str, e: &keyring::Error) -> VmsError {
    VmsError::SecretStore(format!("OS keyring {op} failed: {e}"))
}

impl SecretStore for OsKeyringStore {
    fn put(&self, key: &CredentialRef, credential: &DeviceCredential) -> VmsResult<()> {
        if credential.username.contains('\n') {
            return Err(VmsError::Validation(
                "device username must not contain a line break".into(),
            ));
        }
        let mut secret = format!("{}\n{}", credential.username, credential.password.expose());
        let res = entry(key)?.set_password(&secret);
        secret.zeroize();
        res.map_err(|e| err("write", &e))
    }

    fn get(&self, key: &CredentialRef) -> VmsResult<Option<DeviceCredential>> {
        let mut secret = match entry(key)?.get_password() {
            Ok(s) => s,
            Err(keyring::Error::NoEntry) => return Ok(None),
            Err(e) => return Err(err("read", &e)),
        };
        let parsed = secret
            .split_once('\n')
            .map(|(u, p)| (u.to_string(), SecretString::new(p)));
        secret.zeroize();
        let (username, password) =
            parsed.ok_or_else(|| VmsError::SecretStore("stored credential is malformed".into()))?;
        Ok(Some(DeviceCredential { username, password }))
    }

    fn delete(&self, key: &CredentialRef) -> VmsResult<()> {
        match entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(err("delete", &e)),
        }
    }

    fn backend_name(&self) -> &'static str {
        if cfg!(target_os = "macos") {
            "macOS Keychain"
        } else {
            "Secret Service"
        }
    }
}
