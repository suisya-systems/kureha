//! kureha#98: the told mark of a stale connector belongs to the account it was told for, and one
//! account's mark does not hide another account's stale connector.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::connector;
use kureha::store;
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(3600);

#[test]
fn told_mark_is_per_account() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("connector-account");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let conn = store::open(&dir.join("kureha.db")).unwrap();
    let t0: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    let now = t0 + SignedDuration::from_hours(3);

    connector::record_read(&conn, 1, "mail", Some("a"), t0).unwrap();
    connector::record_read(&conn, 2, "mail", Some("b"), t0).unwrap();
    let due = connector::stale(&conn, 2, LIMIT, now).unwrap();
    assert_eq!(due.len(), 1);
    connector::told(&conn, 2, &due[0], now).unwrap();

    let owner: i64 = conn
        .query_row(
            "SELECT account FROM event WHERE kind = 'connector_stale_told'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(owner, 2);
    assert!(connector::stale(&conn, 2, LIMIT, now).unwrap().is_empty());
    assert_eq!(connector::stale(&conn, 1, LIMIT, now).unwrap().len(), 1);
}
