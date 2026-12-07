use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{ARGON2ID_IDENT, Argon2, Params};
use vms_domain::{VmsError, VmsResult};

/// Highest Argon2 costs a password hash may ask for, so a crafted hash can't make a sign-in
/// allocate gigabytes or run for minutes.
const MAX_HASH_M_COST_KIB: u32 = 262_144;
const MAX_HASH_T_COST: u32 = 16;
const MAX_HASH_P_COST: u32 = 8;
const MIN_HASH_SALT_LEN: usize = 16;
const HASH_OUTPUT_LEN: usize = 32;

/// Minimum local-account password policy.
pub fn validate_password_policy(password: &str) -> VmsResult<()> {
    let len = password.chars().count();
    if len < 10 {
        return Err(VmsError::Validation(
            "password must be at least 10 characters".into(),
        ));
    }
    if len > 256 {
        return Err(VmsError::Validation("password is too long".into()));
    }
    let classes = [
        password.chars().any(|c| c.is_ascii_lowercase()),
        password.chars().any(|c| c.is_ascii_uppercase()),
        password.chars().any(|c| c.is_ascii_digit()),
        password.chars().any(|c| !c.is_ascii_alphanumeric()),
    ];
    if classes.iter().filter(|x| **x).count() < 3 {
        return Err(VmsError::Validation(
            "password needs three of: lowercase, uppercase, digit, symbol".into(),
        ));
    }
    Ok(())
}

/// Argon2id PHC hash with a random salt.
pub fn hash_password(password: &str) -> VmsResult<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| VmsError::Internal(format!("password hashing failed: {e}")))
}

/// Constant-time verification. Hashes that fail [`check_password_hash`] verify as false
/// without running Argon2.
pub fn verify_password(password: &str, hash: &str) -> bool {
    supported_hash(hash).is_some_and(|h| {
        Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}

/// Checks a password hash from outside this computer (a setup file) against the rules
/// [`verify_password`] applies: a PHC string for Argon2id v=19 with m ≤ 262144 KiB, t ≤ 16,
/// 1 ≤ p ≤ 8, a salt of at least 16 bytes and a 32-byte output.
pub fn check_password_hash(hash: &str) -> VmsResult<()> {
    supported_hash(hash).map(|_| ()).ok_or_else(|| {
        VmsError::Validation("password hash is not a supported Argon2id hash".into())
    })
}

/// The parsed hash when it is one this app verifies.
fn supported_hash(hash: &str) -> Option<PasswordHash<'_>> {
    let parsed = PasswordHash::new(hash).ok()?;
    if parsed.algorithm != ARGON2ID_IDENT || parsed.version != Some(0x13) {
        return None;
    }
    // Also enforces Argon2's own rules, such as m ≥ 8·p and t ≥ 1.
    let params = Params::try_from(&parsed).ok()?;
    if params.m_cost() > MAX_HASH_M_COST_KIB
        || params.t_cost() > MAX_HASH_T_COST
        || !(1..=MAX_HASH_P_COST).contains(&params.p_cost())
    {
        return None;
    }
    let mut salt = [0u8; 64];
    let salt_len = parsed.salt?.decode_b64(&mut salt).ok()?.len();
    if salt_len < MIN_HASH_SALT_LEN || parsed.hash?.len() != HASH_OUTPUT_LEN {
        return None;
    }
    Some(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use argon2::{Algorithm, Version};
    use std::time::{Duration, Instant};

    const PASSWORD: &str = "Correct-Horse-9";

    /// A real hash of `PASSWORD` with chosen settings.
    fn hash_with(algorithm: Algorithm, version: Version, params: Params, salt: &[u8]) -> String {
        let salt = SaltString::encode_b64(salt).unwrap();
        Argon2::new(algorithm, version, params)
            .hash_password(PASSWORD.as_bytes(), &salt)
            .unwrap()
            .to_string()
    }

    fn params(m: u32, t: u32, p: u32, len: usize) -> Params {
        Params::new(m, t, p, Some(len)).unwrap()
    }

    #[test]
    fn hash_and_verify() {
        let h = hash_password("Correct-Horse-9").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(!h.contains("Correct-Horse-9"));
        assert!(verify_password("Correct-Horse-9", &h));
        assert!(!verify_password("wrong", &h));
        assert!(!verify_password("x", "not-a-hash"));
        check_password_hash(&h).unwrap();
    }

    #[test]
    fn policy() {
        assert!(validate_password_policy("short1A").is_err());
        assert!(validate_password_policy("alllowercaseletters").is_err());
        validate_password_policy("Kantor-Pusat-2026").unwrap();
    }

    #[test]
    fn supported_hashes_within_the_caps_verify() {
        let salt = [7u8; 16];
        let h = hash_with(
            Algorithm::Argon2id,
            Version::V0x13,
            params(64, 3, 2, 32),
            &salt,
        );
        check_password_hash(&h).unwrap();
        assert!(verify_password(PASSWORD, &h));
        assert!(!verify_password("Correct-Horse-8", &h));
    }

    #[test]
    fn hashes_outside_the_rules_are_refused_even_with_the_right_password() {
        let salt = [7u8; 16];
        for h in [
            hash_with(
                Algorithm::Argon2i,
                Version::V0x13,
                params(64, 1, 1, 32),
                &salt,
            ),
            hash_with(
                Algorithm::Argon2d,
                Version::V0x13,
                params(64, 1, 1, 32),
                &salt,
            ),
            hash_with(
                Algorithm::Argon2id,
                Version::V0x10,
                params(64, 1, 1, 32),
                &salt,
            ),
            hash_with(
                Algorithm::Argon2id,
                Version::V0x13,
                params(64, 1, 1, 32),
                &[7; 8],
            ),
            hash_with(
                Algorithm::Argon2id,
                Version::V0x13,
                params(64, 1, 1, 16),
                &salt,
            ),
            hash_with(
                Algorithm::Argon2id,
                Version::V0x13,
                params(64, 1, 1, 64),
                &salt,
            ),
            hash_with(
                Algorithm::Argon2id,
                Version::V0x13,
                params(64, 17, 1, 32),
                &salt,
            ),
            hash_with(
                Algorithm::Argon2id,
                Version::V0x13,
                params(72, 1, 9, 32),
                &salt,
            ),
        ] {
            assert!(!verify_password(PASSWORD, &h), "{h}");
            assert_eq!(
                check_password_hash(&h).unwrap_err(),
                VmsError::Validation("password hash is not a supported Argon2id hash".into()),
                "{h}"
            );
        }
        let good = hash_with(
            Algorithm::Argon2id,
            Version::V0x13,
            params(64, 1, 1, 32),
            &salt,
        );
        for bad in [
            good.replacen("$v=19", "", 1),
            good.replacen("m=64,", "m=262145,", 1),
            good.replacen("m=64,", "m=7,", 1),
            good.replacen("t=1,", "t=0,", 1),
            good.replacen("p=1", "p=0", 1),
            good.replacen(",p=1", ",p=1,x=1", 1),
            good.rsplit_once('$').unwrap().0.to_string(),
            String::new(),
            "$argon2id$v=19$m=64,t=1,p=1".into(),
        ] {
            assert!(check_password_hash(&bad).is_err(), "{bad}");
            assert!(!verify_password(PASSWORD, &bad), "{bad}");
        }
        check_password_hash(&good.replacen("m=64,", "m=262144,", 1)).unwrap();
        check_password_hash(&good.replacen("t=1,", "t=16,", 1)).unwrap();
    }

    #[test]
    fn crafted_costs_are_refused_without_running_argon2() {
        let salt = [7u8; 16];
        let good = hash_with(
            Algorithm::Argon2id,
            Version::V0x13,
            params(64, 1, 1, 32),
            &salt,
        );
        for bad in [
            good.replacen("m=64,", "m=4194304,", 1),
            good.replacen("t=1,", "t=100000,", 1),
        ] {
            let started = Instant::now();
            assert!(!verify_password(PASSWORD, &bad), "{bad}");
            assert!(started.elapsed() < Duration::from_secs(1), "{bad}");
        }
    }
}
