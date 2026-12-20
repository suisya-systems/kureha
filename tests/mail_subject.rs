//! kureha#134: the mail connector also writes the subject into `source_observation.detail`, and an
//! awaited line names the mail by it (and by the other party's address) instead of by a message id.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::awaited;
use kureha::bot::mail;
use kureha::store;
use rusqlite::Connection;
use std::fs;
use std::path::PathBuf;

fn subject_of(headers: &str) -> Option<String> {
    let bytes = format!("{headers}\n\nbody\n");
    mail::detail_of(bytes.as_bytes())["subject"]
        .as_str()
        .map(str::to_string)
}

#[test]
fn the_subject_is_decoded_from_its_header_encoding() {
    assert_eq!(
        subject_of("Subject: hello  there").as_deref(),
        Some("hello  there")
    );
    // UTF-8, base64 ("請求書の件").
    assert_eq!(
        subject_of("Subject: =?UTF-8?B?6KuL5rGC5pu444Gu5Lu2?=").as_deref(),
        Some("請求書の件")
    );
    // Q encoding: underscore is a space, =XX a byte; Latin-1 and UTF-8.
    assert_eq!(
        subject_of("Subject: =?iso-8859-1?Q?caf=E9_au_lait?=").as_deref(),
        Some("café au lait")
    );
    assert_eq!(
        subject_of("Subject: =?utf-8?q?na=C3=AFve?=").as_deref(),
        Some("naïve")
    );
    // Adjacent encoded words join with no space between; plain text around them keeps its own.
    assert_eq!(
        subject_of("Subject: Re: =?UTF-8?Q?a?= =?UTF-8?Q?b?= end").as_deref(),
        Some("Re: ab end")
    );
    // A folded header line is one subject.
    assert_eq!(
        subject_of("Subject: first\n second").as_deref(),
        Some("first second")
    );
}

#[test]
fn a_subject_that_cannot_be_decoded_or_is_missing_is_left_out() {
    assert_eq!(subject_of("From: a@b"), None);
    assert_eq!(subject_of("Subject:   "), None);
    // A charset this connector does not decode: no subject, not the raw encoded word.
    assert_eq!(
        subject_of("Subject: =?iso-2022-jp?B?GyRCJDMkcyRrGyhC?="),
        None
    );
}

#[test]
fn the_subject_is_bounded_and_has_no_control_characters() {
    let long = "x".repeat(500);
    let s = subject_of(&format!("Subject: {long}")).unwrap();
    assert_eq!(s.chars().count(), 200);
    let s = subject_of("Subject: =?UTF-8?Q?a=0Ab=00c?=").unwrap();
    assert!(!s.chars().any(char::is_control), "{s:?}");
}

fn conn(name: &str) -> Connection {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("ms-{name}.db"));
    let _ = fs::remove_file(&path);
    store::open(&path).unwrap()
}

#[test]
fn a_reread_fills_the_subject_into_a_row_that_lacks_it() {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("ms-fill");
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(d.join("new")).unwrap();
    fs::create_dir_all(d.join("cur")).unwrap();
    fs::write(
        d.join("new/1.m"),
        "Message-ID: <m@example.com>\nFrom: me@example.com\nDate: Tue, 1 Dec 2026 09:00:00 +0000\n\
Subject: Quarterly plan\n\nbody\n",
    )
    .unwrap();
    let c = conn("fill");
    let now: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    mail::read(&c, 1, &d, now).unwrap();
    // The row as the version before this change stored it: the same keys, no subject.
    let stored: String = c
        .query_row("SELECT detail FROM source_observation", [], |r| r.get(0))
        .unwrap();
    let mut old: serde_json::Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(old["subject"], "Quarterly plan");
    old.as_object_mut().unwrap().remove("subject");
    c.execute(
        "UPDATE source_observation SET detail = ?1",
        [old.to_string()],
    )
    .unwrap();

    let report = mail::read(&c, 1, &d, now).unwrap();
    assert_eq!((report.new, report.filled), (0, 1));
    let stored: String = c
        .query_row("SELECT detail FROM source_observation", [], |r| r.get(0))
        .unwrap();
    let filled: serde_json::Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(filled["subject"], "Quarterly plan");
    assert_eq!(filled["thread"], old["thread"]);
    // Filled once.
    assert_eq!(mail::read(&c, 1, &d, now).unwrap().filled, 0);
}

fn insert(c: &Connection, source_ref: &str, detail: &str) {
    c.execute(
        "INSERT INTO source_observation (source, source_ref, version, body, detail, observed_at)
         VALUES ('mail', ?1, 'v', '', ?2, '2026-12-19T00:00:00Z')",
        [source_ref, detail],
    )
    .unwrap();
}

#[test]
fn an_awaited_line_shows_the_subject_and_the_other_party() {
    let c = conn("line");
    let me = vec!["me@example.com".to_string()];
    let now: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    insert(
        &c,
        "1",
        r#"{"thread":"t","from":"me@example.com","date":"2026-12-01T00:00:00Z","subject":"Quarterly plan"}"#,
    );
    insert(
        &c,
        "2",
        r#"{"thread":"t","from":"jane@example.org","date":"2026-12-02T00:00:00Z","subject":"Re: Quarterly plan"}"#,
    );
    insert(
        &c,
        "3",
        r#"{"thread":"t","from":"me@example.com","date":"2026-12-03T00:00:00Z","subject":"RE: Re: Quarterly plan, v2"}"#,
    );
    let list = awaited::awaited(&c, 1, now, 3, &me).unwrap();
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].subject.as_deref(), Some("Quarterly plan, v2"));
    assert_eq!(list[0].other.as_deref(), Some("jane@example.org"));

    let text = awaited::section(&list, 3, &TimeZone::UTC, 2000);
    let line = text.lines().nth(1).unwrap();
    assert!(line.contains("Quarterly plan, v2"), "{line}");
    assert!(line.contains("jane@example.org"), "{line}");
    assert!(!line.starts_with("・t "), "{line}");
}

#[test]
fn without_a_stored_subject_the_line_shows_the_thread_key_as_before() {
    let c = conn("fallback");
    let me = vec!["me@example.com".to_string()];
    let now: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    insert(
        &c,
        "1",
        r#"{"thread":"abc123@example.com","from":"me@example.com","date":"2026-12-01T00:00:00Z"}"#,
    );
    let list = awaited::awaited(&c, 1, now, 3, &me).unwrap();
    assert_eq!(list[0].subject, None);
    assert_eq!(list[0].other, None);
    let text = awaited::section(&list, 3, &TimeZone::UTC, 2000);
    assert!(
        text.contains("・abc123@example.com — 12月1日に送信、19日待ち"),
        "{text}"
    );
}

#[test]
fn a_long_subject_keeps_the_line_within_its_bound() {
    let c = conn("long");
    let me = vec!["me@example.com".to_string()];
    let now: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    let detail = serde_json::json!({
        "thread": "t", "from": "me@example.com", "date": "2026-12-01T00:00:00Z",
        "subject": "あ".repeat(200),
    });
    insert(&c, "1", &detail.to_string());
    insert(
        &c,
        "2",
        &serde_json::json!({
            "thread": "t", "from": "someone.with.a.very.long.name@a-very-long-domain.example.org",
            "date": "2026-11-30T00:00:00Z",
        })
        .to_string(),
    );
    let list = awaited::awaited(&c, 1, now, 3, &me).unwrap();
    let text = awaited::section(&list, 3, &TimeZone::UTC, 2000);
    for line in text.lines().skip(1) {
        assert!(line.chars().count() <= 120, "{line}");
    }
    assert!(
        text.contains("日待ち") || text.lines().nth(1).unwrap().ends_with('…'),
        "{text}"
    );
}
