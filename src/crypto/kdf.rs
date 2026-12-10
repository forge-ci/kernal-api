//! HKDF-SHA256 (RFC 5869).

use super::CryptoError;
use crypto_sha2::Sha256;
use std::fmt;

/// Largest output one HKDF-SHA256 expansion can produce (255 * 32 bytes).
pub const HKDF_SHA256_MAX_OUTPUT: usize = 255 * 32;

/// Extract a key from `ikm` with `salt`, then expand it under `info` to fill
/// `out` completely. An empty `salt` is the RFC's "not provided" salt.
///
/// # Errors
/// [`CryptoError::InvalidLength`] when `out` is longer than
/// [`HKDF_SHA256_MAX_OUTPUT`]; `out` is left unchanged.
pub fn hkdf_sha256(
    salt: &[u8],
    ikm: &[u8],
    info: &[u8],
    out: &mut [u8],
) -> Result<(), CryptoError> {
    HkdfSha256::new(salt, ikm).expand(info, out)
}

/// An extracted HKDF-SHA256 pseudorandom key, for several expansions from one
/// extraction (for example one key per direction). The key is wiped on drop
/// and `Debug` is redacted.
#[derive(Clone)]
pub struct HkdfSha256(hkdf::Hkdf<Sha256>);

impl HkdfSha256 {
    /// Run HKDF-Extract over `ikm` with `salt` (empty means "not provided").
    pub fn new(salt: &[u8], ikm: &[u8]) -> Self {
        Self(hkdf::Hkdf::new(Some(salt), ikm))
    }

    /// Run HKDF-Expand under `info`, filling `out` completely.
    ///
    /// # Errors
    /// [`CryptoError::InvalidLength`] when `out` is longer than
    /// [`HKDF_SHA256_MAX_OUTPUT`].
    pub fn expand(&self, info: &[u8], out: &mut [u8]) -> Result<(), CryptoError> {
        if out.len() > HKDF_SHA256_MAX_OUTPUT {
            return Err(CryptoError::InvalidLength);
        }
        self.0
            .expand(info, out)
            .map_err(|_| CryptoError::InvalidLength)
    }
}

impl fmt::Debug for HkdfSha256 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("HkdfSha256([REDACTED])")
    }
}
