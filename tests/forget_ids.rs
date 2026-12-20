//! kureha#96: forget deletes rows that other records still name by id, so the id of a deleted
//! matter, draft or approval is never given to a later row, also in a database made before the
//! migration that gives these tables AUTOINCREMENT.

use jiff::Timestamp;
use kureha::bot::forget;
use kureha::store;
use rusqlite::Connection;
use std::path::PathBuf;

fn path(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("forget-ids-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("kureha.db")
}

fn seed_one(c: &Connection, source_ref: &str) {
    c.execute(
        "INSERT INTO source_observation (source, source_ref, version, body, observed_at)
         VALUES ('mail', ?1, 'v1', 'text', '2026-12-20T09:00:00Z')",
        [source_ref],
    )
    .unwrap();
    let s = c.last_insert_rowid();
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'reply', 's', ?1, 'open', 'ai', '2026-12-20T09:01:00Z')",
        [s],
    )
    .unwrap();
    let m = c.last_insert_rowid();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, written_at)
         VALUES (1, ?1, 'b', '[]', '2026-12-20T09:03:00Z')",
        [m],
    )
    .unwrap();
    let d = c.last_insert_rowid();
    c.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, by, at)
         VALUES (1, ?1, 'b', '[]', 'screen', '2026-12-20T09:04:00Z')",
        [d],
    )
    .unwrap();
}

fn max_ids(c: &Connection) -> (i64, i64, i64) {
    let m = |t: &str| -> i64 {
        c.query_row(&format!("SELECT coalesce(max(id), 0) FROM {t}"), [], |r| {
            r.get(0)
        })
        .unwrap()
    };
    (m("matter"), m("draft"), m("approval"))
}

#[test]
fn an_id_of_a_forgotten_row_is_not_given_to_a_later_one() {
    let mut c = store::open(&path("forget")).unwrap();
    seed_one(&c, "m1");
    let before = max_ids(&c);
    let now: Timestamp = "2026-12-21T08:00:00Z".parse().unwrap();

    forget::forget(&mut c, 1, "mail", "m1", now).unwrap();
    seed_one(&c, "m2");

    let after = max_ids(&c);
    assert!(
        after.0 > before.0 && after.1 > before.1 && after.2 > before.2,
        "ids were reused: before {before:?}, after {after:?}"
    );
}

#[test]
fn the_migration_keeps_every_row_and_id_and_stops_reuse() {
    let p = path("migrate");
    {
        let c = store::open(&p).unwrap();
        // Put the three tables back to what the migration before this one left: plain ids.
        for t in ["matter", "draft", "approval"] {
            let sql: String = c
                .query_row("SELECT sql FROM sqlite_master WHERE name = ?1", [t], |r| {
                    r.get(0)
                })
                .unwrap();
            let plain = sql.replace(" AUTOINCREMENT", "");
            c.execute_batch(&format!("DROP TABLE {t}; {plain};"))
                .unwrap();
        }
        seed_one(&c, "m1");
        seed_one(&c, "m2");
        c.pragma_update(None, "user_version", store::SCHEMA_VERSION - 1)
            .unwrap();
    }

    let mut c = store::open(&p).unwrap();

    assert_eq!(max_ids(&c), (2, 2, 2));
    for t in ["matter", "draft", "approval"] {
        let sql: String = c
            .query_row("SELECT sql FROM sqlite_master WHERE name = ?1", [t], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(sql.contains("AUTOINCREMENT"), "{t}: {sql}");
    }
    let now: Timestamp = "2026-12-21T08:00:00Z".parse().unwrap();
    forget::forget(&mut c, 1, "mail", "m2", now).unwrap();
    seed_one(&c, "m3");
    assert_eq!(max_ids(&c), (3, 3, 3));
}
