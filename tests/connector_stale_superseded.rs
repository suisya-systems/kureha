//! kureha#125: a stale warning whose spell ended (the connector was read again) is not sent, nor
//! marked, even when it was queued before the read.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::connector;
use kureha::store;
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(3600);

#[test]
fn a_read_since_makes_the_queued_warning_obsolete() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("connector-superseded");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let conn = store::open(&dir.join("kureha.db")).unwrap();
    let t0: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    let now = t0 + SignedDuration::from_hours(2);

    connector::record_read(&conn, 1, "mail", None, t0).unwrap();
    let due = connector::stale(&conn, 1, LIMIT, now).unwrap();
    assert_eq!(due.len(), 1);
    assert!(connector::still_due(&conn, 1, &due[0]).unwrap());

    connector::record_read(&conn, 1, "mail", None, now).unwrap();
    assert!(!connector::still_due(&conn, 1, &due[0]).unwrap());
}
