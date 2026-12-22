//! Local AES-256-GCM credential vault stored inside the app's data directory.
//!
//! Eliminates OS keychain prompts across rebuilds, app updates, and headless or
//! minimal Linux desktops while keeping credentials encrypted at rest under a
//! random 256-bit key in `0600`-protected files.

use crate::random::fill_random;
use crate::{DeviceCredential, SecretStore, SecretString};
use parking_lot::Mutex;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use vms_domain::{CredentialRef, VmsError, VmsResult};
use zeroize::Zeroizing;

const KEY_FILE: &str = "credentials.key";
const VAULT_FILE: &str = "credentials.vault";

const MAGIC: &[u8; 8] = b"UVMVAULT";
const FORMAT_VERSION: u16 = 1;
const AEAD_AES_256_GCM: u8 = 1;
const KEY_LEN: usize = 32;
const TAG_LEN: usize = 16;

const VERSION_AT: usize = MAGIC.len();
const AEAD_AT: usize = VERSION_AT + 2;
const NONCE_AT: usize = AEAD_AT + 1;
const HEADER_LEN: usize = NONCE_AT + NONCE_LEN;

/// Upper bound on serialized vault size so corrupt files cannot allocate unbounded memory.
const MAX_VAULT_BYTES: usize = 16 * 1024 * 1024;

/// Encrypted local credential vault inside an application data directory.
pub struct VaultSecretStore {
    dir: PathBuf,
    lock: Mutex<()>,
}

impl VaultSecretStore {
    /// Creates a credential vault rooted at `data_dir`. Files are created lazily on first write.
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: data_dir.into(),
            lock: Mutex::new(()),
        }
    }

    fn key_path(&self) -> PathBuf {
        self.dir.join(KEY_FILE)
    }

    fn vault_path(&self) -> PathBuf {
        self.dir.join(VAULT_FILE)
    }

    fn load_existing_key(&self) -> VmsResult<Zeroizing<[u8; KEY_LEN]>> {
        let path = self.key_path();
        let bytes = Zeroizing::new(fs::read(&path).map_err(|e| store_err("read vault key", &e))?);
        parse_key(&path, &bytes)
    }

    fn load_or_create_key(&self) -> VmsResult<Zeroizing<[u8; KEY_LEN]>> {
        let path = self.key_path();
        match fs::read(&path) {
            Ok(raw) => {
                let bytes = Zeroizing::new(raw);
                parse_key(&path, &bytes)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir_all(&self.dir)
                    .map_err(|err| store_err("create vault directory", &err))?;
                let mut key = Zeroizing::new([0u8; KEY_LEN]);
                fill_random(&mut *key)?;

                let mut tmp = tempfile::NamedTempFile::new_in(&self.dir)
                    .map_err(|err| store_err("create temporary vault key", &err))?;
                set_owner_only_file(tmp.as_file())?;
                tmp.write_all(&*key)
                    .map_err(|err| store_err("write vault key", &err))?;
                tmp.as_file()
                    .sync_all()
                    .map_err(|err| store_err("sync vault key", &err))?;
                match tmp.persist_noclobber(&path) {
                    Ok(_) => Ok(key),
                    Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
                        self.load_existing_key()
                    }
                    Err(err) => Err(store_err("save vault key", &err.error)),
                }
            }
            Err(e) => Err(store_err("read vault key", &e)),
        }
    }

    fn read_entries_if_present(
        &self,
        master_key: &[u8; KEY_LEN],
    ) -> VmsResult<Option<BTreeMap<String, DeviceCredential>>> {
        let path = self.vault_path();
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(store_err("open vault", &e)),
        };
        let len = file
            .metadata()
            .map_err(|e| store_err("stat vault", &e))?
            .len();
        if len > MAX_VAULT_BYTES as u64 {
            return Err(VmsError::SecretStore(
                "credential vault exceeds maximum size".into(),
            ));
        }
        ensure_owner_only_file(&file)?;
        let mut raw = Vec::new();
        let mut bounded = file.take((MAX_VAULT_BYTES + 1) as u64);
        bounded
            .read_to_end(&mut raw)
            .map_err(|e| store_err("read vault", &e))?;
        if raw.len() > MAX_VAULT_BYTES {
            return Err(VmsError::SecretStore(
                "credential vault exceeds maximum size".into(),
            ));
        }
        open_vault(master_key, &raw).map(Some)
    }

    fn write_entries(
        &self,
        master_key: &[u8; KEY_LEN],
        entries: &BTreeMap<String, DeviceCredential>,
    ) -> VmsResult<()> {
        fs::create_dir_all(&self.dir).map_err(|err| store_err("create vault directory", &err))?;
        let sealed = seal_vault(master_key, entries)?;
        let path = self.vault_path();
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir)
            .map_err(|err| store_err("create temporary vault", &err))?;
        set_owner_only_file(tmp.as_file())?;
        tmp.write_all(&sealed)
            .map_err(|err| store_err("write vault", &err))?;
        tmp.as_file()
            .sync_all()
            .map_err(|err| store_err("sync vault", &err))?;
        tmp.persist(&path)
            .map_err(|err| store_err("save vault", &err.error))?;
        Ok(())
    }
}

impl SecretStore for VaultSecretStore {
    fn put(&self, key: &CredentialRef, credential: &DeviceCredential) -> VmsResult<()> {
        let _guard = self.lock.lock();
        let master_key = self.load_or_create_key()?;
        let mut entries = self
            .read_entries_if_present(&master_key)?
            .unwrap_or_default();
        entries.insert(key.as_str().to_string(), credential.clone());
        self.write_entries(&master_key, &entries)
    }

    fn get(&self, key: &CredentialRef) -> VmsResult<Option<DeviceCredential>> {
        let _guard = self.lock.lock();
        let path = self.vault_path();
        if !path.try_exists().map_err(|e| store_err("stat vault", &e))? {
            return Ok(None);
        }
        let master_key = self.load_existing_key()?;
        let Some(mut entries) = self.read_entries_if_present(&master_key)? else {
            return Ok(None);
        };
        Ok(entries.remove(key.as_str()))
    }

    fn delete(&self, key: &CredentialRef) -> VmsResult<()> {
        let _guard = self.lock.lock();
        let path = self.vault_path();
        if !path.try_exists().map_err(|e| store_err("stat vault", &e))? {
            return Ok(());
        }
        let master_key = self.load_existing_key()?;
        let Some(mut entries) = self.read_entries_if_present(&master_key)? else {
            return Ok(());
        };
        if entries.remove(key.as_str()).is_some() {
            self.write_entries(&master_key, &entries)?;
        }
        Ok(())
    }

    fn clear_app_credentials(&self) -> VmsResult<()> {
        let _guard = self.lock.lock();
        let remaining = self.load_existing_key().ok().and_then(|master_key| {
            let mut entries = self.read_entries_if_present(&master_key).ok()??;
            entries.retain(|k, _| !CredentialRef::from_raw(k.clone()).is_app_credential());
            (!entries.is_empty()).then_some((master_key, entries))
        });
        if let Some((master_key, entries)) = remaining {
            return self.write_entries(&master_key, &entries);
        }
        for path in [self.vault_path(), self.key_path()] {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(store_err("remove vault file", &e)),
            }
        }
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "Local AES-256-GCM Vault"
    }
}

fn parse_key(path: &Path, bytes: &[u8]) -> VmsResult<Zeroizing<[u8; KEY_LEN]>> {
    if bytes.len() != KEY_LEN {
        return Err(VmsError::SecretStore(
            "credential vault key has invalid length".into(),
        ));
    }
    ensure_owner_only_path(path)?;
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    key.copy_from_slice(bytes);
    Ok(key)
}

fn store_err(op: &str, err: &io::Error) -> VmsError {
    VmsError::SecretStore(format!("credential vault {op} failed: {err}"))
}

fn damaged() -> VmsError {
    VmsError::SecretStore("credential vault is damaged or encrypted with another key".into())
}

#[cfg(unix)]
fn set_owner_only_file(file: &File) -> VmsResult<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|e| store_err("set vault permissions", &e))
}

#[cfg(not(unix))]
fn set_owner_only_file(_file: &File) -> VmsResult<()> {
    Ok(())
}

#[cfg(unix)]
fn ensure_owner_only_file(file: &File) -> VmsResult<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = file
        .metadata()
        .map_err(|e| store_err("read vault permissions", &e))?
        .permissions()
        .mode();
    if (mode & 0o077) != 0 {
        set_owner_only_file(file)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_owner_only_file(_file: &File) -> VmsResult<()> {
    Ok(())
}

#[cfg(unix)]
fn ensure_owner_only_path(path: &Path) -> VmsResult<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)
        .map_err(|e| store_err("read vault permissions", &e))?
        .permissions()
        .mode();
    if (mode & 0o077) != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|e| store_err("set vault permissions", &e))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_owner_only_path(_path: &Path) -> VmsResult<()> {
    Ok(())
}

fn aead_key(raw: &[u8; KEY_LEN]) -> VmsResult<LessSafeKey> {
    let unbound = UnboundKey::new(&AES_256_GCM, raw)
        .map_err(|_| VmsError::SecretStore("failed to initialize vault cipher".into()))?;
    Ok(LessSafeKey::new(unbound))
}

fn seal_vault(
    master_key: &[u8; KEY_LEN],
    entries: &BTreeMap<String, DeviceCredential>,
) -> VmsResult<Vec<u8>> {
    let count = u32::try_from(entries.len())
        .map_err(|_| VmsError::SecretStore("credential vault holds too many entries".into()))?;

    let mut body_len: usize = 4;
    for (k, v) in entries {
        let entry_len = 12usize
            .checked_add(k.len())
            .and_then(|n| n.checked_add(v.username.len()))
            .and_then(|n| n.checked_add(v.password.expose().len()))
            .ok_or_else(|| VmsError::SecretStore("credential vault exceeds maximum size".into()))?;
        body_len = body_len
            .checked_add(entry_len)
            .ok_or_else(|| VmsError::SecretStore("credential vault exceeds maximum size".into()))?;
    }
    let total_len = HEADER_LEN
        .checked_add(body_len)
        .and_then(|n| n.checked_add(TAG_LEN))
        .ok_or_else(|| VmsError::SecretStore("credential vault exceeds maximum size".into()))?;
    if total_len > MAX_VAULT_BYTES {
        return Err(VmsError::SecretStore(
            "credential vault exceeds maximum size".into(),
        ));
    }

    let mut nonce = [0u8; NONCE_LEN];
    fill_random(&mut nonce)?;
    let key = aead_key(master_key)?;

    // Exact capacity up front so plaintext bytes never relocate into freed heap memory.
    let mut file = Zeroizing::new(Vec::with_capacity(total_len));
    file.extend_from_slice(MAGIC);
    file.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    file.push(AEAD_AES_256_GCM);
    file.extend_from_slice(&nonce);
    debug_assert_eq!(file.len(), HEADER_LEN);

    file.extend_from_slice(&count.to_le_bytes());
    for (k, v) in entries {
        push_str(&mut file, k)?;
        push_str(&mut file, &v.username)?;
        push_str(&mut file, v.password.expose())?;
    }
    debug_assert_eq!(file.len(), HEADER_LEN + body_len);

    let (header, body) = file.split_at_mut(HEADER_LEN);
    let tag = key
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(&*header),
            body,
        )
        .map_err(|_| VmsError::SecretStore("credential vault encryption failed".into()))?;
    file.extend_from_slice(tag.as_ref());
    Ok(std::mem::take(&mut *file))
}

fn push_str(buf: &mut Vec<u8>, s: &str) -> VmsResult<()> {
    let len = u32::try_from(s.len())
        .map_err(|_| VmsError::SecretStore("credential field is too large for vault".into()))?;
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
    Ok(())
}

fn open_vault(
    master_key: &[u8; KEY_LEN],
    raw: &[u8],
) -> VmsResult<BTreeMap<String, DeviceCredential>> {
    if raw.len() < HEADER_LEN + TAG_LEN {
        return Err(damaged());
    }
    if &raw[..MAGIC.len()] != MAGIC {
        return Err(damaged());
    }
    let version = u16::from_le_bytes([raw[VERSION_AT], raw[VERSION_AT + 1]]);
    if version > FORMAT_VERSION {
        return Err(VmsError::SecretStore(format!(
            "credential vault version {version} is newer than this app supports"
        )));
    }
    if version != FORMAT_VERSION || raw[AEAD_AT] != AEAD_AES_256_GCM {
        return Err(damaged());
    }
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&raw[NONCE_AT..HEADER_LEN]);

    let (aad, sealed) = raw.split_at_checked(HEADER_LEN).ok_or_else(damaged)?;
    let key = aead_key(master_key)?;
    let mut plaintext = Zeroizing::new(sealed.to_vec());
    let len = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad),
            plaintext.as_mut_slice(),
        )
        .map_err(|_| damaged())?
        .len();
    plaintext.truncate(len);

    decode_entries(&plaintext)
}

fn decode_entries(plaintext: &[u8]) -> VmsResult<BTreeMap<String, DeviceCredential>> {
    let mut cursor = 0usize;
    let count = take_u32(plaintext, &mut cursor)?;
    let mut entries = BTreeMap::new();
    for _ in 0..count {
        let key = take_str(plaintext, &mut cursor)?.to_string();
        let username = take_str(plaintext, &mut cursor)?.to_string();
        let password = SecretString::new(take_str(plaintext, &mut cursor)?);
        if entries
            .insert(key, DeviceCredential { username, password })
            .is_some()
        {
            return Err(damaged());
        }
    }
    if cursor != plaintext.len() {
        return Err(damaged());
    }
    Ok(entries)
}

fn take_u32(buf: &[u8], cursor: &mut usize) -> VmsResult<usize> {
    let end = cursor.checked_add(4).ok_or_else(damaged)?;
    let slice = buf.get(*cursor..end).ok_or_else(damaged)?;
    *cursor = end;
    let val = u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
    usize::try_from(val).map_err(|_| damaged())
}

fn take_str<'a>(buf: &'a [u8], cursor: &mut usize) -> VmsResult<&'a str> {
    let len = take_u32(buf, cursor)?;
    let end = cursor.checked_add(len).ok_or_else(damaged)?;
    let slice = buf.get(*cursor..end).ok_or_else(damaged)?;
    *cursor = end;
    std::str::from_utf8(slice).map_err(|_| damaged())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(name: &str) -> CredentialRef {
        CredentialRef::from_raw(format!("unified-vms/device/{name}"))
    }

    #[test]
    fn round_trip_persists_across_reopen_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let store = VaultSecretStore::new(dir.path());

        assert_eq!(store.get(&r("missing")).unwrap(), None);
        store.delete(&r("missing")).unwrap();

        let first = DeviceCredential::new("admin", "Secret!123");
        let second = DeviceCredential::new("user\nline", "P@ss\u{1f512}word");
        store.put(&r("cam-1"), &first).unwrap();
        store.put(&r("cam-2"), &second).unwrap();
        store.check().unwrap();

        let reopened = VaultSecretStore::new(dir.path());
        assert_eq!(reopened.get(&r("cam-1")).unwrap(), Some(first));
        assert_eq!(reopened.get(&r("cam-2")).unwrap(), Some(second.clone()));

        let updated = DeviceCredential::new("operator", "NewPass-456");
        reopened.put(&r("cam-1"), &updated).unwrap();
        reopened.delete(&r("cam-2")).unwrap();

        let third_open = VaultSecretStore::new(dir.path());
        assert_eq!(third_open.get(&r("cam-1")).unwrap(), Some(updated));
        assert_eq!(third_open.get(&r("cam-2")).unwrap(), None);
    }

    #[test]
    fn tamper_and_key_loss_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let store = VaultSecretStore::new(dir.path());
        let cred = DeviceCredential::new("admin", "vault-pass");
        store.put(&r("cam-1"), &cred).unwrap();

        let vault_path = dir.path().join(VAULT_FILE);
        let original = fs::read(&vault_path).unwrap();

        // Corrupt ciphertext/tag byte.
        let mut flipped_body = original.clone();
        let last = flipped_body.len() - 1;
        flipped_body[last] ^= 0x01;
        fs::write(&vault_path, &flipped_body).unwrap();
        assert!(matches!(
            store.get(&r("cam-1")),
            Err(VmsError::SecretStore(_))
        ));
        assert!(matches!(
            store.put(&r("cam-2"), &cred),
            Err(VmsError::SecretStore(_))
        ));
        assert!(matches!(
            store.delete(&r("cam-1")),
            Err(VmsError::SecretStore(_))
        ));

        // Corrupt AAD byte (nonce).
        let mut flipped_aad = original.clone();
        flipped_aad[NONCE_AT] ^= 0x80;
        fs::write(&vault_path, &flipped_aad).unwrap();
        assert!(matches!(
            store.get(&r("cam-1")),
            Err(VmsError::SecretStore(_))
        ));

        // Corrupt magic header.
        let mut bad_magic = original.clone();
        bad_magic[0] = b'X';
        fs::write(&vault_path, &bad_magic).unwrap();
        assert!(matches!(
            store.get(&r("cam-1")),
            Err(VmsError::SecretStore(_))
        ));

        // Newer version fails cleanly.
        let mut newer = original.clone();
        newer[VERSION_AT..VERSION_AT + 2].copy_from_slice(&2u16.to_le_bytes());
        fs::write(&vault_path, &newer).unwrap();
        let err = store.get(&r("cam-1")).unwrap_err();
        assert!(err.to_string().contains("version 2"));

        // Restore valid vault, then tamper/remove key.
        fs::write(&vault_path, &original).unwrap();
        let key_path = dir.path().join(KEY_FILE);
        fs::write(&key_path, [0x11u8; KEY_LEN]).unwrap();
        assert!(matches!(
            store.get(&r("cam-1")),
            Err(VmsError::SecretStore(_))
        ));
        fs::remove_file(&key_path).unwrap();
        assert!(matches!(
            store.get(&r("cam-1")),
            Err(VmsError::SecretStore(_))
        ));
    }

    #[test]
    fn clear_app_credentials_wipes_app_entries_is_idempotent_and_recovers_corrupt_vault() {
        let dir = tempfile::tempdir().unwrap();
        let store = VaultSecretStore::new(dir.path());
        let dev = r("cam-1");
        let auth = CredentialRef::remembered_login();
        let account = CredentialRef::for_vendor_account(&vms_domain::VendorAccountId::new());
        let cred = DeviceCredential::new("admin", "secret");
        store.put(&dev, &cred).unwrap();
        store.put(&auth, &cred).unwrap();
        store.put(&account, &cred).unwrap();

        store.clear_app_credentials().unwrap();
        assert_eq!(store.get(&dev).unwrap(), None);
        assert_eq!(store.get(&auth).unwrap(), None);
        assert_eq!(store.get(&account).unwrap(), None);
        assert!(!dir.path().join(VAULT_FILE).exists());
        assert!(!dir.path().join(KEY_FILE).exists());

        // Idempotent when already empty.
        store.clear_app_credentials().unwrap();

        // Recovers cleanly when vault file is corrupted.
        store.put(&dev, &cred).unwrap();
        fs::write(dir.path().join(VAULT_FILE), b"corrupt").unwrap();
        store.clear_app_credentials().unwrap();
        assert_eq!(store.get(&dev).unwrap(), None);
        store.put(&dev, &cred).unwrap();
        assert_eq!(store.get(&dev).unwrap(), Some(cred));
    }

    #[cfg(unix)]
    #[test]
    fn files_are_created_with_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let store = VaultSecretStore::new(dir.path());
        store
            .put(&r("cam-1"), &DeviceCredential::new("admin", "secret"))
            .unwrap();

        for name in [KEY_FILE, VAULT_FILE] {
            let mode = fs::metadata(dir.path().join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "{name} should be 0600");
        }
    }
}
