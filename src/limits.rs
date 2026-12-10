//! Upper bounds on how much work one source may cause. A hostile or broken feed
//! (a 2 GB file, a rule that repeats every second) must not stall the instance's sync worker.
//!
use crate::error::{Error, Limit, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    ///largets response body accepted, in bytes
    pub max_bytes: usize,
    ///most events a source may list (before recurrence expansion)
    pub max_events: usize,
    ///most occurrences one recurring event may expand into
    pub max_occurrences: usize,
    /// how many days ahead recurring events are expanded
    pub horizon_days: u32,
    /// how many days back events are still kept, so this week's external blocks stay visible
    pub lookback_days: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes: 5 * 1024 * 1024,
            max_events: 10_000,
            max_occurrences: 5_000,
            horizon_days: 90,
            lookback_days: 7,
        }
    }
}

impl Limits {
    pub fn check_bytes(&self, len: usize) -> Result<()> {
        check(len, self.max_bytes, Limit::Bytes)
    }

    pub fn check_events(&self, count: usize) -> Result<()> {
        check(count, self.max_events, Limit::Events)
    }

    pub fn check_occurrences(&self, count: usize) -> Result<()> {
        check(count, self.max_occurrences, Limit::Occurrences)
    }
}

fn check(value: usize, max: usize, which: Limit) -> Result<()> {
    if value > max {
        Err(Error::Limit(which))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn at_the_limit_is_allowed_one_over_is_not() {
        let l = Limits::default();
        assert!(l.check_events(l.max_events).is_ok());
        assert_eq!(
            l.check_events(l.max_events + 1),
            Err(Error::Limit(Limit::Events))
        );
    }
    #[test]
    fn default_horizon_is_90_days() {
        assert_eq!(Limits::default().horizon_days, 90);
    }
    #[test]
    fn default_lookback_is_7_days() {
        assert_eq!(Limits::default().lookback_days, 7);
    }
}
