//! Per-source configuration, and the time-zone rules for turning a source's local times into
//! UTC.

use std::fmt;

use chrono::{DateTime, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;

use crate::error::{Error, Result};
use crate::limits::Limits;

///Every format source possible
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Ics,
    Csv,
    Json,
}

///How much of each event reaches the instance
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DetailLevel {
    /// Start and end only (default)
    #[default]
    BusyOnly,
    /// Also keep title and meeting link
    Full,
}

/// Source URL treated as credential. Debug hides it, and it has no Display.
/// Call [`SourceUrl::expose`] only where the request is actually made.
#[derive(Clone, PartialEq, Eq)]
pub struct SourceUrl(String);

impl SourceUrl {
    pub fn new(url: impl Into<String>) -> Self {
        Self(url.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SourceUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SourceUrl(<redacted>")
    }
}

/// Calendar a firm has connected, mapped to one lawyer on the instance
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceConfig {
    pub id: String,
    /// Stable id, stored on every block this source produces
    pub kind: SourceKind,
    pub url: SourceUrl,
    pub lawyer_id: i64,
    /// Used for source times that carry no zone
    pub fallback_tz: Tz,
    pub detail: DetailLevel,
    pub limits: Limits,
}

impl SourceConfig {
    /// Set for Busy-only and default limits; set `detail` / `limits` afterwards to change them
    pub fn new(
        id: impl Into<String>,
        kind: SourceKind,
        url: SourceUrl,
        lawyer_id: i64,
        fallback_tz: &str,
    ) -> Result<Self> {
        Ok(Self {
            id: id.into(),
            kind,
            url,
            lawyer_id,
            fallback_tz: parse_tz(fallback_tz)?,
            detail: DetailLevel::default(),
            limits: Limits::default(),
        })
    }
}

pub fn parse_tz(name: &str) -> Result<Tz> {
    name.parse::<Tz>().map_err(|_| Error::Time {
        reason: "unknown time zone",
    })
}

/// Converts local wall-clock time to UTC
/// A time that happens twice (clocks go back) resolves to the first one. A time that never
/// happens (clocks go forward) is an error: guessing could shift a block by an hour.
pub fn local_to_utc(local: NaiveDateTime, tz: Tz) -> Result<DateTime<Utc>> {
    match tz.from_local_datetime(&local) {
        LocalResult::Single(t) => Ok(t.with_timezone(&Utc)),
        LocalResult::Ambiguous(first, _) => Ok(first.with_timezone(&Utc)),
        LocalResult::None => Err(Error::Time {
            reason: "local time does not exist",
        }),
    }
}

/// The UTC window covering the whole local day `date`: midnight to the next midnight.
/// On a day with a clock change this is 23 or 25 hours long, which is correct
pub fn all_day_window(date: NaiveDate, tz: Tz) -> Result<(DateTime<Utc>, DateTime<Utc>)> {
    let next = date.succ_opt().ok_or(Error::Time {
        reason: "date out of range",
    })?;
    day_range(date, next, tz)
}

pub fn day_range(
    first: NaiveDate,
    end_exclusive: NaiveDate,
    tz: Tz,
) -> Result<(DateTime<Utc>, DateTime<Utc>)> {
    if end_exclusive <= first {
        return Err(Error::Time {
            reason: "end before start",
        });
    }
    Ok((start_of_day(first, tz)?, start_of_day(end_exclusive, tz)?))
}

/// Midnight, or the first hour that exists if the zone skips midnight on that day
fn start_of_day(date: NaiveDate, tz: Tz) -> Result<DateTime<Utc>> {
    for hour in 0..3 {
        let time = NaiveTime::from_hms_opt(hour, 0, 0).expect("hour below 24");
        if let Ok(t) = local_to_utc(date.and_time(time), tz) {
            return Ok(t);
        }
    }
    Err(Error::Time {
        reason: "no valid start of day",
    })
}

/// The IANA zone named by `tzid`, or `fallback` when the name isn't one (Outlook writes
/// Windows names such as `Singapore Standard Time`).
pub fn resolve_tz(tzid: &str, fallback: Tz) -> Tz {
    tzid.trim().parse::<Tz>().unwrap_or(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn local(y: i32, m: u32, d: u32, h: u32, min: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, m, d)
            .unwrap()
            .and_hms_opt(h, min, 0)
            .unwrap()
    }

    #[test]
    fn manila_nine_am_is_one_am_utc() {
        let tz = parse_tz("Asia/Manila").unwrap();
        let utc = local_to_utc(local(2026, 12, 9, 9, 0), tz).unwrap();
        assert_eq!(utc.to_rfc3339(), "2026-12-09T01:00:00+00:00");
    }

    #[test]
    fn manila_all_day_runs_from_16_00_utc_to_16_00_utc() {
        let tz = parse_tz("Asia/Manila").unwrap();
        let (s, e) = all_day_window(NaiveDate::from_ymd_opt(2026, 12, 9).unwrap(), tz).unwrap();
        assert_eq!(s.to_rfc3339(), "2026-12-08T16:00:00+00:00");
        assert_eq!(e.to_rfc3339(), "2026-12-09T16:00:00+00:00");
    }

    #[test]
    fn clock_going_forward_is_an_error() {
        let tz = parse_tz("America/New_York").unwrap();
        assert!(local_to_utc(local(2026, 3, 8, 2, 30), tz).is_err());
    }

    #[test]
    fn clock_going_back_takes_the_first_time() {
        let tz = parse_tz("America/New_York").unwrap();
        let utc = local_to_utc(local(2026, 11, 1, 1, 30), tz).unwrap();
        assert_eq!(utc.to_rfc3339(), "2026-11-01T05:30:00+00:00");
    }

    #[test]
    fn spring_forward_day_is_23_hours() {
        let tz = parse_tz("America/New_York").unwrap();
        let (s, e) = all_day_window(NaiveDate::from_ymd_opt(2026, 3, 8).unwrap(), tz).unwrap();
        assert_eq!(e - s, Duration::hours(23));
    }

    #[test]
    fn unknown_zone_is_rejected() {
        assert!(parse_tz("Mars/Olympus").is_err());
    }

    #[test]
    fn debug_hides_the_url() {
        let url = SourceUrl::new("https://calendar.example/secret-token.ics");
        assert!(!format!("{url:?}").contains("secret-token"));
    }

    #[test]
    fn three_day_range_across_spring_forward_is_71_hours() {
        let tz = parse_tz("America/New_York").unwrap();
        let first = NaiveDate::from_ymd_opt(2026, 3, 7).unwrap();
        let end = NaiveDate::from_ymd_opt(2026, 3, 10).unwrap();
        let (s, e) = day_range(first, end, tz).unwrap();
        assert_eq!(e - s, Duration::hours(71));
    }

    #[test]
    fn empty_or_backwards_day_range_is_an_error() {
        let tz = parse_tz("Asia/Manila").unwrap();
        let d = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap();
        assert!(day_range(d, d, tz).is_err());
    }

    #[test]
    fn resolve_tz_uses_iana_name_else_fallback() {
        let manila = parse_tz("Asia/Manila").unwrap();
        let berlin = parse_tz("Europe/Berlin").unwrap();
        assert_eq!(resolve_tz("Europe/Berlin", manila), berlin);
        assert_eq!(resolve_tz("Singapore Standard Time", manila), manila);
    }
}
