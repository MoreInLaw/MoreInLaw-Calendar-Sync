//! One busy window read from a firm's calendar, after parsing and recurrence expansion.
//!
//! Every read adapter (ICS, CSV, JSON) produces `ExternalEvent`s, so everything after parsing
//! (diffing, storage, slot mapping) works the same whatever the source was (FR-13). Times are
//! UTC (FR-9); adapters convert from the source's time zone before building one.

use std::fmt;

use chrono::{DateTime, Utc};

/// The event's status at the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventStatus {
    Confirmed,
    /// Not yet confirmed at the source. Still blocks time, since the lawyer may attend.
    Tentative,
    /// Cancelled at the source. Never blocks time (FR-14).
    Cancelled,
}

/// The parts of an event kept only when the firm opts in to full detail (D2).
///
/// `Debug` hides the values so a stray `{:?}` in a log line can't leak them (NFR-1).
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Detail {
    pub title: Option<String>,
    /// Meeting link (e.g. a video-call URL).
    pub link: Option<String>,
}

impl fmt::Debug for Detail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Detail")
            .field("title", &self.title.as_ref().map(|_| "<redacted>"))
            .field("link", &self.link.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// One event from a firm's calendar, as a half-open UTC window `[start, end)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalEvent {
    /// Id of the configured source this came from.
    pub source_id: String,
    /// The source's own id for the event (the ICS `UID`). For one occurrence of a recurring
    /// event this is the `UID` plus the occurrence's original start, so each occurrence is its
    /// own block.
    pub external_id: String,
    pub start: DateTime<Utc>,
    /// Exclusive: an event ending at 10:00 does not block a slot starting at 10:00.
    pub end: DateTime<Utc>,
    /// True for all-day events, which block the whole day (FR-11).
    pub all_day: bool,
    pub status: EventStatus,
    /// Title and link, present only in full-detail mode.
    pub detail: Option<Detail>,
}

impl ExternalEvent {
    /// Identity used to match an event across runs: same source and same external id means
    /// the same block, even if its times changed (FR-14).
    pub fn key(&self) -> (&str, &str) {
        (&self.source_id, &self.external_id)
    }

    /// True when this event should block time: not cancelled and a non-empty window.
    pub fn blocks_time(&self) -> bool {
        self.status != EventStatus::Cancelled && self.start < self.end
    }

    /// True when this event overlaps `[start, end)`. Touching ends don't overlap, matching the
    /// kernel's `slots_overlap`.
    pub fn overlaps(&self, start: DateTime<Utc>, end: DateTime<Utc>) -> bool {
        self.start < end && start < self.end
    }

    /// Drops title and link, for busy-only mode (the D2 default).
    pub fn into_busy_only(mut self) -> Self {
        self.detail = None;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(hour: u32, min: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 9, hour, min, 0).unwrap()
    }

    fn event(start: DateTime<Utc>, end: DateTime<Utc>, status: EventStatus) -> ExternalEvent {
        ExternalEvent {
            source_id: "website".into(),
            external_id: "uid-1".into(),
            start,
            end,
            all_day: false,
            status,
            detail: Some(Detail {
                title: Some("Client meeting".into()),
                link: Some("https://meet.example/abc".into()),
            }),
        }
    }

    #[test]
    fn cancelled_event_does_not_block() {
        assert!(event(at(9, 0), at(9, 50), EventStatus::Confirmed).blocks_time());
        assert!(event(at(9, 0), at(9, 50), EventStatus::Tentative).blocks_time());
        assert!(!event(at(9, 0), at(9, 50), EventStatus::Cancelled).blocks_time());
    }

    #[test]
    fn empty_window_does_not_block() {
        assert!(!event(at(9, 0), at(9, 0), EventStatus::Confirmed).blocks_time());
        assert!(!event(at(10, 0), at(9, 0), EventStatus::Confirmed).blocks_time());
    }

    #[test]
    fn touching_ends_do_not_overlap() {
        let e = event(at(9, 0), at(10, 0), EventStatus::Confirmed);
        assert!(!e.overlaps(at(10, 0), at(10, 50)));
        assert!(!e.overlaps(at(8, 0), at(9, 0)));
        assert!(e.overlaps(at(9, 30), at(10, 20)));
    }

    #[test]
    fn debug_hides_detail() {
        let shown = format!("{:?}", event(at(9, 0), at(9, 50), EventStatus::Confirmed));
        assert!(!shown.contains("Client meeting"));
        assert!(!shown.contains("meet.example"));
    }

    #[test]
    fn busy_only_drops_detail() {
        let e = event(at(9, 0), at(9, 50), EventStatus::Confirmed).into_busy_only();
        assert!(e.detail.is_none());
    }
}
