//! kureha#280: an entry of makiba that waits for the person is called by one word, in the text
//! table (the plain texts shown without a layout included), on the page and in `kureha week`.

use jiff::tz::TimeZone;
use kureha::bot::page::{self, Tokens};
use kureha::bot::text;
use kureha::store;
use std::net::{IpAddr, Ipv4Addr};
use std::process::Command;

/// The older word, which no text says of an entry that waits.
const OLDER: &str = "保留";

#[test]
fn no_text_of_the_table_calls_a_waiting_entry_by_the_older_word() {
    let older: Vec<&str> = text::table()
        .iter()
        .filter(|e| e.ja.contains(OLDER))
        .map(|e| e.name)
        .collect();
    assert!(older.is_empty(), "{older:?}");
}

/// A database holding one entry that waits and one put off.
fn record(name: &str) -> std::path::PathBuf {
    let db = std::env::temp_dir().join(format!("kureha-word-{name}-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&db);
    let conn = store::open(&db).unwrap();
    for (id, source) in [(1, 11), (2, 12)] {
        conn.execute(
            "INSERT INTO observation (id, source_id, version, part, observed_at) \
             VALUES (?1, ?2, 'v1', 'answer', '2026-05-01T00:00:00Z')",
            rusqlite::params![id, source],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO present (source_id, observation_id) VALUES (11, 1), (12, 2)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO promise (observation_id, review_at, state, made_by, interaction) \
         VALUES (2, '2026-05-03T00:00:00Z', 'waiting', 'person', 1)",
        [],
    )
    .unwrap();
    db
}

#[test]
fn the_page_does_not_call_a_waiting_entry_by_the_older_word() {
    let db = record("page");
    let tokens = Tokens::new();
    let request = format!(
        "GET /?t={} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        tokens.issue()
    );
    let now = "2026-05-02T03:00:00Z".parse().unwrap();
    let local = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let response = page::respond(&db, &tokens, local, &request, now, &TimeZone::UTC);
    let _ = std::fs::remove_file(&db);
    assert_eq!(response.status, 200);
    assert!(!response.body.contains(OLDER), "{}", response.body);
}

// `kureha week` only reads the DB and exits at once, so waiting for it with `output` is bounded.
#[allow(clippy::disallowed_methods)]
#[test]
fn the_week_does_not_call_a_waiting_entry_by_the_older_word() {
    let db = record("week");
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .arg("week")
        .env("KUREHA_DB", &db)
        .env("KUREHA_MODEL", "[\"false\"]")
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&db);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(!said.is_empty() && !said.contains(OLDER), "{said}");
}
