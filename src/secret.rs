//! Secret containers that zeroize on drop and redact `Debug`.
//!
//! The private backend volatile-writes zeroes over the whole allocation when a
//! value is dropped, so a secret does not outlive its owner in freed memory.
//! Moving a container moves the allocation, not the bytes; copying the bytes
//! out (for example with `to_vec`) creates an ordinary, unprotected copy that
//! the caller then owns.

use std::fmt;
use zeroize::Zeroize as _;

/// Owned secret bytes: zeroized on drop, redacted in `Debug`.
///
/// There is deliberately no `Display`, `PartialEq` or `Hash`: comparing a
/// secret should use a constant-time primitive such as
/// `crypto::hmac_sha256_verify`.
#[derive(Clone, Default)]
pub struct SecretBytes(Vec<u8>);

impl SecretBytes {
    /// Take ownership of `bytes`; the allocation is wiped when dropped.
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// Copy `bytes` into a new secret. The caller still owns (and should wipe)
    /// the source.
    pub fn from_slice(bytes: &[u8]) -> Self {
        Self(bytes.to_vec())
    }

    /// A secret of `length` zero bytes, to be filled through
    /// [`as_mut_bytes`](Self::as_mut_bytes).
    pub fn zeroed(length: usize) -> Self {
        Self(vec![0; length])
    }

    /// Borrow the secret bytes.
    pub fn expose(&self) -> &[u8] {
        &self.0
    }

    /// Mutably borrow the secret bytes.
    pub fn as_mut_bytes(&mut self) -> &mut [u8] {
        &mut self.0
    }

    /// Number of secret bytes.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the secret is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<Vec<u8>> for SecretBytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self::new(bytes)
    }
}

impl From<SecretString> for SecretBytes {
    fn from(mut value: SecretString) -> Self {
        Self(std::mem::take(&mut value.0).into_bytes())
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "SecretBytes([REDACTED; {} bytes])", self.0.len())
    }
}

/// Owned secret UTF-8 text (a password, token or key line): zeroized on drop,
/// redacted in `Debug`.
#[derive(Clone, Default)]
pub struct SecretString(String);

impl SecretString {
    /// Take ownership of `text`; the allocation is wiped when dropped.
    pub fn new(text: String) -> Self {
        Self(text)
    }

    /// Borrow the secret text.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Mutably borrow the owned string, for example to read a line into it.
    /// Growing it may reallocate; the backend cannot wipe a buffer the
    /// `String` has already released, so reserve capacity first.
    pub fn as_mut_string(&mut self) -> &mut String {
        &mut self.0
    }

    /// Length in bytes.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the secret is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<String> for SecretString {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "SecretString([REDACTED; {} bytes])",
            self.0.len()
        )
    }
}

/// Overwrite `bytes` with zeroes in a way the optimizer may not elide.
pub fn wipe(bytes: &mut [u8]) {
    bytes.zeroize();
}

/// Overwrite a string's whole allocation with zeroes and clear it.
pub fn wipe_string(text: &mut String) {
    text.zeroize();
}

/// Overwrite a vector's whole allocation (including spare capacity) with
/// zeroes and clear it.
pub fn wipe_vec(bytes: &mut Vec<u8>) {
    bytes.zeroize();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_is_redacted() {
        let bytes = SecretBytes::from_slice(b"hunter2");
        assert_eq!(format!("{bytes:?}"), "SecretBytes([REDACTED; 7 bytes])");
        let text = SecretString::new("hunter2".into());
        assert_eq!(format!("{text:?}"), "SecretString([REDACTED; 7 bytes])");
        assert!(!format!("{:?}", SecretBytes::from(text)).contains("hunter2"));
    }

    #[test]
    fn wipe_clears() {
        let mut bytes = *b"abc";
        wipe(&mut bytes);
        assert_eq!(bytes, [0; 3]);
        let mut text = String::from("abc");
        wipe_string(&mut text);
        assert!(text.is_empty());
    }
}
