//! Gets a source's bytes over HTTP, with `ETag` / `Last-Modified` caching (FR-7) and the
//! size limit enforced while reading (NFR-4).
//!
//! The source URL is a credential (FR-4): it is only exposed when building the request, and no
//! error carries it. `reqwest::Error` includes the URL in its text, so it is never wrapped or
//! formatted here, only mapped to [`Error::Fetch`].

use std::time::Duration;

use reqwest::header::{
    CONTENT_LENGTH, ETAG, HeaderMap, HeaderName, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED,
};
use reqwest::{Client, StatusCode, redirect};

use crate::error::{Error, Limit, Result};
use crate::limits::Limits;
use crate::mapping::SourceUrl;
use crate::store::SyncState;

/// What one fetch returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched {
    /// 304: the source hasn't changed since the stored validators. Keep the stored blocks.
    NotModified,
    /// 2xx: a new body, plus the validators to store in [`SyncState`] for the next fetch.
    Body {
        bytes: Vec<u8>,
        etag: Option<String>,
        last_modified: Option<String>,
    },
}

/// A client with the defaults this crate expects: 30 s timeout, at most 5 redirects, and a
/// generic user agent. Build one and share it across sources.
pub fn client() -> Client {
    Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(redirect::Policy::limited(5))
        .user_agent(concat!(
            env!("CARGO_PKG_NAME"),
            "/",
            env!("CARGO_PKG_VERSION")
        ))
        .build()
        .expect("static client settings are valid")
}

/// Fetches `url`, sending `If-None-Match` / `If-Modified-Since` from `state` when present.
///
/// - 304 gives [`Fetched::NotModified`].
/// - Any other non-2xx status gives `Error::Fetch { status: Some(code) }`.
/// - A network error or timeout gives `Error::Fetch { status: None }`.
/// - A body larger than `limits.max_bytes` gives `Error::Limit(Bytes)`, checked against
///   `Content-Length` first and then on every chunk, so a server that lies about or leaves out
///   the length still can't push more than the limit into memory.
pub async fn fetch(
    client: &Client,
    url: &SourceUrl,
    state: &SyncState,
    limits: &Limits,
) -> Result<Fetched> {
    let mut request = client.get(url.expose());
    if let Some(etag) = &state.etag {
        request = request.header(IF_NONE_MATCH, etag);
    }
    if let Some(last_modified) = &state.last_modified {
        request = request.header(IF_MODIFIED_SINCE, last_modified);
    }

    let mut response = request.send().await.map_err(|_| unreachable())?;
    let status = response.status();
    if status == StatusCode::NOT_MODIFIED {
        return Ok(Fetched::NotModified);
    }
    if !status.is_success() {
        return Err(Error::Fetch {
            status: Some(status.as_u16()),
        });
    }

    let etag = header_text(response.headers(), ETAG);
    let last_modified = header_text(response.headers(), LAST_MODIFIED);

    // Reject early when the server admits the body is too big.
    if let Some(len) =
        header_text(response.headers(), CONTENT_LENGTH).and_then(|value| value.parse::<u64>().ok())
        && len > limits.max_bytes as u64
    {
        return Err(Error::Limit(Limit::Bytes));
    }

    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unreachable())? {
        limits.check_bytes(bytes.len() + chunk.len())?;
        bytes.extend_from_slice(&chunk);
    }

    Ok(Fetched::Body {
        bytes,
        etag,
        last_modified,
    })
}

fn unreachable() -> Error {
    Error::Fetch { status: None }
}

/// A header's value as text, or `None` if missing or not visible ASCII.
fn header_text(headers: &HeaderMap, name: HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, headers, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn url(server: &MockServer) -> SourceUrl {
        SourceUrl::new(format!("{}/cal.ics", server.uri()))
    }

    fn small(max_bytes: usize) -> Limits {
        Limits {
            max_bytes,
            ..Limits::default()
        }
    }

    #[tokio::test]
    async fn ok_returns_body_and_validators() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/cal.ics"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("BEGIN:VCALENDAR")
                    .insert_header("ETag", "\"v1\"")
                    .insert_header("Last-Modified", "Wed, 09 Dec 2026 00:00:00 GMT"),
            )
            .mount(&server)
            .await;

        let got = fetch(
            &client(),
            &url(&server),
            &SyncState::default(),
            &Limits::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            got,
            Fetched::Body {
                bytes: b"BEGIN:VCALENDAR".to_vec(),
                etag: Some("\"v1\"".into()),
                last_modified: Some("Wed, 09 Dec 2026 00:00:00 GMT".into()),
            }
        );
    }

    #[tokio::test]
    async fn stored_validators_are_sent_and_304_is_not_modified() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(header("If-None-Match", "\"v1\""))
            .and(headers(
                "If-Modified-Since",
                vec!["Wed", "09 Dec 2026 00:00:00 GMT"],
            ))
            .respond_with(ResponseTemplate::new(304))
            .expect(1)
            .mount(&server)
            .await;

        let state = SyncState {
            etag: Some("\"v1\"".into()),
            last_modified: Some("Wed, 09 Dec 2026 00:00:00 GMT".into()),
            ..SyncState::default()
        };
        let got = fetch(&client(), &url(&server), &state, &Limits::default())
            .await
            .unwrap();
        assert_eq!(got, Fetched::NotModified);
    }

    #[tokio::test]
    async fn error_status_is_reported_without_url() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let err = fetch(
            &client(),
            &url(&server),
            &SyncState::default(),
            &Limits::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err, Error::Fetch { status: Some(404) });
        assert!(!err.to_string().contains(&server.uri()));
    }

    #[tokio::test]
    async fn server_error_is_reported() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let err = fetch(
            &client(),
            &url(&server),
            &SyncState::default(),
            &Limits::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err, Error::Fetch { status: Some(500) });
    }

    #[tokio::test]
    async fn body_over_limit_is_rejected() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 1024]))
            .mount(&server)
            .await;

        let err = fetch(&client(), &url(&server), &SyncState::default(), &small(100))
            .await
            .unwrap_err();
        assert_eq!(err, Error::Limit(Limit::Bytes));
    }

    #[tokio::test]
    async fn body_at_limit_is_accepted() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 100]))
            .mount(&server)
            .await;

        let got = fetch(&client(), &url(&server), &SyncState::default(), &small(100))
            .await
            .unwrap();
        assert!(matches!(got, Fetched::Body { bytes, .. } if bytes.len() == 100));
    }

    #[tokio::test]
    async fn unreachable_source_has_no_status_and_no_url() {
        // Bind then drop a listener so the port is very likely closed.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let secret = format!("http://127.0.0.1:{port}/private/secret-token.ics");

        let err = fetch(
            &client(),
            &SourceUrl::new(secret),
            &SyncState::default(),
            &Limits::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err, Error::Fetch { status: None });
        assert!(!err.to_string().contains("secret-token"));
        assert!(!format!("{err:?}").contains("secret-token"));
    }
}
