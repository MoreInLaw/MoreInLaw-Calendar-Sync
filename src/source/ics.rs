//! Reads an ICS feed (Google Calendar, Outlook, any iCalendar link) into busy windows (FR-1).
//!
//! Recurring events are expanded for the sync window (FR-12), `RECURRENCE-ID` overrides replace
//! the occurrence they move, and everything ends in [`finish`] like every other adapter.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::str::FromStr;

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};
use chrono_tz::Tz;
use icalendar::rrule::RRuleSet;
use icalendar::{Calendar, CalendarDateTime, Component, DatePerhapsTime, Event, EventLike};

use crate::error::{Error, Result};
use crate::event::{Detail, EventStatus, ExternalEvent};
use crate::mapping::{SourceConfig, day_range, local_to_utc, resolve_tz};
use crate::origin::is_moreinlaw_origin;
use crate::recurrence::{self, StartKind, Window};
use crate::source::{ReadSource, finish, occurrence_id};

const LOCAL_FORMAT: &str = "%Y%m%dT%H%M%S";

/// The ICS read adapter.
#[derive(Debug, Clone, Copy, Default)]
pub struct IcsSource;

/// What [`IcsSource::parse_report`] returns: the events, plus how many were left out because
/// they could not be read (so a health check can report it).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IcsReport {
    pub events: Vec<ExternalEvent>,
    /// Events skipped for a bad RRULE, impossible times, and similar. One bad event never
    /// blanks the rest of the schedule.
    pub skipped: usize,
}

impl ReadSource for IcsSource {
    fn parse_at(
        &self,
        bytes: &[u8],
        config: &SourceConfig,
        now: DateTime<Utc>,
    ) -> Result<Vec<ExternalEvent>> {
        self.parse_report(bytes, config, now).map(|r| r.events)
    }
}

impl IcsSource {
    /// Like [`ReadSource::parse_at`], but also counts the events that had to be skipped.
    pub fn parse_report(
        &self,
        bytes: &[u8],
        config: &SourceConfig,
        now: DateTime<Utc>,
    ) -> Result<IcsReport> {
        config.limits.check_bytes(bytes.len())?;
        let text = std::str::from_utf8(bytes).map_err(|_| Error::Parse {
            format: "ics",
            reason: "not UTF-8",
        })?;
        let calendar = Calendar::from_str(text).map_err(|_| Error::Parse {
            format: "ics",
            reason: "malformed calendar",
        })?;
        let window = Window::around(now, &config.limits);

        // Sort the VEVENTs into series masters (last one per UID wins) and overrides.
        let mut masters: Vec<(&str, &Event)> = Vec::new();
        let mut master_index: HashMap<&str, usize> = HashMap::new();
        let mut overrides: Vec<(&str, &Event)> = Vec::new();
        let mut seen = 0;
        for event in calendar.events() {
            seen += 1;
            config.limits.check_events(seen)?;
            let Some(uid) = event.get_uid().map(str::trim).filter(|u| !u.is_empty()) else {
                continue;
            };
            if is_moreinlaw_origin(uid) || is_transparent(event) {
                continue;
            }
            if event.property_value("RECURRENCE-ID").is_some() {
                overrides.push((uid, event));
            } else if let Some(&i) = master_index.get(uid) {
                masters[i] = (uid, event);
            } else {
                master_index.insert(uid, masters.len());
                masters.push((uid, event));
            }
        }

        let mut skipped = 0;
        let mut series: Vec<Vec<(DateTime<Utc>, ExternalEvent)>> = Vec::new();
        let mut series_of: HashMap<&str, usize> = HashMap::new();
        for (uid, event) in &masters {
            match expand_master(uid, event, config, window) {
                Ok(occurrences) => {
                    series_of.insert(uid, series.len());
                    series.push(occurrences);
                }
                Err(e @ Error::Limit(_)) => return Err(e),
                Err(_) => skipped += 1,
            }
        }

        let mut moved: Vec<ExternalEvent> = Vec::new();
        for (uid, event) in &overrides {
            match parse_override(uid, event, config) {
                Ok((original_start, replacement)) => {
                    if let Some(&i) = series_of.get(uid) {
                        series[i].retain(|(start, _)| *start != original_start);
                    }
                    if in_window(replacement.start, replacement.end, window) {
                        moved.push(replacement);
                    }
                }
                Err(Error::Limit(l)) => return Err(Error::Limit(l)),
                Err(_) => skipped += 1,
            }
        }

        let events = series
            .into_iter()
            .flatten()
            .map(|(_, e)| e)
            .chain(moved)
            .collect();
        Ok(IcsReport {
            events: finish(events, config)?,
            skipped,
        })
    }
}

/// An event's times, worked out once and reused for every occurrence.
struct Times {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    all_day: bool,
    /// For all-day events: how many days it covers (at least 1).
    days: i64,
    kind: StartKind,
    /// Zone used to re-anchor floating and date-only starts.
    tz: Tz,
    /// DTSTART as written, without zone.
    local_start: NaiveDateTime,
}

fn parse_times(event: &Event, fallback: Tz) -> Result<Times> {
    let start = event.get_start().ok_or(Error::Time {
        reason: "missing start",
    })?;
    let duration = event.property_value("DURATION").and_then(parse_duration);

    match &start {
        DatePerhapsTime::Date(first) => {
            let days = match event.get_end() {
                Some(end) => (end.date_naive() - *first).num_days(),
                None => duration.map_or(1, |d| (d.num_seconds() + 86_399) / 86_400),
            }
            .max(1);
            let end_exclusive = *first + Duration::days(days);
            let (start, end) = day_range(*first, end_exclusive, fallback)?;
            Ok(Times {
                start,
                end,
                all_day: true,
                days,
                kind: StartKind::Date,
                tz: fallback,
                local_start: first.and_hms_opt(0, 0, 0).expect("midnight exists"),
            })
        }
        DatePerhapsTime::DateTime(dt) => {
            let (kind, tz, local_start) = match dt {
                CalendarDateTime::Utc(t) => (StartKind::Utc, Tz::UTC, t.naive_utc()),
                CalendarDateTime::Floating(n) => (StartKind::Floating, fallback, *n),
                CalendarDateTime::WithTimezone { date_time, tzid } => {
                    match tzid.trim().parse::<Tz>() {
                        Ok(tz) => (StartKind::Zoned, tz, *date_time),
                        // Not an IANA name (Outlook): treated as floating in the fallback zone.
                        Err(_) => (StartKind::Floating, fallback, *date_time),
                    }
                }
            };
            let start = date_time_to_utc(dt, fallback)?;
            let end = match event.get_end() {
                Some(end) => perhaps_to_utc(&end, fallback)?,
                None => start + duration.unwrap_or_else(Duration::zero),
            };
            if end < start {
                return Err(Error::Time {
                    reason: "end before start",
                });
            }
            Ok(Times {
                start,
                end,
                all_day: false,
                days: 0,
                kind,
                tz,
                local_start,
            })
        }
    }
}

fn date_time_to_utc(dt: &CalendarDateTime, fallback: Tz) -> Result<DateTime<Utc>> {
    match dt {
        CalendarDateTime::Utc(t) => Ok(*t),
        CalendarDateTime::Floating(n) => local_to_utc(*n, fallback),
        CalendarDateTime::WithTimezone { date_time, tzid } => {
            local_to_utc(*date_time, resolve_tz(tzid, fallback))
        }
    }
}

fn perhaps_to_utc(value: &DatePerhapsTime, fallback: Tz) -> Result<DateTime<Utc>> {
    match value {
        DatePerhapsTime::DateTime(dt) => date_time_to_utc(dt, fallback),
        DatePerhapsTime::Date(d) => {
            let next = d.succ_opt().ok_or(Error::Time {
                reason: "date out of range",
            })?;
            Ok(day_range(*d, next, fallback)?.0)
        }
    }
}

/// `PnW`, or `PnDTnHnMnS` with every part optional, with an optional leading sign.
fn parse_duration(text: &str) -> Option<Duration> {
    let text = text.trim();
    let (negative, text) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    let rest = text.strip_prefix('P')?;
    let mut seconds: i64 = 0;
    let mut digits = String::new();
    let mut in_time = false;
    let mut any = false;
    for c in rest.chars() {
        match c {
            '0'..='9' => digits.push(c),
            'T' if digits.is_empty() => in_time = true,
            'W' | 'D' | 'H' | 'M' | 'S' => {
                let n: i64 = digits.parse().ok()?;
                digits.clear();
                let unit = match (c, in_time) {
                    ('W', false) => 7 * 86_400,
                    ('D', false) => 86_400,
                    ('H', true) => 3_600,
                    ('M', true) => 60,
                    ('S', true) => 1,
                    _ => return None,
                };
                seconds = seconds.checked_add(n.checked_mul(unit)?)?;
                any = true;
            }
            _ => return None,
        }
    }
    if !digits.is_empty() || !any {
        return None;
    }
    Some(Duration::seconds(if negative { -seconds } else { seconds }))
}

fn is_transparent(event: &Event) -> bool {
    event
        .property_value("TRANSP")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("TRANSPARENT"))
}

fn status_of(event: &Event) -> EventStatus {
    match event.property_value("STATUS").map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("CANCELLED") => EventStatus::Cancelled,
        Some(s) if s.eq_ignore_ascii_case("TENTATIVE") => EventStatus::Tentative,
        _ => EventStatus::Confirmed,
    }
}

/// Title, and a link from `URL`, `X-GOOGLE-CONFERENCE`, or an `https://` `LOCATION`.
fn detail_of(event: &Event) -> Detail {
    let non_empty = |s: Option<&str>| {
        s.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let link = non_empty(event.get_url())
        .or_else(|| non_empty(event.property_value("X-GOOGLE-CONFERENCE")))
        .or_else(|| {
            non_empty(event.get_location())
                .filter(|l| l.to_ascii_lowercase().starts_with("https://"))
        });
    Detail {
        title: non_empty(event.get_summary()),
        link,
    }
}

fn single_event(uid: &str, event: &Event, t: &Times) -> ExternalEvent {
    ExternalEvent {
        source_id: String::new(),
        external_id: uid.to_owned(),
        start: t.start,
        end: t.end,
        all_day: t.all_day,
        status: status_of(event),
        detail: Some(detail_of(event)),
    }
}

/// True when `[start, end)` overlaps the window. A zero-length event counts when its start is
/// inside it.
fn in_window(start: DateTime<Utc>, end: DateTime<Utc>, window: Window) -> bool {
    if start == end {
        start >= window.from && start < window.to
    } else {
        start < window.to && end > window.from
    }
}

/// A master event: one event if it doesn't repeat, otherwise one per occurrence in the window.
/// Each item is paired with the occurrence's original start, which overrides refer to.
fn expand_master(
    uid: &str,
    event: &Event,
    config: &SourceConfig,
    window: Window,
) -> Result<Vec<(DateTime<Utc>, ExternalEvent)>> {
    let t = parse_times(event, config.fallback_tz)?;
    let base = single_event(uid, event, &t);

    let recurring =
        event.property_value("RRULE").is_some() || event.multi_properties().contains_key("RDATE");
    if !recurring {
        return Ok(if in_window(t.start, t.end, window) {
            vec![(t.start, base)]
        } else {
            Vec::new()
        });
    }

    let set = recurrence_set(event, &t)?;
    // An occurrence that started before the window may still run into it.
    let reach = if t.all_day {
        Duration::days(t.days + 1)
    } else {
        t.end - t.start
    };
    let search = Window {
        from: window.from - reach,
        to: window.to,
    };
    let starts = recurrence::expand(&set, t.kind, t.tz, search, &config.limits)?;

    let mut out = Vec::with_capacity(starts.len());
    for original in starts {
        let (start, end) = if t.all_day {
            let day = original.with_timezone(&t.tz).date_naive();
            match day_range(day, day + Duration::days(t.days), t.tz) {
                Ok(range) => range,
                Err(_) => continue,
            }
        } else {
            (original, original + (t.end - t.start))
        };
        if !in_window(start, end, window) {
            continue;
        }
        let mut occurrence = base.clone();
        occurrence.external_id = occurrence_id(uid, original);
        occurrence.start = start;
        occurrence.end = end;
        out.push((original, occurrence));
    }
    Ok(out)
}

/// The rule set for a recurring event.
///
/// UTC and IANA-zoned starts go through `icalendar`. Floating, date-only and Outlook-zoned
/// starts are written out by hand without any zone, because a `TZID` that isn't an IANA name
/// would make `rrule` reject the whole set; `recurrence::occurrences` then re-anchors them.
fn recurrence_set(event: &Event, t: &Times) -> Result<RRuleSet> {
    let bad = Error::Parse {
        format: "ics",
        reason: "bad recurrence rule",
    };
    if matches!(t.kind, StartKind::Utc | StartKind::Zoned) {
        return event.get_recurrence().map_err(|_| bad);
    }

    let dtstart = t.local_start.format(LOCAL_FORMAT).to_string();
    let mut text = format!("DTSTART:{dtstart}\n");
    match event.property_value("RRULE") {
        Some(rule) => {
            let _ = writeln!(text, "RRULE:{rule}");
        }
        // Like icalendar does: with no RRULE, DTSTART is itself the first occurrence.
        None => {
            let _ = writeln!(text, "RDATE:{dtstart}");
        }
    }
    for key in ["RDATE", "EXDATE"] {
        for prop in event.multi_properties().get(key).into_iter().flatten() {
            let values: Vec<String> = prop.value().split(',').map(local_value).collect();
            let _ = writeln!(text, "{key}:{}", values.join(","));
        }
    }
    text.parse::<RRuleSet>().map_err(|_| bad)
}

/// An RDATE/EXDATE value without its zone; a bare date becomes midnight.
fn local_value(value: &str) -> String {
    let value = value.trim();
    if value.len() == 8 && NaiveDate::parse_from_str(value, "%Y%m%d").is_ok() {
        format!("{value}T000000")
    } else {
        value.to_owned()
    }
}

/// An override (`RECURRENCE-ID`): returns the original start it replaces, and the event to use
/// instead, carrying that occurrence's id.
fn parse_override(
    uid: &str,
    event: &Event,
    config: &SourceConfig,
) -> Result<(DateTime<Utc>, ExternalEvent)> {
    let recurrence_id = event.get_recurrence_id().ok_or(Error::Time {
        reason: "bad recurrence id",
    })?;
    let original = perhaps_to_utc(&recurrence_id, config.fallback_tz)?;
    let t = parse_times(event, config.fallback_tz)?;
    let mut replacement = single_event(uid, event, &t);
    replacement.external_id = occurrence_id(uid, original);
    Ok((original, replacement))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Limit;
    use crate::mapping::{DetailLevel, SourceKind, SourceUrl};
    use chrono::TimeZone;
    use std::collections::HashSet;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 9, 0, 0, 0).unwrap()
    }

    fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
    }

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

    /// One VCALENDAR around the given VEVENT bodies (one per argument, `\n`-separated lines).
    fn calendar(events: &[&str]) -> Vec<u8> {
        let mut text = String::from("BEGIN:VCALENDAR\nVERSION:2.0\nPRODID:-//test//EN\n");
        for body in events {
            let _ = write!(text, "BEGIN:VEVENT\n{body}\nEND:VEVENT\n");
        }
        text.push_str("END:VCALENDAR\n");
        text.replace('\n', "\r\n").into_bytes()
    }

    fn run_with(config: &SourceConfig, events: &[&str]) -> Result<Vec<ExternalEvent>> {
        IcsSource.parse_at(&calendar(events), config, now())
    }

    fn run(events: &[&str]) -> Vec<ExternalEvent> {
        run_with(&config(), events).unwrap()
    }

    fn one(events: &[&str]) -> ExternalEvent {
        let mut out = run(events);
        assert_eq!(out.len(), 1, "{out:?}");
        out.remove(0)
    }

    #[test]
    fn utc_event_parses() {
        let e = one(&["UID:a\nDTSTART:20261210T010000Z\nDTEND:20261210T020000Z"]);
        assert_eq!(e.start, utc(2026, 12, 10, 1, 0));
        assert_eq!(e.end, utc(2026, 12, 10, 2, 0));
        assert_eq!(e.external_id, "a");
        assert_eq!(e.source_id, "website");
        assert!(!e.all_day);
    }

    #[test]
    fn tzid_event_converts_to_utc() {
        let e = one(&[
            "UID:a\nDTSTART;TZID=Asia/Manila:20261210T090000\nDTEND;TZID=Asia/Manila:20261210T100000",
        ]);
        assert_eq!(e.start, utc(2026, 12, 10, 1, 0));
        assert_eq!(e.end, utc(2026, 12, 10, 2, 0));
    }

    #[test]
    fn floating_event_uses_fallback_zone() {
        let e = one(&["UID:a\nDTSTART:20261210T090000\nDTEND:20261210T100000"]);
        assert_eq!(e.start, utc(2026, 12, 10, 1, 0));
    }

    #[test]
    fn unknown_tzid_uses_fallback_zone() {
        let e = one(&[
            "UID:a\nDTSTART;TZID=Singapore Standard Time:20261210T090000\nDTEND;TZID=Singapore Standard Time:20261210T100000",
        ]);
        assert_eq!(e.start, utc(2026, 12, 10, 1, 0));
    }

    #[test]
    fn all_day_blocks_whole_local_day() {
        let e = one(&["UID:a\nDTSTART;VALUE=DATE:20261210\nDTEND;VALUE=DATE:20261211"]);
        assert!(e.all_day);
        assert_eq!(e.start, utc(2026, 12, 9, 16, 0));
        assert_eq!(e.end, utc(2026, 12, 10, 16, 0));
    }

    #[test]
    fn all_day_without_end_is_one_day() {
        let e = one(&["UID:a\nDTSTART;VALUE=DATE:20261210"]);
        assert_eq!(e.end - e.start, Duration::days(1));
    }

    #[test]
    fn multi_day_all_day_spans_every_day() {
        let e = one(&["UID:a\nDTSTART;VALUE=DATE:20261210\nDTEND;VALUE=DATE:20261213"]);
        assert_eq!(e.start, utc(2026, 12, 9, 16, 0));
        assert_eq!(e.end, utc(2026, 12, 12, 16, 0));
    }

    #[test]
    fn duration_instead_of_dtend() {
        let e = one(&["UID:a\nDTSTART:20261210T010000Z\nDURATION:PT50M"]);
        assert_eq!(e.end, utc(2026, 12, 10, 1, 50));
    }

    #[test]
    fn no_end_and_no_duration_is_zero_length_and_never_blocks() {
        let e = one(&["UID:a\nDTSTART:20261210T010000Z"]);
        assert_eq!(e.start, e.end);
        assert!(!e.blocks_time());
    }

    #[test]
    fn durations_parse() {
        assert_eq!(parse_duration("PT50M"), Some(Duration::minutes(50)));
        assert_eq!(parse_duration("P1W"), Some(Duration::weeks(1)));
        assert_eq!(
            parse_duration("P1DT2H30M"),
            Some(Duration::hours(26) + Duration::minutes(30))
        );
        assert_eq!(parse_duration("-PT15M"), Some(Duration::minutes(-15)));
        for bad in ["", "P", "PT", "5M", "P1H", "PT5", "PTM"] {
            assert_eq!(parse_duration(bad), None, "{bad}");
        }
    }

    #[test]
    fn cancelled_event_is_marked_cancelled() {
        let e = one(&["UID:a\nDTSTART:20261210T010000Z\nDTEND:20261210T020000Z\nSTATUS:CANCELLED"]);
        assert_eq!(e.status, EventStatus::Cancelled);
        let e = one(&["UID:a\nDTSTART:20261210T010000Z\nDTEND:20261210T020000Z\nSTATUS:TENTATIVE"]);
        assert_eq!(e.status, EventStatus::Tentative);
    }

    #[test]
    fn transparent_event_is_skipped() {
        let out =
            run(&["UID:a\nDTSTART:20261210T010000Z\nDTEND:20261210T020000Z\nTRANSP:TRANSPARENT"]);
        assert!(out.is_empty());
    }

    #[test]
    fn event_without_uid_is_skipped() {
        assert!(run(&["DTSTART:20261210T010000Z\nDTEND:20261210T020000Z"]).is_empty());
    }

    #[test]
    fn moreinlaw_event_is_skipped() {
        let out = run(&[
            "UID:b42.morein.example@moreinlaw\nDTSTART:20261210T010000Z\nDTEND:20261210T020000Z",
            "UID:keep\nDTSTART:20261210T030000Z\nDTEND:20261210T040000Z",
        ]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].external_id, "keep");
    }

    #[test]
    fn weekly_rrule_expands_within_horizon() {
        let out =
            run(&["UID:w\nDTSTART:20261210T010000Z\nDTEND:20261210T020000Z\nRRULE:FREQ=WEEKLY"]);
        assert_eq!(out.len(), 13);
        let ids: HashSet<_> = out.iter().map(|e| e.external_id.clone()).collect();
        assert_eq!(ids.len(), 13);
        assert!(ids.contains("w#20261210T010000Z"));
        assert!(out.iter().all(|e| e.end - e.start == Duration::hours(1)));
    }

    #[test]
    fn exdate_removes_occurrence() {
        let out = run(&[
            "UID:w\nDTSTART:20261210T010000Z\nDTEND:20261210T020000Z\nRRULE:FREQ=WEEKLY\nEXDATE:20261217T010000Z",
        ]);
        assert_eq!(out.len(), 12);
        assert!(out.iter().all(|e| e.external_id != "w#20261217T010000Z"));
    }

    #[test]
    fn override_replaces_occurrence() {
        let out = run(&[
            "UID:w\nDTSTART:20261210T010000Z\nDTEND:20261210T020000Z\nRRULE:FREQ=WEEKLY",
            "UID:w\nRECURRENCE-ID:20261217T010000Z\nDTSTART:20261217T050000Z\nDTEND:20261217T060000Z",
        ]);
        assert_eq!(out.len(), 13);
        let moved: Vec<_> = out
            .iter()
            .filter(|e| e.external_id == "w#20261217T010000Z")
            .collect();
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].start, utc(2026, 12, 17, 5, 0));
        assert!(!out.iter().any(|e| e.start == utc(2026, 12, 17, 1, 0)));
    }

    #[test]
    fn override_without_master_is_kept_on_its_own() {
        let out = run(&[
            "UID:w\nRECURRENCE-ID:20261217T010000Z\nDTSTART:20261217T050000Z\nDTEND:20261217T060000Z",
        ]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].external_id, "w#20261217T010000Z");
    }

    #[test]
    fn cancelled_override_removes_the_block() {
        let out = run(&[
            "UID:w\nDTSTART:20261210T010000Z\nDTEND:20261210T020000Z\nRRULE:FREQ=WEEKLY;COUNT=2",
            "UID:w\nRECURRENCE-ID:20261217T010000Z\nDTSTART:20261217T010000Z\nDTEND:20261217T020000Z\nSTATUS:CANCELLED",
        ]);
        assert_eq!(out.len(), 2);
        let cancelled = out
            .iter()
            .find(|e| e.external_id == "w#20261217T010000Z")
            .unwrap();
        assert!(!cancelled.blocks_time());
    }

    #[test]
    fn floating_rrule_is_anchored_in_fallback_zone_not_server_zone() {
        let out = run(&[
            "UID:f\nDTSTART:20261210T090000\nDTEND:20261210T100000\nRRULE:FREQ=DAILY;COUNT=3",
        ]);
        let starts: Vec<_> = out.iter().map(|e| e.start).collect();
        assert_eq!(
            starts,
            vec![
                utc(2026, 12, 10, 1, 0),
                utc(2026, 12, 11, 1, 0),
                utc(2026, 12, 12, 1, 0)
            ]
        );
    }

    #[test]
    fn outlook_zoned_rrule_is_anchored_in_fallback_zone() {
        let out = run(&[
            "UID:o\nDTSTART;TZID=Singapore Standard Time:20261210T090000\nDTEND;TZID=Singapore Standard Time:20261210T100000\nRRULE:FREQ=WEEKLY;COUNT=2\nEXDATE;TZID=Singapore Standard Time:20261217T090000",
        ]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].start, utc(2026, 12, 10, 1, 0));
    }

    #[test]
    fn all_day_rrule_keeps_the_local_day() {
        let out = run(&[
            "UID:d\nDTSTART;VALUE=DATE:20261210\nDTEND;VALUE=DATE:20261211\nRRULE:FREQ=WEEKLY;COUNT=2",
        ]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].start, utc(2026, 12, 9, 16, 0));
        assert_eq!(out[1].start, utc(2026, 12, 16, 16, 0));
        assert!(out.iter().all(|e| e.all_day));
    }

    #[test]
    fn rrule_over_limit_is_an_error() {
        let mut c = config();
        c.limits.max_occurrences = 10;
        let r = run_with(
            &c,
            &["UID:m\nDTSTART:20261210T010000Z\nDTEND:20261210T010100Z\nRRULE:FREQ=MINUTELY"],
        );
        assert_eq!(r, Err(Error::Limit(Limit::Occurrences)));
    }

    #[test]
    fn rrule_ended_before_window_gives_nothing() {
        let out = run(&[
            "UID:w\nDTSTART:20260101T010000Z\nDTEND:20260101T020000Z\nRRULE:FREQ=WEEKLY;COUNT=3",
        ]);
        assert!(out.is_empty());
    }

    #[test]
    fn bad_rrule_skips_only_that_event() {
        let bytes = calendar(&[
            "UID:bad\nDTSTART:20261210T010000Z\nDTEND:20261210T020000Z\nRRULE:FREQ=SOMETIMES",
            "UID:ok\nDTSTART:20261211T010000Z\nDTEND:20261211T020000Z",
        ]);
        let report = IcsSource.parse_report(&bytes, &config(), now()).unwrap();
        assert_eq!(report.skipped, 1);
        assert_eq!(report.events.len(), 1);
        assert_eq!(report.events[0].external_id, "ok");
    }

    #[test]
    fn occurrence_in_a_dst_gap_is_skipped() {
        let mut c = config();
        c.fallback_tz = "America/New_York".parse().unwrap();
        let now = utc(2026, 3, 1, 0, 0);
        let bytes = calendar(&[
            "UID:g\nDTSTART:20260301T023000\nDTEND:20260301T033000\nRRULE:FREQ=WEEKLY;COUNT=3",
        ]);
        let out = IcsSource.parse_at(&bytes, &c, now).unwrap();
        // 2026-03-08 02:30 doesn't exist in New York.
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].start, utc(2026, 3, 1, 7, 30));
    }

    #[test]
    fn event_outside_window_is_dropped() {
        assert!(run(&["UID:a\nDTSTART:20270601T010000Z\nDTEND:20270601T020000Z"]).is_empty());
        assert!(run(&["UID:b\nDTSTART:20261001T010000Z\nDTEND:20261001T020000Z"]).is_empty());
    }

    #[test]
    fn past_week_event_is_kept() {
        let e = one(&["UID:a\nDTSTART:20261205T010000Z\nDTEND:20261205T020000Z"]);
        assert_eq!(e.start, utc(2026, 12, 5, 1, 0));
    }

    #[test]
    fn busy_only_strips_title() {
        let e = one(&["UID:a\nDTSTART:20261210T010000Z\nDTEND:20261210T020000Z\nSUMMARY:Client X"]);
        assert_eq!(e.detail, None);
    }

    #[test]
    fn full_detail_keeps_title_and_meet_link() {
        let mut c = config();
        c.detail = DetailLevel::Full;
        let out = run_with(&c, &["UID:a\nDTSTART:20261210T010000Z\nDTEND:20261210T020000Z\nSUMMARY:Client X\nX-GOOGLE-CONFERENCE:https://meet.google.com/abc-defg-hij"]).unwrap();
        let detail = out[0].detail.as_ref().unwrap();
        assert_eq!(detail.title.as_deref(), Some("Client X"));
        assert_eq!(
            detail.link.as_deref(),
            Some("https://meet.google.com/abc-defg-hij")
        );
    }

    #[test]
    fn https_location_is_a_link_but_a_room_is_not() {
        let mut c = config();
        c.detail = DetailLevel::Full;
        let out = run_with(&c, &[
            "UID:a\nDTSTART:20261210T010000Z\nDTEND:20261210T020000Z\nLOCATION:https://zoom.example/j/1",
            "UID:b\nDTSTART:20261211T010000Z\nDTEND:20261211T020000Z\nLOCATION:Room 4",
        ]).unwrap();
        assert_eq!(
            out[0].detail.as_ref().unwrap().link.as_deref(),
            Some("https://zoom.example/j/1")
        );
        assert_eq!(out[1].detail.as_ref().unwrap().link, None);
    }

    #[test]
    fn not_utf8_is_parse_error() {
        let r = IcsSource.parse_at(&[0xff, 0xfe, 0x00], &config(), now());
        assert_eq!(
            r,
            Err(Error::Parse {
                format: "ics",
                reason: "not UTF-8"
            })
        );
    }

    #[test]
    fn malformed_is_parse_error() {
        let r = IcsSource.parse_at(b"BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\n", &config(), now());
        assert_eq!(
            r,
            Err(Error::Parse {
                format: "ics",
                reason: "malformed calendar"
            })
        );
    }

    #[test]
    fn oversized_is_limit_error() {
        let mut c = config();
        c.limits.max_bytes = 10;
        let r = IcsSource.parse_at(&calendar(&["UID:a\nDTSTART:20261210T010000Z"]), &c, now());
        assert_eq!(r, Err(Error::Limit(Limit::Bytes)));
    }
}
