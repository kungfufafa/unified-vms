use argon2::Argon2;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use vms_domain::{VmsError, VmsResult};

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

/// Constant-time verification; malformed hashes verify as false.
pub fn verify_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .map(|h| {
            Argon2::default()
                .verify_password(password.as_bytes(), &h)
                .is_ok()
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_and_verify() {
        let h = hash_password("Correct-Horse-9").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(!h.contains("Correct-Horse-9"));
        assert!(verify_password("Correct-Horse-9", &h));
        assert!(!verify_password("wrong", &h));
        assert!(!verify_password("x", "not-a-hash"));
    }

    #[test]
    fn policy() {
        assert!(validate_password_policy("short1A").is_err());
        assert!(validate_password_policy("alllowercaseletters").is_err());
        validate_password_policy("Kantor-Pusat-2026").unwrap();
    }
}
