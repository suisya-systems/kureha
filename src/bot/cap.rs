//! The day's cap on model calls, and the event each call leaves.
//!
//! ponytail: this caps calls, not money: with a command as the model there is no usage figure.
//! Tokens are counted when the model module reports usage.
//!
//! A day is the local calendar day. A call is counted when it is about to start, so calls in
//! flight together cannot pass the cap; the cap is held by the program, never by the model.
//! The count survives a restart through the events, each of which says when its call began, so
//! a call over midnight counts on the day it began. A call still running when the program is
//! killed leaves no event and is not counted after the restart.

use crate::store::{self, EventLog};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use std::sync::Arc;
use std::time::Instant;

/// The calls allowed a day unless the setting says otherwise.
pub const DEFAULT_DAILY_CAP: u32 = 200;

/// How many calls were taken on one day.
pub struct DailyCap {
    limit: u32,
    day: Option<Date>,
    used: u32,
}

impl DailyCap {
    pub fn new(limit: u32) -> Self {
        DailyCap {
            limit,
            day: None,
            used: 0,
        }
    }

    pub fn limit(&self) -> u32 {
        self.limit
    }

    pub fn set_limit(&mut self, limit: u32) {
        self.limit = limit;
    }

    /// Calls already taken on `today` (calls made before a restart, read from the log).
    pub fn seed(&mut self, today: Date, used: u32) {
        self.day = Some(today);
        self.used = used;
    }

    /// Takes one call on `today`; false, taking nothing, when the day's cap is used up. A new
    /// day starts from none.
    pub fn take(&mut self, today: Date) -> bool {
        if self.day != Some(today) {
            self.day = Some(today);
            self.used = 0;
        }
        if self.used >= self.limit {
            return false;
        }
        self.used += 1;
        true
    }
}

/// The local date now.
pub fn today() -> Date {
    TimeZone::system().to_datetime(Timestamp::now()).date()
}

/// The start of the local day now.
pub fn day_start() -> Timestamp {
    let zone = TimeZone::system();
    let now = Timestamp::now();
    zone.to_timestamp(zone.to_datetime(now).date().at(0, 0, 0, 0))
        .unwrap_or(now)
}

/// How many model calls the log holds since the local day began.
pub fn calls_today(events: &EventLog) -> u32 {
    events.count_since(store::kind::MODEL_CALL, day_start())
}

/// Writes the call's event when dropped, so a call whose task stop aborts is written too.
pub struct CallRecord {
    events: Option<Arc<EventLog>>,
    what: &'static str,
    start: Instant,
    /// When the call began: it counts against that day, whenever it ends.
    started_at: Timestamp,
    outcome: &'static str,
}

impl CallRecord {
    pub fn start(events: Option<Arc<EventLog>>, what: &'static str) -> Self {
        CallRecord {
            events,
            what,
            start: Instant::now(),
            started_at: Timestamp::now(),
            outcome: "dropped",
        }
    }

    pub fn finish(&mut self, outcome: &'static str) {
        self.outcome = outcome;
    }
}

impl Drop for CallRecord {
    fn drop(&mut self) {
        if let Some(events) = &self.events {
            events.record(
                store::kind::MODEL_CALL,
                self.what,
                &format!(
                    "started={} duration_ms={} outcome={}",
                    self.started_at,
                    self.start.elapsed().as_millis(),
                    self.outcome
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(d: i8) -> Date {
        Date::constant(2026, 12, d)
    }

    #[test]
    fn the_cap_refuses_past_its_limit_and_a_new_day_starts_from_none() {
        let mut cap = DailyCap::new(2);
        assert!(cap.take(day(1)) && cap.take(day(1)));
        assert!(!cap.take(day(1)));
        assert!(cap.take(day(2)));
    }

    #[test]
    fn a_call_that_began_before_the_day_is_not_counted_after_a_restart() {
        let dir = std::env::temp_dir().join(format!("kureha-cap-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let log = EventLog::open(&dir.join("k.db")).unwrap();
        let start = day_start();
        let before: Timestamp = Timestamp::from_second(start.as_second() - 60).unwrap();
        let kind = store::kind::MODEL_CALL;
        // Written now, but begun a minute before the day: yesterday's call.
        log.record(
            kind,
            "dm",
            &format!("started={before} duration_ms=90000 outcome=ok"),
        );
        log.record(
            kind,
            "dm",
            &format!("started={start} duration_ms=5 outcome=ok"),
        );
        assert_eq!(log.count_since(kind, start), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_seeded_count_counts_against_the_cap() {
        let mut cap = DailyCap::new(3);
        cap.seed(day(1), 3);
        assert!(!cap.take(day(1)));
    }
}
