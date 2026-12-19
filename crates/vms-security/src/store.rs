use crate::DeviceCredential;
use crate::random::fill_random;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use vms_domain::{CredentialRef, VmsError, VmsResult};

/// OS-backed secret custody. Implementations must never log or persist plaintext elsewhere.
pub trait SecretStore: Send + Sync {
    fn put(&self, key: &CredentialRef, credential: &DeviceCredential) -> VmsResult<()>;
    fn get(&self, key: &CredentialRef) -> VmsResult<Option<DeviceCredential>>;
    fn delete(&self, key: &CredentialRef) -> VmsResult<()>;
    fn clear_app_credentials(&self) -> VmsResult<()>;
    fn backend_name(&self) -> &'static str;

    /// Whether saved credentials survive a restart of the app. Only stores that keep them in
    /// this process's memory say `false`.
    fn is_persistent(&self) -> bool {
        true
    }

    /// Proves the store works right now: saves, reads back and deletes a throwaway entry
    /// under a random ref no device can have (`unified-vms/check/<random>`). The entry is
    /// deleted even when reading it back fails, so nothing is left behind.
    fn check(&self) -> VmsResult<()> {
        let key = CredentialRef::from_raw(format!("unified-vms/check/{}", random_hex()?));
        let probe = DeviceCredential::new("unified-vms", random_hex()?);
        self.put(&key, &probe)?;
        let read_back = self.get(&key);
        let deleted = self.delete(&key);
        if read_back? != Some(probe) {
            return Err(VmsError::SecretStore(
                "the password store didn't return the entry it saved".into(),
            ));
        }
        deleted
    }
}

/// 16 random bytes as 32 lowercase hex digits.
fn random_hex() -> VmsResult<String> {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut bytes = [0u8; 16];
    fill_random(&mut bytes)?;
    Ok(bytes
        .iter()
        .flat_map(|b| [DIGITS[usize::from(b >> 4)], DIGITS[usize::from(b & 0xF)]])
        .map(char::from)
        .collect())
}

/// Process-local store for tests and simulator runs. Not persisted, so it reports
/// [`SecretStore::is_persistent`] as `false`.
#[derive(Default)]
pub struct MemorySecretStore {
    inner: Mutex<HashMap<String, DeviceCredential>>,
    persistent: bool,
}

impl MemorySecretStore {
    /// A memory store that reports itself persistent, so tests can reach code that refuses
    /// stores which lose passwords on restart (such as importing device passwords). Tests
    /// only.
    #[doc(hidden)]
    pub fn persistent_for_tests() -> Self {
        Self {
            persistent: true,
            ..Self::default()
        }
    }
}

impl SecretStore for MemorySecretStore {
    fn put(&self, key: &CredentialRef, credential: &DeviceCredential) -> VmsResult<()> {
        self.inner
            .lock()
            .insert(key.as_str().to_string(), credential.clone());
        Ok(())
    }

    fn get(&self, key: &CredentialRef) -> VmsResult<Option<DeviceCredential>> {
        Ok(self.inner.lock().get(key.as_str()).cloned())
    }

    fn delete(&self, key: &CredentialRef) -> VmsResult<()> {
        self.inner.lock().remove(key.as_str());
        Ok(())
    }

    fn clear_app_credentials(&self) -> VmsResult<()> {
        self.inner
            .lock()
            .retain(|k, _| !CredentialRef::from_raw(k.clone()).is_app_credential());
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "memory"
    }

    fn is_persistent(&self) -> bool {
        self.persistent
    }
}

/// Default application data directory (`VMS_DATA_DIR` if set, otherwise the user's
/// platform application-data folder for `UnifiedVMS`).
pub fn default_data_dir() -> std::path::PathBuf {
    use std::path::PathBuf;
    if let Some(d) = std::env::var_os("VMS_DATA_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(d);
    }
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let base = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|h| h.join("Library/Application Support"))
    } else {
        var("XDG_DATA_HOME").or_else(|| var("HOME").map(|h| h.join(".local/share")))
    };
    base.map(|p| p.join("UnifiedVMS"))
        .unwrap_or_else(|| PathBuf::from(".unified-vms"))
}

/// The production store for this platform.
pub fn platform_store(data_dir: &std::path::Path) -> Arc<dyn SecretStore> {
    #[cfg(windows)]
    {
        let _ = data_dir;
        Arc::new(crate::WindowsCredentialStore)
    }
    #[cfg(not(windows))]
    {
        Arc::new(crate::VaultSecretStore::new(data_dir))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A memory store that records the refs it is given and can lose or refuse entries.
    #[derive(Default)]
    struct Flaky {
        inner: MemorySecretStore,
        refs: Mutex<Vec<String>>,
        fail_get: bool,
        forget: bool,
    }

    impl SecretStore for Flaky {
        fn put(&self, key: &CredentialRef, credential: &DeviceCredential) -> VmsResult<()> {
            self.refs.lock().push(key.as_str().to_string());
            if self.forget {
                return Ok(());
            }
            self.inner.put(key, credential)
        }

        fn get(&self, key: &CredentialRef) -> VmsResult<Option<DeviceCredential>> {
            if self.fail_get {
                return Err(VmsError::SecretStore("OS keyring read failed".into()));
            }
            self.inner.get(key)
        }

        fn delete(&self, key: &CredentialRef) -> VmsResult<()> {
            self.inner.delete(key)
        }

        fn clear_app_credentials(&self) -> VmsResult<()> {
            self.inner.clear_app_credentials()
        }

        fn backend_name(&self) -> &'static str {
            "flaky"
        }
    }

    #[test]
    fn check_round_trips_and_leaves_nothing_behind() {
        let store = MemorySecretStore::default();
        store.check().unwrap();
        store.check().unwrap();
        assert!(store.inner.lock().is_empty());
    }

    #[test]
    fn check_uses_a_fresh_ref_no_device_can_have() {
        let store = Flaky::default();
        store.check().unwrap();
        store.check().unwrap();
        let refs = store.refs.lock();
        assert_eq!(refs.len(), 2);
        assert_ne!(refs[0], refs[1]);
        for r in refs.iter() {
            let suffix = r.strip_prefix("unified-vms/check/").unwrap();
            assert_eq!(suffix.len(), 32, "{r}");
            assert!(suffix.chars().all(|c| c.is_ascii_hexdigit()), "{r}");
        }
    }

    #[test]
    fn check_deletes_its_entry_even_when_reading_fails() {
        let store = Flaky {
            fail_get: true,
            ..Flaky::default()
        };
        assert_eq!(
            store.check().unwrap_err(),
            VmsError::SecretStore("OS keyring read failed".into())
        );
        assert_eq!(store.refs.lock().len(), 1);
        assert!(store.inner.inner.lock().is_empty());
    }

    #[test]
    fn check_fails_when_the_store_loses_what_it_saved() {
        let store = Flaky {
            forget: true,
            ..Flaky::default()
        };
        assert!(matches!(store.check(), Err(VmsError::SecretStore(_))));
    }

    #[test]
    fn only_memory_stores_are_not_persistent() {
        assert!(!MemorySecretStore::default().is_persistent());
        assert!(MemorySecretStore::persistent_for_tests().is_persistent());
        assert!(Flaky::default().is_persistent());
    }
}
