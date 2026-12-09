//! Errors returned by this crate.
//!
//! No variant carries a source URL, event title, client name or credential, so any `Error`
//! can be logged as it is (NFR-1). The caller already knows which source or target it was
//! working on and can log that id next to the error.

use thiserror::Error;

/// Shorthand for results in this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Which bound from NFR-4 a source went over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum Limit {
    /// The response body was larger than allowed.
    #[error("size")]
    Bytes,
    /// The source listed more events than allowed.
    #[error("event count")]
    Events,
    /// Recurrence expansion produced more occurrences than allowed.
    #[error("recurrence")]
    Occurrences,
}

/// Everything that can go wrong in a sync run.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The source body is not valid `format` (e.g. `"ics"`). `reason` is fixed text written
    /// by this crate, never copied from the body.
    #[error("invalid {format} source: {reason}")]
    Parse {
        format: &'static str,
        reason: &'static str,
    },
    /// An event's times could not be turned into a UTC window: unknown time zone, end before
    /// start, or a local time that doesn't exist (daylight-saving gap).
    #[error("invalid event time: {reason}")]
    Time { reason: &'static str },
    /// The source went over one of the configured limits.
    #[error("source exceeds the {0} limit")]
    Limit(Limit),
    /// Fetching the source failed. `status` is the HTTP status, or `None` for a network error
    /// or timeout.
    #[error("{}", match status {
            Some(s) => format!("source fetch failed with HTTP {s}"),
            None => "source unreachable".to_owned(),
        })]
    Fetch { status: Option<u16> },
    /// The caller's storage failed. The text comes from the caller's store and must follow the
    /// same rule: no event text, no URLs.
    #[error("storage error: {0}")]
    Store(String),
    /// A two-way write target refused or failed a request.
    #[error("{}", match status {
            Some(s) => format!("write target failed with HTTP {s}"),
            None => "write target unreachable".to_owned(),
    })]
    Target { status: Option<u16> },
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetch_error_shows_status_only() {
        assert_eq!(
            Error::Fetch { status: Some(404) }.to_string(),
            "source fetch failed with HTTP 404"
        );
        assert_eq!(
            Error::Fetch { status: None }.to_string(),
            "source unreachable"
        );
    }

    #[test]
    fn limit_error_names_the_limit() {
        assert_eq!(
            Error::Limit(Limit::Occurrences).to_string(),
            "source exceeds the recurrence limit"
        );
    }
}
