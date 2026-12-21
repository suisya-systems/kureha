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
    let other = V1.replacen("\"interface\": 3", "\"interface\": 4", 1);
    assert!(store::import(&mut conn, &other, at("2026-12-17T09:00:00Z")).is_err());
    assert!(store::observations(&conn).unwrap().is_empty());
}

#[test]
fn the_version_and_the_asked_time_recorded_are_the_ones_makiba_states() {
    let path = fresh_db("makiba_version");
    let mut conn = store::open(&path).unwrap();
    store::import(&mut conn, V1, at("2026-12-17T09:00:00Z")).unwrap();
    let rows = store::observations(&conn).unwrap();
    assert_eq!(rows[0].version, "c101c101c101c101");
    // Read ten minutes later, 102's asked time is still the one makiba states.
    assert_eq!(rows[1].asked_at, Some(at("2026-12-17T08:58:00Z")));
}

#[test]
fn a_kept_field_changed_under_the_same_version_is_updated_in_place() {
    let path = fresh_db("in_place");
    let mut conn = store::open(&path).unwrap();
    store::import(&mut conn, V1, at("2026-12-17T09:00:00Z")).unwrap();
    let before = store::events(&conn, None).unwrap().len();

    // makiba changed 101's recommendation without changing its version.
    let mut v: serde_json::Value = serde_json::from_str(V1).unwrap();
    v["model"]["answers"]["entries"][0]["recommended_answer"] = serde_json::json!("no");
    let added = store::import(&mut conn, &v.to_string(), at("2026-12-17T09:05:00Z")).unwrap();
    assert_eq!(added, 0);

    let rows = store::observations(&conn).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].recommended_answer.as_deref(), Some("no"));
    // Nothing was recorded for it: no new observation, no event.
    assert_eq!(store::events(&conn, None).unwrap().len(), before);
}

/// Sets every present observation back to the version kureha computed before makiba stated one.
fn as_recorded_before_makiba_stated_versions(conn: &rusqlite::Connection, text: &str) {
    for p in kureha::screen::parse(text).unwrap() {
        conn.execute(
            "UPDATE observation SET version = ?2 WHERE source_id = ?1",
            rusqlite::params![p.id, p.legacy_version()],
        )
        .unwrap();
    }
}

#[test]
fn an_observation_recorded_under_the_old_version_takes_makibas_without_a_new_one() {
    let path = fresh_db("legacy_adopted");
    let mut conn = store::open(&path).unwrap();
    store::import(&mut conn, V1, at("2026-12-17T09:00:00Z")).unwrap();
    as_recorded_before_makiba_stated_versions(&conn, V1);
    let ids_before: Vec<i64> = {
        let mut s = conn
            .prepare("SELECT observation_id FROM present ORDER BY source_id")
            .unwrap();
        s.query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    let events_before = store::events(&conn, None).unwrap().len();

    assert_eq!(
        store::import(&mut conn, V1, at("2026-12-17T09:05:00Z")).unwrap(),
        0
    );
    let rows = store::observations(&conn).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].version, "c101c101c101c101");
    assert_eq!(store::events(&conn, None).unwrap().len(), events_before);
    let ids_after: Vec<i64> = {
        let mut s = conn
            .prepare("SELECT observation_id FROM present ORDER BY source_id")
            .unwrap();
        s.query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    assert_eq!(ids_before, ids_after);
}

#[test]
fn an_entry_changed_between_the_old_read_and_the_first_new_one_is_a_new_observation() {
    let path = fresh_db("legacy_changed");
    let mut conn = store::open(&path).unwrap();
    store::import(&mut conn, V1, at("2026-12-17T09:00:00Z")).unwrap();
    as_recorded_before_makiba_stated_versions(&conn, V1);

    let mut v: serde_json::Value = serde_json::from_str(V1).unwrap();
    v["model"]["answers"]["entries"][0]["recommended_answer"] = serde_json::json!("no");
    assert_eq!(
        store::import(&mut conn, &v.to_string(), at("2026-12-17T09:05:00Z")).unwrap(),
        1
    );
}

/// `V1` without entry 102.
fn v1_without_102() -> String {
    let mut v: serde_json::Value = serde_json::from_str(V1).unwrap();
    let entries = v["model"]["answers"]["entries"].as_array_mut().unwrap();
    entries.retain(|e| e["id"] != 102);
    v.to_string()
}

fn gone_events(conn: &rusqlite::Connection) -> Vec<store::Event> {
    store::events(conn, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "gone")
        .collect()
}

#[test]
fn entry_absent_from_a_good_read_is_gone_once() {
    let path = fresh_db("gone_once");
    let mut conn = store::open(&path).unwrap();
    let without = v1_without_102();

    store::import(&mut conn, V1, at("2026-12-17T09:00:00Z")).unwrap();
    assert!(gone_events(&conn).is_empty());
    let version = store::observations(&conn)
        .unwrap()
        .into_iter()
        .find(|o| o.source_id == 102)
        .unwrap()
        .version;

    // 102 is absent from a good read: one `gone` event with its id and version.
    assert_eq!(
        store::import(&mut conn, &without, at("2026-12-17T09:05:00Z")).unwrap(),
        0
    );
    let gone = gone_events(&conn);
    assert_eq!(gone.len(), 1);
    assert_eq!(gone[0].reference, "answer:102");
    assert_eq!(gone[0].detail, format!("version {version}"));
    assert_eq!(gone[0].at, at("2026-12-17T09:05:00Z"));

    // Absent again: still once.
    store::import(&mut conn, &without, at("2026-12-17T09:10:00Z")).unwrap();
    assert_eq!(gone_events(&conn).len(), 1);

    // A read that failed or returned another interface writes nothing, and concludes nothing.
    let before = store::events(&conn, None).unwrap().len();
    let other = V1.replacen("\"interface\": 3", "\"interface\": 4", 1);
    assert!(store::import(&mut conn, "not json", at("2026-12-17T09:12:00Z")).is_err());
    assert!(store::import(&mut conn, &other, at("2026-12-17T09:13:00Z")).is_err());
    assert_eq!(store::events(&conn, None).unwrap().len(), before);

    // 102 comes back: a new observation, even at the same version, and nothing else is gone.
    assert_eq!(
        store::import(&mut conn, V1, at("2026-12-17T09:15:00Z")).unwrap(),
        1
    );
    assert_eq!(gone_events(&conn).len(), 1);
    let rows = store::observations(&conn).unwrap();
    assert_eq!(rows.iter().filter(|r| r.source_id == 102).count(), 2);

    // Absent again after coming back: a second event.
    store::import(&mut conn, &without, at("2026-12-17T09:20:00Z")).unwrap();
    assert_eq!(gone_events(&conn).len(), 2);
}
