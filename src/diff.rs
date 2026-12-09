//! Compares the blocks stored from the last run with what the source says now, and returns
//! only what changed. Two runs against an unchanged source give an empty
//! [`Changes`], so the caller writes nothing.

use std::collections::HashMap;

use crate::event::ExternalEvent;

/// What to do to the stored blocks of one source
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    ///In the source, not stored yet
    pub added: Vec<ExternalEvent>,
    ///Stored, but moved or edited at the source
    pub changed: Vec<ExternalEvent>,
    ///Stored, but gone from the source or cancelled there. Holds the old version
    pub removed: Vec<ExternalEvent>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.changed.is_empty() && self.removed.is_empty()
    }
}

/// `previous` is what the store holds; `current` is what the source returned this run.
/// Cancelled and empty events in `current` count as absent, so they free the time.
/// Output is sorted by event key so results are deterministic.
pub fn diff(previous: &[ExternalEvent], current: &[ExternalEvent]) -> Changes {
    let prev: HashMap<_, _> = previous.iter().map(|e| (e.key(), e)).collect();
    let cur: HashMap<_, _> = current
        .iter()
        .filter(|e| e.blocks_time())
        .map(|e| (e.key(), e))
        .collect();

    let mut out = Changes::default();
    for (key, event) in &cur {
        match prev.get(key) {
            None => out.added.push((**event).clone()),
            Some(old) if old != event => out.changed.push((**event).clone()),
            Some(_) => {}
        }
    }

    for (key, old) in &prev {
        if !cur.contains_key(key) {
            out.removed.push((**old).clone());
        }
    }

    for list in [&mut out.added, &mut out.changed, &mut out.removed] {
        list.sort_by(|a, b| a.key().cmp(&b.key()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::EventStatus;
    use chrono::{TimeZone, Utc};

    fn ev(id: &str, hour: u32, status: EventStatus) -> ExternalEvent {
        ExternalEvent {
            source_id: "website".into(),
            external_id: id.into(),
            start: Utc.with_ymd_and_hms(2026, 12, 9, hour, 0, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 12, 9, hour + 1, 0, 0).unwrap(),
            all_day: false,
            status,
            detail: None,
        }
    }

    #[test]
    fn unchanged_source_changes_nothing() {
        let a = [
            ev("a", 9, EventStatus::Confirmed),
            ev("b", 11, EventStatus::Confirmed),
        ];
        assert!(diff(&a, &a).is_empty());
    }

    #[test]
    fn new_event_is_added() {
        let c = diff(&[], &[ev("a", 9, EventStatus::Confirmed)]);
        assert_eq!(c.added.len(), 1);
        assert!(c.changed.is_empty() && c.removed.is_empty());
    }

    #[test]
    fn moved_event_is_changed_not_added() {
        let c = diff(
            &[ev("a", 9, EventStatus::Confirmed)],
            &[ev("a", 10, EventStatus::Confirmed)],
        );
        assert_eq!(c.changed.len(), 1);
        assert!(c.added.is_empty() && c.removed.is_empty());
    }

    #[test]
    fn deleted_event_is_removed() {
        let c = diff(&[ev("a", 9, EventStatus::Confirmed)], &[]);
        assert_eq!(c.removed.len(), 1);
    }

    #[test]
    fn cancelled_event_is_removed() {
        let c = diff(
            &[ev("a", 9, EventStatus::Confirmed)],
            &[ev("a", 9, EventStatus::Cancelled)],
        );
        assert_eq!(c.removed.len(), 1);
    }

    #[test]
    fn cancelled_event_never_seen_before_is_ignored() {
        assert!(diff(&[], &[ev("a", 9, EventStatus::Cancelled)]).is_empty());
    }
}
