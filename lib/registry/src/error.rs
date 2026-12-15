use std::time::Duration;

/// Errors of the Registry client. Messages follow the Go client's wording.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Go's `net/url` parser rejects the registry URL.
    #[error("invalid registry URL: {0}")]
    InvalidUrl(String),
    /// The registry URL has no scheme.
    #[error("missing URL scheme (expected http:// or https://)")]
    MissingScheme,
    /// The registry URL scheme is neither `http` nor `https`.
    #[error("unsupported URL scheme: {0} (supported: http, https)")]
    UnsupportedScheme(String),
    /// An `https` registry URL was given to a build without the `rustls` feature.
    #[error("https registry URLs require the `rustls` feature of bleriot-registry")]
    TlsUnavailable,
    /// The provider TTL is below 2 ns, so its refresh interval (TTL / 2) would be zero.
    #[error("ttl must be positive")]
    InvalidTtl,
    /// The TTL exceeds the largest Go `time.Duration` (about 292 years).
    #[error("ttl {0:?} exceeds the maximum Registry duration")]
    TtlTooLarge(Duration),
    /// This client already provides the register.
    #[error("register {0:?} already has an active provider")]
    DuplicateProvider(String),
    /// The request body could not be encoded.
    #[error("failed to marshal request: {0}")]
    Marshal(String),
    /// The publication request could not be built from the registry URL.
    #[error("failed to create request: {0}")]
    CreateRequest(String),
    /// The change-request URL could not be built from the registry URL.
    #[error("invalid base URL: {0}")]
    InvalidBaseUrl(String),
    /// The HTTP exchange failed (connection, I/O, or protocol error).
    #[error("request failed: {0}")]
    Request(String),
    /// The cancellation token fired before the request completed.
    #[error("request cancelled")]
    Cancelled,
    /// The Registry answered with an unexpected HTTP status code.
    #[error("unexpected status code: {0}")]
    Status(u16),
    /// The change-request response could not be decoded.
    #[error("failed to decode response: {0}")]
    Decode(String),
}

/// Joins an error and its sources into one line, like Go's wrapped error text.
pub(crate) fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !text.ends_with(&cause_text) {
            text.push_str(": ");
            text.push_str(&cause_text);
        }
        source = cause.source();
    }
    text
}
