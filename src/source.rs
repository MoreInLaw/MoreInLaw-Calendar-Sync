//! What every read adapter (ICS, CSV, JSON) has in common. Adapters take **bytes**, not URLs,
//! so they can be tested without a network; `fetch` is what gets the bytes. Read adapters have
//! no write path.

use chrono::{DateTime, Utc};

use crate::error::{Error, Result};
use crate::event::ExternalEvent;
use crate::mapping::{DetailLevel, SourceConfig, SourceKind};
use crate::origin::is_moreinlaw_origin;

/// Separates a source UID from the original start of one occurrence of a recurring event.
pub const OCCURRENCE_SEP: char = '#';

pub mod ics;

/// Turns one source's raw bytes into events
pub trait ReadSource {
    /// Parses `bytes` into events with UTC times, treating `now` as the current time: recurring
    /// events are expanded for `[now - lookback, now + horizon)` (see [`crate::Limits`]).
    /// Implementations should check `config.limits.check_bytes` first and pass their result
    /// through [`finish`]. Tests call this with a fixed `now`.
    fn parse_at(
        &self,
        bytes: &[u8],
        config: &SourceConfig,
        now: DateTime<Utc>,
    ) -> Result<Vec<ExternalEvent>>;

    /// [`ReadSource::parse_at`] with the real clock.
    fn parse(&self, bytes: &[u8], config: &SourceConfig) -> Result<Vec<ExternalEvent>> {
        self.parse_at(bytes, config, Utc::now())
    }
}

/// The `external_id` for one occurrence of a recurring event: each occurrence is its own block.
pub fn occurrence_id(uid: &str, original_start: DateTime<Utc>) -> String {
    format!(
        "{uid}{OCCURRENCE_SEP}{}",
        original_start.format("%Y%m%dT%H%M%SZ")
    )
}

/// The source's own UID, with any occurrence suffix removed.
pub fn base_uid(external_id: &str) -> &str {
    external_id
        .split(OCCURRENCE_SEP)
        .next()
        .unwrap_or(external_id)
}

/// Parses `bytes` with the reader for `config.kind`, treating `now` as the current time.
pub fn read(bytes: &[u8], config: &SourceConfig, now: DateTime<Utc>) -> Result<Vec<ExternalEvent>> {
    match config.kind {
        SourceKind::Ics => ics::IcsSource.parse_at(bytes, config, now),
        SourceKind::Csv => Err(Error::Parse {
            format: "csv",
            reason: "reader not available yet",
        }),
        SourceKind::Json => Err(Error::Parse {
            format: "json",
            reason: "reader not available yet",
        }),
    }
}

/// Steps every adapter must end with, so they behave the same:
/// 1. enforce the event-count limit,
/// 2. skip events MoreInLaw wrote itself,
/// 3. drop title and link unless the source is in full-detail mode,
/// 4. stamp the source id
pub fn finish(mut events: Vec<ExternalEvent>, config: &SourceConfig) -> Result<Vec<ExternalEvent>> {
    config.limits.check_events(events.len())?;

    events.retain(|e| {
        !is_moreinlaw_origin(&e.external_id) && !is_moreinlaw_origin(base_uid(&e.external_id))
    });

    for e in &mut events {
        e.source_id.clone_from(&config.id);
        if config.detail == DetailLevel::BusyOnly {
            e.detail = None;
        }
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{Error, Limit};
    use crate::event::{Detail, EventStatus};
    use crate::mapping::{SourceKind, SourceUrl};
    use chrono::TimeZone;

    fn config() -> SourceConfig {
        SourceConfig::new(
            "website",
            SourceKind::Ics,
            SourceUrl::new("https://example.test/cal.ics"),
            1,
            "Asia/Manila",
        )
        .unwrap()
    }

    fn ev(uid: &str) -> ExternalEvent {
        ExternalEvent {
            source_id: String::new(),
            external_id: uid.into(),
            start: Utc.with_ymd_and_hms(2026, 12, 9, 1, 0, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 12, 9, 2, 0, 0).unwrap(),
            all_day: false,
            status: EventStatus::Confirmed,
            detail: Some(Detail {
                title: Some("Client".into()),
                link: None,
            }),
        }
    }

    #[test]
    fn moreinlaw_written_events_are_skipped() {
        let out = finish(
            vec![ev("abc@google.com"), ev("b42.morein.ph@moreinlaw")],
            &config(),
        )
        .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].external_id, "abc@google.com");
    }

    #[test]
    fn skipped_even_with_an_occurrence_suffix() {
        let id = occurrence_id(
            "b42.morein.ph@moreinlaw",
            Utc.with_ymd_and_hms(2026, 12, 9, 1, 0, 0).unwrap(),
        );
        assert!(finish(vec![ev(&id)], &config()).unwrap().is_empty());
    }

    #[test]
    fn busy_only_strips_detail_and_stamps_source() {
        let out = finish(vec![ev("x")], &config()).unwrap();
        assert_eq!(out[0].detail, None);
        assert_eq!(out[0].source_id, "website");
    }

    #[test]
    fn full_detail_keeps_it() {
        let mut c = config();
        c.detail = DetailLevel::Full;
        assert!(finish(vec![ev("x")], &c).unwrap()[0].detail.is_some());
    }

    #[test]
    fn too_many_events_is_an_error() {
        let mut c = config();
        c.limits.max_events = 1;
        assert_eq!(
            finish(vec![ev("a"), ev("b")], &c),
            Err(Error::Limit(Limit::Events))
        );
    }

    #[test]
    fn occurrence_id_round_trips_to_base_uid() {
        let id = occurrence_id("uid-1", Utc.with_ymd_and_hms(2026, 12, 9, 1, 0, 0).unwrap());
        assert_eq!(id, "uid-1#20261209T010000Z");
        assert_eq!(base_uid(&id), "uid-1");
    }
}
