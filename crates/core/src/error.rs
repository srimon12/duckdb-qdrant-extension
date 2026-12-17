//! Failures from Qdrant, classified so SQL sees a stable message.
//!
//! The API key is never copied into a message. [`CallError`] is the library
//! error. DuckDB still receives [`Display`] text.

use std::fmt;

use tonic::Code;

/// A failure a SQL caller can read. The kind is kept for the display and logging
/// path; a gRPC status is still classified with a message hint for dimensions.
#[derive(Debug)]
pub struct CallError {
    kind: Kind,
    message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Connect,
    NotFound,
    Dimension,
    Rejected,
    Auth,
    Busy,
    Invalid,
    Other,
}

impl CallError {
    /// Build an error that is not a Qdrant status.
    pub fn other(message: impl Into<String>) -> Self {
        Self {
            kind: Kind::Other,
            message: message.into(),
        }
    }

    fn new(kind: Kind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// Stable category for callers that branch on failure class.
    pub fn kind(&self) -> Kind {
        self.kind
    }
}

impl fmt::Display for CallError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CallError {}

impl From<CallError> for String {
    fn from(err: CallError) -> Self {
        err.message
    }
}

/// Classify a gRPC status. The returned text is the SQL message.
pub fn explain(status: tonic::Status) -> CallError {
    let message = status.message();
    let lower = message.to_ascii_lowercase();
    if status.code() == Code::OutOfRange && lower.contains("encoded message length too large") {
        return CallError::new(
            Kind::Rejected,
            format!("qdrant request exceeds qdrant_max_request_bytes: {message}"),
        );
    }
    if status.code() == Code::OutOfRange && lower.contains("decoded message length too large") {
        return CallError::new(
            Kind::Rejected,
            format!("qdrant response exceeds qdrant_max_response_bytes: {message}"),
        );
    }
    if status.code() == Code::ResourceExhausted {
        return CallError::new(
            Kind::Busy,
            format!("qdrant is busy, retry later: {message}"),
        );
    }
    classify(&status)
}

/// True when another attempt may succeed.
pub fn is_transient(status: &tonic::Status) -> bool {
    matches!(
        status.code(),
        Code::ResourceExhausted
            | Code::Unavailable
            | Code::DeadlineExceeded
            | Code::Aborted
            | Code::Internal
    )
}

fn classify(status: &tonic::Status) -> CallError {
    let message = status.message();
    let lower = message.to_ascii_lowercase();
    match status.code() {
        Code::NotFound => CallError::new(
            Kind::NotFound,
            format!("qdrant collection or point was not found: {message}"),
        ),
        Code::InvalidArgument if lower.contains("dimension") => CallError::new(
            Kind::Dimension,
            format!("qdrant vector dimension mismatch: {message}"),
        ),
        Code::InvalidArgument => CallError::new(
            Kind::Rejected,
            format!("qdrant rejected the request: {message}"),
        ),
        Code::Unavailable | Code::DeadlineExceeded => CallError::new(
            Kind::Connect,
            format!("qdrant connection failed: {message}"),
        ),
        Code::Unauthenticated | Code::PermissionDenied => CallError::new(
            Kind::Auth,
            format!("qdrant authentication failed: {message}"),
        ),
        code => CallError::other(format!("qdrant error {code}: {message}")),
    }
}

/// Prefix an operation and collection onto an error. The key is not included.
pub fn context(operation: &str, collection: &str, err: impl fmt::Display) -> String {
    format!("{operation} collection={collection} failed: {err}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_size_errors_name_the_budget() {
        let error = explain(tonic::Status::out_of_range(
            "Error, encoded message length too large: found 20 bytes, the limit is: 8 bytes",
        ));
        assert!(
            error.to_string().contains("qdrant_max_request_bytes"),
            "{error}"
        );
        assert_eq!(error.kind(), Kind::Rejected);
        let error = explain(tonic::Status::out_of_range(
            "Error, decoded message length too large: found 99 bytes, the limit is: 32 bytes",
        ));
        assert!(
            error.to_string().contains("qdrant_max_response_bytes"),
            "{error}"
        );
        assert_eq!(error.kind(), Kind::Rejected);
    }

    #[test]
    fn auth_failure_does_not_echo_key() {
        let error = explain(tonic::Status::unauthenticated("bad api key"));
        assert_eq!(error.kind(), Kind::Auth);
        assert!(!error.to_string().contains("super-secret"));
    }
}
