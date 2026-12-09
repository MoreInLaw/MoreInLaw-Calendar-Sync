//! The origin marker: how MoreInLaw recognises calendar events it wrote itself.
//!
//! Every event MoreInLaw puts into an outside calendar, whether a busy-feed entry (FR-23) or a
//! two-way write (FR-35), has the UID `{booking-id}.{instance-host}@moreinlaw`. On import,
//! events carrying it are skipped (FR-17), so MoreInLaw bookings never come back as external
//! blocks. The writer uses the host part to touch only its own events (FR-34).
//!
//! The format is meant to move into `moreinlaw-kernel` 0.7 (REQUIREMENTS §8); this module then
//! becomes a re-export.

use std::fmt;

/// Ending shared by every MoreInLaw-written UID. Compared without regard to ASCII case.
pub const UID_SUFFIX: &str = "@moreinlaw";

const MAX_BOOKING_ID_LEN: usize = 64;
const MAX_HOST_LEN: usize = 253;
const MAX_LABEL_LEN: usize = 63;

/// Which instance wrote an event, and for which of its bookings.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OriginMarker {
    booking_id: String,
    instance_host: String,
}

impl OriginMarker {
    /// Returns `None` if either part would make an invalid or ambiguous UID. The booking id must
    /// be 1–64 ASCII letters, digits, `-` or `_` (no `.`, which separates it from the host). The
    /// host must be a DNS name; it is stored lower-cased.
    pub fn new(booking_id: &str, instance_host: &str) -> Option<Self> {
        let host = instance_host.to_ascii_lowercase();
        if valid_booking_id(booking_id) && valid_host(&host) {
            Some(Self {
                booking_id: booking_id.to_owned(),
                instance_host: host,
            })
        } else {
            None
        }
    }

    pub fn booking_id(&self) -> &str {
        &self.booking_id
    }

    pub fn instance_host(&self) -> &str {
        &self.instance_host
    }

    /// The UID to write on the outside event.
    pub fn to_uid(&self) -> String {
        format!("{}.{}{}", self.booking_id, self.instance_host, UID_SUFFIX)
    }

    /// Reads a marker back from a UID. `None` for UIDs MoreInLaw didn't write, and for
    /// malformed ones that merely end in `@moreinlaw`.
    pub fn parse(uid: &str) -> Option<Self> {
        let (booking_id, host) = strip_suffix(uid.trim())?.split_once('.')?;
        Self::new(booking_id, host)
    }

    /// True when this marker was written by `instance_host`. Each instance only updates or
    /// deletes events it wrote itself (FR-34).
    pub fn is_from(&self, instance_host: &str) -> bool {
        self.instance_host.eq_ignore_ascii_case(instance_host)
    }
}

impl fmt::Display for OriginMarker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_uid())
    }
}

/// True when an imported event must be skipped because MoreInLaw wrote it (FR-17).
///
/// Deliberately looser than [`OriginMarker::parse`]: anything ending in `@moreinlaw` is
/// skipped, even if malformed, because importing one of our own events back is the loop this
/// marker exists to stop.
pub fn is_moreinlaw_origin(uid: &str) -> bool {
    strip_suffix(uid.trim()).is_some()
}

/// The UID without its `@moreinlaw` ending, or `None` if it doesn't have one.
fn strip_suffix(uid: &str) -> Option<&str> {
    let cut = uid.len().checked_sub(UID_SUFFIX.len())?;
    // `get` instead of slicing: a non-ASCII UID may not have a char boundary at `cut`.
    let tail = uid.get(cut..)?;
    if tail.eq_ignore_ascii_case(UID_SUFFIX) {
        uid.get(..cut)
    } else {
        None
    }
}

fn valid_booking_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_BOOKING_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= MAX_HOST_LEN
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= MAX_LABEL_LEN
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let m = OriginMarker::new("b42", "morein.salengalaw.com").unwrap();
        assert_eq!(m.to_uid(), "b42.morein.salengalaw.com@moreinlaw");
        assert_eq!(OriginMarker::parse(&m.to_uid()), Some(m));
    }

    #[test]
    fn host_keeps_its_dots() {
        let m = OriginMarker::parse("b42.morein.salengalaw.com@moreinlaw").unwrap();
        assert_eq!(m.booking_id(), "b42");
        assert_eq!(m.instance_host(), "morein.salengalaw.com");
    }

    #[test]
    fn suffix_and_host_ignore_case() {
        let m = OriginMarker::parse("B42.MoreIn.PH@MoreInLaw").unwrap();
        assert_eq!(m.booking_id(), "B42");
        assert_eq!(m.instance_host(), "morein.ph");
        assert!(m.is_from("MOREIN.PH"));
        assert!(!m.is_from("morein.salengalaw.com"));
    }

    #[test]
    fn rejects_foreign_and_malformed() {
        for uid in [
            "",
            "abc123@google.com",
            "@moreinlaw",
            ".morein.ph@moreinlaw",
            "b42.@moreinlaw",
            "b42.-bad.com@moreinlaw",
            "b42.morein..ph@moreinlaw",
            "b42.morein.ph@moreinlaw.evil.com",
        ] {
            assert_eq!(OriginMarker::parse(uid), None, "{uid}");
        }
    }

    #[test]
    fn booking_id_cannot_contain_a_dot() {
        assert_eq!(OriginMarker::new("b.42", "morein.ph"), None);
    }

    #[test]
    fn import_skips_anything_ending_in_suffix() {
        assert!(is_moreinlaw_origin("b42.morein.ph@moreinlaw"));
        assert!(is_moreinlaw_origin("garbage@MOREINLAW"));
        assert!(!is_moreinlaw_origin("abc123@google.com"));
        assert!(!is_moreinlaw_origin("moreinlaw"));
    }

    #[test]
    fn non_ascii_does_not_panic() {
        for uid in ["ñ", "éééééééé@moreinla", "ü.morein.ph@moreinlaw"] {
            let _ = OriginMarker::parse(uid);
            let _ = is_moreinlaw_origin(uid);
        }
    }
}
