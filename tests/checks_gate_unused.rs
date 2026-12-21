//! kureha#198: a gate check that is not in use stops nothing, so the person is told by DM: once per
//! check and reason, and once when it is in use again. A restart tells nothing twice, and a DM
//! Discord refused goes again. The DM, its row and its event never hold the check's own text.
//!
//! The running gate (`gate::run`) is driven on tokio's paused clock. All mail here is made up.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::checks::{Check, Checks, Mutator, Sample, Verdict};
use kureha::bot::gate::{self, Dispatched, Submitted, dispatch_due, shown, submit};
use kureha::bot::sender::DryRunSender;
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

const ANN: &str = "ann@example.com";
const KIND: &str = "Mail/Reply/1/OriginalParty/no-attachment/no-link";
const PERSON: u64 = 7;

const NO_PAST: &str = "検査「数字」は使いません: 試すための過去の下書き（送信済みで、元のメールの本文が残っているもの）がありません。\nこの検査が使えるようになるまで、下書きはこの検査を通さずに扱います。また使えるようになったら知らせます。";
const REFUSES_REAL: &str = "検査「数字」は使いません: 実際の過去の下書きを拒みました。\nこの検査が使えるようになるまで、下書きはこの検査を通さずに扱います。また使えるようになったら知らせます。";
const UNTESTED: &str = "検査「数字」は使いません: 「数字を変えたもの」を作れる過去の下書きがなく、試せません。\nこの検査が使えるようになるまで、下書きはこの検査を通さずに扱います。また使えるようになったら知らせます。";
const IN_USE: &str = "検査「数字」をまた使っています。";

/// What the check says of a draft it refuses: it quotes the draft.
const QUOTE: &str = "が元のメールにありません";

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("checks-unused-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn conn(path: &Path) -> Connection {
    let c = Connection::open(path).unwrap();
    c.busy_timeout(Duration::from_secs(10)).unwrap();
    c
}

fn at(minutes: i64) -> Timestamp {
    "2026-12-20T10:00:00Z".parse::<Timestamp>().unwrap() + SignedDuration::from_mins(minutes)
}

fn numbers(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|n| !n.is_empty())
        .collect()
}

/// Refuses a body with a number its source does not hold.
struct NumberCheck;

impl Check for NumberCheck {
    fn name(&self) -> &'static str {
        "数字"
    }
    fn kind(&self) -> &str {
        KIND
    }
    fn catches(&self) -> &'static [Mutator] {
        &[Mutator::ChangeNumber]
    }
    fn judge(&self, d: &Sample) -> Verdict {
        let source = numbers(&d.source);
        match numbers(&d.body).iter().find(|n| !source.contains(n)) {
            Some(n) => Verdict::Refuse(format!("{n} {QUOTE}")),
            None => Verdict::Pass,
        }
    }
}

// ---- the record ----

/// A reply `body` to mail `n` with text `source`, approved and sent: a real past draft.
fn went(c: &Connection, n: u32, source: &str, body: &str) {
    let detail = serde_json::json!({ "thread": format!("t{n}"), "from": ANN, "subject": "予定" });
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', ?2, ?3, '2026-12-20T09:00:00Z')",
        params![
            format!("<m{n}@example.com>"),
            format!("Content-Type: text/plain; charset=utf-8\n\n{source}\n"),
            detail.to_string()
        ],
    )
    .unwrap();
    let mail = c.last_insert_rowid();
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', '予定', ?1, 'open', 'ai', '2026-12-20T09:00:00Z')",
        [mail],
    )
    .unwrap();
    let to = serde_json::json!([ANN]).to_string();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, ?3, 'v1', '2026-12-20T09:30:00Z')",
        params![c.last_insert_rowid(), body, to],
    )
    .unwrap();
    let draft = c.last_insert_rowid();
    c.execute(
        "INSERT INTO draft_source (account, draft_id, source_observation_id) VALUES (1, ?1, ?2)",
        params![draft, mail],
    )
    .unwrap();
    let when = "2026-12-20T09:40:00Z";
    c.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
         VALUES (1, ?1, ?2, ?3, 'v1', 'screen', ?4)",
        params![draft, body, to, when],
    )
    .unwrap();
    let approval = c.last_insert_rowid();
    c.execute(
        "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, source_version, at)
         VALUES (1, ?1, 'bound', ?2, ?3, 'v1', ?4)",
        params![draft, body, to, when],
    )
    .unwrap();
    store::append(
        c,
        when.parse().unwrap(),
        "approval_bound",
        &approval.to_string(),
        &serde_json::json!({ "shown": c.last_insert_rowid() }).to_string(),
    )
    .unwrap();
    let minute = i64::from(n) * 10;
    let Submitted::Queued { number, .. } = submit(c, approval, at(minute)).unwrap() else {
        panic!("not queued");
    };
    shown(c, number, at(minute)).unwrap();
    assert_eq!(
        dispatch_due(c, &DryRunSender, at(minute + 5)).unwrap(),
        vec![Dispatched::Delivered(number)]
    );
}

/// Every mail body kept so far is emptied, as `expire.rs` does after `KUREHA_BODY_DAYS`.
fn expire(c: &Connection) {
    c.execute_batch(
        "UPDATE source_observation SET body = '', body_expired_at = '2026-12-20T12:00:00Z'
         WHERE body_expired_at IS NULL",
    )
    .unwrap();
}

/// The notice rows about a check, as (state, body), oldest first.
fn rows(c: &Connection) -> Vec<(String, String)> {
    c.prepare("SELECT state, body FROM notice WHERE body LIKE '検査「%' ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

// ---- the running bot ----

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<String>>,
    refuse: AtomicBool,
    refused: Mutex<Vec<String>>,
}

impl StandIn {
    /// The DMs about a check taken since the last call.
    fn take(&self) -> Vec<String> {
        let mut all = std::mem::take(&mut *self.sent.lock().unwrap());
        all.retain(|t| t.starts_with("検査「"));
        all
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        if self.refuse.load(Ordering::SeqCst) {
            self.refused.lock().unwrap().push(msg.text);
            return Err("discord is down".into());
        }
        self.sent.lock().unwrap().push(msg.text);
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

struct NoModel;
impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Err(ModelError::Failed("no model here".into()))
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// One run of kureha with the check in its list, and its gate; dropped, the gate ends.
struct Run {
    bot: Bot<StandIn, NoModel>,
    discord: Arc<StandIn>,
    gate: JoinHandle<()>,
}

impl Drop for Run {
    fn drop(&mut self) {
        self.gate.abort();
    }
}

fn start(path: &Path, discord: StandIn) -> Run {
    let discord = Arc::new(discord);
    let events = Arc::new(EventLog::open(path).unwrap());
    events.record(store::kind::START, "bot", "");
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
    bot.set_checks(Checks::new(vec![Arc::new(NumberCheck)]));
    let gate = tokio::spawn(gate::run(bot.clone()));
    Run { bot, discord, gate }
}

fn down() -> StandIn {
    let discord = StandIn::default();
    discord.refuse.store(true, Ordering::SeqCst);
    discord
}

/// Long enough on the paused clock for several looks at the checks, and for the longest wait of
/// the outbox before it tries a refused DM again.
async fn looks() {
    tokio::time::sleep(Duration::from_secs(3600)).await;
}

fn say(text: &str) -> Incoming {
    Incoming::Message {
        author: PERSON,
        guild: None,
        channel: 1000 + PERSON,
        text: text.into(),
    }
}

#[tokio::test(start_paused = true)]
async fn a_check_that_drops_out_of_use_is_told_once() {
    let path = db("once");
    let c = conn(&path);
    went(&c, 1, "3 名でいかがですか。", "3 名で伺います。");
    let run = start(&path, StandIn::default());
    // In use from the start: nothing to tell.
    looks().await;
    assert_eq!(run.discord.take(), Vec::<String>::new());

    // Its past drafts' mails expire: told once, however often it is looked at.
    expire(&c);
    looks().await;
    assert_eq!(run.discord.take(), [NO_PAST]);
    looks().await;
    assert_eq!(run.discord.take(), Vec::<String>::new());

    // A restart tells nothing twice.
    drop(run);
    let run = start(&path, StandIn::default());
    looks().await;
    assert_eq!(run.discord.take(), Vec::<String>::new());

    // In use again: told once, also across a restart.
    went(&c, 2, "14 時はどうですか。", "14 時で結構です。");
    looks().await;
    assert_eq!(run.discord.take(), [IN_USE]);
    looks().await;
    drop(run);
    let run = start(&path, StandIn::default());
    looks().await;
    assert_eq!(run.discord.take(), Vec::<String>::new());

    // Out of use once more, for the same reason: told once more.
    expire(&c);
    looks().await;
    assert_eq!(run.discord.take(), [NO_PAST]);
    looks().await;
    assert_eq!(run.discord.take(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn each_reason_is_told_once_until_the_check_is_in_use_again() {
    let path = db("reasons");
    let c = conn(&path);
    // A check that lands with nothing to be tried on is told.
    let run = start(&path, StandIn::default());
    looks().await;
    assert_eq!(run.discord.take(), [NO_PAST]);

    // Another reason: a past draft with no number to change.
    went(&c, 1, "いつがよいですか。", "金曜でお願いします。");
    looks().await;
    assert_eq!(run.discord.take(), [UNTESTED]);

    // Back to the first reason, and to the second: both were told.
    expire(&c);
    looks().await;
    went(&c, 2, "場所はどこですか。", "駅前でお願いします。");
    looks().await;
    assert_eq!(run.discord.take(), Vec::<String>::new());

    // In use, and then the second reason again: told anew.
    went(&c, 3, "3 時はどうですか。", "3 時に伺います。");
    looks().await;
    assert_eq!(run.discord.take(), [IN_USE]);
    expire(&c);
    went(&c, 4, "場所はどこですか。", "駅前でお願いします。");
    looks().await;
    assert_eq!(run.discord.take(), [UNTESTED]);
}

#[tokio::test(start_paused = true)]
async fn a_check_that_refuses_a_real_draft_is_told_without_its_own_text() {
    let path = db("refuses");
    let c = conn(&path);
    went(&c, 1, "3 時はどうですか。", "4 時に伺います。");
    let run = start(&path, StandIn::default());
    looks().await;
    assert_eq!(run.discord.take(), [REFUSES_REAL]);
    // More drafts it refuses change nothing of the reason.
    went(&c, 2, "5 時はどうですか。", "6 時に伺います。");
    looks().await;
    assert_eq!(run.discord.take(), Vec::<String>::new());

    assert_eq!(rows(&c), [("sent".to_string(), REFUSES_REAL.to_string())]);
    let events: Vec<(String, String)> = c
        .prepare("SELECT \"ref\", detail FROM event WHERE kind = 'check_told'")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let notice: i64 = c
        .query_row(
            "SELECT id FROM notice WHERE body = ?1",
            [REFUSES_REAL],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        events,
        [(
            "check@数字".to_string(),
            format!("state=refuses-real notice={notice}")
        )]
    );
}

#[tokio::test(start_paused = true)]
async fn a_dm_discord_refused_goes_again_and_before_the_next_one() {
    let path = db("refused");
    let c = conn(&path);
    let run = start(&path, down());
    looks().await;
    assert!(!run.discord.refused.lock().unwrap().is_empty());
    assert_eq!(rows(&c), [("queued".to_string(), NO_PAST.to_string())]);

    // The check comes back while the first DM still waits: that one goes first, each once.
    went(&c, 1, "3 名でいかがですか。", "3 名で伺います。");
    looks().await;
    run.discord.refuse.store(false, Ordering::SeqCst);
    looks().await;
    looks().await;
    assert_eq!(run.discord.take(), [NO_PAST, IN_USE]);
}

#[tokio::test(start_paused = true)]
async fn a_dm_a_stop_or_a_restart_dropped_is_told_again() {
    let path = db("dropped");
    let c = conn(&path);
    let run = start(&path, down());
    looks().await;
    assert_eq!(rows(&c), [("queued".to_string(), NO_PAST.to_string())]);

    // A stop drops it, and nothing is told while the gate is closed.
    run.bot.handle(say("止めて")).await.unwrap();
    run.discord.refuse.store(false, Ordering::SeqCst);
    assert_eq!(rows(&c), [("dropped".to_string(), NO_PAST.to_string())]);
    looks().await;
    assert_eq!(run.discord.take(), Vec::<String>::new());
    run.bot.handle(say("再開")).await.unwrap();
    looks().await;
    assert_eq!(run.discord.take(), [NO_PAST]);

    // One still queued when kureha ends: the next start tells it once, and the replay of the
    // pending list leaves it to the gate.
    went(&c, 1, "3 名でいかがですか。", "3 名で伺います。");
    run.discord.refuse.store(true, Ordering::SeqCst);
    looks().await;
    assert_eq!(rows(&c).last().unwrap().0, "queued");
    assert!(store::queued_notices(&c).unwrap().is_empty());
    drop(run);
    let run = start(&path, StandIn::default());
    looks().await;
    assert_eq!(run.discord.take(), [IN_USE]);
    looks().await;
    assert_eq!(run.discord.take(), Vec::<String>::new());
}
