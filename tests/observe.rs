//! Observations of makiba's pending entries, read from a stand-in `makiba screen model` output.

use jiff::Timestamp;
use kureha::store;
use std::path::PathBuf;

const V1: &str = include_str!("fixtures/screen_model_v1.json");
const V2: &str = include_str!("fixtures/screen_model_v2.json");

fn fresh_db(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.db"));
    let _ = std::fs::remove_file(&path);
    path
}

fn at(s: &str) -> Timestamp {
    s.parse().unwrap()
}

#[test]
fn importing_the_same_output_ten_times_keeps_one_row_per_entry() {
    let path = fresh_db("same_ten_times");
    let mut conn = store::open(&path).unwrap();

    let first = store::import(&mut conn, V1, at("2026-12-17T09:00:00Z")).unwrap();
    assert_eq!(first, 3);
    for i in 1..10 {
        let later = at("2026-12-17T09:00:00Z") + jiff::SignedDuration::from_secs(60 * i);
        assert_eq!(store::import(&mut conn, V1, later).unwrap(), 0);
    }

    let rows = store::observations(&conn).unwrap();
    assert_eq!(rows.len(), 3);
    let ids: Vec<i64> = rows.iter().map(|r| r.source_id).collect();
    assert_eq!(ids, vec![101, 102, 103]);

    // The first observation is kept: its time, and the asked time derived from `age_s`.
    let first_row = &rows[0];
    assert_eq!(first_row.part, "answer");
    assert_eq!(first_row.task_id.as_deref(), Some("r10-1"));
    assert_eq!(first_row.project.as_deref(), Some("alpha"));
    assert_eq!(first_row.recommended_answer.as_deref(), Some("yes"));
    assert_eq!(first_row.observed_at, at("2026-12-17T09:00:00Z"));
    assert_eq!(first_row.asked_at, Some(at("2026-12-17T08:00:00Z")));
    assert_eq!(rows[2].part, "merge");
}

#[test]
fn a_new_version_of_an_entry_is_a_new_observation() {
    let path = fresh_db("new_version");
    let mut conn = store::open(&path).unwrap();
    store::import(&mut conn, V1, at("2026-12-17T09:00:00Z")).unwrap();

    // 102's recommended answer changed (a new version); 101 and 103 are only older; 104 is new.
    let added = store::import(&mut conn, V2, at("2026-12-17T09:05:00Z")).unwrap();
    assert_eq!(added, 2);

    let rows = store::observations(&conn).unwrap();
    assert_eq!(rows.len(), 5);
    let of = |id: i64| {
        rows.iter()
            .filter(|r| r.source_id == id)
            .collect::<Vec<_>>()
    };
    assert_eq!(of(101).len(), 1);
    assert_eq!(of(103).len(), 1);
    assert_eq!(of(104).len(), 1);
    assert_eq!(of(104)[0].part, "hand_merge");
    let versions = of(102);
    assert_eq!(versions.len(), 2);
    assert_ne!(versions[0].version, versions[1].version);
    assert_eq!(versions[1].recommended_answer.as_deref(), Some("no"));

    // Importing the newer output again adds nothing.
    assert_eq!(
        store::import(&mut conn, V2, at("2026-12-17T09:10:00Z")).unwrap(),
        0
    );
}

#[test]
fn the_database_is_versioned_and_reopens_without_loss() {
    let path = fresh_db("reopen");
    {
        let mut conn = store::open(&path).unwrap();
        store::import(&mut conn, V1, at("2026-12-17T09:00:00Z")).unwrap();
    }
    let conn = store::open(&path).unwrap();
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, store::SCHEMA_VERSION);
    assert_eq!(store::observations(&conn).unwrap().len(), 3);
}

#[test]
fn an_output_of_another_interface_version_is_refused() {
    let path = fresh_db("other_interface");
    let mut conn = store::open(&path).unwrap();
    let other = V1.replacen("\"interface\": 2", "\"interface\": 3", 1);
    assert!(store::import(&mut conn, &other, at("2026-12-17T09:00:00Z")).is_err());
    assert!(store::observations(&conn).unwrap().is_empty());
}
