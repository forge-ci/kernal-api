//! HMAC-SHA256 (RFC 2104 / FIPS 198-1).

use crypto_sha2::Sha256;
use hmac::{KeyInit as _, Mac as _};
use std::fmt;

type Backend = hmac::Hmac<Sha256>;

/// Length in bytes of an HMAC-SHA256 tag.
pub const HMAC_SHA256_LENGTH: usize = 32;

fn keyed(key: &[u8]) -> Backend {
    // HMAC accepts any key length (long keys are hashed first).
    Backend::new_from_slice(key).unwrap_or_else(|_| unreachable!("HMAC accepts every key length"))
}

/// Compute the HMAC-SHA256 tag of `message` under `key`.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; HMAC_SHA256_LENGTH] {
    let mut mac = HmacSha256::new(key);
    mac.update(message);
    mac.finalize()
}

/// Check `tag` against the HMAC-SHA256 of `message` in constant time.
///
/// A `tag` of any length other than [`HMAC_SHA256_LENGTH`] is rejected.
/// Truncated tags are not accepted; compare a truncation explicitly if a
/// protocol requires one.
#[must_use]
pub fn hmac_sha256_verify(key: &[u8], message: &[u8], tag: &[u8]) -> bool {
    let mut mac = HmacSha256::new(key);
    mac.update(message);
    mac.verify(tag)
}

/// Incremental HMAC-SHA256. `Debug` is redacted; the keyed state is wiped
/// when dropped.
#[derive(Clone)]
pub struct HmacSha256(Backend);

impl HmacSha256 {
    /// Start a MAC under `key` (any length).
    pub fn new(key: &[u8]) -> Self {
        Self(keyed(key))
    }

    /// Absorb more message bytes.
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    /// Finish and return the tag.
    pub fn finalize(self) -> [u8; HMAC_SHA256_LENGTH] {
        self.0.finalize().into_bytes().into()
    }

    /// Finish and compare against `tag` in constant time; only a full
    /// 32-byte tag can match.
    #[must_use]
    pub fn verify(self, tag: &[u8]) -> bool {
        tag.len() == HMAC_SHA256_LENGTH && self.0.verify_slice(tag).is_ok()
    }
}

impl fmt::Debug for HmacSha256 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("HmacSha256([REDACTED])")
    }
}
