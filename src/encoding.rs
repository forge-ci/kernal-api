//! Base64 encoding and decoding: standard padded by default, plus the
//! URL-safe and unpadded RFC 4648 forms through [`Base64Form`] (#669).
//!
//! Decoding is strict for the chosen form: a padded form requires canonical
//! padding, an unpadded form rejects `=`, non-zero trailing bits are
//! rejected, and whitespace is not skipped.

use base64::{engine::general_purpose::STANDARD, Engine as _};

/// Invalid standard Base64 input.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct Base64DecodeError(base64::DecodeError);

/// Encode bytes using the standard Base64 alphabet with padding.
pub fn base64_encode(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// Decode canonical padded Base64 using the standard alphabet.
///
/// # Errors
/// Returns an error for invalid characters, padding, or trailing bits.
pub fn base64_decode(text: &str) -> Result<Vec<u8>, Base64DecodeError> {
    STANDARD.decode(text).map_err(Base64DecodeError)
}

/// One of the four RFC 4648 Base64 forms.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Base64Form {
    /// Standard alphabet (`+`, `/`) with `=` padding, as [`base64_encode`].
    Standard,
    /// Standard alphabet without padding.
    StandardNoPad,
    /// URL- and filename-safe alphabet (`-`, `_`) with `=` padding.
    UrlSafe,
    /// URL-safe alphabet without padding (JWT, PKCE and similar tokens).
    UrlSafeNoPad,
}

impl Base64Form {
    fn engine(self) -> &'static base64::engine::GeneralPurpose {
        use base64::engine::general_purpose as gp;
        match self {
            Self::Standard => &STANDARD,
            Self::StandardNoPad => &gp::STANDARD_NO_PAD,
            Self::UrlSafe => &gp::URL_SAFE,
            Self::UrlSafeNoPad => &gp::URL_SAFE_NO_PAD,
        }
    }
}

/// Encode bytes in the chosen form.
pub fn base64_encode_with(form: Base64Form, bytes: &[u8]) -> String {
    form.engine().encode(bytes)
}

/// Decode text strictly in the chosen form.
///
/// # Errors
/// Returns an error for characters outside the form's alphabet, padding that
/// does not match the form, or non-zero trailing bits.
pub fn base64_decode_with(form: Base64Form, text: &str) -> Result<Vec<u8>, Base64DecodeError> {
    form.engine().decode(text).map_err(Base64DecodeError)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_base64_requires_canonical_padding() {
        assert_eq!(base64_encode(&[0xfb, 0xff]), "+/8=");
        assert_eq!(base64_decode("+/8=").unwrap(), [0xfb, 0xff]);
        assert!(base64_decode("+/8").is_err());
        assert!(base64_decode("-_8=").is_err());
        assert!(base64_decode("+/9=").is_err());
    }
}
