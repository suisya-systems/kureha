//! kureha#193: a forgotten mail is also forgotten by the stored draft of another mail that was
//! written from it.
//!
//! Mail A is handed with the thread for the draft of mail B. Forgetting A deletes that draft
//! while it has no approval (with its shown copy and track record), and the next draft pass writes
//! it again without A; an approved draft stays, and the answer shows both counts. A draft stored
//! before `draft_source` has no record of its rows: it stays and the answer names it. All mail
//! here is made up; nothing reaches a network.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError, Outgoing, forget,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn now() -> Timestamp {
    "2026-12-20T09:00:00Z".parse().unwrap()
}

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("forget-thread-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn conn(path: &Path) -> Connection {
    Connection::open(path).unwrap()
}

/// The mail `name` of `thread`, whose text is `TEXT-<name>`; returns its row id.
fn mail(path: &Path, name: &str, thread: &str, hour: u32) -> i64 {
    let date = format!("2026-12-20T{hour:02}:00:00Z");
    let detail = serde_json::json!({
        "thread": thread, "from": "ann@example.com", "subject": format!("SUBJECT-{name}"),
        "date": date,
    });
    let c = conn(path);
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', ?2, ?3, ?4)",
        params![
            name,
            format!("Subject: s\n\nTEXT-{name}"),
            detail.to_string(),
            date
        ],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// An open `needs_reply` matter that names row `row`.
fn matter(path: &Path, row: i64) -> i64 {
    let c = conn(path);
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', 'SUMMARY', ?1, 'open', 'ai', '2026-12-20T08:30:00Z')",
        [row],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn count(path: &Path, sql: &str) -> i64 {
    conn(path).query_row(sql, [], |r| r.get(0)).unwrap()
}

fn drafts(path: &Path) -> Vec<(String, i64)> {
    conn(path)
        .prepare("SELECT body, matter_id FROM draft ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// Gives the draft of the matter `m` one more shown copy.
fn derive(path: &Path, m: i64) {
    let c = conn(path);
    let d: i64 = c
        .query_row("SELECT id FROM draft WHERE matter_id = ?1", [m], |r| {
            r.get(0)
        })
        .unwrap();
    c.execute(
        "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, at)
         VALUES (1, ?1, 'offered', 'ABOUT-B', '[]', '2026-12-20T09:00:00Z')",
        [d],
    )
    .unwrap();
}

fn approve(path: &Path, m: i64) {
    let c = conn(path);
    let d: i64 = c
        .query_row("SELECT id FROM draft WHERE matter_id = ?1", [m], |r| {
            r.get(0)
        })
        .unwrap();
    c.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, by, at)
         VALUES (1, ?1, 'ABOUT-B', '[]', 'screen', '2026-12-20T09:00:00Z')",
        [d],
    )
    .unwrap();
}

fn forget_mail(path: &Path, name: &str) -> forget::Forgotten {
    forget::forget(&mut conn(path), 1, "mail", name, now()).unwrap()
}

// ---- a stand-in Discord and a scripted model ----

struct StandIn;

impl Discord for StandIn {
    async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
}

struct Script {
    prompts: Arc<Mutex<Vec<String>>>,
}

impl Model for Script {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.prompts.lock().unwrap().push(prompt);
        Ok(serde_json::json!({ "body": "ABOUT-B" }).to_string())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Fixed;
impl Clock for Fixed {
    fn now(&self) -> Timestamp {
        now()
    }
}

/// One draft pass; returns the prompts it asked.
async fn draft_pass(path: &Path) -> Vec<String> {
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let bot = Bot::with_events(
        Config {
            person: 1,
            defer_after: Duration::from_secs(30),
            stop_limit: Duration::from_secs(5),
        },
        Arc::new(StandIn),
        Script {
            prompts: prompts.clone(),
        },
        Arc::new(Quiet),
        Arc::new(EventLog::open(path).unwrap()),
    );
    bot.set_clock(Arc::new(Fixed));
    bot.set_time_zone(TimeZone::UTC);
    bot.draft_matters().await.unwrap();
    prompts.lock().unwrap().clone()
}

/// Mail a and b of one thread, the draft of b written with a handed, and its shown copy.
async fn written_from_a(name: &str) -> (PathBuf, i64) {
    let path = db(name);
    mail(&path, "a", "t", 7);
    let m = matter(&path, mail(&path, "b", "t", 8));
    let prompts = draft_pass(&path).await;
    assert!(prompts[0].contains("TEXT-a") && prompts[0].contains("TEXT-b"));
    assert_eq!(drafts(&path), [("ABOUT-B".to_string(), m)]);
    derive(&path, m);
    (path, m)
}

#[tokio::test]
async fn forgetting_a_mail_deletes_the_unapproved_draft_written_from_it_and_it_is_written_again() {
    let (path, m) = written_from_a("unapproved").await;

    let f = forget_mail(&path, "a");

    assert_eq!(drafts(&path), []);
    assert_eq!(count(&path, "SELECT count(*) FROM approval_shown"), 0);
    assert_eq!(count(&path, "SELECT count(*) FROM draft_source"), 0);
    let w = f.with_thread.expect("a draft was reached");
    assert_eq!((w.kept, w.deleted), (0, 1));
    assert!(
        forget::words(&f).contains("承認済みの 0 件は残し、まだ承認していない 1 件は削除しました")
    );

    let prompts = draft_pass(&path).await;
    assert!(!prompts[0].contains("TEXT-a") && prompts[0].contains("TEXT-b"));
    assert_eq!(drafts(&path), [("ABOUT-B".to_string(), m)]);
    assert_eq!(count(&path, "SELECT count(*) FROM draft_source"), 1);
}

#[tokio::test]
async fn an_approved_draft_written_from_the_forgotten_mail_stays() {
    let (path, m) = written_from_a("approved").await;
    approve(&path, m);
    let shown = count(&path, "SELECT count(*) FROM approval_shown");
    assert!(shown >= 1);

    let f = forget_mail(&path, "a");

    assert_eq!(drafts(&path), [("ABOUT-B".to_string(), m)]);
    assert_eq!(count(&path, "SELECT count(*) FROM approval"), 1);
    assert_eq!(count(&path, "SELECT count(*) FROM approval_shown"), shown);
    let w = f.with_thread.expect("a draft was reached");
    assert_eq!((w.kept, w.deleted), (1, 0));
    assert!(
        forget::words(&f).contains("承認済みの 1 件は残し、まだ承認していない 0 件は削除しました")
    );
}

#[tokio::test]
async fn a_draft_with_no_recorded_source_stays_and_the_answer_names_it() {
    let (path, m) = written_from_a("legacy").await;
    // As a draft stored before the table was: no row says what it was written from.
    conn(&path).execute("DELETE FROM draft_source", []).unwrap();

    let f = forget_mail(&path, "a");

    assert_eq!(drafts(&path), [("ABOUT-B".to_string(), m)]);
    assert!(f.with_thread.is_none());
    assert_eq!(f.unrecorded, 1);
    assert!(forget::words(&f).contains("同じやり取りのほかのメールの下書き 1 件は"));
}

#[tokio::test]
async fn a_forget_that_reaches_no_draft_says_nothing_of_drafts() {
    let path = db("none");
    mail(&path, "a", "t", 7);
    let f = forget_mail(&path, "a");
    assert!(f.with_thread.is_none());
    assert_eq!(f.unrecorded, 0);
    assert!(!forget::words(&f).contains("下書き"));
}
