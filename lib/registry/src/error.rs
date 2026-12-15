use std::time::Duration;

use reqwest::StatusCode;

/// Errors of the Registry client.
///
/// Messages describe only the failure itself; the underlying error, if any,
/// is available through [`std::error::Error::source`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The Registry URL cannot be parsed.
    #[error("invalid registry URL")]
    InvalidUrl(#[source] url::ParseError),
    /// The Registry URL is relative: it has no scheme.
    #[error("missing URL scheme (expected http:// or https://)")]
    MissingScheme,
    /// The Registry URL scheme is neither `http` nor `https`.
    #[error("unsupported URL scheme: {0} (supported: http, https)")]
    UnsupportedScheme(String),
    /// An `https` Registry URL was given to a build without the `rustls` feature.
    #[error("https registry URLs require the `rustls` feature of bleriot-registry")]
    TlsUnavailable,
    /// The HTTP client cannot be built.
    #[error("failed to build the HTTP client")]
    HttpClient(#[source] reqwest::Error),
    /// The provider TTL is shorter than 2 ns, so its refresh interval (TTL / 2)
    /// would be zero.
    #[error("ttl must be at least 2 ns")]
    InvalidTtl,
    /// The TTL is longer than the Registry accepts: `i64::MAX` nanoseconds,
    /// about 292 years.
    #[error("ttl {0:?} is longer than the registry accepts")]
    TtlTooLarge(Duration),
    /// This client already provides the register.
    #[error("register {0:?} already has an active provider")]
    DuplicateProvider(String),
    /// The HTTP exchange failed (connection, I/O, or protocol error).
    #[error("request failed")]
    Request(#[source] reqwest::Error),
    /// The cancellation token fired before the request completed.
    #[error("request cancelled")]
    Cancelled,
    /// The Registry answered with an unexpected HTTP status.
    #[error("unexpected HTTP status: {0}")]
    Status(StatusCode),
    /// The change-request response is not the expected JSON document.
    #[error("invalid change-request response")]
    Decode(#[source] serde_json::Error),
}
