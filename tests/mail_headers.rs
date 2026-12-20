//! kureha#101, from the diff review: a quoted sender name with a comma still gives the address,
//! and a message without a valid `Date` is not judged (its time is not invented).

use jiff::Timestamp;
use kureha::bot::{awaited, mail};

#[test]
fn a_quoted_name_with_a_comma_gives_the_address() {
    let detail = mail::detail_of(b"From: \"Doe, Jane\" <Me@Example.com>\nMessage-ID: <a@b>\n\nx\n");
    assert_eq!(detail["from"], "me@example.com");
    let detail = mail::detail_of(b"From: me@example.com, other@example.com\n\nx\n");
    assert_eq!(detail["from"], "me@example.com");
}

fn conn(name: &str) -> rusqlite::Connection {
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mh-{name}.db"));
    let _ = std::fs::remove_file(&path);
    kureha::store::open(&path).unwrap()
}

fn insert(c: &rusqlite::Connection, source_ref: &str, detail: &str) {
    c.execute(
        "INSERT INTO source_observation (source, source_ref, version, body, detail, observed_at)
         VALUES ('mail', ?1, 'v', '', ?2, '2026-12-19T00:00:00Z')",
        [source_ref, detail],
    )
    .unwrap();
}

#[test]
fn an_undated_or_badly_dated_message_does_not_change_what_is_awaited() {
    let c = conn("dates");
    let me = vec!["me@example.com".to_string()];
    let now: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    insert(
        &c,
        "1",
        r#"{"thread":"t","from":"me@example.com","date":"2026-12-01T00:00:00Z"}"#,
    );
    // An undated reply, and one with a date that is no time: neither answers, neither is awaited.
    insert(&c, "2", r#"{"thread":"t","from":"you@example.com"}"#);
    insert(
        &c,
        "3",
        r#"{"thread":"t","from":"you@example.com","date":"soon"}"#,
    );
    let list = awaited::awaited(&c, 1, now, 3, &me).unwrap();
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].last.to_string(), "2026-12-01T00:00:00Z");

    // A thread of undated messages alone is not listed.
    insert(&c, "4", r#"{"thread":"u","from":"me@example.com"}"#);
    assert_eq!(awaited::awaited(&c, 1, now, 3, &me).unwrap().len(), 1);
}
