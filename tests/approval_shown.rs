//! kureha#149: the draft content an approval was offered and bound against lives in the deletable
//! table `approval_shown`; the `approval_offered` and `approval_bound` events name its row by id
//! and hold none of that content. A missing row never approves: the press closes, and an
//! approval whose row is gone no longer holds. The event log stays append-only.
//!
//! Made-up mail only.

use jiff::Timestamp;
use kureha::bot::approval;
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 7;
const DM: u64 = 1000 + PERSON;
const BODY: &str = "Dear Bob, the plum crates arrive on Friday — 金曜に届きます。";
const RECIPIENT: &str = "bob.orchard@example.org";
const TO: &str = "[\"bob.orchard@example.org\"]";
const GONE: &str = "この下書きは、もう承認待ちではありません。";
const CHANGED: &str =
    "この下書きは表示した後に変わったため、承認しませんでした。新しい表示から承認してください。";

fn now() -> Timestamp {
    "2026-12-21T09:00:00Z".parse().unwrap()
}

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("approval-shown-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

/// One mail, its open matter and one draft of `body`; returns the draft's id.
fn setup(path: &Path, body: &str) -> i64 {
    let c = Connection::open(path).unwrap();
    let detail = serde_json::json!({
        "thread": "t1", "from": RECIPIENT, "subject": "Plums"
    })
    .to_string();
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', '<p1@example.org>', 'v1', 'When do the plums come?', ?1, ?2)",
        params![detail, now().to_string()],
    )
    .unwrap();
    let row = c.last_insert_rowid();
    c.execute(
        "INSERT INTO matter (account, kind, summary, state, written_by, created_at,
                             source_observation_id)
         VALUES (1, 'needs_reply', 'reply to bob', 'open', 'ai', ?1, ?2)",
        params![now().to_string(), row],
    )
    .unwrap();
    let matter = c.last_insert_rowid();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, ?3, 'v1', ?4)",
        params![matter, body, TO, now().to_string()],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// The approval rows: (id, revoked).
fn approvals(path: &Path) -> Vec<(i64, bool)> {
    let c = Connection::open(path).unwrap();
    let mut stmt = c
        .prepare("SELECT id, revoked_at IS NOT NULL FROM approval ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The (kind, ref, detail) of every approval event.
fn approval_events(path: &Path) -> Vec<(String, String, String)> {
    let c = Connection::open(path).unwrap();
    let mut stmt = c
        .prepare(
            "SELECT kind, \"ref\", detail FROM event
             WHERE kind IN ('approval_offered', 'approval_bound') ORDER BY id",
        )
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// A row of `approval_shown`: (draft_id, kind, body, recipients, source_version).
type Shown = (i64, String, String, String, Option<String>);

fn shown(path: &Path, id: i64) -> Option<Shown> {
    Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT draft_id, kind, body, recipients, source_version
             FROM approval_shown WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .ok()
}

fn shown_id(detail: &str) -> i64 {
    let v: serde_json::Value = serde_json::from_str(detail).unwrap();
    let obj = v.as_object().expect("an object");
    assert_eq!(obj.len(), 1, "the detail holds only the row id: {detail}");
    obj["shown"].as_i64().expect("a row id")
}

// ---- a stand-in Discord ----

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<(u64, Outgoing)>>,
    answers: Mutex<Vec<String>>,
}

impl StandIn {
    fn sent(&self) -> Vec<(u64, Outgoing)> {
        self.sent.lock().unwrap().clone()
    }
    fn answers(&self) -> Vec<String> {
        self.answers.lock().unwrap().clone()
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push((channel, msg));
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.answers.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.answers.lock().unwrap().push(msg.text);
        Ok(())
    }
}

struct NoModel;
impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        panic!("an approval asks no model");
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

fn bot(path: &Path) -> (Bot<StandIn, NoModel>, Arc<StandIn>) {
    let discord = Arc::new(StandIn::default());
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        NoModel,
        Arc::new(Quiet),
        events,
    );
    (bot, discord)
}

fn press(id: u64, custom_id: &str) -> Incoming {
    Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id,
            token: "tok".to_string(),
        },
        custom_id: custom_id.to_string(),
    }
}

async fn until(mut f: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(10), "waited too long");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Offers draft `id` and returns its approve button's custom id.
async fn offer(bot: &Bot<StandIn, NoModel>, discord: &StandIn, id: i64) -> String {
    let before = discord.sent().len();
    assert!(approval::offer(bot, id).await.unwrap(), "not offered");
    until(|| discord.sent().len() > before).await;
    let (_, msg) = discord.sent().into_iter().nth(before).unwrap();
    msg.buttons
        .iter()
        .find(|b| b.custom_id.starts_with("kureha:approve:"))
        .expect("an approve button")
        .custom_id
        .clone()
}

/// Presses `button` and returns the answer given to the press.
async fn press_answer(
    bot: &Bot<StandIn, NoModel>,
    discord: &StandIn,
    id: u64,
    button: &str,
) -> String {
    let before = discord.answers().len();
    bot.handle(press(id, button)).await.unwrap();
    until(|| discord.answers().len() > before).await;
    discord.answers()[before].clone()
}

// ---- the declared tests ----

#[tokio::test]
async fn offered_and_bound_events_hold_no_draft_content() {
    let path = db("ids-only");
    let d = setup(&path, BODY);
    let (bot, discord) = bot(&path);
    let button = offer(&bot, &discord, d).await;
    let answer = press_answer(&bot, &discord, 41, &button).await;
    assert_eq!(answer, "承認しました。まだ何も送っていません。");
    assert_eq!(approvals(&path).len(), 1);

    let events = approval_events(&path);
    let kinds: Vec<&str> = events.iter().map(|(k, _, _)| k.as_str()).collect();
    assert_eq!(kinds, ["approval_offered", "approval_bound"], "{events:?}");
    for (kind, _, detail) in &events {
        assert!(!detail.contains("plum"), "{kind} holds the body: {detail}");
        assert!(!detail.contains("金曜"), "{kind} holds the body: {detail}");
        assert!(
            !detail.contains(RECIPIENT),
            "{kind} holds the recipients: {detail}"
        );
        assert!(
            !detail.contains("bob"),
            "{kind} holds the recipients: {detail}"
        );
        let row = shown(&path, shown_id(detail)).expect("the named row");
        let want_kind = if kind == "approval_offered" {
            "offered"
        } else {
            "bound"
        };
        assert_eq!(
            row,
            (
                d,
                want_kind.to_string(),
                BODY.to_string(),
                TO.to_string(),
                Some("v1".to_string())
            )
        );
    }
}

#[tokio::test]
async fn a_deleted_offered_row_closes_the_press() {
    let path = db("offered-gone");
    let d = setup(&path, BODY);
    let (bot, discord) = bot(&path);
    let button = offer(&bot, &discord, d).await;
    let c = Connection::open(&path).unwrap();
    assert_eq!(approval::forget_shown(&c, d).unwrap(), 1);
    let answer = press_answer(&bot, &discord, 42, &button).await;
    assert_eq!(answer, GONE);
    assert!(approvals(&path).is_empty());
}

#[tokio::test]
async fn a_deleted_bound_row_voids_the_approval() {
    let path = db("bound-gone");
    let d = setup(&path, BODY);
    let (bot, discord) = bot(&path);
    let button = offer(&bot, &discord, d).await;
    press_answer(&bot, &discord, 43, &button).await;
    let rows = approvals(&path);
    assert_eq!(rows.len(), 1);
    let id = rows[0].0;
    let c = Connection::open(&path).unwrap();
    assert!(approval::live(&c, id).unwrap());
    assert_eq!(approval::forget_shown(&c, d).unwrap(), 2);
    assert!(!approval::live(&c, id).unwrap());
    assert_eq!(approval::void_stale(&c, now()).unwrap(), 1);
    assert_eq!(approvals(&path), vec![(id, true)]);
}

#[tokio::test]
async fn a_shown_id_is_never_used_again() {
    let path = db("no-reuse");
    let d = setup(&path, BODY);
    let (bot, discord) = bot(&path);
    offer(&bot, &discord, d).await;
    let first = shown_id(&approval_events(&path)[0].2);
    let c = Connection::open(&path).unwrap();
    assert_eq!(approval::forget_shown(&c, d).unwrap(), 1);
    offer(&bot, &discord, d).await;
    let second = shown_id(&approval_events(&path)[1].2);
    assert!(second > first, "{second} after {first}");
}

#[tokio::test]
async fn the_press_still_compares_byte_for_byte() {
    let path = db("bytes");
    let d = setup(&path, BODY);
    let (bot, discord) = bot(&path);
    let button = offer(&bot, &discord, d).await;
    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE draft SET body = ?2 WHERE id = ?1",
            params![d, format!("{BODY} ")],
        )
        .unwrap();
    let answer = press_answer(&bot, &discord, 44, &button).await;
    assert_eq!(answer, CHANGED);
    assert!(approvals(&path).is_empty());
}

#[test]
fn the_migration_adds_the_table_and_keeps_the_guard() {
    let path = db("migration");
    {
        let c = Connection::open(&path).unwrap();
        c.execute_batch("DROP TABLE approval_shown;").unwrap();
        // The version before the kureha#149 migration (the 13th), whatever is appended after it.
        c.pragma_update(None, "user_version", 12).unwrap();
        store::append(&c, now(), "start", "bot", "").unwrap();
    }
    let c = store::open(&path).unwrap();
    let version: i64 = c
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, store::SCHEMA_VERSION);
    let n: i64 = c
        .query_row("SELECT count(*) FROM approval_shown", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
    let refused = c.execute("DELETE FROM event", []).unwrap_err();
    assert!(
        refused.to_string().contains("event is append-only"),
        "{refused}"
    );
    let refused = c.execute("UPDATE event SET detail = ''", []).unwrap_err();
    assert!(
        refused.to_string().contains("event is append-only"),
        "{refused}"
    );
}
