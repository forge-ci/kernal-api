//! Typed HTTP client failures. Every error the client returns is an
//! `io::Error` whose payload is the private [`HttpError`], so callers recover
//! the failure class with [`ErrorKind::of`] instead of parsing messages.

use std::error::Error as StdError;
use std::fmt;
use std::io;

type BoxError = Box<dyn StdError + Send + Sync>;

/// Why an HTTP operation failed. Recover it from a returned `io::Error` with
/// [`ErrorKind::of`]; the `io::ErrorKind` stays as documented on each variant.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// The request or client configuration was rejected before any lookup or
    /// connection (URL, headers, body, limits). `io::ErrorKind::InvalidData`,
    /// or `Unsupported` for an option the compiled backend lacks.
    InvalidRequest,
    /// Host name resolution failed. Nothing was sent. `io::ErrorKind::Other`.
    Dns,
    /// TCP connection establishment failed. Nothing was sent.
    /// `io::ErrorKind::Other`.
    Connect,
    /// The TLS handshake or certificate verification failed. Nothing was
    /// sent. `io::ErrorKind::Other`.
    Tls,
    /// DNS, TCP and TLS setup did not finish within `Limits::connect_timeout`
    /// (or the total deadline ran out first). Nothing was sent.
    /// `io::ErrorKind::TimedOut`.
    ConnectTimeout,
    /// The response head or body missed the read or total deadline. The
    /// request may have been processed. `io::ErrorKind::TimedOut`.
    Timeout,
    /// The client's [`CancelToken`](super::CancelToken) was cancelled. The
    /// request may have been sent. `io::ErrorKind::ConnectionAborted`.
    Cancelled,
    /// The response broke a limit or the redirect policy, or a body read
    /// followed an earlier failure. `io::ErrorKind::InvalidData`.
    InvalidResponse,
    /// The connection failed or the peer broke the protocol after the request
    /// may have been written. `io::ErrorKind::Other`.
    Protocol,
}

impl ErrorKind {
    /// The class of an error returned by this module, or `None` for an error
    /// from elsewhere (including `WouldBlock` from a nested blocking call).
    pub fn of(error: &io::Error) -> Option<Self> {
        error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<HttpError>())
            .map(|inner| inner.kind)
    }

    /// True when the failure happened before any request byte was written, so
    /// retrying cannot repeat a side effect.
    pub fn request_not_sent(self) -> bool {
        matches!(
            self,
            Self::InvalidRequest | Self::Dns | Self::Connect | Self::Tls | Self::ConnectTimeout
        )
    }

    fn io_kind(self) -> io::ErrorKind {
        match self {
            Self::InvalidRequest | Self::InvalidResponse => io::ErrorKind::InvalidData,
            Self::ConnectTimeout | Self::Timeout => io::ErrorKind::TimedOut,
            Self::Cancelled => io::ErrorKind::ConnectionAborted,
            Self::Dns | Self::Connect | Self::Tls | Self::Protocol => io::ErrorKind::Other,
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid HTTP request",
            Self::Dns => "HTTP DNS lookup failed",
            Self::Connect => "HTTP connect failed",
            Self::Tls => "HTTP TLS handshake failed",
            Self::ConnectTimeout => "HTTP connect timed out",
            Self::Timeout => "HTTP request timed out",
            Self::Cancelled => "HTTP request cancelled",
            Self::InvalidResponse => "invalid HTTP response",
            Self::Protocol => "HTTP transport failed",
        }
    }
}

/// Facade-owned error payload. Backend errors stay behind `source()` and
/// never carry the request URL.
pub(super) struct HttpError {
    kind: ErrorKind,
    message: &'static str,
    source: Option<BoxError>,
}

impl fmt::Debug for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpError")
            .field("kind", &self.kind)
            .field("message", &self.message)
            .field("source", &self.source)
            .finish()
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.source {
            Some(source) => write!(f, "{}: {source}", self.message),
            None => f.write_str(self.message),
        }
    }
}

impl StdError for HttpError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn StdError + 'static))
    }
}

/// A classified error with a specific message and no backend source.
pub(super) fn error(kind: ErrorKind, message: &'static str) -> io::Error {
    io::Error::new(
        kind.io_kind(),
        HttpError {
            kind,
            message,
            source: None,
        },
    )
}

/// `InvalidRequest` with `io::ErrorKind::Unsupported`, for an option the
/// compiled backend lacks.
#[cfg(all(
    feature = "http-client-rustls",
    not(feature = "http-client-platform-roots"),
    not(feature = "http-client")
))]
pub(super) fn unsupported(message: &'static str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        HttpError {
            kind: ErrorKind::InvalidRequest,
            message,
            source: None,
        },
    )
}

/// Wrap a backend error. A class already tagged deeper in its source chain
/// (for example DNS under the connector's error) wins over `fallback`.
pub(super) fn classify(fallback: ErrorKind, source: impl Into<BoxError>) -> io::Error {
    let source = source.into();
    let kind = find_kind(&*source).unwrap_or(fallback);
    io::Error::new(
        kind.io_kind(),
        HttpError {
            kind,
            message: kind.message(),
            source: Some(source),
        },
    )
}

/// The outermost class tagged anywhere in an error's source chain. Looks
/// inside `io::Error` payloads, which `source()` itself skips.
pub(super) fn find_kind(mut error: &(dyn StdError + 'static)) -> Option<ErrorKind> {
    loop {
        if let Some(tagged) = error.downcast_ref::<HttpError>() {
            return Some(tagged.kind);
        }
        // `io::Error::source` skips its own payload, so step into it.
        error = match error
            .downcast_ref::<io::Error>()
            .and_then(io::Error::get_ref)
        {
            Some(payload) => payload as &(dyn StdError + 'static),
            None => error.source()?,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_survive_wrapping_and_map_to_documented_io_kinds() {
        let dns = error(ErrorKind::Dns, "lookup");
        let wrapped = classify(ErrorKind::Connect, io::Error::other(dns));
        assert_eq!(ErrorKind::of(&wrapped), Some(ErrorKind::Dns));
        assert_eq!(wrapped.kind(), io::ErrorKind::Other);
        let plain = classify(ErrorKind::Tls, io::Error::other("handshake"));
        assert_eq!(ErrorKind::of(&plain), Some(ErrorKind::Tls));
        assert!(plain.to_string().starts_with("HTTP TLS handshake failed: "));
        assert_eq!(
            error(ErrorKind::Cancelled, "x").kind(),
            io::ErrorKind::ConnectionAborted
        );
        assert_eq!(
            error(ErrorKind::ConnectTimeout, "x").kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(ErrorKind::of(&io::Error::other("foreign")), None);
        assert!(ErrorKind::Tls.request_not_sent());
        assert!(!ErrorKind::Protocol.request_not_sent());
        assert!(!ErrorKind::Cancelled.request_not_sent());
    }
}
