//! Expands recurring events into one event per occurrence, inside a time window (FR-12).
//!
//! STATUS: single events work. RRULE expansion is not written yet: `expand` returns an error
//! for any recurring event rather than silently dropping its later occurrences.

use chrono::{DateTime, Duration, Utc};

use crate::error::{Error, Result};
use crate::event::ExternalEvent;
use crate::limits::Limits;

/// The span of time the calendar aims to sync - from `from` (inclusive) to `to` (exclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
}

impl Window {
    /// From `now` for `days` days ahead (default horizon: 90, see [`crate::limits::Limits`]).
    pub fn next_days(now: DateTime<Utc>, days: u32) -> Self {
        Self {
            from: now,
            to: now + Duration::days(i64::from(days)),
        }
    }
}

/// The recurrence data that rides along with an event in the source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recurrence {
    /// The raw `RRULE` value, e.g. `FREQ=WEEKLY;BYDAY=MO,WE`
    pub rrule: Option<String>,
    pub exdates: Vec<DateTime<Utc>>,
}

/// Returns the occurrences of `base` that overlap `window`. Never returns more than
/// `limits.max_occurrences`; going over is an error, not a silent cut-off.
pub fn expand(
    base: &ExternalEvent,
    rule: &Recurrence,
    window: Window,
    limits: &Limits,
) -> Result<Vec<ExternalEvent>> {
    if rule.rrule.is_none() {
        return Ok(if base.overlaps(window.from, window.to) {
            vec![base.clone()]
        } else {
            Vec::new()
        });
    }

    let _ = limits;
    Err(Error::Parse {
        format: "ics",
        reason: "recurring events are not supported yet",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::EventStatus;
    use chrono::TimeZone;

    fn at(day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, day, hour, 0, 0).unwrap()
    }

    fn base() -> ExternalEvent {
        ExternalEvent {
            source_id: "website".into(),
            external_id: "uid-1".into(),
            start: at(9, 1),
            end: at(9, 2),
            all_day: false,
            status: EventStatus::Confirmed,
            detail: None,
        }
    }

    fn window() -> Window {
        Window {
            from: at(1, 0),
            to: at(31, 0),
        }
    }

    #[test]
    fn single_event_inside_window_is_kept() {
        let out = expand(
            &base(),
            &Recurrence::default(),
            window(),
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(out, vec![base()]);
    }

    #[test]
    fn single_event_outside_window_is_dropped() {
        let w = Window {
            from: at(20, 0),
            to: at(31, 0),
        };
        let out = expand(&base(), &Recurrence::default(), w, &Limits::default()).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn rrule_is_an_error_not_a_silent_drop() {
        let rule = Recurrence {
            rrule: Some("FREQ=WEEKLY".into()),
            exdates: vec![],
        };
        assert!(expand(&base(), &rule, window(), &Limits::default()).is_err());
    }

    #[test]
    #[ignore = "RRULE expansion not implemented yet"]
    fn weekly_event_gives_one_block_per_week() {
        let rule = Recurrence {
            rrule: Some("FREQ=WEEKLY".into()),
            exdates: vec![],
        };
        let out = expand(&base(), &rule, window(), &Limits::default()).unwrap();
        assert_eq!(out.len(), 4); // 9th, 16th, 23rd, 30th
    }
}
