//! X25519 Diffie-Hellman (RFC 7748).

use super::CryptoError;
use crate::secret::wipe;
use std::fmt;
use zeroize::Zeroize as _;

/// Length in bytes of X25519 public keys, secrets and shared secrets.
pub const X25519_KEY_LENGTH: usize = 32;

/// A peer's or our own X25519 public key (a Montgomery u-coordinate).
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub struct X25519PublicKey([u8; X25519_KEY_LENGTH]);

impl X25519PublicKey {
    /// Wrap 32 received bytes. Every 32-byte string is a valid encoding;
    /// low-order points are rejected later by `diffie_hellman`.
    pub const fn from_bytes(bytes: [u8; X25519_KEY_LENGTH]) -> Self {
        Self(bytes)
    }

    /// Borrow the 32-byte encoding.
    pub const fn as_bytes(&self) -> &[u8; X25519_KEY_LENGTH] {
        &self.0
    }

    /// Copy out the 32-byte encoding.
    pub const fn to_bytes(self) -> [u8; X25519_KEY_LENGTH] {
        self.0
    }
}

impl From<[u8; X25519_KEY_LENGTH]> for X25519PublicKey {
    fn from(bytes: [u8; X25519_KEY_LENGTH]) -> Self {
        Self(bytes)
    }
}

impl AsRef<[u8]> for X25519PublicKey {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for X25519PublicKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("X25519PublicKey(")?;
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        formatter.write_str(")")
    }
}

/// The 32-byte X25519 output. Zeroized on drop, redacted in `Debug`. Feed it
/// to a KDF (for example `hkdf_sha256`) rather than using it as a key.
pub struct X25519SharedSecret([u8; X25519_KEY_LENGTH]);

impl X25519SharedSecret {
    /// Borrow the raw shared secret.
    pub fn expose(&self) -> &[u8; X25519_KEY_LENGTH] {
        &self.0
    }
}

impl Drop for X25519SharedSecret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for X25519SharedSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("X25519SharedSecret([REDACTED])")
    }
}

fn random_secret() -> Result<x25519_dalek::StaticSecret, CryptoError> {
    let mut bytes = [0_u8; X25519_KEY_LENGTH];
    if getrandom::fill(&mut bytes).is_err() {
        return Err(CryptoError::EntropyUnavailable);
    }
    let secret = x25519_dalek::StaticSecret::from(bytes);
    wipe(&mut bytes);
    Ok(secret)
}

fn agree(
    secret: &x25519_dalek::StaticSecret,
    peer: &X25519PublicKey,
) -> Result<X25519SharedSecret, CryptoError> {
    let shared = secret.diffie_hellman(&x25519_dalek::PublicKey::from(peer.0));
    if !shared.was_contributory() {
        return Err(CryptoError::NonContributory);
    }
    Ok(X25519SharedSecret(shared.to_bytes()))
}

/// A long-lived X25519 secret that can be stored and reused. Zeroized on
/// drop, redacted in `Debug`, and not `Clone`.
pub struct X25519StaticSecret(x25519_dalek::StaticSecret);

impl X25519StaticSecret {
    /// Generate a secret from operating-system entropy.
    ///
    /// # Errors
    /// [`CryptoError::EntropyUnavailable`] when the OS cannot supply entropy.
    pub fn generate() -> Result<Self, CryptoError> {
        random_secret().map(Self)
    }

    /// Restore a stored secret. Clamping is applied during scalar
    /// multiplication, as RFC 7748 specifies; the caller should wipe `bytes`.
    pub fn from_bytes(bytes: [u8; X25519_KEY_LENGTH]) -> Self {
        Self(x25519_dalek::StaticSecret::from(bytes))
    }

    /// Borrow the stored secret bytes, for example to persist them.
    pub fn expose(&self) -> &[u8; X25519_KEY_LENGTH] {
        self.0.as_bytes()
    }

    /// The matching public key.
    pub fn public_key(&self) -> X25519PublicKey {
        X25519PublicKey(x25519_dalek::PublicKey::from(&self.0).to_bytes())
    }

    /// Compute the shared secret with `peer`.
    ///
    /// # Errors
    /// [`CryptoError::NonContributory`] when `peer` is a low-order point.
    pub fn diffie_hellman(
        &self,
        peer: &X25519PublicKey,
    ) -> Result<X25519SharedSecret, CryptoError> {
        agree(&self.0, peer)
    }
}

impl fmt::Debug for X25519StaticSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("X25519StaticSecret([REDACTED])")
    }
}

/// A single-use X25519 secret: `diffie_hellman` consumes it, so it cannot be
/// reused or persisted. Zeroized on drop, redacted in `Debug`.
pub struct X25519EphemeralSecret(x25519_dalek::StaticSecret);

impl X25519EphemeralSecret {
    /// Generate a secret from operating-system entropy.
    ///
    /// # Errors
    /// [`CryptoError::EntropyUnavailable`] when the OS cannot supply entropy.
    pub fn generate() -> Result<Self, CryptoError> {
        random_secret().map(Self)
    }

    /// The matching public key, to send to the peer.
    pub fn public_key(&self) -> X25519PublicKey {
        X25519PublicKey(x25519_dalek::PublicKey::from(&self.0).to_bytes())
    }

    /// Compute the shared secret with `peer`, consuming this secret.
    ///
    /// # Errors
    /// [`CryptoError::NonContributory`] when `peer` is a low-order point.
    pub fn diffie_hellman(self, peer: &X25519PublicKey) -> Result<X25519SharedSecret, CryptoError> {
        agree(&self.0, peer)
    }
}

impl fmt::Debug for X25519EphemeralSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("X25519EphemeralSecret([REDACTED])")
    }
}
