//! kureha#90: a put-off entry whose makiba entry changed after it was put off is shown as it is
//! now (the observation `present` points at), with the time it comes back.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::page::{self, Tokens};
use kureha::store;
use std::net::{IpAddr, Ipv4Addr};

#[test]
fn a_put_off_entry_is_shown_at_its_current_version() {
    let dir = std::env::temp_dir().join(format!("kureha-page-current-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("kureha.db");
    let conn = store::open(&db).unwrap();
    for (id, version, rec) in [(1, "v1", "old advice"), (2, "v2", "new advice")] {
        conn.execute(
            "INSERT INTO observation (id, source_id, version, part, task_id, project, \
             recommended_answer, observed_at) VALUES (?1, 7, ?2, 'answer', 't', 'p', ?3, \
             '2026-05-01T00:00:00Z')",
            rusqlite::params![id, version, rec],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO present (source_id, observation_id) VALUES (7, 2)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO promise (observation_id, review_at, state, made_by, interaction) \
         VALUES (1, '2026-05-03T00:00:00Z', 'waiting', 'person', 1)",
        [],
    )
    .unwrap();
    let tokens = Tokens::new();
    let t = tokens.issue();
    let now: Timestamp = "2026-05-02T03:00:00Z".parse().unwrap();
    let req = format!("GET /?t={t} HTTP/1.1\r\n\r\n");
    let r = page::respond(
        &db,
        &tokens,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        &req,
        now,
        &TimeZone::UTC,
    );
    assert_eq!(r.status, 200);
    assert!(r.body.contains("new advice") && r.body.contains("2026-05-03"));
    assert!(!r.body.contains("old advice"));
    let _ = std::fs::remove_dir_all(&dir);
}
