//! "About you" proposals are stored only while every message handed to the model is still in the
//! record (no. 371): a `kureha forget --before` during the call must not be followed by rows that
//! restate what was forgotten.
//!
//! The stand-in model runs the forget's own function while it is asked. Nothing reaches a network.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::Outgoing;
use kureha::bot::about_you::Tokens;
use kureha::bot::about_you_ask::{self, Pass};
use kureha::bot::{Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::store::{self, EventLog, Who};
use rusqlite::Connection;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PERSON: u64 = 1;
const ANSWER: &str = r#"[{"body":"PROPOSED-ONE"},{"body":"PROPOSED-TWO"}]"#;
const OLDER: &str = "OLDER-WORDS";
const NEWER: &str = "NEWER-WORDS";

#[derive(Default)]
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

/// What happens to the record while the model is asked.
type During = Box<dyn FnOnce(&mut Connection) + Send>;

struct Script {
    path: PathBuf,
    answer: &'static str,
    during: Mutex<Option<During>>,
    prompts: Arc<Mutex<Vec<String>>>,
}

impl Model for Script {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.prompts.lock().unwrap().push(prompt);
        if let Some(during) = self.during.lock().unwrap().take() {
            let mut conn = Connection::open(&self.path).unwrap();
            conn.busy_timeout(Duration::from_secs(5)).unwrap();
            during(&mut conn);
        }
        Ok(self.answer.to_string())
    }
}

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<String>>>);

impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

struct TestClock(Timestamp);
impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        self.0
    }
}

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn day1() -> Timestamp {
    at("2026-05-02T03:00:00Z")
}

fn day2() -> Timestamp {
    at("2026-05-03T03:00:00Z")
}

fn fresh_db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("forget-about-you-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn say(conn: &Connection, when: &str, who: Who, body: &str) -> i64 {
    store::utterance_add(conn, at(when), who, body, false).unwrap()
}

fn forget(conn: &mut Connection, before: &str, deleted: usize) {
    assert_eq!(
        store::forget_before(conn, at(before), day1()).unwrap(),
        deleted
    );
}

fn column(path: &Path, sql: &str) -> Vec<String> {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn.prepare(sql).unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn proposed(path: &Path) -> Vec<String> {
    column(path, "SELECT body FROM about_you ORDER BY id")
}

fn events(path: &Path, kind: &str) -> Vec<String> {
    column(
        path,
        &format!("SELECT detail FROM event WHERE kind = '{kind}' ORDER BY id"),
    )
}

/// What one pass did, sent, logged and asked.
struct Seen {
    pass: Pass,
    sent: Vec<String>,
    lines: Vec<String>,
    prompt: String,
}

/// One pass of a fresh bot at `now`; `during` runs while the model is asked.
fn pass(path: &Path, now: Timestamp, answer: &'static str, during: Option<During>) -> Seen {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let discord = Arc::new(StandIn::default());
    let lines = Lines::default();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let model = Script {
        path: path.to_path_buf(),
        answer,
        during: Mutex::new(during),
        prompts: prompts.clone(),
    };
    let pass = rt.block_on(async {
        let events = Arc::new(EventLog::open(path).unwrap());
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(30),
            stop_limit: Duration::from_secs(5),
        };
        let bot = Bot::with_events(
            config,
            discord.clone(),
            model,
            Arc::new(lines.clone()),
            events,
        );
        bot.set_clock(Arc::new(TestClock(now)));
        bot.set_time_zone(TimeZone::UTC);
        let addr: SocketAddr = "127.0.0.1:4000".parse().unwrap();
        let pass = bot.about_you_pass(&Tokens::new(), addr).await.unwrap();
        // The cap only catches a hang.
        let start = Instant::now();
        while matches!(pass, Pass::Stored(1..)) && discord.sent.lock().unwrap().is_empty() {
            assert!(start.elapsed() < Duration::from_secs(10), "no DM");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        pass
    });
    rt.shutdown_background();
    let sent = discord.sent.lock().unwrap().clone();
    let lines = lines.0.lock().unwrap().clone();
    let prompt = prompts.lock().unwrap().last().unwrap().clone();
    Seen {
        pass,
        sent,
        lines,
        prompt,
    }
}

fn assert_nothing_stored(path: &Path, seen: &Seen, handed: usize) {
    assert_eq!(seen.pass, Pass::Stored(0));
    assert_eq!(proposed(path), Vec::<String>::new());
    assert_eq!(seen.sent, Vec::<String>::new());
    assert_eq!(
        events(path, "about_you_discarded"),
        [format!("reason=forgotten handed={handed}")]
    );
    assert_eq!(events(path, about_you_ask::ASKED), Vec::<String>::new());
    let said: Vec<_> = seen
        .lines
        .iter()
        .filter(|l| l.contains("not stored"))
        .collect();
    assert_eq!(said.len(), 1, "{:?}", seen.lines);
    for words in [OLDER, NEWER, "PROPOSED"] {
        assert!(
            !seen.lines.iter().any(|l| l.contains(words)),
            "{:?}",
            seen.lines
        );
    }
}

fn assert_stored(path: &Path, seen: &Seen) {
    assert_eq!(seen.pass, Pass::Stored(2));
    assert_eq!(proposed(path), ["PROPOSED-ONE", "PROPOSED-TWO"]);
    assert_eq!(seen.sent.len(), 1, "{:?}", seen.sent);
    assert_eq!(events(path, about_you_ask::ASKED).len(), 1);
    assert_eq!(events(path, "about_you_discarded"), Vec::<String>::new());
}

#[test]
fn a_forget_of_one_handed_message_stores_nothing_and_the_rest_is_handed_again() {
    let path = fresh_db("one");
    let conn = Connection::open(&path).unwrap();
    say(&conn, "2026-05-01T01:00:00Z", Who::Person, OLDER);
    say(&conn, "2026-05-01T02:00:00Z", Who::Person, NEWER);
    let seen = pass(
        &path,
        day1(),
        ANSWER,
        Some(Box::new(|c| forget(c, "2026-05-01T01:30:00Z", 1))),
    );
    assert!(seen.prompt.contains(OLDER) && seen.prompt.contains(NEWER));
    assert_nothing_stored(&path, &seen, 2);

    let next = pass(&path, day2(), "[]", None);
    assert!(next.prompt.contains(NEWER), "{}", next.prompt);
    assert!(!next.prompt.contains(OLDER), "{}", next.prompt);
}

#[test]
fn a_new_message_that_took_a_forgotten_id_does_not_stand_for_it() {
    let path = fresh_db("reused");
    let conn = Connection::open(&path).unwrap();
    let id = say(&conn, "2026-05-01T01:00:00Z", Who::Person, OLDER);
    let seen = pass(
        &path,
        day1(),
        ANSWER,
        Some(Box::new(move |c| {
            forget(c, "2026-05-02T00:00:00Z", 1);
            assert_eq!(say(c, "2026-05-02T02:00:00Z", Who::Person, NEWER), id);
        })),
    );
    assert_nothing_stored(&path, &seen, 1);
}

#[test]
fn a_new_row_with_a_forgotten_id_and_time_but_other_words_does_not_stand_for_it() {
    let path = fresh_db("same-time");
    let conn = Connection::open(&path).unwrap();
    let id = say(&conn, "2026-05-01T01:00:00Z", Who::Person, OLDER);
    let seen = pass(
        &path,
        day1(),
        ANSWER,
        Some(Box::new(move |c| {
            forget(c, "2026-05-02T00:00:00Z", 1);
            assert_eq!(say(c, "2026-05-01T01:00:00Z", Who::Person, NEWER), id);
        })),
    );
    assert_nothing_stored(&path, &seen, 1);
}

#[test]
fn with_no_forget_the_proposals_are_stored_also_for_a_message_cut_for_the_prompt() {
    let path = fresh_db("none");
    let conn = Connection::open(&path).unwrap();
    let long = format!("{}TAIL", "x".repeat(about_you_ask::CHARS));
    say(&conn, "2026-05-01T01:00:00Z", Who::Person, &long);
    let seen = pass(&path, day1(), ANSWER, None);
    assert!(!seen.prompt.contains("TAIL"));
    assert_stored(&path, &seen);
}

#[test]
fn a_forget_that_reaches_no_handed_message_stores_as_before() {
    let path = fresh_db("unreached");
    let conn = Connection::open(&path).unwrap();
    say(&conn, "2026-05-01T00:00:00Z", Who::Kureha, "an old answer");
    say(&conn, "2026-05-01T02:00:00Z", Who::Person, NEWER);
    let seen = pass(
        &path,
        day1(),
        ANSWER,
        Some(Box::new(|c| forget(c, "2026-05-01T01:00:00Z", 1))),
    );
    assert_stored(&path, &seen);
}
