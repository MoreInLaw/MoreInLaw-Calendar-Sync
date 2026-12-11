//! One sync run for one source: fetch, parse, diff, store (FR-15, FR-16, FR-17).
//!
//! The caller runs [`sync_source`] for each connected source on its own schedule. A failure at
//! any step leaves the stored blocks as they were and `last_ok` unchanged, so the instance keeps
//! the lawyer's last good schedule and can show a "last synced" warning.

use chrono::{DateTime, Duration, Utc};
use reqwest::Client;

use crate::diff::{Changes, diff};
use crate::error::Result;
use crate::fetch::{Fetched, fetch};
use crate::mapping::SourceConfig;
use crate::source::read;
use crate::store::{Store, SyncState};

/// Hours a 304 is trusted before the source is fetched in full again. Recurring events are
/// expanded around "now", so without a full fetch new occurrences would never appear.
pub const FULL_REFRESH_HOURS: i64 = 24;

/// What one sync run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncOutcome {
    /// The source answered 304: nothing changed. Only `last_ok` moved.
    NotModified,
    /// A new body was read. `changes` is what was applied; empty means nothing changed.
    Updated { changes: Changes },
}

/// [`sync_source_at`] with the real clock.
pub async fn sync_source<S: Store>(
    client: &Client,
    config: &SourceConfig,
    store: &S,
) -> Result<SyncOutcome> {
    sync_source_at(client, config, store, Utc::now()).await
}

/// Fetches `config`'s source, parses it, and applies the difference to `store`.
///
/// - A fetch or parse error is returned with the store untouched.
/// - A 304 only sets `last_ok`.
/// - Blocks are applied before the state is saved, so a failure between the two only causes a
///   full fetch next time, which then finds nothing to change.
pub async fn sync_source_at<S: Store>(
    client: &Client,
    config: &SourceConfig,
    store: &S,
    now: DateTime<Utc>,
) -> Result<SyncOutcome> {
    let mut state = store.load_state(&config.id).await?;

    let recent_full = state
        .last_full
        .is_some_and(|t| now - t < Duration::hours(FULL_REFRESH_HOURS));
    let validators = if recent_full {
        state.clone()
    } else {
        SyncState::default()
    };

    match fetch(client, &config.url, &validators, &config.limits).await? {
        Fetched::NotModified => {
            state.last_ok = Some(now);
            store.save_state(&config.id, &state).await?;
            Ok(SyncOutcome::NotModified)
        }
        Fetched::Body {
            bytes,
            etag,
            last_modified,
        } => {
            let events = read(&bytes, config, now)?;
            let previous = store.load_blocks(&config.id).await?;
            let changes = diff(&previous, &events);
            if !changes.is_empty() {
                store.apply(&config.id, &changes).await?;
            }

            state.etag = etag;
            state.last_modified = last_modified;
            state.last_ok = Some(now);
            state.last_full = Some(now);
            store.save_state(&config.id, &state).await?;
            Ok(SyncOutcome::Updated { changes })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use crate::fetch::client;
    use crate::mapping::{SourceKind, SourceUrl};
    use crate::store::MemoryStore;
    use chrono::TimeZone;
    use wiremock::matchers::{header, method};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const A: &str = "UID:a\nDTSTART:20261210T010000Z\nDTEND:20261210T020000Z";
    const B: &str = "UID:b\nDTSTART:20261211T010000Z\nDTEND:20261211T020000Z";
    const A_MOVED: &str = "UID:a\nDTSTART:20261210T030000Z\nDTEND:20261210T040000Z";
    const OURS: &str =
        "UID:b42.morein.ph@moreinlaw\nDTSTART:20261212T010000Z\nDTEND:20261212T020000Z";

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 9, 0, 0, 0).unwrap()
    }

    fn config(server: &MockServer) -> SourceConfig {
        SourceConfig::new(
            "website",
            SourceKind::Ics,
            SourceUrl::new(format!("{}/cal.ics", server.uri())),
            1,
            "Asia/Manila",
        )
        .unwrap()
    }

    fn calendar(events: &[&str]) -> String {
        let mut text = String::from("BEGIN:VCALENDAR\nVERSION:2.0\nPRODID:-//test//EN\n");
        for body in events {
            text.push_str(&format!("BEGIN:VEVENT\n{body}\nEND:VEVENT\n"));
        }
        text.push_str("END:VCALENDAR\n");
        text.replace('\n', "\r\n")
    }

    async fn serve(server: &MockServer, events: &[&str], etag: &str) {
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(calendar(events))
                    .insert_header("ETag", etag),
            )
            .mount(server)
            .await;
    }

    async fn first_run(server: &MockServer, store: &MemoryStore) {
        serve(server, &[A, B], "\"v1\"").await;
        sync_source_at(&client(), &config(server), store, now())
            .await
            .unwrap();
        server.reset().await;
    }

    #[tokio::test]
    async fn first_run_adds_blocks_and_stores_validators() {
        let server = MockServer::start().await;
        let store = MemoryStore::new();
        serve(&server, &[A, B], "\"v1\"").await;

        let out = sync_source_at(&client(), &config(&server), &store, now())
            .await
            .unwrap();
        let SyncOutcome::Updated { changes } = out else {
            panic!("expected Updated, got {out:?}");
        };
        assert_eq!(changes.added.len(), 2);

        let state = store.load_state("website").await.unwrap();
        assert_eq!(state.etag.as_deref(), Some("\"v1\""));
        assert_eq!(state.last_ok, Some(now()));
        assert_eq!(state.last_full, Some(now()));
    }

    #[tokio::test]
    async fn unchanged_source_answers_304_and_only_moves_last_ok() {
        let server = MockServer::start().await;
        let store = MemoryStore::new();
        first_run(&server, &store).await;

        Mock::given(method("GET"))
            .and(header("If-None-Match", "\"v1\""))
            .respond_with(ResponseTemplate::new(304))
            .expect(1)
            .mount(&server)
            .await;

        let later = now() + Duration::hours(1);
        let out = sync_source_at(&client(), &config(&server), &store, later)
            .await
            .unwrap();
        assert_eq!(out, SyncOutcome::NotModified);

        assert_eq!(store.load_blocks("website").await.unwrap().len(), 2);
        let state = store.load_state("website").await.unwrap();
        assert_eq!(state.last_ok, Some(later));
        assert_eq!(state.last_full, Some(now()));
    }

    #[tokio::test]
    async fn server_error_keeps_blocks_and_last_ok() {
        let server = MockServer::start().await;
        let store = MemoryStore::new();
        first_run(&server, &store).await;

        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let err = sync_source_at(
            &client(),
            &config(&server),
            &store,
            now() + Duration::hours(1),
        )
        .await
        .unwrap_err();
        assert_eq!(err, Error::Fetch { status: Some(500) });
        assert_eq!(store.load_blocks("website").await.unwrap().len(), 2);
        assert_eq!(
            store.load_state("website").await.unwrap().last_ok,
            Some(now())
        );
    }

    #[tokio::test]
    async fn malformed_body_keeps_blocks() {
        let server = MockServer::start().await;
        let store = MemoryStore::new();
        first_run(&server, &store).await;

        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\n"),
            )
            .mount(&server)
            .await;

        let err = sync_source_at(
            &client(),
            &config(&server),
            &store,
            now() + Duration::hours(1),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Parse { .. }), "{err:?}");
        assert_eq!(store.load_blocks("website").await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn moved_and_deleted_events_are_applied() {
        let server = MockServer::start().await;
        let store = MemoryStore::new();
        first_run(&server, &store).await;
        serve(&server, &[A_MOVED], "\"v2\"").await;

        let out = sync_source_at(
            &client(),
            &config(&server),
            &store,
            now() + Duration::hours(1),
        )
        .await
        .unwrap();
        let SyncOutcome::Updated { changes } = out else {
            panic!("expected Updated, got {out:?}");
        };
        assert_eq!(changes.changed.len(), 1);
        assert_eq!(changes.removed.len(), 1);

        let blocks = store.load_blocks("website").await.unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(
            blocks[0].start,
            Utc.with_ymd_and_hms(2026, 12, 10, 3, 0, 0).unwrap()
        );
    }

    #[tokio::test]
    async fn day_old_state_fetches_in_full() {
        let server = MockServer::start().await;
        let store = MemoryStore::new();
        first_run(&server, &store).await;
        serve(&server, &[A, B], "\"v1\"").await;

        let later = now() + Duration::hours(FULL_REFRESH_HOURS + 1);
        sync_source_at(&client(), &config(&server), &store, later)
            .await
            .unwrap();

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].headers.get("if-none-match").is_none());
        assert_eq!(
            store.load_state("website").await.unwrap().last_full,
            Some(later)
        );
    }

    #[tokio::test]
    async fn moreinlaw_events_are_never_stored() {
        let server = MockServer::start().await;
        let store = MemoryStore::new();
        serve(&server, &[A, OURS], "\"v1\"").await;

        sync_source_at(&client(), &config(&server), &store, now())
            .await
            .unwrap();
        let blocks = store.load_blocks("website").await.unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].external_id, "a");
    }

    #[tokio::test]
    async fn unsupported_kind_is_an_error_and_stores_nothing() {
        let server = MockServer::start().await;
        let store = MemoryStore::new();
        serve(&server, &[A], "\"v1\"").await;
        let mut cfg = config(&server);
        cfg.kind = SourceKind::Csv;

        let err = sync_source_at(&client(), &cfg, &store, now())
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Parse { format: "csv", .. }), "{err:?}");
        assert!(store.load_blocks("website").await.unwrap().is_empty());
    }
}
