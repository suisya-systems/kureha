//! kureha#101: the mail connector writes the thread key, the sender and the date into
//! `source_observation.detail` when it reads a message; awaited replies are computed from
//! `detail` alone, so an expired body does not break them.

use jiff::Timestamp;
use kureha::bot::awaited;
use kureha::bot::mail;
use kureha::store;
use rusqlite::Connection;
use std::fs;
use std::path::{Path, PathBuf};

fn dir(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mail-detail-{name}"));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(d.join("new")).unwrap();
    fs::create_dir_all(d.join("cur")).unwrap();
    d
}

fn conn(folder: &Path) -> Connection {
    store::open(&folder.join("kureha.db")).unwrap()
}

fn at(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn detail(c: &Connection, source_ref: &str) -> serde_json::Value {
    let text: String = c
        .query_row(
            "SELECT detail FROM source_observation WHERE source_ref = ?1",
            [source_ref],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

const FIRST: &str = "Message-ID: <First@Example.com>\nFrom: Me <Me@Example.com>\nTo: you@example.com\n\
Date: Tue, 1 Dec 2026 09:00:00 +0000\nSubject: hello\n\nbody\n";
const REPLY: &str = "Message-ID: <r1@example.com>\nIn-Reply-To: <first@example.com>\n\
References: <first@example.com>\nFrom: you@example.com\nTo: me@example.com\n\
Date: Wed, 2 Dec 2026 09:00:00 +0000\nSubject: Re: hello\n\nanswer\n";

#[test]
fn the_connector_writes_thread_sender_and_date_into_detail() {
    let d = dir("keys");
    fs::write(d.join("new/1.first"), FIRST).unwrap();
    fs::write(d.join("cur/2.reply:2,S"), REPLY).unwrap();
    let c = conn(&d);
    mail::read(&c, 1, &d, at("2026-12-20T09:00:00Z")).unwrap();

    let first = detail(&c, "1.first");
    assert_eq!(first["thread"], "first@example.com");
    assert_eq!(first["from"], "me@example.com");
    assert_eq!(first["date"], "2026-12-01T09:00:00Z");
    assert_eq!(first["message_id"], "first@example.com");

    let reply = detail(&c, "2.reply");
    assert_eq!(reply["thread"], "first@example.com");
    assert_eq!(reply["from"], "you@example.com");
    assert_eq!(reply["message_id"], "r1@example.com");
}

#[test]
fn a_message_without_headers_gets_the_keys_it_has() {
    let d = dir("bare");
    fs::write(d.join("new/1.bare"), "Subject: only\n\nbody\n").unwrap();
    let c = conn(&d);
    mail::read(&c, 1, &d, at("2026-12-20T09:00:00Z")).unwrap();
    assert_eq!(detail(&c, "1.bare"), serde_json::json!({}));
}

#[test]
fn a_reread_fills_an_empty_detail_and_changes_nothing_else() {
    let d = dir("fill");
    fs::write(d.join("new/1.first"), FIRST).unwrap();
    let c = conn(&d);
    mail::read(&c, 1, &d, at("2026-12-20T09:00:00Z")).unwrap();
    // A row stored before the connector wrote detail, whose body has expired since.
    c.execute(
        "UPDATE source_observation SET detail = '{}', body = '', body_expired_at = '2026-12-21T00:00:00Z'",
        [],
    )
    .unwrap();

    let again = mail::read(&c, 1, &d, at("2026-12-22T09:00:00Z")).unwrap();
    assert_eq!(again.new, 0);
    assert_eq!(again.filled, 1);
    assert_eq!(detail(&c, "1.first")["from"], "me@example.com");
    let (body, observed, expired): (String, String, Option<String>) = c
        .query_row(
            "SELECT body, observed_at, body_expired_at FROM source_observation",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(body, "");
    assert_eq!(observed, "2026-12-20T09:00:00Z");
    assert_eq!(expired.as_deref(), Some("2026-12-21T00:00:00Z"));

    // Filled once: the next read fills nothing.
    assert_eq!(
        mail::read(&c, 1, &d, at("2026-12-23T09:00:00Z"))
            .unwrap()
            .filled,
        0
    );
}

#[test]
fn a_forgotten_message_is_neither_read_nor_filled() {
    let d = dir("forgotten");
    fs::write(d.join("new/1.first"), FIRST).unwrap();
    let c = conn(&d);
    mail::read(&c, 1, &d, at("2026-12-20T09:00:00Z")).unwrap();
    c.execute("UPDATE source_observation SET detail = '{}'", [])
        .unwrap();
    // Forget: the row goes, a `deleted` row stays.
    let (version,): (String,) = c
        .query_row("SELECT version FROM source_observation", [], |r| {
            Ok((r.get(0)?,))
        })
        .unwrap();
    c.execute("DELETE FROM source_observation", []).unwrap();
    c.execute(
        "INSERT INTO deleted (account, at, source_table, source_id, source, source_ref, version)
         VALUES (1, '2026-12-21T00:00:00Z', 'source_observation', 1, 'mail', '1.first', ?1)",
        [&version],
    )
    .unwrap();

    let again = mail::read(&c, 1, &d, at("2026-12-22T09:00:00Z")).unwrap();
    assert_eq!((again.new, again.filled), (0, 0));
    let rows: i64 = c
        .query_row("SELECT COUNT(*) FROM source_observation", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}

fn me() -> Vec<String> {
    vec!["me@example.com".to_string()]
}

#[test]
fn awaited_reads_detail_alone_and_an_expired_body_does_not_matter() {
    let d = dir("expired");
    fs::write(d.join("new/1.first"), FIRST).unwrap();
    let c = conn(&d);
    mail::read(&c, 1, &d, at("2026-12-20T09:00:00Z")).unwrap();
    c.execute(
        "UPDATE source_observation SET body = '', body_expired_at = '2026-12-21T00:00:00Z'",
        [],
    )
    .unwrap();

    let list = awaited::awaited(&c, 1, at("2026-12-20T09:00:00Z"), 3, &me()).unwrap();
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].thread, "first@example.com");
    assert_eq!(list[0].days, 19);
}

#[test]
fn another_source_with_the_same_ref_does_not_hide_a_mail() {
    let d = dir("collision");
    fs::write(d.join("new/1.first"), FIRST).unwrap();
    let c = conn(&d);
    mail::read(&c, 1, &d, at("2026-12-20T09:00:00Z")).unwrap();
    // A later calendar row with the same source_ref, and a detail shaped like a mail's answer.
    c.execute(
        "INSERT INTO source_observation (source, source_ref, version, body, detail, observed_at)
         VALUES ('calendar', '1.first', 'v9', '', '{\"thread\":\"first@example.com\",\"from\":\"you@example.com\",\"date\":\"2026-12-19T00:00:00Z\"}', '2026-12-20T10:00:00Z')",
        [],
    )
    .unwrap();

    let list = awaited::awaited(&c, 1, at("2026-12-20T09:00:00Z"), 3, &me()).unwrap();
    assert_eq!(list.len(), 1, "{list:?}");
}

#[test]
fn an_answer_in_the_thread_means_nothing_is_awaited() {
    let d = dir("answered");
    fs::write(d.join("new/1.first"), FIRST).unwrap();
    fs::write(d.join("new/2.reply"), REPLY).unwrap();
    let c = conn(&d);
    mail::read(&c, 1, &d, at("2026-12-20T09:00:00Z")).unwrap();
    assert!(
        awaited::awaited(&c, 1, at("2026-12-20T09:00:00Z"), 3, &me())
            .unwrap()
            .is_empty()
    );
    // Nobody named as the person: nothing is awaited.
    assert!(
        awaited::awaited(&c, 1, at("2026-12-20T09:00:00Z"), 3, &[])
            .unwrap()
            .is_empty()
    );
}
