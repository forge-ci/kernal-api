//! Signing, MAC, KDF, key agreement and AEAD primitives with
//! application-owned key storage.
//!
//! `crypto` selects Ed25519, HMAC-SHA-256 and Minisign. The additive
//! `crypto-kdf` (HKDF-SHA256), `crypto-x25519` (X25519) and `crypto-aead`
//! (ChaCha20-Poly1305) features add one module each (#669). No backend type
//! appears in a public signature. Applications own protocol design: nonce
//! schedules, key-separation labels, transcript binding and key storage.

#[cfg(feature = "crypto-aead")]
pub mod aead;
#[cfg(feature = "crypto")]
pub mod ed25519;
#[cfg(feature = "crypto")]
pub mod hmac;
#[cfg(feature = "crypto-kdf")]
pub mod kdf;
#[cfg(feature = "crypto")]
pub mod minisign;
#[cfg(feature = "crypto-x25519")]
pub mod x25519;

#[cfg(any(
    feature = "crypto-kdf",
    feature = "crypto-x25519",
    feature = "crypto-aead"
))]
mod error;
#[cfg(any(
    feature = "crypto-kdf",
    feature = "crypto-x25519",
    feature = "crypto-aead"
))]
pub use error::CryptoError;
