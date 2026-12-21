//! kureha#100: an executor gets the rows of one matter and returns a draft through a schema with
//! no recipient, approval or kind field. An answer with an unknown field, or that does not match
//! the schema, is refused whole; the draft is stored bound to the source version; the rows handed
//! over are recorded; mail bodies of other threads are not handed; nothing is sent.

use jiff::Timestamp;
use kureha::bot::draft::{self, Provider, Refused};
use kureha::bot::{Children, Model, ModelError};
use kureha::store::EventLog;
use rusqlite::Connection;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn log(name: &str) -> EventLog {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("draft-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    EventLog::open(&d.join("kureha.db")).unwrap()
}

fn at() -> Timestamp {
    "2026-12-20T09:00:00Z".parse().unwrap()
}

const PROVIDER: Provider = Provider {
    name: "stand-in",
    model: Some("m1"),
};

/// A model that answers with a fixed text and keeps the prompts it was asked.
struct Scripted {
    answer: String,
    prompts: Arc<Mutex<Vec<String>>>,
}

impl Model for Scripted {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.prompts.lock().unwrap().push(prompt);
        Ok(self.answer.clone())
    }
}

fn model(answer: &str) -> (Scripted, Arc<Mutex<Vec<String>>>) {
    let prompts = Arc::new(Mutex::new(Vec::new()));
    (
        Scripted {
            answer: answer.to_string(),
            prompts: prompts.clone(),
        },
        prompts,
    )
}

fn mail(c: &Connection, source_ref: &str, thread: &str, body: &str, from: &str, n: u32) -> i64 {
    let detail = serde_json::json!({ "thread": thread, "from": from }).to_string();
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![
            source_ref,
            format!("v-{source_ref}"),
            body,
            detail,
            format!("2026-12-1{n}T09:00:00Z")
        ],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn matter(c: &Connection, row: i64) -> i64 {
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'reply', 's', ?1, 'open', 'ai', '2026-12-20T00:00:00Z')",
        [row],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// A thread of two messages and one message of another thread, and a matter on the thread.
fn rig(name: &str) -> (EventLog, i64) {
    let l = log(name);
    let m = l.with_conn(|c| {
        mail(c, "a1", "t1", "first of thread one", "ann@example.com", 1);
        let own = mail(c, "a2", "t1", "second of thread one", "ann@example.com", 2);
        mail(c, "b1", "t2", "SECRET of thread two", "bob@example.com", 3);
        matter(c, own)
    });
    (l, m)
}

fn drafts(l: &EventLog) -> Vec<(String, String, Option<String>)> {
    l.with_conn(|c| {
        let mut s = c
            .prepare("SELECT body, recipients, source_version FROM draft ORDER BY id")
            .unwrap();
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    })
}

async fn run(l: &EventLog, answer: &str, m: i64) -> Result<i64, Refused> {
    let (model, _) = model(answer);
    draft::write(l, &model, &Arc::new(Children::new()), 1, m, PROVIDER, at()).await
}

#[tokio::test]
async fn draft_with_an_unknown_field_is_refused() {
    let (l, m) = rig("unknown");
    for answer in [
        r#"{"body": "hi", "recipients": ["x@example.com"]}"#,
        r#"{"body": "hi", "approved": true}"#,
        r#"{"body": "hi", "kind": "mail_reply"}"#,
        r#"{"recipient": "x@example.com", "body": "hi"}"#,
    ] {
        let r = run(&l, answer, m).await;
        assert!(matches!(r, Err(Refused::Unreadable(_))), "{answer}: {r:?}");
    }
    assert!(drafts(&l).is_empty());
}

#[tokio::test]
async fn draft_that_does_not_match_the_schema_is_refused() {
    let (l, m) = rig("mismatch");
    for answer in [
        "",
        "not json",
        "```json\n{\"body\": \"hi\"}\n```",
        r#"{}"#,
        r#"{"body": 3}"#,
        r#"["hi"]"#,
        r#"[{"body": "hi"}]"#,
    ] {
        let r = run(&l, answer, m).await;
        assert!(matches!(r, Err(Refused::Unreadable(_))), "{answer}: {r:?}");
    }
    assert!(drafts(&l).is_empty());
}

#[test]
fn the_schema_has_a_body_and_no_recipient_approval_or_kind() {
    let schema = draft::schema();
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.keys().collect::<Vec<_>>(), vec!["body", "claims"]);
    assert_eq!(schema["additionalProperties"], false);
}

#[tokio::test]
async fn a_draft_is_stored_bound_to_the_source_version_with_recipients_from_the_thread() {
    let (l, m) = rig("stored");
    let id = run(&l, r#"{"body": "Thanks, Friday works."}"#, m)
        .await
        .unwrap();
    assert_eq!(id, 1);
    assert_eq!(
        drafts(&l),
        vec![(
            "Thanks, Friday works.".to_string(),
            r#"["ann@example.com"]"#.to_string(),
            Some("v-a2".to_string())
        )]
    );
}

#[tokio::test]
async fn only_the_matters_thread_is_handed_and_each_row_is_recorded() {
    let (l, m) = rig("handed");
    let (model, prompts) = model(r#"{"body": "ok"}"#);
    draft::write(&l, &model, &Arc::new(Children::new()), 1, m, PROVIDER, at())
        .await
        .unwrap();
    let prompt = prompts.lock().unwrap()[0].clone();
    assert!(prompt.contains("first of thread one"));
    assert!(prompt.contains("second of thread one"));
    assert!(!prompt.contains("SECRET"));
    let handed: Vec<(String, String, Option<String>, String, i64)> = l.with_conn(|c| {
        let mut s = c
            .prepare(
                "SELECT at, provider, model, source_table, source_id FROM handover ORDER BY id",
            )
            .unwrap();
        s.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    });
    let at = at().to_string();
    let t = |id: i64| {
        (
            at.clone(),
            "stand-in".to_string(),
            Some("m1".to_string()),
            "source_observation".to_string(),
            id,
        )
    };
    assert_eq!(handed, vec![t(1), t(2)]);
}

#[tokio::test]
async fn an_expired_body_is_not_handed_and_gives_no_draft() {
    let (l, m) = rig("expired");
    l.with_conn(|c| {
        c.execute(
            "UPDATE source_observation SET body = '', body_expired_at = '2026-12-19T00:00:00Z'
             WHERE source_ref = 'a2'",
            [],
        )
        .unwrap();
    });
    let r = run(&l, r#"{"body": "hi"}"#, m).await;
    assert!(matches!(r, Err(Refused::Expired(_))), "{r:?}");
    assert!(drafts(&l).is_empty());
    let n: i64 = l.with_conn(|c| {
        c.query_row("SELECT count(*) FROM handover", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(n, 0);
}

#[tokio::test]
async fn a_matter_with_no_source_row_gives_no_draft() {
    let l = log("nosource");
    let m = l.with_conn(|c| {
        c.execute(
            "INSERT INTO matter (account, kind, summary, state, written_by, created_at)
             VALUES (1, 'reply', 's', 'open', 'ai', '2026-12-20T00:00:00Z')",
            [],
        )
        .unwrap();
        c.last_insert_rowid()
    });
    let r = run(&l, r#"{"body": "hi"}"#, m).await;
    assert!(matches!(r, Err(Refused::NoSource(_))), "{r:?}");
    assert!(!draft::words(&r.unwrap_err()).is_empty());
}

#[tokio::test]
async fn nothing_is_sent() {
    let (l, m) = rig("nosend");
    run(&l, r#"{"body": "hi"}"#, m).await.unwrap();
    let sends: i64 = l.with_conn(|c| {
        c.query_row(
            "SELECT (SELECT count(*) FROM send) + (SELECT count(*) FROM approval)",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(sends, 0);
}
