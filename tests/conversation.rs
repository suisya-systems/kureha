//! kureha#47: what the person and kureha say in the DM is recorded by the program, the prompt of
//! a DM is built by the program from the last turns, a stopped answer is recorded as stopped,
//! and `kureha forget --before <time>` deletes rows and writes one event with the count.
//!
//! Each bot runs on a runtime of its own; `shutdown_background` of that runtime is the restart.

use kureha::bot::{Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Incoming, Outgoing};
use kureha::store::EventLog;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "common/note.rs"]
mod note;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;

struct StandIn {
    sent: Mutex<Vec<String>>,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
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

/// Answers `answer: <the last line of the prompt>`, keeps every prompt it was given; when
/// `hang` is set it never answers.
struct Recorder {
    prompts: Arc<Mutex<Vec<String>>>,
    hang: bool,
}

impl Model for Recorder {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        let last = prompt.lines().last().unwrap_or("").to_string();
        self.prompts.lock().unwrap().push(prompt);
        if self.hang {
            std::future::pending::<()>().await;
        }
        Ok(format!("answer to {last}"))
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

fn fresh_db(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("conversation-{name}.db"));
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    path
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

fn message(text: &str) -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: PERSON,
        text: text.into(),
    }
}

/// Runs one bot on `path` until `body` is done, then kills its runtime; returns what it sent.
fn run_bot<F, Fut>(
    path: &Path,
    hang: bool,
    prompts: &Arc<Mutex<Vec<String>>>,
    body: F,
) -> Vec<String>
where
    F: FnOnce(Bot<StandIn, Recorder>, Arc<StandIn>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let rt = runtime();
    let discord = Arc::new(StandIn {
        sent: Mutex::new(Vec::new()),
    });
    let d = discord.clone();
    let model = Recorder {
        prompts: prompts.clone(),
        hang,
    };
    let path = path.to_path_buf();
    rt.block_on(async move {
        let events = Arc::new(EventLog::open(&path).unwrap());
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(30),
            stop_limit: Duration::from_secs(5),
        };
        let bot = Bot::with_events(config, d.clone(), model, Arc::new(Quiet), events);
        body(bot, d).await;
    });
    rt.shutdown_background();
    discord.sent.lock().unwrap().clone()
}

/// Waits until `done` holds; the cap only catches a hang.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn utterances(path: &Path) -> Vec<(String, String, bool)> {
    let conn = rusqlite::Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT who, body, stopped FROM utterance ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, bool>(2)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
}

#[test]
fn second_message_prompt_carries_the_first_exchange_after_a_restart() {
    let path = fresh_db("restart");
    let prompts = Arc::new(Mutex::new(Vec::new()));

    // The row is written after the send returned, and the runtime's end does not wait for it.
    let p = path.clone();
    let first = run_bot(&path, false, &prompts, |bot, d| async move {
        bot.handle(message("first question")).await.unwrap();
        until("the first answer", || !d.sent.lock().unwrap().is_empty()).await;
        until("the first answer's row", || utterances(&p).len() >= 2).await;
    });
    assert_eq!(first, ["answer to first question"]);
    assert_eq!(
        note::without(&prompts.lock().unwrap()[0]),
        "first question",
        "with nothing before it, the prompt is the message"
    );

    // A new process: only the database carries the first exchange.
    let p = path.clone();
    let second = run_bot(&path, false, &prompts, |bot, d| async move {
        bot.handle(message("second question")).await.unwrap();
        until("the second answer", || !d.sent.lock().unwrap().is_empty()).await;
        until("the second answer's row", || utterances(&p).len() >= 4).await;
    });
    assert_eq!(second, ["answer to second question"]);

    let prompt = prompts.lock().unwrap()[1].clone();
    let at = |needle: &str| {
        prompt
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} is not in the prompt: {prompt}"))
    };
    assert!(at("first question") < at("answer to first question"));
    assert!(at("answer to first question") < at("second question"));
    assert!(
        prompt.ends_with("second question"),
        "the new message comes last: {prompt}"
    );

    assert_eq!(
        utterances(&path),
        [
            ("person".to_string(), "first question".to_string(), false),
            (
                "kureha".to_string(),
                "answer to first question".to_string(),
                false
            ),
            ("person".to_string(), "second question".to_string(), false),
            (
                "kureha".to_string(),
                "answer to second question".to_string(),
                false
            ),
        ]
    );
}

#[test]
fn an_answer_a_stop_ended_is_recorded_as_stopped() {
    let path = fresh_db("stopped");
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let seen = prompts.clone();
    run_bot(&path, true, &prompts, |bot, _| async move {
        let work = bot.handle(message("a slow question"));
        until("the model call to start", || {
            !seen.lock().unwrap().is_empty()
        })
        .await;
        bot.handle(message("stop")).await.unwrap();
        let _ = work.await;
    });
    assert_eq!(
        utterances(&path),
        [
            ("person".to_string(), "a slow question".to_string(), false),
            ("kureha".to_string(), String::new(), true),
        ]
    );
}

// `kureha forget` only reads and writes the DB and exits at once, so waiting for it with `output`
// is bounded.
#[allow(clippy::disallowed_methods)]
#[test]
fn forget_before_deletes_the_older_rows_and_writes_one_event_with_the_count() {
    let path = fresh_db("forget");
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let p = path.clone();
    run_bot(&path, false, &prompts, |bot, d| async move {
        bot.handle(message("one")).await.unwrap();
        until("the answer", || !d.sent.lock().unwrap().is_empty()).await;
        until("the answer's row", || utterances(&p).len() >= 2).await;
    });
    // Everything recorded so far is older than a time in the future.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_kureha"))
        .env("KUREHA_DB", &path)
        .args(["forget", "--before", "2999-01-01T00:00:00Z"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(utterances(&path).is_empty());
    let conn = rusqlite::Connection::open(&path).unwrap();
    let details: Vec<String> = conn
        .prepare("SELECT detail FROM event WHERE kind = 'forget'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(details.len(), 1, "{details:?}");
    assert!(details[0].contains("count=2"), "{details:?}");
}

// kureha#79: kureha's row is written once Discord accepted the answer, not when the model
// returned it.

/// A Discord whose first send of an answer (a text starting `answer to`) waits for `release`,
/// and which refuses every send of an answer when `refuse` is set.
struct Gated {
    sent: Mutex<Vec<String>>,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    hold: std::sync::atomic::AtomicBool,
    refuse: bool,
}

impl Gated {
    fn new(hold: bool, refuse: bool) -> Arc<Self> {
        Arc::new(Gated {
            sent: Mutex::new(Vec::new()),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
            hold: std::sync::atomic::AtomicBool::new(hold),
            refuse,
        })
    }
}

impl Discord for Gated {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        if msg.text.starts_with("answer to") {
            if self.refuse {
                return Err("refused".to_string());
            }
            if self.hold.swap(false, std::sync::atomic::Ordering::SeqCst) {
                self.entered.notify_one();
                self.release.notified().await;
            }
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

/// Runs one bot on `path` with `discord` until `body` is done, then kills its runtime.
fn run_gated<F, Fut>(path: &Path, discord: &Arc<Gated>, body: F)
where
    F: FnOnce(Bot<Gated, Recorder>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let rt = runtime();
    let model = Recorder {
        prompts: Arc::new(Mutex::new(Vec::new())),
        hang: false,
    };
    let path = path.to_path_buf();
    let d = discord.clone();
    rt.block_on(async move {
        let events = Arc::new(EventLog::open(&path).unwrap());
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(30),
            stop_limit: Duration::from_secs(5),
        };
        let bot = Bot::with_events(config, d, model, Arc::new(Quiet), events);
        body(bot).await;
    });
    rt.shutdown_background();
}

/// A message whose answer goes out as two parts (Discord's limit is 2000 characters).
fn long_message() -> String {
    "x".repeat(2500)
}

#[test]
fn cancelled_answer_is_recorded_as_stopped() {
    let path = fresh_db("cancelled");
    let discord = Gated::new(true, false);
    let d = discord.clone();
    let p = path.clone();
    run_gated(&path, &discord, |bot| async move {
        let work = bot.handle(message(&long_message()));
        d.entered.notified().await;
        work.await.unwrap();
        // The first part is with Discord and the second waits in the queue: nothing of kureha
        // is recorded yet.
        assert_eq!(utterances(&p).len(), 1, "{:?}", utterances(&p));
        bot.handle(message("stop")).await.unwrap();
        d.release.notify_one();
        until("the stopped row", || utterances(&p).len() == 2).await;
    });
    assert_eq!(
        utterances(&path),
        [
            ("person".to_string(), long_message(), false),
            ("kureha".to_string(), String::new(), true),
        ]
    );
}

#[test]
fn an_answer_is_recorded_once_discord_accepted_every_part() {
    let path = fresh_db("accepted");
    let discord = Gated::new(true, false);
    let d = discord.clone();
    let p = path.clone();
    run_gated(&path, &discord, |bot| async move {
        bot.handle(message(&long_message())).await.unwrap();
        d.entered.notified().await;
        assert_eq!(utterances(&p).len(), 1, "{:?}", utterances(&p));
        d.release.notify_one();
        until("the answer's row", || utterances(&p).len() == 2).await;
    });
    assert_eq!(
        utterances(&path)[1],
        (
            "kureha".to_string(),
            format!("answer to {}", long_message()),
            false
        )
    );
    assert_eq!(discord.sent.lock().unwrap().len(), 2, "two parts were sent");
}

#[test]
fn an_answer_discord_refused_leaves_no_kureha_row() {
    let path = fresh_db("refused");
    let discord = Gated::new(false, true);
    let p = path.clone();
    run_gated(&path, &discord, |bot| async move {
        bot.handle(message("a question")).await.unwrap();
        until("the failed send to be logged", || {
            let conn = rusqlite::Connection::open(&p).unwrap();
            conn.query_row(
                "SELECT count(*) FROM event WHERE kind = 'send_failed'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
                > 0
        })
        .await;
    });
    assert_eq!(
        utterances(&path),
        [("person".to_string(), "a question".to_string(), false)]
    );
}

fn at(text: &str) -> jiff::Timestamp {
    text.parse().unwrap()
}

#[test]
fn forget_deletes_the_rows_before_the_cutoff_and_keeps_those_at_and_after_it() {
    use kureha::store::{self, Who};
    let path = fresh_db("forget-cutoff");
    let mut conn = store::open(&path).unwrap();
    let cut = at("2026-12-01T12:00:00Z");
    for (time, body) in [
        ("2026-12-01T11:59:59Z", "before"),
        ("2026-12-01T12:00:00Z", "exactly at"),
        ("2026-12-01T12:00:01Z", "after"),
    ] {
        store::utterance_add(&conn, at(time), Who::Person, body, false).unwrap();
    }
    let count = store::forget_before(&mut conn, cut, at("2026-12-02T00:00:00Z")).unwrap();
    assert_eq!(count, 1);
    let kept: Vec<String> = utterances(&path).into_iter().map(|u| u.1).collect();
    assert_eq!(kept, ["exactly at", "after"]);
}

#[test]
fn forget_whose_event_cannot_be_written_gives_the_deleted_rows_back() {
    use kureha::store::{self, Who};
    let path = fresh_db("forget-rollback");
    let mut conn = store::open(&path).unwrap();
    for (time, body) in [
        ("2026-12-01T11:00:00Z", "one"),
        ("2026-12-01T11:30:00Z", "two"),
    ] {
        store::utterance_add(&conn, at(time), Who::Person, body, false).unwrap();
    }
    // The event insert fails after the rows were deleted.
    conn.execute_batch(
        "CREATE TRIGGER no_forget_event BEFORE INSERT ON event WHEN NEW.kind = 'forget' \
         BEGIN SELECT RAISE(ABORT, 'no event'); END;",
    )
    .unwrap();
    let result = store::forget_before(
        &mut conn,
        at("2026-12-01T12:00:00Z"),
        at("2026-12-02T00:00:00Z"),
    );
    assert!(result.is_err());
    let kept: Vec<String> = utterances(&path).into_iter().map(|u| u.1).collect();
    assert_eq!(kept, ["one", "two"]);
}

/// kureha#181: the DM prompt writes one `handover` row (`source_table` `utterance`) per turn it
/// carries: the earlier turns and the new message, each by its id.
#[test]
fn the_dm_prompt_writes_one_handover_row_per_turn_it_carries() {
    let path = fresh_db("handover");
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let p = path.clone();
    run_bot(&path, false, &prompts, |bot, _| async move {
        bot.handle(message("one")).await.unwrap();
        until("the first answer", || utterances(&p).len() >= 2).await;
        bot.handle(message("two")).await.unwrap();
        until("the second answer", || utterances(&p).len() >= 4).await;
    });
    let conn = rusqlite::Connection::open(&path).unwrap();
    let rows: Vec<(String, i64)> = conn
        .prepare(
            "SELECT provider, source_id FROM handover WHERE source_table = 'utterance' ORDER BY id",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let ids: Vec<i64> = rows.iter().map(|r| r.1).collect();
    // First call: the message (1). Second: turns 1 and 2, then the new message (3).
    assert_eq!(ids, [1, 1, 2, 3], "{rows:?}");
    assert!(rows.iter().all(|r| r.0 == "model-command"), "{rows:?}");
}
