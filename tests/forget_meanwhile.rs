//! kureha#190: a mail forgotten while a model is asked about it leaves nothing of the answer.
//!
//! The stand-in model runs `kureha forget`'s own function during the call, so the answer always
//! arrives after the forget. A draft is not stored when its matter is gone or when any mail handed
//! with it was forgotten; that is no refusal of the model and the person is told nothing. The
//! needs-reply judgement is held the same way. All mail here is made up; nothing reaches a network.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::needs_reply::{self, Settings};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError, Outgoing, forget,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ME: &str = "me@example.com";

fn now() -> Timestamp {
    "2026-12-20T09:00:00Z".parse().unwrap()
}

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("forget-meanwhile-{name}"));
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

fn forget_mail(path: &Path, name: &str) {
    forget::forget(&mut conn(path), 1, "mail", name, now()).unwrap();
}

fn count(path: &Path, sql: &str) -> i64 {
    conn(path).query_row(sql, [], |r| r.get(0)).unwrap()
}

/// The body and the matter of every draft.
fn drafts(path: &Path) -> Vec<(String, i64)> {
    conn(path)
        .prepare("SELECT body, matter_id FROM draft ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// No refusal or failure of a draft is written down, and no notice waits for the person.
fn nothing_told(path: &Path) {
    let refusals = "SELECT count(*) FROM event
                    WHERE kind IN ('draft_refused', 'draft_failed', 'draft_told')";
    assert_eq!(count(path, refusals), 0, "a refusal was written down");
    assert_eq!(count(path, "SELECT count(*) FROM notice"), 0, "a notice");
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

/// Answers through its function, which may forget a mail first; it keeps every prompt.
struct Script {
    #[allow(clippy::type_complexity)]
    answer: Box<dyn Fn() -> Result<String, ModelError> + Send + Sync>,
    prompts: Arc<Mutex<Vec<String>>>,
}

impl Model for Script {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.prompts.lock().unwrap().push(prompt);
        (self.answer)()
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

/// One draft pass whose model answers with `answer`; returns the prompts it was asked.
async fn draft_pass(
    path: &Path,
    answer: impl Fn() -> Result<String, ModelError> + Send + Sync + 'static,
) -> Vec<String> {
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let bot = Bot::with_events(
        Config {
            person: 1,
            defer_after: Duration::from_secs(30),
            stop_limit: Duration::from_secs(5),
        },
        Arc::new(StandIn),
        Script {
            answer: Box::new(answer),
            prompts: prompts.clone(),
        },
        Arc::new(Quiet),
        Arc::new(EventLog::open(path).unwrap()),
    );
    bot.set_clock(Arc::new(Fixed));
    bot.set_time_zone(TimeZone::UTC);
    let pass = bot.draft_matters().await.unwrap();
    assert_eq!(pass.drafts, drafts(path).len());
    prompts.lock().unwrap().clone()
}

fn body(text: &str) -> Result<String, ModelError> {
    Ok(serde_json::json!({ "body": text }).to_string())
}

// ---- the draft ----

#[tokio::test]
async fn a_mail_forgotten_while_its_draft_is_written_leaves_no_draft() {
    let path = db("own");
    matter(&path, mail(&path, "b", "t", 8));
    let p = path.clone();
    let prompts = draft_pass(&path, move || {
        forget_mail(&p, "b");
        body("ABOUT-B")
    })
    .await;
    assert!(prompts[0].contains("TEXT-b"));
    assert_eq!(drafts(&path), []);
    nothing_told(&path);
}

#[tokio::test]
async fn a_draft_handed_a_forgotten_mail_of_the_thread_is_written_again_without_it() {
    let path = db("thread");
    mail(&path, "a", "t", 7);
    let m = matter(&path, mail(&path, "b", "t", 8));
    let p = path.clone();
    let prompts = draft_pass(&path, move || {
        forget_mail(&p, "a");
        body("ABOUT-A")
    })
    .await;
    assert!(prompts[0].contains("TEXT-a") && prompts[0].contains("TEXT-b"));
    assert_eq!(drafts(&path), []);
    nothing_told(&path);

    let prompts = draft_pass(&path, || body("ABOUT-B")).await;
    assert!(!prompts[0].contains("TEXT-a") && prompts[0].contains("TEXT-b"));
    assert_eq!(drafts(&path), [("ABOUT-B".to_string(), m)]);
}

#[tokio::test]
async fn an_unreadable_answer_about_a_forgotten_mail_is_no_refusal() {
    let path = db("unreadable");
    mail(&path, "a", "t", 7);
    let m = matter(&path, mail(&path, "b", "t", 8));
    let p = path.clone();
    draft_pass(&path, move || {
        forget_mail(&p, "a");
        Ok("not the form".to_string())
    })
    .await;
    assert_eq!(drafts(&path), []);
    nothing_told(&path);

    // The matter is still to be drafted.
    draft_pass(&path, || body("ABOUT-B")).await;
    assert_eq!(drafts(&path), [("ABOUT-B".to_string(), m)]);
}

#[tokio::test]
async fn a_failed_call_about_a_forgotten_mail_is_not_told() {
    let path = db("failed");
    matter(&path, mail(&path, "b", "t", 8));
    let p = path.clone();
    draft_pass(&path, move || {
        forget_mail(&p, "b");
        Err(ModelError::TimedOut)
    })
    .await;
    assert_eq!(drafts(&path), []);
    nothing_told(&path);
}

#[tokio::test]
async fn a_mail_forgotten_while_another_draft_is_written_is_not_told() {
    let path = db("later");
    let first = matter(&path, mail(&path, "b", "t", 8));
    matter(&path, mail(&path, "c", "u", 8));
    let p = path.clone();
    let prompts = draft_pass(&path, move || {
        forget_mail(&p, "c");
        body("ABOUT-B")
    })
    .await;
    assert_eq!(prompts.len(), 1);
    assert_eq!(drafts(&path), [("ABOUT-B".to_string(), first)]);
    nothing_told(&path);
}

// ---- the needs-reply judgement ----

/// One needs-reply pass whose model answers `answer` after forgetting `gone`; returns the prompts.
async fn judge(path: &Path, gone: Option<&str>, answer: &str) -> Vec<String> {
    let log = EventLog::open(path).unwrap();
    let settings = Settings {
        self_addrs: vec![ME.to_string()],
        model: None,
    };
    let mut prompts = Vec::new();
    needs_reply::judge_new_mail(&log, &settings, now(), |prompt| {
        prompts.push(prompt);
        if let Some(name) = gone {
            forget_mail(path, name);
        }
        std::future::ready(Ok(answer.to_string()))
    })
    .await
    .unwrap();
    prompts
}

const JUDGED: &str = "SELECT count(*) FROM event WHERE kind = 'needs_reply_judged'";
const MATTERS: &str = "SELECT count(*) FROM matter";

#[tokio::test]
async fn a_judgement_made_from_a_forgotten_mail_is_not_kept_and_is_made_again() {
    for (name, answer) in [
        ("judged-yes", r#"{"needs_reply": true}"#),
        ("judged-no", r#"{"needs_reply": false}"#),
        ("judged-unreadable", "not the form"),
    ] {
        let path = db(name);
        mail(&path, "a", "t", 7);
        mail(&path, "b", "t", 8);
        let prompts = judge(&path, Some("a"), answer).await;
        assert!(prompts[0].contains("TEXT-a"), "{name}");
        assert_eq!(count(&path, MATTERS), 0, "{name}");
        assert_eq!(count(&path, JUDGED), 0, "{name}");

        let prompts = judge(&path, None, r#"{"needs_reply": true}"#).await;
        assert!(!prompts[0].contains("TEXT-a"), "{name}");
        assert_eq!(count(&path, MATTERS), 1, "{name}");
        assert_eq!(count(&path, JUDGED), 1, "{name}");
    }
}

#[tokio::test]
async fn a_judgement_of_a_mail_forgotten_meanwhile_is_not_kept() {
    for (name, answer) in [
        ("newest-yes", r#"{"needs_reply": true}"#),
        ("newest-unreadable", "not the form"),
    ] {
        let path = db(name);
        mail(&path, "b", "t", 8);
        judge(&path, Some("b"), answer).await;
        assert_eq!(count(&path, MATTERS), 0, "{name}");
        assert_eq!(count(&path, JUDGED), 0, "{name}");
    }
}
