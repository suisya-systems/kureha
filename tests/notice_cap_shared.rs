//! kureha#95: the day's cap of non-urgent notices is one cap. A notice the partner raised
//! counts towards it in the morning list's and the returns' count (`store::non_urgent_count`).

use jiff::Timestamp;
use kureha::store::{self, DayCap, EventLog, Morning};
use std::path::{Path, PathBuf};

fn fresh_db(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("notice-cap-{name}.db"));
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    path
}

fn at(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn day(limit: u32) -> DayCap {
    DayCap {
        from: at("2026-12-19T00:00:00Z"),
        to: at("2026-12-20T00:00:00Z"),
        limit,
    }
}

/// Writes the event a queued partner notice leaves, at `when`.
fn partner_notice(path: &Path, when: &str) {
    let conn = store::open(path).unwrap();
    store::append(
        &conn,
        at(when),
        "notice_queued",
        "partner-notice@notice 2026-12-19 09:00#1",
        "partner notice resting on rows 7",
    )
    .unwrap();
}

#[test]
fn a_morning_list_past_the_cap_counting_the_partners_notice_is_capped() {
    let path = fresh_db("morning");
    partner_notice(&path, "2026-12-19T03:00:00Z");
    let events = EventLog::open(&path).unwrap();
    let now = at("2026-12-19T05:00:00Z");
    let got = events
        .queue_morning("2026-12-19 14:00", now, day(1), &[7], "list")
        .unwrap();
    assert_eq!(got, Morning::Capped);
    let conn = store::open(&path).unwrap();
    let capped = store::events(&conn, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "capped")
        .count();
    assert_eq!(capped, 1);
}

#[test]
fn a_partner_notice_of_another_day_does_not_count() {
    let path = fresh_db("other-day");
    partner_notice(&path, "2026-12-18T03:00:00Z");
    let events = EventLog::open(&path).unwrap();
    let now = at("2026-12-19T05:00:00Z");
    let got = events
        .queue_morning("2026-12-19 14:00", now, day(1), &[7], "list")
        .unwrap();
    assert!(matches!(got, Morning::Queued { .. }), "{got:?}");
}

#[test]
fn the_announcers_replay_leaves_a_partner_notice_to_the_notice_loop() {
    let path = fresh_db("replay");
    let conn = store::open(&path).unwrap();
    for _ in 0..2 {
        conn.execute(
            "INSERT INTO notice (state, body, created_at) VALUES ('queued', 'x', '2026-12-19T00:00:00Z')",
            [],
        )
        .unwrap();
    }
    // Notice 1 is the partner's, notice 2 a plain pending-list DM.
    store::append(
        &conn,
        at("2026-12-19T00:00:00Z"),
        "notice_queued",
        "partner-notice@notice 2026-12-19 09:00#1",
        "partner notice resting on rows 7",
    )
    .unwrap();
    let ids: Vec<i64> = store::queued_notices(&conn)
        .unwrap()
        .iter()
        .map(|n| n.id)
        .collect();
    assert_eq!(ids, vec![2]);
}

#[test]
fn the_count_includes_the_partners_notice() {
    let path = fresh_db("count");
    partner_notice(&path, "2026-12-19T03:00:00Z");
    let conn = store::open(&path).unwrap();
    assert_eq!(store::non_urgent_count(&conn, day(3)).unwrap(), 1);
}
