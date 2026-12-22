//! The day's cap on model calls, and the event each call leaves.
//!
//! ponytail: this caps calls, not money: with a command as the model there is no usage figure.
//! Tokens are counted when the model module reports usage.
//!
//! A day is the local calendar day. A call is counted when it is about to start, so calls in
//! flight together cannot pass the cap; the cap is held by the program, never by the model.
//! The count survives a restart: each call is written down (`EventLog::reserve_call`) before
//! its child starts, so a call killed with the program still counts, and a call over midnight
//! counts on the day it began. The `model_call` event, with the duration, is written when the
//! call ends.
//!
//! The calls about mail take from the same count and have a share of it (kureha#228): past the
//! share no mail call starts, and the rest of the day's calls stays for everything else. Such a
//! call is taken before the mail is handed over ([`MailCall`]), so that no mail is recorded as
//! handed over for a call the cap then refuses.

use super::ModelError;
use crate::store::{self, EventLog};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// The calls allowed a day unless the setting says otherwise.
pub const DEFAULT_DAILY_CAP: u32 = 200;

/// The most of the day's calls that judging mail and writing drafts take together unless the
/// setting says otherwise; with a smaller day's cap, at most three fifths of it (which 120 is of
/// 200), so that a lowered cap still leaves calls for the person.
pub const DEFAULT_MAIL_SHARE: u32 = 120;

/// How many calls were taken on one day.
pub struct DailyCap {
    limit: u32,
    /// Mail's share as set; `None` is the default.
    mail_share: Option<u32>,
    day: Option<Date>,
    used: u32,
    /// How many of `used` were about mail.
    mail_used: u32,
}

impl DailyCap {
    pub fn new(limit: u32) -> Self {
        DailyCap {
            limit,
            mail_share: None,
            day: None,
            used: 0,
            mail_used: 0,
        }
    }

    pub fn limit(&self) -> u32 {
        self.limit
    }

    pub fn set_limit(&mut self, limit: u32) {
        self.limit = limit;
    }

    pub fn set_mail_share(&mut self, share: Option<u32>) {
        self.mail_share = share;
    }

    /// The most calls a day about mail.
    pub fn mail_share(&self) -> u32 {
        let part = u64::from(self.limit) * 3 / 5;
        self.mail_share
            .unwrap_or_else(|| DEFAULT_MAIL_SHARE.min(part as u32))
    }

    /// Calls about mail already taken on the day given to [`DailyCap::seed`].
    pub fn seed_mail(&mut self, used: u32) {
        self.mail_used = used;
    }

    /// Whether a call about mail can start on `today`: neither mail's share nor the day's cap is
    /// used up.
    pub fn mail_left(&mut self, today: Date) -> bool {
        self.turn(today);
        self.mail_used < self.mail_share() && self.used < self.limit
    }

    /// Takes one call about mail on `today`; false, taking nothing, when none is left for mail.
    pub fn take_mail(&mut self, today: Date) -> bool {
        if !self.mail_left(today) || !self.take(today) {
            return false;
        }
        self.mail_used += 1;
        true
    }

    /// Gives back a call about mail taken on `day` that did not start; on a later day there is
    /// nothing to give back.
    fn give_back_mail(&mut self, day: Date) {
        if self.day == Some(day) {
            self.used = self.used.saturating_sub(1);
            self.mail_used = self.mail_used.saturating_sub(1);
        }
    }

    /// A new day starts from none.
    fn turn(&mut self, today: Date) {
        if self.day != Some(today) {
            self.day = Some(today);
            self.used = 0;
            self.mail_used = 0;
        }
    }

    /// Calls already taken on `today` (calls made before a restart, read from the log).
    pub fn seed(&mut self, today: Date, used: u32) {
        self.day = Some(today);
        self.used = used;
    }

    /// Takes one call on `today`; false, taking nothing, when the day's cap is used up. A new
    /// day starts from none.
    pub fn take(&mut self, today: Date) -> bool {
        self.turn(today);
        if self.used >= self.limit {
            return false;
        }
        self.used += 1;
        true
    }
}

/// A call about mail taken from the day's cap and mail's share, not started yet. Dropped before
/// [`MailCall::start`], it is given back.
pub struct MailCall {
    cap: Arc<Mutex<DailyCap>>,
    day: Date,
    started: bool,
}

impl MailCall {
    /// Takes a call about mail; `None` when none is left for mail today.
    pub fn take(cap: &Arc<Mutex<DailyCap>>) -> Option<Self> {
        Self::take_on(cap, today())
    }

    fn take_on(cap: &Arc<Mutex<DailyCap>>, day: Date) -> Option<Self> {
        cap.lock().unwrap().take_mail(day).then(|| MailCall {
            cap: cap.clone(),
            day,
            started: false,
        })
    }

    /// The call is about to start at `at`: it is written down and stays counted, on the day it
    /// starts also when it was taken before midnight. When it cannot be, it is given back and
    /// must not start.
    pub fn start(mut self, events: Option<&EventLog>, at: Timestamp) -> Result<(), ModelError> {
        let day = TimeZone::system().to_datetime(at).date();
        if self.day != day {
            let mut cap = self.cap.lock().unwrap();
            if !cap.take_mail(day) {
                return Err(ModelError::CapReached(cap.mail_share().min(cap.limit())));
            }
            drop(cap);
            // The day it was taken on is over: nothing of it is left to give back.
            self.day = day;
        }
        if let Some(events) = events {
            events
                .reserve_mail_call(at)
                .map_err(|e| ModelError::Failed(format!("could not count the call: {e}")))?;
        }
        self.started = true;
        Ok(())
    }
}

impl Drop for MailCall {
    fn drop(&mut self) {
        if !self.started {
            self.cap.lock().unwrap().give_back_mail(self.day);
        }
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

/// How many model calls were written down since the local day began. When they cannot be read
/// the answer is "all of them", so no call starts on a count that is not known.
pub fn calls_today(events: &EventLog) -> u32 {
    events.calls_since(day_start()).unwrap_or_else(|e| {
        eprintln!("kureha: could not count today's model calls, so none will start: {e}");
        u32::MAX
    })
}

/// As [`calls_today`], the calls about mail alone.
pub fn mail_calls_today(events: &EventLog) -> u32 {
    events.mail_calls_since(day_start()).unwrap_or_else(|e| {
        eprintln!("kureha: could not count today's calls about mail, so none will start: {e}");
        u32::MAX
    })
}

/// Writes the call's event when dropped, so a call whose task stop aborts is written too.
pub struct CallRecord {
    events: Option<Arc<EventLog>>,
    what: &'static str,
    start: Instant,
    outcome: &'static str,
}

impl CallRecord {
    pub fn start(events: Option<Arc<EventLog>>, what: &'static str) -> Self {
        CallRecord {
            events,
            what,
            start: Instant::now(),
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
                    "duration_ms={} outcome={}",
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
    fn a_call_killed_before_it_ended_still_counts_after_a_restart_and_one_from_yesterday_does_not()
    {
        let dir = std::env::temp_dir().join(format!("kureha-cap-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("k.db");
        let start = day_start();
        {
            let log = EventLog::open(&path).unwrap();
            let yesterday = Timestamp::from_second(start.as_second() - 60).unwrap();
            log.reserve_call(yesterday).unwrap();
            // Reserved, and the program is killed: no `model_call` event is ever written.
            log.reserve_call(Timestamp::now()).unwrap();
        }
        let restarted = EventLog::open(&path).unwrap();
        assert_eq!(calls_today(&restarted), 1);
        let mut cap = DailyCap::new(1);
        cap.seed(today(), calls_today(&restarted));
        assert!(!cap.take(today()), "the killed call used the cap");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mails_share_leaves_the_rest_and_a_new_day_starts_from_none() {
        let mut cap = DailyCap::new(5);
        assert_eq!(cap.mail_share(), 3);
        assert!((0..3).all(|_| cap.take_mail(day(1))));
        assert!(!cap.mail_left(day(1)) && !cap.take_mail(day(1)));
        assert!(cap.take(day(1)) && cap.take(day(1)) && !cap.take(day(1)));
        assert!(cap.take_mail(day(2)));
        // The day's cap still bounds mail when others used it.
        let mut cap = DailyCap::new(1);
        cap.set_mail_share(Some(1));
        assert!(cap.take(day(1)) && !cap.take_mail(day(1)));
    }

    #[test]
    fn a_taken_mail_call_holds_its_place_and_is_given_back_only_when_it_did_not_start() {
        let cap = Arc::new(Mutex::new(DailyCap::new(5)));
        cap.lock().unwrap().seed(today(), 4);
        let call = MailCall::take(&cap).expect("the last call of the day");
        // Another call cannot take it meanwhile.
        assert!(!cap.lock().unwrap().take(today()));
        drop(call);
        let call = MailCall::take(&cap).expect("it was given back");
        call.start(None, Timestamp::now()).unwrap();
        assert!(MailCall::take(&cap).is_none());
        assert!(!cap.lock().unwrap().take(today()));
    }

    #[test]
    fn a_mail_call_taken_before_midnight_counts_on_the_day_it_starts() {
        let cap = Arc::new(Mutex::new(DailyCap::new(5)));
        let call = MailCall::take_on(&cap, today().yesterday().unwrap()).unwrap();
        call.start(None, Timestamp::now()).unwrap();
        // Two of mail's three calls are left today.
        let mut cap = cap.lock().unwrap();
        assert!(cap.take_mail(today()) && cap.take_mail(today()) && !cap.take_mail(today()));
    }

    #[test]
    fn a_mail_call_that_cannot_be_written_down_is_given_back() {
        let dir = std::env::temp_dir().join(format!("kureha-cap-mail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let log = EventLog::open(&dir.join("k.db")).unwrap();
        log.with_conn(|c| c.execute("DROP TABLE model_start", []))
            .unwrap();
        let cap = Arc::new(Mutex::new(DailyCap::new(1)));
        cap.lock().unwrap().set_mail_share(Some(1));
        let call = MailCall::take(&cap).unwrap();
        assert!(matches!(
            call.start(Some(&log), Timestamp::now()),
            Err(ModelError::Failed(_))
        ));
        assert!(
            cap.lock().unwrap().take_mail(today()),
            "both counts are back"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_default_share_is_120_and_less_under_a_lowered_cap() {
        assert_eq!(DailyCap::new(DEFAULT_DAILY_CAP).mail_share(), 120);
        assert_eq!(DailyCap::new(u32::MAX).mail_share(), 120);
        assert_eq!(DailyCap::new(100).mail_share(), 60);
    }

    #[test]
    fn a_seeded_count_counts_against_the_cap() {
        let mut cap = DailyCap::new(3);
        cap.seed(day(1), 3);
        assert!(!cap.take(day(1)));
    }
}
