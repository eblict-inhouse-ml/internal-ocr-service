//! Machine-client secrets: generation and AES-256-GCM at rest (design D4).
//!
//! The server must recover the secret to verify HMACs, so it is encrypted
//! under `APP_MASTER_KEY` with a random 96-bit nonce per row. The client's row
//! ID is bound in as associated data, so a ciphertext copied to another row
//! does not decrypt. `key_version` allows re-encryption under a new key.

use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::{rngs::OsRng, RngCore};
use secrecy::{ExposeSecret as _, SecretString};
use uuid::Uuid;

use crate::config::MasterKey;

/// Key version written today.
pub const CURRENT_KEY_VERSION: i32 = 1;

/// Random bytes in a generated secret (256 bits).
const SECRET_BYTES: usize = 32;

#[derive(Debug, thiserror::Error)]
#[error("secret cannot be decrypted")]
pub struct DecryptError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    pub ciphertext: Vec<u8>,
    pub nonce: [u8; 12],
    pub key_version: i32,
}

/// A new 256-bit secret, base64url without padding (43 characters).
pub fn generate() -> SecretString {
    let mut bytes = [0u8; SECRET_BYTES];
    OsRng.fill_bytes(&mut bytes);
    SecretString::from(URL_SAFE_NO_PAD.encode(bytes))
}

fn cipher(key: &MasterKey) -> Aes256Gcm {
    Aes256Gcm::new(key.expose().into())
}

/// Encrypts `secret` for the client row `client`.
pub fn seal(key: &MasterKey, client: Uuid, secret: &SecretString) -> Sealed {
    let mut nonce = [0u8; 12];
    OsRng.fill_bytes(&mut nonce);
    let ciphertext = cipher(key)
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: secret.expose_secret().as_bytes(),
                aad: client.as_bytes(),
            },
        )
        .expect("AES-GCM encryption of a short message cannot fail");
    Sealed {
        ciphertext,
        nonce,
        key_version: CURRENT_KEY_VERSION,
    }
}

/// Decrypts a stored secret; fails for a wrong key, a different client row, or tampering.
pub fn open(
    key: &MasterKey,
    client: Uuid,
    ciphertext: &[u8],
    nonce: &[u8],
) -> Result<SecretString, DecryptError> {
    if nonce.len() != 12 {
        return Err(DecryptError);
    }
    let plain = cipher(key)
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad: client.as_bytes(),
            },
        )
        .map_err(|_| DecryptError)?;
    String::from_utf8(plain)
        .map(SecretString::from)
        .map_err(|_| DecryptError)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(b: u8) -> MasterKey {
        MasterKey::from_bytes([b; 32])
    }

    #[test]
    fn generated_secrets_are_256_bit_and_distinct() {
        let (a, b) = (generate(), generate());
        assert_ne!(a.expose_secret(), b.expose_secret());
        let raw = URL_SAFE_NO_PAD.decode(a.expose_secret()).unwrap();
        assert_eq!(raw.len(), 32);
    }

    #[test]
    fn round_trip() {
        let (k, client, secret) = (key(7), Uuid::now_v7(), generate());
        let sealed = seal(&k, client, &secret);
        let opened = open(&k, client, &sealed.ciphertext, &sealed.nonce).unwrap();
        assert_eq!(opened.expose_secret(), secret.expose_secret());
        assert_eq!(sealed.key_version, 1);
    }

    #[test]
    fn ciphertext_is_not_plaintext_and_nonces_differ() {
        let (k, client, secret) = (key(7), Uuid::now_v7(), generate());
        let (a, b) = (seal(&k, client, &secret), seal(&k, client, &secret));
        let plain = secret.expose_secret().as_bytes();
        assert_ne!(&a.ciphertext[..plain.len()], plain);
        assert!(!a.ciphertext.windows(plain.len()).any(|w| w == plain));
        assert_ne!(a.nonce, b.nonce);
        assert_ne!(a.ciphertext, b.ciphertext);
    }

    #[test]
    fn wrong_key_other_row_or_tampering_fails() {
        let (k, client, secret) = (key(7), Uuid::now_v7(), generate());
        let sealed = seal(&k, client, &secret);
        assert!(open(&key(8), client, &sealed.ciphertext, &sealed.nonce).is_err());
        assert!(open(&k, Uuid::now_v7(), &sealed.ciphertext, &sealed.nonce).is_err());
        let mut bad = sealed.ciphertext.clone();
        bad[0] ^= 1;
        assert!(open(&k, client, &bad, &sealed.nonce).is_err());
        assert!(open(&k, client, &sealed.ciphertext, &sealed.nonce[..11]).is_err());
    }
}
