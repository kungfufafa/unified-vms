//! Helpers for the unit tests: a signed-in service and a password store that lists its
//! entries and can be told to fail.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use parking_lot::Mutex;
use vms_domain::{CredentialRef, VmsError, VmsResult};
use vms_security::{DeviceCredential, MemorySecretStore, SecretStore};
use vms_storage::Database;

use crate::AppService;

/// Password of the `admin` account every test service is signed in with.
pub(crate) const PW: &str = "Str0ng-Passw0rd!";

/// A service on an empty in-memory database with a memory password store, signed in as the
/// system owner `admin`.
pub(crate) fn service() -> AppService {
    service_with(Arc::new(MemorySecretStore::default()))
}

/// [`service`] with the given password store.
pub(crate) fn service_with(secrets: Arc<dyn SecretStore>) -> AppService {
    let svc = AppService::new(Database::open_in_memory().unwrap(), secrets);
    svc.bootstrap_admin("admin", "Admin", PW).unwrap();
    svc.login("admin", PW).unwrap();
    svc
}

/// Runs before a store operation with its key; an error fails the operation.
type Hook = Mutex<Option<Box<dyn FnMut(&CredentialRef) -> VmsResult<()> + Send>>>;

/// A memory password store that keeps the list of its entries and counts writes. Each
/// operation can be made to fail like an unreachable OS store, and reads and writes can run
/// a hook first (one call at a time: calls made while it runs skip it).
#[derive(Default)]
pub(crate) struct TestStore {
    inner: MemorySecretStore,
    refs: Mutex<BTreeSet<String>>,
    pub(crate) puts: AtomicUsize,
    pub(crate) fail_get: AtomicBool,
    pub(crate) fail_put: AtomicBool,
    pub(crate) fail_delete: AtomicBool,
    before_get: Hook,
    before_put: Hook,
}

impl TestStore {
    /// The refs of the entries the store holds, sorted.
    pub(crate) fn refs(&self) -> Vec<String> {
        self.refs.lock().iter().cloned().collect()
    }

    /// Whether the store holds an entry for `key`.
    pub(crate) fn has(&self, key: &CredentialRef) -> bool {
        self.refs.lock().contains(key.as_str())
    }

    /// The password saved under `key`, if any.
    pub(crate) fn password(&self, key: &CredentialRef) -> Option<String> {
        self.inner
            .get(key)
            .unwrap()
            .map(|c| c.password.expose().to_string())
    }

    /// Installs `hook`, run before each write.
    pub(crate) fn on_put(
        &self,
        hook: impl FnMut(&CredentialRef) -> VmsResult<()> + Send + 'static,
    ) {
        *self.before_put.lock() = Some(Box::new(hook));
    }

    /// Installs `hook`, run before each read.
    pub(crate) fn on_get(
        &self,
        hook: impl FnMut(&CredentialRef) -> VmsResult<()> + Send + 'static,
    ) {
        *self.before_get.lock() = Some(Box::new(hook));
    }

    fn fail_if(flag: &AtomicBool, op: &str) -> VmsResult<()> {
        if flag.load(Ordering::SeqCst) {
            return Err(VmsError::SecretStore(format!("OS keyring {op} failed")));
        }
        Ok(())
    }

    /// Runs the hook, taken out of its slot meanwhile: a hook may wait for store calls on
    /// another thread, which then run without it.
    fn run(hook: &Hook, key: &CredentialRef) -> VmsResult<()> {
        let Some(mut running) = hook.lock().take() else {
            return Ok(());
        };
        let result = running(key);
        hook.lock().get_or_insert(running);
        result
    }
}

impl SecretStore for TestStore {
    fn put(&self, key: &CredentialRef, credential: &DeviceCredential) -> VmsResult<()> {
        Self::fail_if(&self.fail_put, "write")?;
        Self::run(&self.before_put, key)?;
        self.puts.fetch_add(1, Ordering::SeqCst);
        self.inner.put(key, credential)?;
        self.refs.lock().insert(key.as_str().to_string());
        Ok(())
    }

    fn get(&self, key: &CredentialRef) -> VmsResult<Option<DeviceCredential>> {
        Self::fail_if(&self.fail_get, "read")?;
        Self::run(&self.before_get, key)?;
        self.inner.get(key)
    }

    fn delete(&self, key: &CredentialRef) -> VmsResult<()> {
        Self::fail_if(&self.fail_delete, "delete")?;
        self.inner.delete(key)?;
        self.refs.lock().remove(key.as_str());
        Ok(())
    }

    fn clear_app_credentials(&self) -> VmsResult<()> {
        Self::fail_if(&self.fail_delete, "delete")?;
        self.inner.clear_app_credentials()?;
        self.refs
            .lock()
            .retain(|k| !CredentialRef::from_raw(k.clone()).is_app_credential());
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "test"
    }
}
