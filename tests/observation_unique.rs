//! The database itself refuses a second row for one (source_id, version, appearance); an entry
//! read twice while present makes one row; the migration that adds `appearance` runs behind the
//! copy made before a schema change.

use jiff::Timestamp;
use kureha::store;
use rusqlite::Connection;
use std::path::PathBuf;

const V1: &str = include_str!("fixtures/screen_model_v1.json");
const V2: &str = include_str!("fixtures/screen_model_v2.json");

fn fresh_db(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.db"));
    for suffix in ["", ".before-v3"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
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
fn a_taken_back_record_leaves_the_entry_present_at_its_earlier_version() {
    let path = fresh_db("unique_forget");
    let mut conn = store::open(&path).unwrap();
    let t1 = at("2026-12-17T09:05:00Z");
    store::import(&mut conn, V1, at("2026-12-17T09:00:00Z")).unwrap();
    let v1_102 = store::observations(&conn)
        .unwrap()
        .into_iter()
        .find(|o| o.source_id == 102)
        .unwrap()
        .version;
    // 102 changes version at t1, then that record is taken back (its notice was not queued).
    assert_eq!(store::import(&mut conn, V2, t1).unwrap(), 2);
    store::forget_at(&conn, t1).unwrap();
    // A good read without 102 and 104: 102 is gone at the version it was last recorded at.
    let mut v: serde_json::Value = serde_json::from_str(V1).unwrap();
    v["model"]["answers"]["entries"]
        .as_array_mut()
        .unwrap()
        .retain(|e| e["id"] != 102);
    store::import(&mut conn, &v.to_string(), at("2026-12-17T09:10:00Z")).unwrap();
    let gone: Vec<_> = store::events(&conn, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "gone")
        .collect();
    assert_eq!(gone.len(), 1);
    assert_eq!(gone[0].reference, "answer:102");
    assert_eq!(gone[0].detail, format!("version {v1_102}"));
}

#[test]
fn a_taken_back_record_restores_the_version_the_entry_was_present_at() {
    let path = fresh_db("unique_forget_abac");
    let mut conn = store::open(&path).unwrap();
    let with = |answer: &str| {
        let mut v: serde_json::Value = serde_json::from_str(V1).unwrap();
        v["model"]["answers"]["entries"][1]["recommended_answer"] = answer.into();
        v.to_string()
    };
    let (a, b, c) = (with("yes"), with("no"), with("maybe"));
    store::import(&mut conn, &a, at("2026-12-17T09:00:00Z")).unwrap();
    let version_a = store::observations(&conn)
        .unwrap()
        .into_iter()
        .find(|o| o.source_id == 102)
        .unwrap()
        .version;
    store::import(&mut conn, &b, at("2026-12-17T09:01:00Z")).unwrap();
    // Back to A while present: not a new observation.
    assert_eq!(
        store::import(&mut conn, &a, at("2026-12-17T09:02:00Z")).unwrap(),
        0
    );
    // C is recorded, then taken back: the entry is present at A again, not at B.
    let t = at("2026-12-17T09:03:00Z");
    assert_eq!(store::import(&mut conn, &c, t).unwrap(), 1);
    store::forget_at(&conn, t).unwrap();
    let mut v: serde_json::Value = serde_json::from_str(&a).unwrap();
    v["model"]["answers"]["entries"]
        .as_array_mut()
        .unwrap()
        .retain(|e| e["id"] != 102);
    store::import(&mut conn, &v.to_string(), at("2026-12-17T09:10:00Z")).unwrap();
    let gone: Vec<_> = store::events(&conn, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "gone")
        .collect();
    assert_eq!(gone.len(), 1);
    assert_eq!(gone[0].detail, format!("version {version_a}"));
}

#[test]
fn a_taken_back_return_is_observed_again_by_the_next_read() {
    let path = fresh_db("unique_forget_return");
    let mut conn = store::open(&path).unwrap();
    let mut v: serde_json::Value = serde_json::from_str(V1).unwrap();
    v["model"]["answers"]["entries"]
        .as_array_mut()
        .unwrap()
        .retain(|e| e["id"] != 102);
    store::import(&mut conn, V1, at("2026-12-17T09:00:00Z")).unwrap();
    store::import(&mut conn, &v.to_string(), at("2026-12-17T09:05:00Z")).unwrap();
    // 102 returns at the same version; its notice could not be queued, so the record goes back.
    let t = at("2026-12-17T09:10:00Z");
    assert_eq!(store::import(&mut conn, V1, t).unwrap(), 1);
    store::forget_at(&conn, t).unwrap();
    // The next unchanged read observes the return again, and no second `gone` is written.
    assert_eq!(
        store::import(&mut conn, V1, at("2026-12-17T09:15:00Z")).unwrap(),
        1
    );
    let gone = store::events(&conn, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "gone")
        .count();
    assert_eq!(gone, 1);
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
    // original constraint and no `present` table.
    {
        let old = Connection::open(&path).unwrap();
        old.execute_batch(
            "DROP TABLE present;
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
    assert!(PathBuf::from(format!("{}.before-v3", path.display())).exists());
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
