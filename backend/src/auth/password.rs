//! Password hashing and policy (design D5, user-auth spec "Local accounts").
//!
//! Hashes are Argon2id PHC strings with a per-password random salt. Verifying
//! against an unknown or disabled account uses a precomputed dummy hash with
//! the same cost, so the time taken does not reveal which accounts exist.

use std::{collections::HashSet, sync::OnceLock};

use argon2::{
    password_hash::{
        rand_core::OsRng, PasswordHash, PasswordHasher as _, PasswordVerifier as _, SaltString,
    },
    Algorithm, Argon2, Params, Version,
};
use secrecy::{ExposeSecret as _, SecretString};

use crate::{
    config::PasswordConfig,
    error::{ApiError, ErrorCode},
};

pub const MIN_LENGTH: usize = 12;
/// Passwords longer than this are refused before hashing (a cheap-DoS guard).
pub const MAX_LENGTH: usize = 256;

static COMMON: &str = include_str!("common_passwords.txt");

fn common() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| COMMON.lines().collect())
}

/// Checks the policy: at least 12 characters and not a common password,
/// including a common password with digits or symbols appended.
pub fn check_policy(password: &str) -> Result<(), ApiError> {
    let weak = |why: &'static str| ApiError::new(ErrorCode::WeakPassword).with_message(why);
    let chars = password.chars().count();
    if chars < MIN_LENGTH {
        return Err(weak("The password must be at least 12 characters."));
    }
    if chars > MAX_LENGTH {
        return Err(weak("The password is too long."));
    }
    let lower = password.to_lowercase();
    let base =
        lower.trim_end_matches(|c: char| c.is_ascii_digit() || "!@#$%^&*()_+-=.,?".contains(c));
    let set = common();
    if set.contains(lower.as_str()) || (base.len() >= 4 && set.contains(base)) {
        return Err(weak("The password is too common."));
    }
    if lower
        .chars()
        .all(|c| c == lower.chars().next().unwrap_or(' '))
    {
        return Err(weak("The password is too simple."));
    }
    Ok(())
}

pub struct Passwords {
    argon: Argon2<'static>,
    dummy: OnceLock<String>,
}

impl Passwords {
    pub fn new(cfg: &PasswordConfig) -> anyhow::Result<Self> {
        let params = Params::new(cfg.memory_kib, cfg.time_cost, cfg.parallelism, None)
            .map_err(|e| anyhow::anyhow!("invalid ARGON2_* parameters: {e}"))?;
        Ok(Self {
            argon: Argon2::new(Algorithm::Argon2id, Version::V0x13, params),
            dummy: OnceLock::new(),
        })
    }

    /// Hashes without checking the policy (the caller does that).
    pub fn hash(&self, password: &SecretString) -> anyhow::Result<String> {
        let salt = SaltString::generate(&mut OsRng);
        self.argon
            .hash_password(password.expose_secret().as_bytes(), &salt)
            .map(|h| h.to_string())
            .map_err(|e| anyhow::anyhow!("cannot hash password: {e}"))
    }

    /// Verifies against `stored`, or against the dummy hash when `None`
    /// (always returning `false` then), taking the same time either way.
    pub fn verify(&self, password: &SecretString, stored: Option<&str>) -> bool {
        let dummy;
        let (hash, real) = match stored {
            Some(h) => (h, true),
            None => {
                dummy = self.dummy_hash();
                (dummy, false)
            }
        };
        let Ok(parsed) = PasswordHash::new(hash) else {
            return false;
        };
        let ok = self
            .argon
            .verify_password(password.expose_secret().as_bytes(), &parsed)
            .is_ok();
        ok && real
    }

    fn dummy_hash(&self) -> &str {
        self.dummy.get_or_init(|| {
            let junk = SecretString::from(format!("dummy-{}", uuid::Uuid::new_v4()));
            self.hash(&junk).unwrap_or_default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passwords() -> Passwords {
        Passwords::new(&PasswordConfig {
            memory_kib: 64,
            time_cost: 1,
            parallelism: 1,
        })
        .unwrap()
    }

    fn secret(s: &str) -> SecretString {
        SecretString::from(s.to_owned())
    }

    #[test]
    fn hash_is_argon2id_salted_and_verifies() {
        let p = passwords();
        let (a, b) = (
            p.hash(&secret("correct horse battery")).unwrap(),
            p.hash(&secret("correct horse battery")).unwrap(),
        );
        assert!(a.starts_with("$argon2id$v=19$m=64,t=1,p=1$"), "{a}");
        assert_ne!(a, b, "per-password salt");
        assert!(p.verify(&secret("correct horse battery"), Some(&a)));
        assert!(!p.verify(&secret("correct horse batterz"), Some(&a)));
        assert!(
            !p.verify(&secret("anything"), None),
            "unknown account never verifies"
        );
        assert!(!p.verify(&secret("anything"), Some("not a phc string")));
    }

    #[test]
    fn production_parameters_are_the_owasp_baseline() {
        let cfg = PasswordConfig {
            memory_kib: 19_456,
            time_cost: 2,
            parallelism: 1,
        };
        let hash = Passwords::new(&cfg)
            .unwrap()
            .hash(&secret("a-long-enough-password"))
            .unwrap();
        assert!(
            hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
            "{hash}"
        );
    }

    #[test]
    fn policy() {
        for weak in [
            "password1234",
            "Password1234",
            "PASSWORD123456!",
            "short-one",
            "11111111111111",
            "qwertyuiop12",
            "iloveyou2026!!",
        ] {
            let err = check_policy(weak).unwrap_err();
            assert_eq!(err.code(), ErrorCode::WeakPassword, "{weak}");
        }
        assert_eq!(
            check_policy(&"x".repeat(300)).unwrap_err().code(),
            ErrorCode::WeakPassword
        );
        for fine in [
            "correct horse battery staple",
            "Tr0ub4dor&3-and-more",
            "নিরাপদ-পাসওয়ার্ড-২০২৬",
        ] {
            assert!(check_policy(fine).is_ok(), "{fine}");
        }
    }
}
