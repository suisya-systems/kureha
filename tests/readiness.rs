//! kureha#92: `kureha ready` counts told, lost, restarts and the median from the event log, and
//! an empty or too short record does not pass.

use jiff::Timestamp;
use kureha::bot::readiness::{Targets, count, missing};
use kureha::store::{self, Event, kind};

fn t(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn ev(at: &str, k: &str, r: &str, d: &str) -> Event {
    Event {
        id: 0,
        at: t(at),
        kind: k.into(),
        reference: r.into(),
        detail: d.into(),
    }
}

#[test]
fn empty_record_does_not_pass_readiness() {
    let n = count(&[], t("2026-01-08T00:00:00Z"));
    let m = missing(&n, &Targets::default());
    assert_eq!(m.len(), 3, "told, restarts and median are missing: {m:?}");
    // Settings of zero do not let an empty record through either: there is no median.
    let zero = Targets {
        told: 0,
        lost_max: 0,
        restarts: 0,
        median_s: 120,
    };
    assert!(!missing(&n, &zero).is_empty());
}

/// An entry observed at `at`, asked at `asked`, its notice sent at `sent`.
fn told(log: &mut Vec<Event>, id: &str, at: &str, asked: &str, sent: &str) {
    let detail = format!("version v asked_at={asked}");
    log.push(ev(at, kind::OBSERVATION_RECORDED, id, &detail));
    log.push(ev(
        at,
        kind::NOTICE_QUEUED,
        &store::notice_ref(t(at)),
        "1 new",
    ));
    log.push(ev(sent, kind::NOTICE_SENT, &store::notice_ref(t(at)), ""));
}

#[test]
fn a_record_that_meets_the_count_passes() {
    let mut log = vec![ev("2026-01-01T00:00:00Z", kind::START, "bot", "")];
    for i in 0..3 {
        let at = format!("2026-01-0{}T01:00:00Z", i + 2);
        log.push(ev(&at, kind::START, "bot", ""));
    }
    for i in 0..20 {
        let at = format!("2026-01-03T10:{i:02}:00Z");
        let sent = format!("2026-01-03T10:{i:02}:30Z");
        told(&mut log, &format!("answers:{i}"), &at, &at, &sent);
    }
    let n = count(&log, t("2026-01-08T00:00:00Z"));
    assert_eq!(
        (n.told, n.lost, n.restarts, n.median_s),
        (20, 0, 3, Some(30))
    );
    assert!(missing(&n, &Targets::default()).is_empty());
}

#[test]
fn a_lost_entry_and_a_slow_median_fail() {
    let mut log = vec![ev("2026-01-01T00:00:00Z", kind::START, "bot", "")];
    told(
        &mut log,
        "answers:1",
        "2026-01-02T10:00:00Z",
        "2026-01-02T09:50:00Z",
        "2026-01-02T10:00:30Z",
    );
    // Gone and never told.
    log.push(ev(
        "2026-01-02T11:00:00Z",
        kind::OBSERVATION_RECORDED,
        "answers:2",
        "version v",
    ));
    log.push(ev(
        "2026-01-02T11:01:00Z",
        kind::GONE,
        "answers:2",
        "version v",
    ));
    // Still open and not told: waiting, not lost.
    log.push(ev(
        "2026-01-02T12:00:00Z",
        kind::OBSERVATION_RECORDED,
        "answers:3",
        "version v",
    ));
    let n = count(&log, t("2026-01-08T00:00:00Z"));
    assert_eq!((n.told, n.lost, n.waiting, n.restarts), (1, 1, 1, 0));
    assert_eq!(n.median_s, Some(630));
    let m = missing(&n, &Targets::default());
    assert_eq!(m.len(), 4, "{m:?}");
}
