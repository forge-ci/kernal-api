//! HMAC-SHA-256 signing and constant-time tag verification.

use ring::hmac;

/// A reusable HMAC-SHA-256 key.
#[derive(Clone)]
pub struct Sha256Key(hmac::Key);

impl Sha256Key {
    /// Prepare a key from caller-supplied secret bytes.
    pub fn new(secret: &[u8]) -> Self {
        Self(hmac::Key::new(hmac::HMAC_SHA256, secret))
    }

    /// Compute the full 32-byte authentication tag for a message.
    pub fn sign(&self, message: &[u8]) -> [u8; 32] {
        let mut tag = [0; 32];
        tag.copy_from_slice(hmac::sign(&self.0, message).as_ref());
        tag
    }

    /// Verify a full authentication tag using a constant-time comparison.
    pub fn verify(&self, message: &[u8], tag: &[u8; 32]) -> bool {
        hmac::verify(&self.0, message, tag).is_ok()
    }

    /// Start an incremental MAC under this key, for messages assembled from
    /// several parts (#669).
    pub fn context(&self) -> Sha256Context {
        Sha256Context(hmac::Context::with_key(&self.0))
    }
}

/// An incremental HMAC-SHA-256 computation started by [`Sha256Key::context`].
/// `Debug` is redacted.
#[derive(Clone)]
pub struct Sha256Context(hmac::Context);

impl Sha256Context {
    /// Absorb more message bytes.
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    /// Finish and return the full 32-byte tag.
    pub fn finalize(self) -> [u8; 32] {
        let mut tag = [0; 32];
        tag.copy_from_slice(self.0.sign().as_ref());
        tag
    }

    /// Finish and compare against a full tag in constant time.
    pub fn verify(self, tag: &[u8; 32]) -> bool {
        use subtle::ConstantTimeEq as _;
        bool::from(self.finalize().ct_eq(tag))
    }
}

impl std::fmt::Debug for Sha256Context {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Sha256Context([REDACTED])")
    }
}

#[cfg(test)]
mod tests {
    use super::Sha256Key;

    #[test]
    fn rfc4231_hmac_sha256() {
        let key = Sha256Key::new(&[0x0b; 20]);
        let tag = [
            0xb0, 0x34, 0x4c, 0x61, 0xd8, 0xdb, 0x38, 0x53, 0x5c, 0xa8, 0xaf, 0xce, 0xaf, 0x0b,
            0xf1, 0x2b, 0x88, 0x1d, 0xc2, 0x00, 0xc9, 0x83, 0x3d, 0xa7, 0x26, 0xe9, 0x37, 0x6c,
            0x2e, 0x32, 0xcf, 0xf7,
        ];
        assert_eq!(key.sign(b"Hi There"), tag);
        assert!(key.verify(b"Hi There", &tag));
        assert!(!key.verify(b"Bye", &tag));
    }
}
