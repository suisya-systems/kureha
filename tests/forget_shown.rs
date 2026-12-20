//! kureha#96 after kureha#149: forget deletes the content a draft's approval was shown and bound
//! against (`approval_shown`), and leaves the append-only event log exactly as it was: the events
//! that name those rows hold ids only.

use jiff::Timestamp;
use kureha::bot::forget;
use kureha::store;
use rusqlite::Connection;

fn db(name: &str) -> Connection {
    let dir =
        std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("forget-shown-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    store::open(&dir.join("kureha.db")).unwrap()
}

fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Two mails, each with a matter, a draft and shown/bound content; returns nothing, the rows
/// are found by their text.
fn seed(c: &Connection) {
    for (n, r) in [(1, "m1"), (2, "m2")] {
        c.execute(
            "INSERT INTO source_observation (source, source_ref, version, body, observed_at)
             VALUES ('mail', ?1, 'v1', 'text', '2026-12-20T09:00:00Z')",
            [r],
        )
        .unwrap();
        c.execute(
            "INSERT INTO matter (account, kind, summary, source_observation_id, state,
                                 written_by, created_at)
             VALUES (1, 'reply', 's', ?1, 'open', 'ai', '2026-12-20T09:01:00Z')",
            [n],
        )
        .unwrap();
        c.execute(
            "INSERT INTO draft (account, matter_id, body, recipients, written_at)
             VALUES (1, ?1, 'draft body', '[]', '2026-12-20T09:03:00Z')",
            [n],
        )
        .unwrap();
        for kind in ["offered", "bound"] {
            c.execute(
                "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, at)
                 VALUES (1, ?1, ?2, 'draft body', '[\"a@example.com\"]', '2026-12-20T09:04:00Z')",
                rusqlite::params![n, kind],
            )
            .unwrap();
        }
        c.execute(
            "INSERT INTO event (at, kind, \"ref\", detail)
             VALUES ('2026-12-20T09:04:00Z', 'approval_offered', ?1, '{\"shown\": 1}')",
            [n.to_string()],
        )
        .unwrap();
    }
}

#[test]
fn forget_deletes_shown_content_and_leaves_the_event_log_alone() {
    let mut c = db("main");
    seed(&c);
    let events: Vec<(i64, String, String, String)> = c
        .prepare("SELECT id, kind, \"ref\", detail FROM event ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let now: Timestamp = "2026-12-21T08:00:00Z".parse().unwrap();

    forget::forget(&mut c, 1, "mail", "m1", now).unwrap();

    // Only the other draft's shown content is left.
    assert_eq!(count(&c, "SELECT count(*) FROM approval_shown"), 2);
    assert_eq!(
        count(&c, "SELECT count(*) FROM approval_shown WHERE draft_id = 1"),
        0
    );
    // The events are as they were: nothing written, nothing deleted, and no event holds a body.
    let after: Vec<(i64, String, String, String)> = c
        .prepare("SELECT id, kind, \"ref\", detail FROM event WHERE id <= ?1 ORDER BY id")
        .unwrap()
        .query_map([events.last().unwrap().0], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(after, events);
    // The log's guard is still there.
    assert!(c.execute("DELETE FROM event", []).is_err());
}

#[test]
fn a_failed_forget_keeps_the_shown_content() {
    let mut c = db("fail");
    seed(&c);
    c.execute_batch(
        "CREATE TRIGGER no_source_delete BEFORE DELETE ON source_observation
         BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
    )
    .unwrap();
    let now: Timestamp = "2026-12-21T08:00:00Z".parse().unwrap();

    assert!(forget::forget(&mut c, 1, "mail", "m1", now).is_err());

    assert_eq!(count(&c, "SELECT count(*) FROM approval_shown"), 4);
    assert_eq!(count(&c, "SELECT count(*) FROM draft"), 2);
}
