//! Failures of the `crypto-kdf`, `crypto-x25519` and `crypto-aead` primitives.

use std::fmt;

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
