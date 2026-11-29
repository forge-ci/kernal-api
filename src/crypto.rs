//! Blessed cryptographic primitives with private backends (#669).
//!
//! Each primitive is its own opt-in feature: `crypto-mac` (HMAC-SHA256),
//! `crypto-kdf` (HKDF-SHA256), `crypto-x25519` (X25519 Diffie-Hellman) and
//! `crypto-aead` (ChaCha20-Poly1305). Every public type is owned by this
//! facade; no backend type, trait or error appears in a signature, so the
//! implementations can be replaced without changing a client. Applications own
//! protocol design: nonce schedules, key separation labels, transcript
//! binding and key storage.

use std::fmt;

#[cfg(feature = "crypto-aead")]
mod aead;
#[cfg(feature = "crypto-kdf")]
mod kdf;
#[cfg(feature = "crypto-mac")]
mod mac;
#[cfg(feature = "crypto-x25519")]
mod x25519;

#[cfg(feature = "crypto-aead")]
pub use aead::{
    chacha20poly1305_open, chacha20poly1305_seal, ChaCha20Poly1305, CHACHA20_POLY1305_KEY_LENGTH,
    CHACHA20_POLY1305_NONCE_LENGTH, CHACHA20_POLY1305_TAG_LENGTH,
};
#[cfg(feature = "crypto-kdf")]
pub use kdf::{hkdf_sha256, HkdfSha256, HKDF_SHA256_MAX_OUTPUT};
#[cfg(feature = "crypto-mac")]
pub use mac::{hmac_sha256, hmac_sha256_verify, HmacSha256, HMAC_SHA256_LENGTH};
#[cfg(feature = "crypto-x25519")]
pub use x25519::{
    X25519EphemeralSecret, X25519PublicKey, X25519SharedSecret, X25519StaticSecret,
    X25519_KEY_LENGTH,
};

/// Semantic failures. Messages never include key, plaintext or tag bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum CryptoError {
    /// An input or requested output length is outside the primitive's limit.
    InvalidLength,
    /// An AEAD ciphertext, tag or associated data failed authentication.
    AuthenticationFailed,
    /// The peer's X25519 public key is a low-order point, so the shared
    /// secret would be all zeroes and carry no contribution from us.
    NonContributory,
    /// Operating-system entropy was unavailable for key generation.
    EntropyUnavailable,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidLength => "cryptographic input or output length is out of range",
            Self::AuthenticationFailed => "authenticated decryption failed",
            Self::NonContributory => "peer X25519 public key is a low-order point",
            Self::EntropyUnavailable => "operating-system entropy unavailable",
        })
    }
}

impl std::error::Error for CryptoError {}
