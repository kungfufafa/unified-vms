//! Windows Credential Manager backend (generic credentials, local-machine persistence).

use crate::{DeviceCredential, SecretStore, SecretString};
use std::ptr;
use vms_domain::{CredentialRef, VmsError, VmsResult};
use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, FILETIME, GetLastError};
use windows_sys::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredEnumerateW,
    CredFree, CredReadW, CredWriteW,
};
use zeroize::Zeroize;

/// Stores each device credential as a generic credential named by its `CredentialRef`.
pub struct WindowsCredentialStore;

impl WindowsCredentialStore {
    pub(crate) fn delete_matching(&self, filter: &str) -> VmsResult<()> {
        let filter_w = wide(filter);
        let mut count: u32 = 0;
        let mut creds_ptr: *mut *mut CREDENTIALW = ptr::null_mut();
        // SAFETY: `filter_w` is NUL-terminated; `creds_ptr` receives an allocation freed below.
        let ok = unsafe { CredEnumerateW(filter_w.as_ptr(), 0, &mut count, &mut creds_ptr) };
        if ok == 0 {
            // SAFETY: GetLastError has no preconditions.
            if unsafe { GetLastError() } == ERROR_NOT_FOUND {
                return Ok(());
            }
            return Err(last_error("enumerate"));
        }
        let mut names = Vec::new();
        if !creds_ptr.is_null() {
            // SAFETY: CredEnumerateW succeeded with `count` entries in `creds_ptr`.
            unsafe {
                for i in 0..count as usize {
                    let entry = *creds_ptr.add(i);
                    if !entry.is_null() && !(*entry).TargetName.is_null() {
                        names.push(from_wide((*entry).TargetName));
                    }
                }
                CredFree(creds_ptr as *const _);
            }
        }
        for name in names {
            self.delete(&CredentialRef::from_raw(name))?;
        }
        Ok(())
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// # Safety
/// `p` must be null or point to a NUL-terminated UTF-16 string.
unsafe fn from_wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0;
    // SAFETY: caller guarantees NUL termination.
    while unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` elements were just read from `p`.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) })
}

fn last_error(op: &str) -> VmsError {
    // SAFETY: GetLastError has no preconditions.
    let code = unsafe { GetLastError() };
    VmsError::SecretStore(format!("Credential Manager {op} failed (error {code})"))
}

impl SecretStore for WindowsCredentialStore {
    fn put(&self, key: &CredentialRef, credential: &DeviceCredential) -> VmsResult<()> {
        let mut target = wide(key.as_str());
        let mut user = wide(&credential.username);
        let mut blob = credential.password.expose().as_bytes().to_vec();
        if blob.len() > 2560 {
            blob.zeroize();
            return Err(VmsError::Validation("device password is too long".into()));
        }
        let cred = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            Comment: ptr::null_mut(),
            LastWritten: FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            },
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: if blob.is_empty() {
                ptr::null_mut()
            } else {
                blob.as_mut_ptr()
            },
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: ptr::null_mut(),
            TargetAlias: ptr::null_mut(),
            UserName: user.as_mut_ptr(),
        };
        // SAFETY: all pointers reference live buffers for the duration of the call.
        let ok = unsafe { CredWriteW(&cred, 0) };
        blob.zeroize();
        if ok == 0 {
            Err(last_error("write"))
        } else {
            Ok(())
        }
    }

    fn get(&self, key: &CredentialRef) -> VmsResult<Option<DeviceCredential>> {
        let target = wide(key.as_str());
        let mut p: *mut CREDENTIALW = ptr::null_mut();
        // SAFETY: `target` is NUL-terminated; `p` receives an allocation freed below.
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut p) };
        if ok == 0 {
            // SAFETY: GetLastError has no preconditions.
            if unsafe { GetLastError() } == ERROR_NOT_FOUND {
                return Ok(None);
            }
            return Err(last_error("read"));
        }
        // SAFETY: CredReadW succeeded so `p` points to a valid CREDENTIALW.
        let (username, mut bytes) = unsafe {
            let c = &*p;
            let bytes = if c.CredentialBlob.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec()
            };
            (from_wide(c.UserName), bytes)
        };
        // SAFETY: `p` was allocated by CredReadW.
        unsafe { CredFree(p as *const _) };
        let password = String::from_utf8(bytes.clone());
        bytes.zeroize();
        let password = password
            .map_err(|_| VmsError::SecretStore("stored credential is not valid UTF-8".into()))?;
        Ok(Some(DeviceCredential {
            username,
            password: SecretString::new(password),
        }))
    }

    fn delete(&self, key: &CredentialRef) -> VmsResult<()> {
        let target = wide(key.as_str());
        // SAFETY: `target` is NUL-terminated.
        let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
        // SAFETY: GetLastError has no preconditions.
        if ok == 0 && unsafe { GetLastError() } != ERROR_NOT_FOUND {
            return Err(last_error("delete"));
        }
        Ok(())
    }

    fn clear_app_credentials(&self) -> VmsResult<()> {
        self.delete_matching(&format!("{}*", CredentialRef::DEVICE_PREFIX))?;
        self.delete_matching(&format!("{}*", CredentialRef::AUTH_PREFIX))
    }

    fn backend_name(&self) -> &'static str {
        "Windows Credential Manager"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_through_credential_manager() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let key = CredentialRef::from_raw(format!("unified-vms/test/{nanos}"));
        let store = WindowsCredentialStore;
        assert_eq!(store.get(&key).unwrap(), None);
        store
            .put(&key, &DeviceCredential::new("admin", "p@ss-wörd:1"))
            .unwrap();
        let got = store.get(&key).unwrap().unwrap();
        assert_eq!(got.username, "admin");
        assert_eq!(got.password.expose(), "p@ss-wörd:1");
        store.delete(&key).unwrap();
        assert_eq!(store.get(&key).unwrap(), None);
        store.delete(&key).unwrap();
    }

    #[test]
    fn delete_matching_clears_only_matching_prefix() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let store = WindowsCredentialStore;
        let a = CredentialRef::from_raw(format!("unified-vms/test-clear-{nanos}/a"));
        let b = CredentialRef::from_raw(format!("unified-vms/test-clear-{nanos}/b"));
        let keep = CredentialRef::from_raw(format!("unified-vms/test-keep-{nanos}"));
        let cred = DeviceCredential::new("admin", "pw");
        store.put(&a, &cred).unwrap();
        store.put(&b, &cred).unwrap();
        store.put(&keep, &cred).unwrap();

        let filter = format!("unified-vms/test-clear-{nanos}/*");
        store.delete_matching(&filter).unwrap();
        assert_eq!(store.get(&a).unwrap(), None);
        assert_eq!(store.get(&b).unwrap(), None);
        assert_eq!(store.get(&keep).unwrap(), Some(cred));
        // Idempotent when nothing matches.
        store.delete_matching(&filter).unwrap();

        store.delete(&keep).unwrap();
    }
}
