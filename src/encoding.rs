//! Base64 in the four RFC 4648 forms: standard or URL-safe alphabet, padded or
//! unpadded.
//!
//! Decoding is strict for the chosen form: a padded codec requires canonical
//! padding, an unpadded codec rejects any `=`, and non-zero trailing bits are
//! rejected. Whitespace is never skipped. The backend is private.

use base64::Engine as _;
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Form {
    Standard,
    StandardNoPad,
    UrlSafe,
    UrlSafeNoPad,
}

/// A base64 codec. Use one of the four associated constants.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Base64(Form);

impl Base64 {
    /// Standard alphabet (`+`, `/`) with `=` padding.
    pub const STANDARD: Self = Self(Form::Standard);
    /// Standard alphabet without padding.
    pub const STANDARD_NO_PAD: Self = Self(Form::StandardNoPad);
    /// URL- and filename-safe alphabet (`-`, `_`) with `=` padding.
    pub const URL_SAFE: Self = Self(Form::UrlSafe);
    /// URL-safe alphabet without padding (JWT, PKCE and similar tokens).
    pub const URL_SAFE_NO_PAD: Self = Self(Form::UrlSafeNoPad);

    fn engine(self) -> &'static base64::engine::GeneralPurpose {
        use base64::engine::general_purpose as gp;
        match self.0 {
            Form::Standard => &gp::STANDARD,
            Form::StandardNoPad => &gp::STANDARD_NO_PAD,
            Form::UrlSafe => &gp::URL_SAFE,
            Form::UrlSafeNoPad => &gp::URL_SAFE_NO_PAD,
        }
    }

    /// Encode `input` into a new string.
    pub fn encode(self, input: impl AsRef<[u8]>) -> String {
        self.engine().encode(input)
    }

    /// Append the encoding of `input` to `output`.
    pub fn encode_to_string(self, input: impl AsRef<[u8]>, output: &mut String) {
        self.engine().encode_string(input, output);
    }

    /// Decode `input` into new bytes.
    ///
    /// # Errors
    /// Returns a [`Base64DecodeError`] describing the first invalid input.
    pub fn decode(self, input: impl AsRef<[u8]>) -> Result<Vec<u8>, Base64DecodeError> {
        self.engine()
            .decode(input)
            .map_err(Base64DecodeError::from_backend)
    }

    /// Append the decoding of `input` to `output`. On error `output` may hold
    /// a partial decoding; discard it.
    ///
    /// # Errors
    /// Returns a [`Base64DecodeError`] describing the first invalid input.
    pub fn decode_to_vec(
        self,
        input: impl AsRef<[u8]>,
        output: &mut Vec<u8>,
    ) -> Result<(), Base64DecodeError> {
        self.engine()
            .decode_vec(input, output)
            .map_err(Base64DecodeError::from_backend)
    }
}

/// Why a base64 input was rejected. Offsets index the input bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Base64DecodeError {
    /// A byte outside the alphabet, or misplaced padding.
    InvalidByte { offset: usize, byte: u8 },
    /// The number of symbols cannot encode whole bytes.
    InvalidLength { length: usize },
    /// The final symbol carries non-zero bits that would be discarded.
    InvalidLastSymbol { offset: usize, byte: u8 },
    /// Padding is missing, superfluous or malformed for this codec.
    InvalidPadding,
}

impl Base64DecodeError {
    fn from_backend(error: base64::DecodeError) -> Self {
        match error {
            base64::DecodeError::InvalidByte(offset, byte) => Self::InvalidByte { offset, byte },
            base64::DecodeError::InvalidLength(length) => Self::InvalidLength { length },
            base64::DecodeError::InvalidLastSymbol { offset, symbol, .. } => {
                Self::InvalidLastSymbol {
                    offset,
                    byte: symbol,
                }
            }
            base64::DecodeError::InvalidPadding => Self::InvalidPadding,
        }
    }
}

impl fmt::Display for Base64DecodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidByte { offset, byte } => {
                write!(
                    formatter,
                    "invalid base64 byte {byte:#04x} at offset {offset}"
                )
            }
            Self::InvalidLength { length } => {
                write!(formatter, "invalid base64 length of {length} symbols")
            }
            Self::InvalidLastSymbol { offset, byte } => {
                write!(
                    formatter,
                    "invalid base64 final symbol {byte:#04x} at offset {offset}"
                )
            }
            Self::InvalidPadding => formatter.write_str("invalid base64 padding"),
        }
    }
}

impl std::error::Error for Base64DecodeError {}
