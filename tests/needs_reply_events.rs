//! kureha#153: the `needs_reply_judged` and `needs_reply_closed` events name the mail row and the
//! matter by their refs and hold no mail thread header (a Message-ID), because forget cannot reach
//! the append-only log. The outcome and the handed ids stay in the judged event's detail.

use jiff::Timestamp;
use kureha::bot::ModelError;
use kureha::bot::needs_reply::{self, Settings};
use kureha::store::EventLog;
use rusqlite::{Connection, params};
use std::future::Future;
use std::path::PathBuf;

const ME: &str = "me@example.com";
const BOB: &str = "bob@example.com";
const HEADER: &str = "<thread-header-153@example.com>";

fn now() -> Timestamp {
    "2026-12-20T09:00:00Z".parse().unwrap()
}

fn block_on<F: Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

fn put(c: &Connection, source_ref: &str, from: &str, date: &str) -> i64 {
    let detail =
        serde_json::json!({ "thread": HEADER, "from": from, "date": date, "subject": "S" });
    let body = format!("From: {from}\nTo: {ME}\nSubject: S\n\nPlease answer.");
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, ?2, ?3, ?4, ?5)",
        params![
            source_ref,
            format!("v-{source_ref}"),
            body,
            detail.to_string(),
            date
        ],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn pass(log: &EventLog) {
    let settings = Settings {
        self_addrs: vec![ME.to_string()],
        model: Some("m1".to_string()),
    };
    block_on(needs_reply::judge_new_mail(log, &settings, now(), |_| {
        std::future::ready(Ok::<_, ModelError>(r#"{"needs_reply": true}"#.to_string()))
    }))
    .unwrap();
}

fn events(log: &EventLog, kind: &str) -> Vec<(String, String)> {
    log.with_conn(|c| {
        let mut s = c
            .prepare("SELECT \"ref\", detail FROM event WHERE kind = ?1 ORDER BY id")
            .unwrap();
        s.query_map([kind], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    })
}

#[test]
fn a_judged_and_a_closed_event_hold_no_thread_header() {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("needs-reply-events-153");
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let log = EventLog::open(&d.join("kureha.db")).unwrap();

    let row = log.with_conn(|c| put(c, "ref-b", BOB, "2026-12-18T09:00:00Z"));
    pass(&log);
    let matter: i64 = log.with_conn(|c| {
        c.query_row("SELECT id FROM matter", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(
        events(&log, needs_reply::JUDGED),
        vec![(
            format!("mail-row@{row}"),
            format!("outcome=yes handed={row}")
        )]
    );

    log.with_conn(|c| put(c, "ref-a", ME, "2026-12-19T09:00:00Z"));
    pass(&log);
    assert_eq!(
        events(&log, needs_reply::CLOSED),
        vec![(format!("matter@{matter}"), String::new())]
    );

    for kind in [needs_reply::JUDGED, needs_reply::CLOSED] {
        for (r, detail) in events(&log, kind) {
            assert!(!detail.contains("thread="), "{kind}: {detail}");
            assert!(!detail.contains(HEADER), "{kind}: {detail}");
            assert!(!r.contains(HEADER), "{kind}: {r}");
        }
    }
}
