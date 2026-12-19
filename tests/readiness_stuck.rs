//! kureha#92: an entry open and never told counts as lost once it is older than the time a
//! telling must meet; a younger one is only waiting.

use jiff::Timestamp;
use kureha::bot::readiness::{Targets, count, missing, render};
use kureha::store::{Event, kind};

fn t(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn open_entry() -> Vec<Event> {
    vec![Event {
        id: 0,
        at: t("2026-01-02T12:00:00Z"),
        kind: kind::OBSERVATION_RECORDED.into(),
        reference: "answers:1".into(),
        detail: "version v asked_at=2026-01-02T12:00:00Z".into(),
    }]
}

#[test]
fn an_entry_that_went_untold_and_came_back_is_lost_once() {
    let targets = Targets::default();
    let mut log = open_entry();
    log.push(Event {
        id: 0,
        at: t("2026-01-02T12:00:30Z"),
        kind: kind::GONE.into(),
        reference: "answers:1".into(),
        detail: "version v".into(),
    });
    log.push(Event {
        id: 0,
        at: t("2026-01-02T12:01:00Z"),
        kind: kind::OBSERVATION_RECORDED.into(),
        reference: "answers:1".into(),
        detail: "version v asked_at=2026-01-02T12:01:00Z".into(),
    });
    let n = count(&log, t("2026-01-02T13:00:00Z"));
    assert_eq!(n.lost_by(&targets), 1);
}

#[test]
fn an_open_untold_entry_is_waiting_while_young_and_lost_when_old() {
    let targets = Targets::default();
    let log = open_entry();

    let young = count(&log, t("2026-01-02T12:01:00Z"));
    assert_eq!(
        (young.lost_by(&targets), young.waiting_by(&targets)),
        (0, 1)
    );

    let old = count(&log, t("2026-01-02T12:03:00Z"));
    assert_eq!((old.lost_by(&targets), old.waiting_by(&targets)), (1, 0));
    assert!(
        missing(&old, &targets)
            .iter()
            .any(|l| l.starts_with("取りこぼし")),
        "a stuck entry fails readiness"
    );
    assert!(render(&old, &targets).contains("取りこぼし\t1 件"));

    // The age limit is the median setting, not a new one.
    let long = Targets {
        median_s: 600,
        ..targets
    };
    assert_eq!(old.lost_by(&long), 0);
}
