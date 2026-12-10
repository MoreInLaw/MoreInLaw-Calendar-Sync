//! Expands a recurring event's rule into the start times that fall inside a window (FR-12).
//!
//! The rule itself is built by `icalendar` (DTSTART + RRULE + RDATE + EXDATE → [`RRuleSet`]);
//! this module queries it, enforces the occurrence limit.

use chrono::{DateTime, Duration, TimeZone, Utc};
use chrono_tz::Tz;
use icalendar::rrule::{self, RRuleSet};

use crate::error::{Error, Limit, Result};
use crate::limits::Limits;
use crate::mapping::local_to_utc;

const SLACK_DAYS: i64 = 2;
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

    /// `[now - lookback_days, now + horizon_days)`: the window a source is synced for.
    pub fn around(now: DateTime<Utc>, limits: &Limits) -> Self {
        Self {
            from: now - Duration::days(i64::from(limits.lookback_days)),
            to: now + Duration::days(i64::from(limits.horizon_days)),
        }
    }
}

/// How `DTSTART` was written. Floating and date-only starts have no zone of their own, and
/// `rrule` expands them in the *server's* zone, so they must be re-anchored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartKind {
    /// `...Z`: already UTC.
    Utc,
    /// `TZID=<IANA name>`: `rrule` expands it in that zone, correctly.
    Zoned,
    /// No `Z`, no usable `TZID`: wall-clock time in the source's fallback zone.
    Floating,
    /// `VALUE=DATE`: midnight in the source's fallback zone.
    Date,
}

/// Original start times (UTC) of every occurrence starting inside `window`, EXDATEs already
/// removed, sorted. `tz` is the zone floating and date-only starts are re-anchored in.
///
/// Going over `limits.max_occurrences`, or `rrule`'s own iteration cap, is
/// `Error::Limit(Occurrences)`: never a silent cut-off. A re-anchored time that falls in a
/// daylight-saving gap is left out.

/// Returns the occurrences of `base` that overlap `window`. Never returns more than
/// `limits.max_occurrences`; going over is an error, not a silent cut-off.
pub fn expand(
    set: &RRuleSet,
    kind: StartKind,
    tz: Tz,
    window: Window,
    limits: &Limits,
) -> Result<Vec<DateTime<Utc>>> {
    let slack = Duration::days(SLACK_DAYS);
    let cap = u16::try_from(limits.max_occurrences.saturating_add(1)).unwrap_or(u16::MAX);
    let found = set
        .clone()
        .after(to_rrule_tz(window.from - slack))
        .before(to_rrule_tz(window.to + slack))
        .all(cap);
    if found.limited {
        return Err(Error::Limit(Limit::Occurrences));
    }

    let mut out = Vec::with_capacity(found.dates.len());
    for date in found.dates {
        let utc = match kind {
            StartKind::Utc | StartKind::Zoned => date.with_timezone(&Utc),
            StartKind::Floating | StartKind::Date => match local_to_utc(date.naive_local(), tz) {
                Ok(t) => t,
                Err(_) => continue,
            },
        };
        if utc >= window.from && utc < window.to {
            out.push(utc);
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

fn to_rrule_tz(t: DateTime<Utc>) -> DateTime<rrule::Tz> {
    rrule::Tz::UTC.from_utc_datetime(&t.naive_utc())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, day, hour, 0, 0).unwrap()
    }

    fn window() -> Window {
        Window {
            from: at(1, 0),
            to: at(31, 0),
        }
    }

    fn set(text: &str) -> RRuleSet {
        text.parse().unwrap()
    }

    fn manila() -> Tz {
        "Asia/Manila".parse().unwrap()
    }

    #[test]
    fn around_uses_lookback_and_horizon() {
        let w = Window::around(at(9, 0), &Limits::default());
        assert_eq!(w.from, at(2, 0));
        assert_eq!(w.to, at(9, 0) + Duration::days(90));
    }

    #[test]
    fn weekly_utc_rule_gives_one_start_per_week() {
        let s = set("DTSTART:20261209T010000Z\nRRULE:FREQ=WEEKLY");
        let out = expand(&s, StartKind::Utc, manila(), window(), &Limits::default()).unwrap();
        assert_eq!(out, vec![at(9, 1), at(16, 1), at(23, 1), at(30, 1)]);
    }

    #[test]
    fn exdate_is_removed() {
        let s = set("DTSTART:20261209T010000Z\nRRULE:FREQ=WEEKLY\nEXDATE:20261216T010000Z");
        let out = expand(&s, StartKind::Utc, manila(), window(), &Limits::default()).unwrap();
        assert_eq!(out, vec![at(9, 1), at(23, 1), at(30, 1)]);
    }

    #[test]
    fn floating_start_is_anchored_in_the_given_zone() {
        // 9:00 Manila is 01:00 UTC, whatever zone the server runs in.
        let s = set("DTSTART:20261209T090000\nRRULE:FREQ=WEEKLY;COUNT=2");
        let out = expand(
            &s,
            StartKind::Floating,
            manila(),
            window(),
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(out, vec![at(9, 1), at(16, 1)]);
    }

    #[test]
    fn rule_ended_before_the_window_gives_nothing() {
        let s = set("DTSTART:20260101T010000Z\nRRULE:FREQ=WEEKLY;COUNT=3");
        let out = expand(&s, StartKind::Utc, manila(), window(), &Limits::default()).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn too_many_expand_is_an_error_not_a_cut() {
        let s = set("DTSTART:20261209T010000Z\nRRULE:FREQ=MINUTELY");
        let limits = Limits {
            max_occurrences: 10,
            ..Limits::default()
        };
        assert_eq!(
            expand(&s, StartKind::Utc, manila(), window(), &limits),
            Err(Error::Limit(Limit::Occurrences))
        );
    }
}
