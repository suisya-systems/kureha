//! The database itself refuses a second row for one (source_id, version, appearance); an entry
//! read twice while present makes one row; the migration that adds `appearance` runs behind the
//! copy made before a schema change.

use jiff::Timestamp;
use kureha::store;
use rusqlite::Connection;
use std::path::PathBuf;

const V1: &str = include_str!("fixtures/screen_model_v1.json");

/// The copy made before migrating to the current schema.
fn before(path: &std::path::Path) -> PathBuf {
    PathBuf::from(format!(
        "{}.before-v{}",
        path.display(),
        store::SCHEMA_VERSION
    ))
}

fn fresh_db(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.db"));
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(before(&path));
    path
}

fn at(s: &str) -> Timestamp {
    s.parse().unwrap()
}

#[test]
fn the_same_entry_read_twice_while_present_makes_one_row() {
    let path = fresh_db("unique_twice");
    let mut conn = store::open(&path).unwrap();
    assert_eq!(
        store::import(&mut conn, V1, at("2026-12-17T09:00:00Z")).unwrap(),
        3
    );
    assert_eq!(
        store::import(&mut conn, V1, at("2026-12-17T09:01:00Z")).unwrap(),
        0
    );
    assert_eq!(store::observations(&conn).unwrap().len(), 3);
}

#[test]
fn the_database_refuses_a_duplicate_observation() {
    let path = fresh_db("unique_direct");
    let mut conn = store::open(&path).unwrap();
    store::import(&mut conn, V1, at("2026-12-17T09:00:00Z")).unwrap();
    let dup = "INSERT INTO observation (source_id, version, part, observed_at, appearance)
               SELECT source_id, version, part, observed_at, appearance FROM observation
               WHERE source_id = 101";
    assert!(conn.execute(dup, []).is_err());
    assert_eq!(store::observations(&conn).unwrap().len(), 3);
}

#[test]
fn an_older_database_is_copied_then_migrated_without_loss() {
    let path = fresh_db("unique_upgrade");
    let mut conn = store::open(&path).unwrap();
    store::import(&mut conn, V1, at("2026-12-17T09:00:00Z")).unwrap();
    drop(conn);
    // Put the database back to what schema version 2 held: the observation table with its
    // original constraint, no `present` table, and no table a later migration adds.
    {
        let old = Connection::open(&path).unwrap();
        old.execute_batch(
            "DROP TABLE present;
             DROP TABLE IF EXISTS notice;
             CREATE TABLE observation_old (
                 id INTEGER PRIMARY KEY, source_id INTEGER NOT NULL, version TEXT NOT NULL,
                 part TEXT NOT NULL, task_id TEXT, project TEXT, recommended_answer TEXT,
                 stop_kind TEXT, asked_at TEXT, observed_at TEXT NOT NULL,
                 UNIQUE (source_id, version));
             INSERT INTO observation_old SELECT id, source_id, version, part, task_id, project,
                 recommended_answer, stop_kind, asked_at, observed_at FROM observation;
             DROP TABLE observation;
             ALTER TABLE observation_old RENAME TO observation;
             PRAGMA user_version = 2;",
        )
        .unwrap();
    }
    let mut conn = store::open(&path).unwrap();
    assert!(before(&path).exists());
    assert_eq!(store::observations(&conn).unwrap().len(), 3);
    // The upgraded rows are present: reading the same output adds nothing and loses nothing.
    assert_eq!(
        store::import(&mut conn, V1, at("2026-12-17T09:05:00Z")).unwrap(),
        0
    );
    assert!(
        store::events(&conn, None)
            .unwrap()
            .iter()
            .all(|e| e.kind != "gone")
    );
}
