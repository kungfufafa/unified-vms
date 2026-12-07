//! Passphrase-encrypted setup files and their passphrases (ADR 0003).
//!
//! A setup file is a fixed header followed by the AES-256-GCM ciphertext and its tag.
//! Integers are little-endian.
//!
//! | Bytes | Field |
//! |---|---|
//! | 8 | magic `UVMSETUP` |
//! | 2 | format version, 1 |
//! | 1 | key derivation, 1 = Argon2id v0x13 |
//! | 4, 4, 4 | Argon2 memory in KiB, passes, lanes |
//! | 16 | salt |
//! | 1 | cipher, 1 = AES-256-GCM |
//! | 12 | nonce |
//! | rest | ciphertext and 16-byte tag |
//!
//! Every header byte is authenticated as associated data. Each file gets a fresh random
//! salt, so each file has its own key and a random nonce is safe. Opening checks the
//! Argon2 parameters against fixed caps before any memory is allocated, so a crafted file
//! can't exhaust memory. Once the version is known, everything wrong with the file or the
//! passphrase gets the same message, so a file can't tell a wrong passphrase from damage.
//! The derived key, the plaintext and Argon2's working memory are wiped after use; ring's
//! internal AES key schedule is not.

use crate::random::fill_random;
use argon2::{Algorithm, Argon2, Block, Params, Version};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use vms_domain::{VmsError, VmsResult};
use zeroize::Zeroizing;

const MAGIC: &[u8; 8] = b"UVMSETUP";
const FORMAT_VERSION: u16 = 1;
const KDF_ARGON2ID: u8 = 1;
const AEAD_AES_256_GCM: u8 = 1;
const SALT_LEN: usize = 16;
const TAG_LEN: usize = 16;
const KEY_LEN: usize = 32;

const VERSION_AT: usize = MAGIC.len();
const KDF_AT: usize = VERSION_AT + 2;
const M_COST_AT: usize = KDF_AT + 1;
const T_COST_AT: usize = M_COST_AT + 4;
const P_COST_AT: usize = T_COST_AT + 4;
const SALT_AT: usize = P_COST_AT + 4;
const AEAD_AT: usize = SALT_AT + SALT_LEN;
const NONCE_AT: usize = AEAD_AT + 1;
const HEADER_LEN: usize = NONCE_AT + NONCE_LEN;

const MAX_M_COST_KIB: u32 = 262_144;
const MAX_T_COST: u32 = 16;
const MAX_P_COST: u32 = 8;

const DAMAGED: &str = "wrong passphrase or damaged file";

/// Crockford base32: digits and capitals without I, L, O and U.
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const PASSPHRASE_SYMBOLS: usize = 25;
const PASSPHRASE_GROUP: usize = 5;
/// Generated passphrases: 25 symbols in five groups joined by dashes.
const PASSPHRASE_LEN: usize = PASSPHRASE_SYMBOLS + PASSPHRASE_SYMBOLS / PASSPHRASE_GROUP - 1;
const MIN_PASSPHRASE_CHARS: usize = 16;
const MAX_PASSPHRASE_CHARS: usize = 256;

/// Argon2id cost parameters of a setup file, stored in its header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KdfParams {
    /// Memory in KiB: at least 8 per lane, at most 262144 (256 MiB).
    pub m_cost_kib: u32,
    /// Passes over the memory: 1 to 16.
    pub t_cost: u32,
    /// Lanes: 1 to 8.
    pub p_cost: u32,
}

impl KdfParams {
    /// What [`seal`] uses: 64 MiB, 3 passes, 1 lane.
    pub const EXPORT: Self = Self {
        m_cost_kib: 65_536,
        t_cost: 3,
        p_cost: 1,
    };

    /// Whether a file with these parameters may be opened at all.
    fn within_caps(self) -> bool {
        (1..=MAX_P_COST).contains(&self.p_cost)
            && (1..=MAX_T_COST).contains(&self.t_cost)
            && (self.p_cost * 8..=MAX_M_COST_KIB).contains(&self.m_cost_kib)
    }
}

/// Encrypts `plaintext` into a setup file with [`KdfParams::EXPORT`].
///
/// The passphrase is put in canonical form first ([`canonical_passphrase`]) and must then
/// pass [`validate_setup_passphrase`].
pub fn seal(passphrase: &str, plaintext: &[u8]) -> VmsResult<Vec<u8>> {
    seal_with(passphrase, plaintext, KdfParams::EXPORT)
}

/// [`seal`] with chosen Argon2id parameters, for tests that can't afford the export
/// parameters on every run. The parameters must be within the caps that [`open`] enforces.
#[doc(hidden)]
pub fn seal_with(passphrase: &str, plaintext: &[u8], params: KdfParams) -> VmsResult<Vec<u8>> {
    if !params.within_caps() {
        return Err(VmsError::Validation(
            "setup file key parameters are out of range".into(),
        ));
    }
    let passphrase = Zeroizing::new(canonical_passphrase(passphrase));
    validate_setup_passphrase(&passphrase)?;
    let mut salt = [0u8; SALT_LEN];
    let mut nonce = [0u8; NONCE_LEN];
    fill_random(&mut salt)?;
    fill_random(&mut nonce)?;
    let key = derive_key(&passphrase, &salt, params)?;

    // Sized up front: growing the buffer would leave copies of the plaintext in freed memory.
    let mut file = Zeroizing::new(Vec::with_capacity(HEADER_LEN + plaintext.len() + TAG_LEN));
    file.extend_from_slice(MAGIC);
    file.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    file.push(KDF_ARGON2ID);
    file.extend_from_slice(&params.m_cost_kib.to_le_bytes());
    file.extend_from_slice(&params.t_cost.to_le_bytes());
    file.extend_from_slice(&params.p_cost.to_le_bytes());
    file.extend_from_slice(&salt);
    file.push(AEAD_AES_256_GCM);
    file.extend_from_slice(&nonce);
    debug_assert_eq!(file.len(), HEADER_LEN);
    file.extend_from_slice(plaintext);
    let (header, body) = file.split_at_mut(HEADER_LEN);
    let tag = key
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(&*header),
            body,
        )
        .map_err(|_| VmsError::Internal("setup file encryption failed".into()))?;
    file.extend_from_slice(tag.as_ref());
    Ok(std::mem::take(&mut *file))
}

/// Decrypts a setup file. The passphrase is put in canonical form first.
///
/// Errors: `Validation("not a Unified VMS setup file")` without the magic,
/// `Validation("setup file version {v} is newer than this app supports")`, and
/// `Validation("wrong passphrase or damaged file")` for anything else wrong with the file
/// or the passphrase.
pub fn open(passphrase: &str, file: &[u8]) -> VmsResult<Zeroizing<Vec<u8>>> {
    let header = parse_header(file)?;
    let passphrase = Zeroizing::new(canonical_passphrase(passphrase));
    let key = derive_key(&passphrase, &header.salt, header.params)?;
    let (aad, sealed) = file.split_at_checked(HEADER_LEN).ok_or_else(damaged)?;
    let mut plaintext = Zeroizing::new(sealed.to_vec());
    let len = key
        .open_in_place(
            Nonce::assume_unique_for_key(header.nonce),
            Aad::from(aad),
            plaintext.as_mut_slice(),
        )
        .map_err(|_| damaged())?
        .len();
    plaintext.truncate(len);
    Ok(plaintext)
}

/// Whether `bytes` starts like a setup file. Says nothing about whether it opens.
pub fn looks_like_setup_file(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

/// The form of a passphrase used for the key, on export and on import alike.
///
/// Surrounding whitespace is trimmed. A passphrase made of 25 Crockford base32 characters,
/// ignoring dashes, spaces and letter case (`O` counts as `0`, `I` and `L` as `1`), becomes
/// `XXXXX-XXXXX-XXXXX-XXXXX-XXXXX` in capitals, the form [`generate_passphrase`] makes.
/// Anything else is only trimmed.
pub fn canonical_passphrase(input: &str) -> String {
    let trimmed = input.trim();
    let mut grouped = Zeroizing::new(String::with_capacity(PASSPHRASE_LEN));
    let mut symbols = 0;
    for c in trimmed.chars().filter(|c| !matches!(c, '-' | ' ')) {
        let Some(symbol) = crockford_symbol(c) else {
            return trimmed.to_string();
        };
        if symbols == PASSPHRASE_SYMBOLS {
            return trimmed.to_string();
        }
        if symbols > 0 && symbols % PASSPHRASE_GROUP == 0 {
            grouped.push('-');
        }
        grouped.push(symbol);
        symbols += 1;
    }
    if symbols == PASSPHRASE_SYMBOLS {
        std::mem::take(&mut *grouped)
    } else {
        trimmed.to_string()
    }
}

/// `c` as a canonical Crockford base32 symbol, if it is one.
fn crockford_symbol(c: char) -> Option<char> {
    match c.to_ascii_uppercase() {
        'O' => Some('0'),
        'I' | 'L' => Some('1'),
        c => u8::try_from(c)
            .ok()
            .filter(|b| CROCKFORD.contains(b))
            .map(char::from),
    }
}

/// A new random passphrase: 25 Crockford base32 characters (125 bits) in five groups,
/// such as `7G2KQ-M4XZT-0B9RW-HN3PC-V8SJE`. Always passes [`validate_setup_passphrase`].
pub fn generate_passphrase() -> VmsResult<String> {
    let mut random = Zeroizing::new([0u8; PASSPHRASE_SYMBOLS]);
    fill_random(random.as_mut_slice())?;
    let mut passphrase = String::with_capacity(PASSPHRASE_LEN);
    for (i, byte) in random.iter().enumerate() {
        if i > 0 && i % PASSPHRASE_GROUP == 0 {
            passphrase.push('-');
        }
        // 256 is a multiple of 32, so the low five bits are uniform.
        passphrase.push(char::from(CROCKFORD[usize::from(byte & 0x1F)]));
    }
    Ok(passphrase)
}

/// Rules for a setup-file passphrase, checked on its canonical form: printable ASCII and
/// spaces only, so it types the same on every computer, and 16 to 256 characters.
pub fn validate_setup_passphrase(passphrase: &str) -> VmsResult<()> {
    if !passphrase.chars().all(|c| c == ' ' || c.is_ascii_graphic()) {
        return Err(VmsError::Validation(
            "passphrase may only contain ASCII letters, digits, punctuation and spaces".into(),
        ));
    }
    // ASCII only from here, so bytes are characters.
    if passphrase.len() < MIN_PASSPHRASE_CHARS {
        return Err(VmsError::Validation(format!(
            "passphrase must be at least {MIN_PASSPHRASE_CHARS} characters"
        )));
    }
    if passphrase.len() > MAX_PASSPHRASE_CHARS {
        return Err(VmsError::Validation("passphrase is too long".into()));
    }
    Ok(())
}

/// What decryption needs from a version 1 header.
struct Header {
    params: KdfParams,
    salt: [u8; SALT_LEN],
    nonce: [u8; NONCE_LEN],
}

fn parse_header(file: &[u8]) -> VmsResult<Header> {
    if !looks_like_setup_file(file) {
        return Err(VmsError::Validation("not a Unified VMS setup file".into()));
    }
    let version = bytes_at(file, VERSION_AT)
        .map(u16::from_le_bytes)
        .ok_or_else(damaged)?;
    if version > FORMAT_VERSION {
        return Err(VmsError::Validation(format!(
            "setup file version {version} is newer than this app supports"
        )));
    }
    if version != FORMAT_VERSION {
        return Err(damaged());
    }
    parse_v1(file).ok_or_else(damaged)
}

/// The version 1 header, or `None` when the file is too short, names an unknown key
/// derivation or cipher, or asks for Argon2 parameters beyond the caps.
fn parse_v1(file: &[u8]) -> Option<Header> {
    if file.len() < HEADER_LEN + TAG_LEN {
        return None;
    }
    let [kdf] = bytes_at(file, KDF_AT)?;
    let [aead] = bytes_at(file, AEAD_AT)?;
    if kdf != KDF_ARGON2ID || aead != AEAD_AES_256_GCM {
        return None;
    }
    let params = KdfParams {
        m_cost_kib: u32::from_le_bytes(bytes_at(file, M_COST_AT)?),
        t_cost: u32::from_le_bytes(bytes_at(file, T_COST_AT)?),
        p_cost: u32::from_le_bytes(bytes_at(file, P_COST_AT)?),
    };
    if !params.within_caps() {
        return None;
    }
    Some(Header {
        params,
        salt: bytes_at(file, SALT_AT)?,
        nonce: bytes_at(file, NONCE_AT)?,
    })
}

/// The `N` bytes of `file` at `at`, if the file is long enough.
fn bytes_at<const N: usize>(file: &[u8], at: usize) -> Option<[u8; N]> {
    file.get(at..at.checked_add(N)?)?.try_into().ok()
}

/// Argon2id of the passphrase as an AES-256-GCM key. The key bytes and Argon2's working
/// memory are wiped before they are freed.
fn derive_key(
    passphrase: &str,
    salt: &[u8; SALT_LEN],
    params: KdfParams,
) -> VmsResult<LessSafeKey> {
    let failed = || VmsError::Internal("setup file key derivation failed".into());
    let argon2_params = Params::new(
        params.m_cost_kib,
        params.t_cost,
        params.p_cost,
        Some(KEY_LEN),
    )
    .map_err(|_| failed())?;
    let block_count = argon2_params.block_count();
    let mut blocks: Zeroizing<Vec<Block>> = Zeroizing::new(Vec::new());
    blocks
        .try_reserve_exact(block_count)
        .map_err(|_| VmsError::ResourceLimit("not enough memory for the setup file key".into()))?;
    blocks.resize(block_count, Block::new());
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, argon2_params)
        .hash_password_into_with_memory(
            passphrase.as_bytes(),
            salt,
            key.as_mut_slice(),
            blocks.as_mut_slice(),
        )
        .map_err(|_| failed())?;
    let key = UnboundKey::new(&AES_256_GCM, key.as_slice()).map_err(|_| failed())?;
    Ok(LessSafeKey::new(key))
}

fn damaged() -> VmsError {
    VmsError::Validation(DAMAGED.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Cheap Argon2 parameters so the tests don't spend seconds per file.
    const FAST: KdfParams = KdfParams {
        m_cost_kib: 64,
        t_cost: 1,
        p_cost: 1,
    };
    /// Not 25 Crockford symbols, so it is used as typed.
    const PASSPHRASE: &str = "correct horse battery staple!";
    const PLAINTEXT: &[u8] =
        br#"{"format":"unified-vms-setup","credentials":[{"password":"hunter2!"}]}"#;

    fn sealed() -> Vec<u8> {
        seal_with(PASSPHRASE, PLAINTEXT, FAST).unwrap()
    }

    fn validation(message: &str) -> VmsError {
        VmsError::Validation(message.into())
    }

    fn le_params(m: u32, t: u32, p: u32) -> Vec<u8> {
        [m, t, p].into_iter().flat_map(u32::to_le_bytes).collect()
    }

    #[test]
    fn round_trip() {
        let file = sealed();
        assert!(looks_like_setup_file(&file));
        assert_eq!(file.len(), HEADER_LEN + PLAINTEXT.len() + TAG_LEN);
        assert!(!file.windows(8).any(|w| w == b"hunter2!"));
        assert_eq!(open(PASSPHRASE, &file).unwrap().as_slice(), PLAINTEXT);
        let padded = format!("  {PASSPHRASE}\n");
        assert_eq!(open(&padded, &file).unwrap().as_slice(), PLAINTEXT);

        let empty = seal_with(PASSPHRASE, b"", FAST).unwrap();
        assert_eq!(empty.len(), HEADER_LEN + TAG_LEN);
        assert!(open(PASSPHRASE, &empty).unwrap().is_empty());
    }

    #[test]
    fn header_layout() {
        let params = KdfParams {
            m_cost_kib: 128,
            t_cost: 2,
            p_cost: 2,
        };
        let file = seal_with(PASSPHRASE, PLAINTEXT, params).unwrap();
        assert_eq!(&file[..8], b"UVMSETUP");
        assert_eq!(&file[8..10], &[1, 0]);
        assert_eq!(file[10], 1);
        assert_eq!(&file[11..23], le_params(128, 2, 2).as_slice());
        assert_eq!(file[39], 1);
        assert_eq!(HEADER_LEN, 52);
        assert_eq!(open(PASSPHRASE, &file).unwrap().as_slice(), PLAINTEXT);
    }

    #[test]
    fn export_parameters() {
        let file = seal(PASSPHRASE, PLAINTEXT).unwrap();
        assert_eq!(
            &file[M_COST_AT..SALT_AT],
            le_params(65_536, 3, 1).as_slice()
        );
        assert_eq!(open(PASSPHRASE, &file).unwrap().as_slice(), PLAINTEXT);
    }

    #[test]
    fn every_file_gets_a_fresh_salt_and_nonce() {
        let a = sealed();
        let b = sealed();
        assert_ne!(a[SALT_AT..AEAD_AT], b[SALT_AT..AEAD_AT]);
        assert_ne!(a[NONCE_AT..HEADER_LEN], b[NONCE_AT..HEADER_LEN]);
        assert_ne!(a[HEADER_LEN..], b[HEADER_LEN..]);
    }

    #[test]
    fn wrong_passphrase() {
        let file = sealed();
        for wrong in [
            "correct horse battery staple",
            "Correct horse battery staple!",
            "correct horse  battery staple!",
            "",
        ] {
            assert_eq!(open(wrong, &file).unwrap_err(), validation(DAMAGED));
        }
    }

    #[test]
    fn every_header_byte_is_authenticated() {
        let file = sealed();
        for i in 0..HEADER_LEN {
            let mut tampered = file.clone();
            // Flipping 0x04 keeps every Argon2 cost either cheap or beyond the caps.
            tampered[i] ^= 0x04;
            let err = open(PASSPHRASE, &tampered).unwrap_err();
            let expected = match i {
                0..8 => validation("not a Unified VMS setup file"),
                8 => validation("setup file version 5 is newer than this app supports"),
                9 => validation("setup file version 1025 is newer than this app supports"),
                _ => validation(DAMAGED),
            };
            assert_eq!(err, expected, "byte {i}");
        }
    }

    #[test]
    fn tampered_ciphertext_or_tag() {
        let file = sealed();
        for i in HEADER_LEN..file.len() {
            let mut tampered = file.clone();
            tampered[i] ^= 0x01;
            assert_eq!(
                open(PASSPHRASE, &tampered).unwrap_err(),
                validation(DAMAGED),
                "byte {i}"
            );
        }
    }

    #[test]
    fn truncated() {
        let file = sealed();
        for len in 0..file.len() {
            let expected = if len < MAGIC.len() {
                validation("not a Unified VMS setup file")
            } else {
                validation(DAMAGED)
            };
            assert_eq!(
                open(PASSPHRASE, &file[..len]).unwrap_err(),
                expected,
                "{len}"
            );
        }
    }

    #[test]
    fn kdf_parameters_beyond_the_caps_are_refused_before_argon2() {
        let file = sealed();
        for (m, t, p) in [
            (MAX_M_COST_KIB + 1, 1, 1),
            (u32::MAX, 1, 1),
            (7, 1, 1),
            (15, 1, 2),
            (64, 0, 1),
            (64, MAX_T_COST + 1, 1),
            (64, u32::MAX, 1),
            (64, 1, 0),
            (128, 1, MAX_P_COST + 1),
            (u32::MAX, u32::MAX, u32::MAX),
        ] {
            let mut crafted = file.clone();
            crafted[M_COST_AT..SALT_AT].copy_from_slice(&le_params(m, t, p));
            let started = Instant::now();
            assert_eq!(
                open(PASSPHRASE, &crafted).unwrap_err(),
                validation(DAMAGED),
                "m={m} t={t} p={p}"
            );
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "m={m} t={t} p={p}"
            );
            let params = KdfParams {
                m_cost_kib: m,
                t_cost: t,
                p_cost: p,
            };
            assert_eq!(
                seal_with(PASSPHRASE, PLAINTEXT, params).unwrap_err(),
                validation("setup file key parameters are out of range")
            );
        }
        let max = KdfParams {
            m_cost_kib: MAX_M_COST_KIB,
            t_cost: MAX_T_COST,
            p_cost: MAX_P_COST,
        };
        assert!(max.within_caps());
        assert!(
            KdfParams {
                m_cost_kib: 8,
                ..FAST
            }
            .within_caps()
        );
        assert!(KdfParams::EXPORT.within_caps());
    }

    #[test]
    fn unknown_ids_and_versions() {
        let file = sealed();
        for (at, value) in [(KDF_AT, 2), (KDF_AT, 0), (AEAD_AT, 2), (AEAD_AT, 0)] {
            let mut crafted = file.clone();
            crafted[at] = value;
            assert_eq!(open(PASSPHRASE, &crafted).unwrap_err(), validation(DAMAGED));
        }
        let mut old = file.clone();
        old[VERSION_AT..KDF_AT].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(open(PASSPHRASE, &old).unwrap_err(), validation(DAMAGED));
        // A newer format may have another header, so its length doesn't matter.
        assert_eq!(
            open(PASSPHRASE, b"UVMSETUP\x02\x00").unwrap_err(),
            validation("setup file version 2 is newer than this app supports")
        );
    }

    #[test]
    fn magic_sniffing() {
        assert!(looks_like_setup_file(&sealed()));
        assert!(looks_like_setup_file(b"UVMSETUP"));
        for other in [
            &b""[..],
            b"UVMSETU",
            b"uvmsetup\x01\x00",
            br#"{"format":"unified-vms-setup"}"#,
            b"\x00UVMSETUP",
        ] {
            assert!(!looks_like_setup_file(other), "{other:?}");
            assert_eq!(
                open(PASSPHRASE, other).unwrap_err(),
                validation("not a Unified VMS setup file")
            );
        }
    }

    #[test]
    fn canonical_form() {
        let canonical = "ABCDE-FGHJK-MNPQR-STVWX-YZ012";
        for typed in [
            canonical,
            "  abcde-fghjk-mnpqr-stvwx-yz012\n",
            "abcdefghjkmnpqrstvwxyz012",
            "ABCDE FGHJK MNPQR STVWX YZ012",
            "abcde - fghjk mnpqr-stvwx yz012",
            "AbCdE-fGhJk-MnPqR-sTvWx-Yz0I2",
        ] {
            assert_eq!(canonical_passphrase(typed), canonical, "{typed:?}");
        }
        assert_eq!(
            canonical_passphrase("oooo0-iiiii-lllll-11111-22222"),
            "00000-11111-11111-11111-22222"
        );
        for kept in [
            "correct horse battery staple!",
            "correct horse battery stapler",
            "ABCDE-FGHJK-MNPQR-STVWX-YZ01",
            "ABCDE-FGHJK-MNPQR-STVWX-YZ0123",
            "ABCDE-FGHJK-MNPQR-STVWX-YZ01U",
            "ABCDE_FGHJK_MNPQR_STVWX_YZ012",
            "ÀBCDE-FGHJK-MNPQR-STVWX-YZ012",
        ] {
            assert_eq!(canonical_passphrase(kept), kept, "{kept:?}");
        }
        assert_eq!(canonical_passphrase("  spaced out  "), "spaced out");
        // Any 25 letters and digits other than U count, so this phrase ignores letter case.
        assert_eq!(
            canonical_passphrase("Correct Horse Battery Staple"),
            "C0RRE-CTH0R-SEBAT-TERYS-TAP1E"
        );
        for typed in ["abcdefghjkmnpqrstvwxyz012", "correct horse battery staple!"] {
            let once = canonical_passphrase(typed);
            assert_eq!(canonical_passphrase(&once), once);
        }
    }

    #[test]
    fn files_open_with_any_spelling_of_a_generated_passphrase() {
        let passphrase = generate_passphrase().unwrap();
        let file = seal_with(&passphrase.to_lowercase(), PLAINTEXT, FAST).unwrap();
        let retyped = passphrase.replace('-', " ");
        assert_eq!(open(&retyped, &file).unwrap().as_slice(), PLAINTEXT);
        assert_eq!(open(&passphrase, &file).unwrap().as_slice(), PLAINTEXT);
    }

    #[test]
    fn generated_passphrases() {
        let a = generate_passphrase().unwrap();
        let b = generate_passphrase().unwrap();
        assert_ne!(a, b);
        for passphrase in [a, b] {
            assert_eq!(passphrase.len(), PASSPHRASE_LEN);
            assert_eq!(PASSPHRASE_LEN, 29);
            for (i, c) in passphrase.chars().enumerate() {
                if i % 6 == 5 {
                    assert_eq!(c, '-', "{passphrase}");
                } else {
                    assert!(CROCKFORD.contains(&(c as u8)), "{passphrase}");
                }
            }
            assert_eq!(canonical_passphrase(&passphrase), passphrase);
            validate_setup_passphrase(&passphrase).unwrap();
        }
    }

    #[test]
    fn passphrase_policy() {
        for good in [
            "correct horse battery staple",
            "0123456789abcdef",
            "~!@#$%^&*()_+{}|",
            &"x".repeat(256),
        ] {
            validate_setup_passphrase(good).unwrap();
        }
        assert_eq!(
            validate_setup_passphrase("0123456789abcde").unwrap_err(),
            validation("passphrase must be at least 16 characters")
        );
        assert_eq!(
            validate_setup_passphrase(&"x".repeat(257)).unwrap_err(),
            validation("passphrase is too long")
        );
        for bad in [
            "kata sandi rahasia é",
            "correct horse battery\tstaple",
            "correct horse battery staple\n",
            "correct\u{0}horse battery staple",
            "correct horse battery staple\u{A0}",
        ] {
            assert_eq!(
                validate_setup_passphrase(bad).unwrap_err(),
                validation(
                    "passphrase may only contain ASCII letters, digits, punctuation and spaces"
                ),
                "{bad:?}"
            );
        }
        assert!(seal_with("too short", PLAINTEXT, FAST).is_err());
    }
}
