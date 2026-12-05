use crate::DeviceCredential;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use vms_domain::{CredentialRef, VmsResult};

/// OS-backed secret custody. Implementations must never log or persist plaintext elsewhere.
pub trait SecretStore: Send + Sync {
    fn put(&self, key: &CredentialRef, credential: &DeviceCredential) -> VmsResult<()>;
    fn get(&self, key: &CredentialRef) -> VmsResult<Option<DeviceCredential>>;
    fn delete(&self, key: &CredentialRef) -> VmsResult<()>;
    fn backend_name(&self) -> &'static str;
}

/// Process-local store for tests and simulator runs. Not persisted.
#[derive(Default)]
pub struct MemorySecretStore {
    inner: Mutex<HashMap<String, DeviceCredential>>,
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

    fn backend_name(&self) -> &'static str {
        "memory"
    }
}

/// The production store for this platform.
pub fn platform_store() -> Arc<dyn SecretStore> {
    #[cfg(windows)]
    {
        Arc::new(crate::WindowsCredentialStore)
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        Arc::new(crate::OsKeyringStore)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        // No supported OS secret store: fail closed rather than persist to disk.
        Arc::new(MemorySecretStore::default())
    }
}
