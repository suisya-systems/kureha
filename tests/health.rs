//! kureha#98: a connector's read position and "last read at" are in the record, so a restart
//! keeps them, and a source gone stale is told to the person once per stale spell.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::connector;
use kureha::store;
use std::path::Path;
use std::time::Duration;

const ACCOUNT: i64 = 1;
const LIMIT: Duration = Duration::from_secs(3600);

fn at(s: &str) -> Timestamp {
    s.parse().unwrap()
}

/// A restart: the connection is closed and the database opened again.
fn restart(path: &Path) -> rusqlite::Connection {
    store::open(path).unwrap()
}

#[test]
fn restart_keeps_cursor_and_staleness() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("health-restart");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    let t0 = at("2026-12-20T09:00:00Z");

    let conn = store::open(&path).unwrap();
    assert_eq!(connector::read_back(&conn, ACCOUNT, "mail").unwrap(), None);
    connector::record_read(&conn, ACCOUNT, "mail", Some("cursor-1"), t0).unwrap();
    connector::record_read(&conn, ACCOUNT, "calendar", Some("sync-9"), t0).unwrap();
    drop(conn);

    // The position and the time come back after the restart, per connector.
    let conn = restart(&path);
    let mail = connector::read_back(&conn, ACCOUNT, "mail")
        .unwrap()
        .unwrap();
    assert_eq!(mail.position.as_deref(), Some("cursor-1"));
    assert_eq!(mail.last_read_at, Some(t0));
    let cal = connector::read_back(&conn, ACCOUNT, "calendar")
        .unwrap()
        .unwrap();
    assert_eq!(cal.position.as_deref(), Some("sync-9"));

    // A read that found nothing new keeps the position and moves the time.
    let t1 = t0 + SignedDuration::from_mins(30);
    connector::record_read(&conn, ACCOUNT, "mail", None, t1).unwrap();
    let mail = connector::read_back(&conn, ACCOUNT, "mail")
        .unwrap()
        .unwrap();
    assert_eq!(mail.position.as_deref(), Some("cursor-1"));
    assert_eq!(mail.last_read_at, Some(t1));

    // Within the limit nothing is stale; past it, the one source not read since is.
    assert!(
        connector::stale(&conn, ACCOUNT, LIMIT, t0 + SignedDuration::from_mins(50))
            .unwrap()
            .is_empty()
    );
    let now = t0 + SignedDuration::from_mins(61);
    let due = connector::stale(&conn, ACCOUNT, LIMIT, now).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].connector, "calendar");
    assert!(!connector::words(&due[0]).is_empty());

    // Told once; a restart does not tell it again, nor does a later look.
    connector::told(&conn, ACCOUNT, &due[0], now).unwrap();
    drop(conn);
    let conn = restart(&path);
    let later = now + SignedDuration::from_hours(5);
    let due = connector::stale(&conn, ACCOUNT, LIMIT, later).unwrap();
    assert_eq!(due.len(), 1, "only mail has gone stale since");
    assert_eq!(due[0].connector, "mail");

    // Read again, then stale again: told again, once.
    connector::told(&conn, ACCOUNT, &due[0], later).unwrap();
    connector::record_read(&conn, ACCOUNT, "calendar", Some("sync-10"), later).unwrap();
    assert!(
        connector::stale(&conn, ACCOUNT, LIMIT, later)
            .unwrap()
            .is_empty()
    );
    let again = later + SignedDuration::from_hours(2);
    let due = connector::stale(&conn, ACCOUNT, LIMIT, again).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].connector, "calendar");

    // A connector never read is not stale: there is no time to be past the limit.
    assert_eq!(connector::read_back(&conn, ACCOUNT, "docs").unwrap(), None);
    // Another account's rows are its own.
    assert!(connector::stale(&conn, 2, LIMIT, again).unwrap().is_empty());
}
