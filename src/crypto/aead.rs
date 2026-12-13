//! ChaCha20-Poly1305 AEAD (RFC 8439).

use super::CryptoError;
use crate::secret::SecretBytes;
use chacha20poly1305::aead::{Aead as _, KeyInit as _, Payload};
use std::fmt;

/// Key length in bytes.
pub const CHACHA20_POLY1305_KEY_LENGTH: usize = 32;
/// Nonce length in bytes.
pub const CHACHA20_POLY1305_NONCE_LENGTH: usize = 12;
/// Authentication tag length in bytes, appended to every ciphertext.
pub const CHACHA20_POLY1305_TAG_LENGTH: usize = 16;

/// A keyed ChaCha20-Poly1305 cipher for repeated seal/open calls. The key
/// schedule is wiped on drop and `Debug` is redacted.
///
/// A nonce must never repeat under one key; the caller owns the nonce
/// schedule (typically a per-direction counter).
pub struct ChaCha20Poly1305(chacha20poly1305::ChaCha20Poly1305);

impl ChaCha20Poly1305 {
    /// Key a cipher. The caller should wipe its copy of `key`.
    pub fn new(key: &[u8; CHACHA20_POLY1305_KEY_LENGTH]) -> Self {
        Self(chacha20poly1305::ChaCha20Poly1305::new(&(*key).into()))
    }

    /// Encrypt `plaintext` and authenticate it with `aad`, returning
    /// `ciphertext || tag`.
    ///
    /// # Errors
    /// [`CryptoError::InvalidLength`] when the input exceeds the RFC 8439
    /// limit.
    pub fn seal(
        &self,
        nonce: &[u8; CHACHA20_POLY1305_NONCE_LENGTH],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        self.0
            .encrypt(
                &(*nonce).into(),
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| CryptoError::InvalidLength)
    }

    /// Verify and decrypt `ciphertext || tag` with `aad`. Nothing is returned
    /// unless the tag authenticates.
    ///
    /// # Errors
    /// [`CryptoError::AuthenticationFailed`] for a wrong key, nonce, AAD,
    /// tag or a truncated or altered ciphertext.
    pub fn open(
        &self,
        nonce: &[u8; CHACHA20_POLY1305_NONCE_LENGTH],
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<SecretBytes, CryptoError> {
        if ciphertext.len() < CHACHA20_POLY1305_TAG_LENGTH {
            return Err(CryptoError::AuthenticationFailed);
        }
        self.0
            .decrypt(
                &(*nonce).into(),
                Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map(SecretBytes::new)
            .map_err(|_| CryptoError::AuthenticationFailed)
    }
}

impl fmt::Debug for ChaCha20Poly1305 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ChaCha20Poly1305([REDACTED])")
    }
}

/// One-shot [`ChaCha20Poly1305::seal`].
///
/// # Errors
/// As [`ChaCha20Poly1305::seal`].
pub fn chacha20poly1305_seal(
    key: &[u8; CHACHA20_POLY1305_KEY_LENGTH],
    nonce: &[u8; CHACHA20_POLY1305_NONCE_LENGTH],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    ChaCha20Poly1305::new(key).seal(nonce, aad, plaintext)
}

/// One-shot [`ChaCha20Poly1305::open`].
///
/// # Errors
/// As [`ChaCha20Poly1305::open`].
pub fn chacha20poly1305_open(
    key: &[u8; CHACHA20_POLY1305_KEY_LENGTH],
    nonce: &[u8; CHACHA20_POLY1305_NONCE_LENGTH],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<SecretBytes, CryptoError> {
    ChaCha20Poly1305::new(key).open(nonce, aad, ciphertext)
}
