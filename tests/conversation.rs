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

    let first = run_bot(&path, false, &prompts, |bot, d| async move {
        bot.handle(message("first question")).await.unwrap();
        until("the first answer", || !d.sent.lock().unwrap().is_empty()).await;
    });
    assert_eq!(first, ["answer to first question"]);
    assert_eq!(
        prompts.lock().unwrap()[0],
        "first question",
        "with nothing before it, the prompt is the message"
    );

    // A new process: only the database carries the first exchange.
    let second = run_bot(&path, false, &prompts, |bot, d| async move {
        bot.handle(message("second question")).await.unwrap();
        until("the second answer", || !d.sent.lock().unwrap().is_empty()).await;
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
    run_bot(&path, false, &prompts, |bot, d| async move {
        bot.handle(message("one")).await.unwrap();
        until("the answer", || !d.sent.lock().unwrap().is_empty()).await;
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
