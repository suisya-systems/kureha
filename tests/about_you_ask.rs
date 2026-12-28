//! kureha#142: the bot asks the model for "about you" rows from the person's own utterances, at
//! most once a day, through the bot's model path (the gate, the day's call cap, the money caps),
//! recording each row handed; it tells the person of the page only when it stored a proposal;
//! and only confirmed rows go into a prompt.
//!
//! Each bot runs on a runtime of its own; `shutdown_background` of that runtime is the restart.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::about_you::{self, Tokens};
use kureha::bot::about_you_ask::{self, Pass};
use kureha::bot::money::{Price, Priced};
use kureha::bot::{Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Incoming, Outgoing};
use kureha::store::{self, EventLog, Who};
use rusqlite::Connection;
use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "common/note.rs"]
mod note;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const MODEL: &str = "m1";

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

/// What the stand-in model was asked, and what it answers to an about-you prompt.
#[derive(Clone, Default)]
struct Script {
    /// Every prompt, in order.
    prompts: Arc<Mutex<Vec<String>>>,
    /// The answers to about-you prompts, in order; with none left it answers `[]`.
    answers: Arc<Mutex<VecDeque<String>>>,
    /// An about-you prompt is never answered.
    hang: bool,
}

impl Script {
    fn answering(answers: &[&str]) -> Self {
        Script {
            answers: Arc::new(Mutex::new(answers.iter().map(|a| a.to_string()).collect())),
            ..Script::default()
        }
    }

    fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }

    fn about_you_prompts(&self) -> Vec<String> {
        self.prompts()
            .into_iter()
            .filter(|p| is_about_you(p))
            .collect()
    }

    fn dm_prompts(&self) -> Vec<String> {
        self.prompts()
            .into_iter()
            .filter(|p| !is_about_you(p))
            .collect()
    }
}

fn is_about_you(prompt: &str) -> bool {
    prompt.starts_with(about_you_ask::PROMPT_HEAD)
}

impl Model for Script {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.prompts.lock().unwrap().push(prompt.clone());
        if is_about_you(&prompt) {
            if self.hang {
                std::future::pending::<()>().await;
            }
            let next = self.answers.lock().unwrap().pop_front();
            return Ok(next.unwrap_or_else(|| "[]".to_string()));
        }
        let last = prompt.lines().last().unwrap_or("").to_string();
        Ok(format!("answer to {last}"))
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct TestClock(Mutex<Timestamp>);
impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

fn day1() -> Timestamp {
    "2026-05-02T03:00:00Z".parse().unwrap()
}

fn day2() -> Timestamp {
    "2026-05-03T03:00:00Z".parse().unwrap()
}

fn addr() -> SocketAddr {
    "127.0.0.1:4000".parse().unwrap()
}

fn fresh_db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("about-you-ask-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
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

/// Runs one bot with `model` on `path` at `now` until `body` is done, then kills its runtime;
/// returns what it sent.
fn run_bot<M, F, Fut>(path: &Path, model: M, now: Timestamp, body: F) -> Vec<String>
where
    M: Model,
    F: FnOnce(Bot<StandIn, M>, Arc<StandIn>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let rt = runtime();
    let discord = Arc::new(StandIn {
        sent: Mutex::new(Vec::new()),
    });
    let d = discord.clone();
    let path = path.to_path_buf();
    rt.block_on(async move {
        let events = Arc::new(EventLog::open(&path).unwrap());
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(30),
            stop_limit: Duration::from_secs(5),
        };
        let bot = Bot::with_events(config, d.clone(), model, Arc::new(Quiet), events);
        bot.set_clock(Arc::new(TestClock(Mutex::new(now))));
        bot.set_time_zone(TimeZone::UTC);
        bot.set_handover_model(Some(MODEL.to_string()));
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

fn say(path: &Path, who: Who, body: &str) -> i64 {
    let conn = Connection::open(path).unwrap();
    store::utterance_add(&conn, Timestamp::now(), who, body, false).unwrap()
}

/// `(state, body, proposed_by, confirmed_at)` of every about-you row, in id order.
fn rows(path: &Path) -> Vec<(String, String, String, Option<String>)> {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT state, body, proposed_by, confirmed_at FROM about_you ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn row_id(path: &Path, body: &str) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row("SELECT id FROM about_you WHERE body = ?1", [body], |r| {
            r.get(0)
        })
        .unwrap()
}

/// `(provider, model, source_id)` of the handover rows of `table`, in id order.
fn handovers(path: &Path, table: &str) -> Vec<(String, Option<String>, i64)> {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT provider, model, source_id FROM handover WHERE source_table = ?1 ORDER BY id",
        )
        .unwrap();
    stmt.query_map([table], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn events(path: &Path, kind: &str) -> Vec<String> {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT detail FROM event WHERE kind = ?1 ORDER BY id")
        .unwrap();
    stmt.query_map([kind], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn get(token: &str) -> String {
    format!("GET /?t={token} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\n\r\n")
}

fn post(action: &str, body: &str) -> String {
    format!(
        "POST /{action} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// The nonce of the form posting to `/<action>` for row `id` in a page body.
fn nonce_in(page: &str, action: &str, id: i64) -> String {
    let form = format!("action=\"/{action}\"");
    let marker = format!("name=\"id\" value=\"{id}\"");
    let at = page
        .match_indices(&form)
        .map(|(i, _)| i)
        .find(|&i| {
            let end = page[i..].find("</form>").map_or(page.len(), |e| i + e);
            page[i..end].contains(&marker)
        })
        .expect("a form for the row");
    let rest = &page[at..];
    let n = rest.find("name=\"n\" value=\"").expect("a nonce") + "name=\"n\" value=\"".len();
    rest[n..].split('"').next().unwrap().to_string()
}

/// The person acts on row `id` on the page, with a fresh page token.
fn on_page(path: &Path, action: &str, id: i64) {
    let tokens = Tokens::new();
    let page = about_you::respond(
        path,
        &tokens,
        true,
        &get(&tokens.issue()),
        day1(),
        &TimeZone::UTC,
    );
    assert_eq!(page.status, 200);
    let n = nonce_in(&page.body, action, id);
    let done = about_you::respond(
        path,
        &tokens,
        true,
        &post(action, &format!("id={id}&n={n}")),
        day1(),
        &TimeZone::UTC,
    );
    assert_eq!(done.status, 200, "{}", done.body);
}

#[test]
fn the_bot_proposes_from_the_persons_own_utterances() {
    let path = fresh_db("proposes");
    let a = say(&path, Who::Person, "I work Tuesday to Saturday.");
    say(&path, Who::Kureha, "KUREHA-ANSWER-TEXT");
    let b = say(&path, Who::Person, "Please keep answers short.");
    let script = Script::answering(&[
        r#"[{"body":"Works Tuesday to Saturday"},{"body":"Likes short answers"}]"#,
    ]);
    let tokens = Arc::new(Tokens::new());
    let t = tokens.clone();
    let sent = run_bot(&path, script.clone(), day1(), |bot, d| async move {
        let pass = bot.about_you_pass(&t, addr()).await.unwrap();
        assert_eq!(pass, Pass::Stored(2));
        until("the DM", || !d.sent.lock().unwrap().is_empty()).await;
    });

    // Only the person's own utterances were handed, each recorded as handed.
    let asked = script.about_you_prompts();
    assert_eq!(asked.len(), 1);
    assert!(
        asked[0].contains("I work Tuesday to Saturday."),
        "{}",
        asked[0]
    );
    assert!(asked[0].contains("Please keep answers short."));
    assert!(!asked[0].contains("KUREHA-ANSWER-TEXT"), "{}", asked[0]);
    assert_eq!(
        handovers(&path, "utterance"),
        vec![
            ("model-command".to_string(), Some(MODEL.to_string()), a),
            ("model-command".to_string(), Some(MODEL.to_string()), b),
        ]
    );
    assert_eq!(events(&path, about_you_ask::HANDED).len(), 1);

    // Stored as proposals of the AI, with no confirmation date.
    let stored = rows(&path);
    assert_eq!(stored.len(), 2);
    for (state, _, by, date) in &stored {
        assert_eq!(
            (state.as_str(), by.as_str(), date),
            ("proposed", "ai", &None)
        );
    }
    let asked_events = events(&path, about_you_ask::ASKED);
    assert_eq!(asked_events.len(), 1);
    assert!(
        asked_events[0].contains("outcome=stored"),
        "{}",
        asked_events[0]
    );
    assert!(
        asked_events[0].contains("proposed=2"),
        "{}",
        asked_events[0]
    );

    // One DM, in the person's language, with the count and a one-time link to the page.
    assert_eq!(sent.len(), 1, "{sent:?}");
    let prefix = "「あなたについて」に、確認待ちの項目が2件あります（1度だけ、この端末の中でだけ開けます）：http://127.0.0.1:4000/?t=";
    assert!(sent[0].starts_with(prefix), "{}", sent[0]);
    let token = &sent[0][prefix.len()..];
    let page = about_you::respond(&path, &tokens, true, &get(token), day1(), &TimeZone::UTC);
    assert_eq!(page.status, 200);
    assert!(page.body.contains("Likes short answers"));
}

#[test]
fn only_confirmed_rows_reach_a_prompt() {
    let path = fresh_db("prompt");
    say(
        &path,
        Who::Person,
        "I start at nine and prefer mail in the morning.",
    );
    let script = Script::answering(&[r#"[{"body":"Starts at nine"},{"body":"UNCONFIRMED-FACT"}]"#]);
    let tokens = Arc::new(Tokens::new());
    let t = tokens.clone();
    run_bot(&path, script.clone(), day1(), |bot, _| async move {
        assert_eq!(
            bot.about_you_pass(&t, addr()).await.unwrap(),
            Pass::Stored(2)
        );
    });

    // With nothing confirmed, the DM prompt is as before: the conversation, then the message.
    let s = script.clone();
    run_bot(&path, script.clone(), day1(), |bot, d| async move {
        bot.handle(message("hello")).await.unwrap();
        until("the answer", || !d.sent.lock().unwrap().is_empty()).await;
        assert_eq!(
            note::without(s.dm_prompts().last().unwrap()),
            "The conversation so far, oldest turn first:\n\
             person: I start at nine and prefer mail in the morning.\n\n\
             The person's new message:\nhello"
        );
    });
    assert!(handovers(&path, "about_you").is_empty());

    // The person confirms one on the page; only it reaches the next DM prompt.
    let confirmed = row_id(&path, "Starts at nine");
    on_page(&path, "confirm", confirmed);
    let s = script.clone();
    run_bot(&path, script.clone(), day1(), |bot, d| async move {
        bot.handle(message("what now")).await.unwrap();
        until("the answer", || !d.sent.lock().unwrap().is_empty()).await;
        let prompt = s.dm_prompts().last().unwrap().clone();
        let head = "About the person (confirmed by the person):\n- Starts at nine\n\n";
        assert!(prompt.starts_with(head), "{prompt}");
        assert!(!prompt.contains("UNCONFIRMED-FACT"), "{prompt}");
        assert!(prompt.ends_with("what now"), "{prompt}");
    });
    // One handover row per row carried, naming the row.
    assert_eq!(
        handovers(&path, "about_you"),
        vec![(
            "model-command".to_string(),
            Some(MODEL.to_string()),
            confirmed
        )]
    );

    // The next day's about-you call carries the confirmed row, never the unconfirmed one.
    say(&path, Who::Person, "I am off on Mondays.");
    let t = tokens.clone();
    run_bot(&path, script.clone(), day2(), |bot, _| async move {
        assert_eq!(
            bot.about_you_pass(&t, addr()).await.unwrap(),
            Pass::Stored(0)
        );
    });
    let asked = script.about_you_prompts();
    let last = asked.last().unwrap();
    assert!(last.contains("- Starts at nine"), "{last}");
    assert!(!last.contains("UNCONFIRMED-FACT"), "{last}");
    assert_eq!(handovers(&path, "about_you").len(), 2);

    // Deleted on the page: it reaches no prompt any more. A later row that takes the freed id
    // and is confirmed is carried with its own body, and its handover names it.
    on_page(&path, "delete", confirmed);
    let s = script.clone();
    run_bot(&path, script.clone(), day2(), |bot, d| async move {
        bot.handle(message("after delete")).await.unwrap();
        until("the answer", || !d.sent.lock().unwrap().is_empty()).await;
        let prompt = s.dm_prompts().last().unwrap().clone();
        assert!(!prompt.contains("Starts at nine"), "{prompt}");
        assert!(!prompt.contains("About the person"), "{prompt}");
    });
    assert_eq!(handovers(&path, "about_you").len(), 2);
    let conn = Connection::open(&path).unwrap();
    // The unconfirmed row goes first, so the new one takes the freed id.
    conn.execute("DELETE FROM about_you WHERE body = 'UNCONFIRMED-FACT'", [])
        .unwrap();
    let reused = about_you::propose(&conn, "Off on Mondays", day2()).unwrap();
    assert_eq!(reused, confirmed, "the id is reused");
    on_page(&path, "confirm", reused);
    let s = script.clone();
    run_bot(&path, script.clone(), day2(), |bot, d| async move {
        bot.handle(message("again")).await.unwrap();
        until("the answer", || !d.sent.lock().unwrap().is_empty()).await;
        let prompt = s.dm_prompts().last().unwrap().clone();
        assert!(
            prompt.starts_with("About the person (confirmed by the person):\n- Off on Mondays\n\n"),
            "{prompt}"
        );
    });
    assert_eq!(handovers(&path, "about_you").len(), 3);
}

#[test]
fn a_model_output_cannot_confirm_a_row() {
    for (n, answer) in [
        r#"[{"body":"x","state":"confirmed"}]"#,
        r#"[{"body":"x","confirmed_at":"2026-05-02T00:00:00Z"}]"#,
        r#"[{"body":"a"},{"body":"b"},{"body":"c"},{"body":"d"}]"#,
        "Here are some facts: the person likes tea.",
    ]
    .into_iter()
    .enumerate()
    {
        let path = fresh_db(&format!("unreadable-{n}"));
        say(&path, Who::Person, "I like tea.");
        let script = Script::answering(&[answer]);
        let tokens = Arc::new(Tokens::new());
        let sent = run_bot(&path, script.clone(), day1(), |bot, _| async move {
            let pass = bot.about_you_pass(&tokens, addr()).await.unwrap();
            assert_eq!(pass, Pass::Unreadable, "{answer}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        });
        assert!(rows(&path).is_empty(), "{answer}");
        assert!(sent.is_empty(), "{answer}: {sent:?}");
        let asked = events(&path, about_you_ask::ASKED);
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains("outcome=unreadable"), "{}", asked[0]);
    }
}

#[test]
fn nothing_to_confirm_sends_no_dm() {
    let path = fresh_db("empty");
    say(&path, Who::Person, "Thanks.");
    let script = Script::answering(&["[]"]);
    let tokens = Arc::new(Tokens::new());
    let sent = run_bot(&path, script.clone(), day1(), |bot, _| async move {
        assert_eq!(
            bot.about_you_pass(&tokens, addr()).await.unwrap(),
            Pass::Stored(0)
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    });
    assert_eq!(script.about_you_prompts().len(), 1);
    assert!(rows(&path).is_empty());
    assert!(sent.is_empty(), "{sent:?}");
    assert!(events(&path, about_you_ask::ASKED)[0].contains("outcome=none"));
}

/// The money wrapper of #99 around `script`; with `price` false the model has no price, so no
/// call can run.
fn priced(path: &Path, script: Script, price: bool) -> Priced<Script> {
    let prices = if price {
        BTreeMap::from([(
            MODEL.to_string(),
            Price {
                currency: "USD".to_string(),
                per_call_micros: 20_000,
            },
        )])
    } else {
        BTreeMap::new()
    };
    let settings = kureha::bot::money::Settings {
        model: Some(MODEL.to_string()),
        prices,
        currency: Some("USD".to_string()),
        day_cap_micros: Some(1_000_000),
        month_cap_micros: Some(10_000_000),
        zone: TimeZone::UTC,
    };
    Priced::new(script, path, settings).unwrap()
}

#[test]
fn a_refused_call_stores_nothing_and_is_tried_on_a_later_day() {
    let path = fresh_db("refused");
    let a = say(&path, Who::Person, "I prefer calls after lunch.");
    let script = Script::answering(&[r#"[{"body":"Prefers calls after lunch"}]"#]);
    let tokens = Arc::new(Tokens::new());
    let model = priced(&path, script.clone(), false);
    let t = tokens.clone();
    let sent = run_bot(&path, model, day1(), |bot, _| async move {
        assert_eq!(bot.about_you_pass(&t, addr()).await.unwrap(), Pass::Failed);
        // The same day, no second call.
        assert_eq!(
            bot.about_you_pass(&t, addr()).await.unwrap(),
            Pass::NotAsked
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    });
    assert!(script.prompts().is_empty(), "no call ran");
    assert!(rows(&path).is_empty());
    assert!(sent.is_empty(), "{sent:?}");
    assert_eq!(events(&path, about_you_ask::FAILED).len(), 1);
    assert!(events(&path, about_you_ask::ASKED).is_empty());
    assert!(!events(&path, "money_call_refused").is_empty());

    // The next day, with a price, the same utterance is handed again and the call runs.
    let model = priced(&path, script.clone(), true);
    let t = tokens.clone();
    run_bot(&path, model, day2(), |bot, d| async move {
        assert_eq!(
            bot.about_you_pass(&t, addr()).await.unwrap(),
            Pass::Stored(1)
        );
        until("the DM", || !d.sent.lock().unwrap().is_empty()).await;
    });
    let asked = script.about_you_prompts();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].contains("I prefer calls after lunch."));
    let handed: Vec<i64> = handovers(&path, "utterance").iter().map(|h| h.2).collect();
    assert_eq!(handed, vec![a, a]);
}

#[test]
fn at_most_one_call_a_day() {
    let path = fresh_db("daily");
    say(&path, Who::Person, "I live in Osaka.");
    let tokens = Arc::new(Tokens::new());

    // The run ends during the call: the model never answers, the runtime is shut down.
    let hanging = Script {
        hang: true,
        ..Script::default()
    };
    let t = tokens.clone();
    let p = path.clone();
    run_bot(&path, hanging.clone(), day1(), |bot, _| async move {
        let b = bot.clone();
        tokio::spawn(async move { b.about_you_pass(&t, addr()).await });
        until("the call", || {
            !events(&p, about_you_ask::HANDED).is_empty() && !hanging.prompts().is_empty()
        })
        .await;
    });
    assert!(events(&path, about_you_ask::ASKED).is_empty());
    assert!(events(&path, about_you_ask::FAILED).is_empty());

    // After the restart, the same day: no call, also with something new said.
    say(&path, Who::Person, "And I like rain.");
    let script = Script::answering(&[r#"[{"body":"Lives in Osaka"}]"#, "[]"]);
    let t = tokens.clone();
    run_bot(&path, script.clone(), day1(), |bot, _| async move {
        assert_eq!(
            bot.about_you_pass(&t, addr()).await.unwrap(),
            Pass::NotAsked
        );
    });
    assert!(script.prompts().is_empty());

    // The next day the same utterances are handed again; a second pass that day makes no call.
    let t = tokens.clone();
    let p = path.clone();
    run_bot(&path, script.clone(), day2(), |bot, d| async move {
        assert_eq!(
            bot.about_you_pass(&t, addr()).await.unwrap(),
            Pass::Stored(1)
        );
        until("the DM", || !d.sent.lock().unwrap().is_empty()).await;
        say(&p, Who::Person, "Something new.");
        assert_eq!(
            bot.about_you_pass(&t, addr()).await.unwrap(),
            Pass::NotAsked
        );
    });
    let asked = script.about_you_prompts();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].contains("I live in Osaka."), "{}", asked[0]);
    assert!(asked[0].contains("And I like rain."), "{}", asked[0]);
}
