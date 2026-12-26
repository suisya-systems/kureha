//! An answer whose question was forgotten while the model worked, or while the answer waited to go
//! out, is not recorded (no. 369): it could repeat the forgotten words. The answer still arrives.
//!
//! The stand-ins run `kureha forget --before`'s own function at the chosen moment: during the model
//! call, or while the first part of the answer is being sent. Nothing reaches a network.

use jiff::Timestamp;
use kureha::bot::{Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Incoming, Outgoing};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const QUESTION: &str = "QUESTION-WORDS";
const NOT_RECORDED: &str = "not recorded";

/// What runs at the chosen moment.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Forget {
    Never,
    /// Everything said so far.
    All,
    /// Only what was said before the database's own earlier exchange ended.
    Earlier,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum When {
    Asking,
    Sending,
}

struct Plan {
    path: PathBuf,
    forget: Forget,
    when: When,
    /// The cut-off of [`Forget::Earlier`].
    earlier: Timestamp,
    done: Mutex<bool>,
}

impl Plan {
    fn run(&self, at: When) {
        let mut done = self.done.lock().unwrap();
        if *done || at != self.when || self.forget == Forget::Never {
            return;
        }
        *done = true;
        let now = Timestamp::now();
        let before = match self.forget {
            Forget::All => now + Duration::from_secs(60),
            _ => self.earlier,
        };
        let mut conn = Connection::open(&self.path).unwrap();
        conn.busy_timeout(Duration::from_secs(5)).unwrap();
        assert!(store::forget_before(&mut conn, before, now).unwrap() > 0);
    }
}

struct StandIn {
    plan: Arc<Plan>,
    sent: Arc<Mutex<Vec<String>>>,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.plan.run(When::Sending);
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

/// Answers with `answer`, or never when it is `None`.
struct Script {
    plan: Arc<Plan>,
    answer: Option<String>,
    asked: Arc<Mutex<bool>>,
}

impl Model for Script {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        self.plan.run(When::Asking);
        *self.asked.lock().unwrap() = true;
        match &self.answer {
            Some(a) => Ok(a.clone()),
            None => std::future::pending().await,
        }
    }
}

struct Lines(Mutex<Vec<String>>);
impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

fn fresh_db(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("forget-answer-{name}.db"));
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    store::open(&path).unwrap();
    path
}

fn utterances(path: &Path) -> Vec<(String, String, bool)> {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT who, body, stopped FROM utterance ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, bool>(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn row(who: &str, body: &str, stopped: bool) -> (String, String, bool) {
    (who.to_string(), body.to_string(), stopped)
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

/// An answer of two parts.
fn long_answer() -> String {
    "ANSWER-WORDS ".repeat(200)
}

struct Outcome {
    rows: Vec<(String, String, bool)>,
    sent: Vec<String>,
    log: Vec<String>,
}

/// One bot on a fresh database, asked [`QUESTION`]. With `answer`, the run ends when the answer
/// was sent whole and then recorded or said not to be; with none, the person stops it.
fn ask(name: &str, forget: Forget, when: When, answer: Option<String>) -> Outcome {
    let path = fresh_db(name);
    // An earlier exchange, and the time between it and the question.
    if forget == Forget::Earlier {
        let conn = Connection::open(&path).unwrap();
        let at = Timestamp::now() - Duration::from_secs(120);
        store::utterance_add(&conn, at, store::Who::Person, "OLD", false).unwrap();
    }
    let plan = Arc::new(Plan {
        path: path.clone(),
        forget,
        when,
        earlier: Timestamp::now() - Duration::from_secs(60),
        done: Mutex::new(false),
    });
    let sent = Arc::new(Mutex::new(Vec::new()));
    let asked = Arc::new(Mutex::new(false));
    let log = Arc::new(Lines(Mutex::new(Vec::new())));
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let events = Arc::new(EventLog::open(&path).unwrap());
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(30),
            stop_limit: Duration::from_secs(5),
        };
        let discord = Arc::new(StandIn {
            plan: plan.clone(),
            sent: sent.clone(),
        });
        let model = Script {
            plan: plan.clone(),
            answer: answer.clone(),
            asked: asked.clone(),
        };
        let bot = Bot::with_events(config, discord, model, log.clone(), events);
        let message = |text: &str| Incoming::Message {
            channel: DM,
            guild: None,
            author: PERSON,
            text: text.into(),
        };
        let work = bot.handle(message(QUESTION));
        match &answer {
            Some(a) => {
                work.await.unwrap();
                let parts = a.chars().count().div_ceil(2000);
                until("every part of the answer", || {
                    sent.lock().unwrap().len() == parts
                })
                .await;
                until("the answer to be settled", || {
                    utterances(&path).iter().any(|r| r.0 == "kureha")
                        || log
                            .0
                            .lock()
                            .unwrap()
                            .iter()
                            .any(|l| l.contains(NOT_RECORDED))
                })
                .await;
            }
            None => {
                until("the model call to start", || *asked.lock().unwrap()).await;
                bot.handle(message("stop")).await.unwrap();
                let _ = work.await;
            }
        }
    });
    rt.shutdown_background();
    let sent = sent.lock().unwrap().clone();
    let log = log.0.lock().unwrap().clone();
    Outcome {
        rows: utterances(&path),
        sent,
        log,
    }
}

fn said_not_recorded(log: &[String]) {
    assert!(log.iter().any(|l| l.contains(NOT_RECORDED)), "{log:?}");
    let words = |l: &&String| l.contains("ANSWER-WORDS") || l.contains(QUESTION);
    assert_eq!(log.iter().find(words), None, "the log holds the words");
}

#[test]
fn an_answer_in_one_part_is_not_recorded_after_its_question_was_forgotten() {
    let out = ask(
        "one",
        Forget::All,
        When::Asking,
        Some("ANSWER-WORDS".into()),
    );
    assert_eq!(out.sent, ["ANSWER-WORDS"], "the answer still arrives");
    assert_eq!(out.rows, []);
    said_not_recorded(&out.log);
}

#[test]
fn an_answer_in_several_parts_is_not_recorded_after_its_question_was_forgotten() {
    let answer = long_answer();
    let out = ask("several", Forget::All, When::Sending, Some(answer.clone()));
    assert_eq!(out.sent.len(), 2);
    assert_eq!(out.sent.concat(), answer, "the answer still arrives whole");
    assert_eq!(out.rows, []);
    said_not_recorded(&out.log);
}

#[test]
fn with_no_forget_the_answer_is_recorded() {
    for (name, answer) in [
        ("kept-one", "ANSWER-WORDS".into()),
        ("kept-several", long_answer()),
    ] {
        let out = ask(name, Forget::Never, When::Asking, Some(answer.clone()));
        assert_eq!(out.sent.concat(), answer);
        assert_eq!(
            out.rows,
            [
                row("person", QUESTION, false),
                row("kureha", &answer, false)
            ]
        );
    }
}

#[test]
fn a_forget_that_does_not_reach_the_question_leaves_the_answer_recorded() {
    for (name, when) in [
        ("earlier-asking", When::Asking),
        ("earlier-sending", When::Sending),
    ] {
        let out = ask(name, Forget::Earlier, when, Some("ANSWER-WORDS".into()));
        assert_eq!(
            out.rows,
            [
                row("person", QUESTION, false),
                row("kureha", "ANSWER-WORDS", false)
            ]
        );
    }
}

#[test]
fn a_stopped_answer_is_not_recorded_after_its_question_was_forgotten() {
    let out = ask("stopped", Forget::All, When::Asking, None);
    assert_eq!(out.rows, []);
    said_not_recorded(&out.log);
}
