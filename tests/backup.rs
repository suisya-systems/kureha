//! The backup written before a schema change: `kureha.db.before-v<N>`, N the version migrated to.

use kureha::store;
use rusqlite::Connection;
use std::path::PathBuf;

/// A database as kureha left it at schema version 1: the observation table and one row.
fn old_db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("backup-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE observation (
            id INTEGER PRIMARY KEY, source_id INTEGER NOT NULL, version TEXT NOT NULL,
            part TEXT NOT NULL, task_id TEXT, project TEXT, recommended_answer TEXT,
            stop_kind TEXT, asked_at TEXT, observed_at TEXT NOT NULL,
            UNIQUE (source_id, version));
         INSERT INTO observation (source_id, version, part, observed_at)
            VALUES (7, 'v', 'answer', '2026-12-17T09:00:00Z');
         PRAGMA user_version = 1;",
    )
    .unwrap();
    path
}

fn user_version(conn: &Connection) -> i64 {
    conn.pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap()
}

fn tables(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn migration_on_an_old_db_leaves_a_readable_copy_of_the_old_schema() {
    let path = old_db("old");
    let copy = path.with_file_name(format!("kureha.db.before-v{}", store::SCHEMA_VERSION));

    let migrated = store::open(&path).unwrap();
    assert_eq!(user_version(&migrated), store::SCHEMA_VERSION);
    assert!(tables(&migrated).contains(&"event".to_string()));

    assert!(copy.exists(), "no copy at {}", copy.display());
    let old = Connection::open(&copy).unwrap();
    assert_eq!(user_version(&old), 1);
    assert_eq!(tables(&old), vec!["observation".to_string()]);
    let rows: i64 = old
        .query_row("SELECT count(*) FROM observation", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);
}

#[test]
fn a_failed_copy_stops_the_migration_and_says_why() {
    let path = old_db("failed");
    // A folder where the copy must go makes the copy fail.
    let copy = path.with_file_name(format!("kureha.db.before-v{}", store::SCHEMA_VERSION));
    std::fs::create_dir_all(&copy).unwrap();

    let err = store::open(&path).unwrap_err();
    let text = err.to_string();
    assert!(
        text.contains("backup") && text.contains("no migration"),
        "{text}"
    );

    let conn = Connection::open(&path).unwrap();
    assert_eq!(user_version(&conn), 1);
    assert_eq!(tables(&conn), vec!["observation".to_string()]);
}

#[test]
fn a_new_db_and_a_current_db_get_no_copy() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("backup-none");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");

    drop(store::open(&path).unwrap());
    drop(store::open(&path).unwrap());

    let names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("before"))
        .collect();
    assert!(names.is_empty(), "{names:?}");
}
