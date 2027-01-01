//! kureha#377: one message brings a reminder's card and a request's, and the reminder's goes first. When
//! the record does not say whether Discord took the reminder's card, there is no request card, also once
//! the record can be read again, and the person is told once how to get one.
//!
//! Driven through `Bot::handle`, `Bot::request_loop`, `Bot::promise_loop` and the record, with a Discord
//! stand-in that refuses the reminder's card at first. Nobody is handed anything; every text is made up.

use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::bot::to_makiba::ToMakiba;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;

const ASK: &str = "READMEの導入を半分に短くしてほしい";
const LINES: &str =
    "{W} remind {\"at\":[\"2026-12-27T17:00\"],\"what\":\"振り込み\"}\n{W} request {}";

const OPEN: &str = "🟡 まだ渡していません";
const REMINDER: &str = "確かめてください ・ お知らせ";
const NO_CARD: &str = "⚪ 頼みごとのカードは、まだありません。何も渡していません。カードを出すには、「makiba：」に続けて、頼みたいことを書いてください。";

/// Keeps the text of each message it took; refuses the reminder's card while told to.
#[derive(Default)]
struct StandIn {
    taken: Mutex<Vec<String>>,
    refuses: AtomicBool,
}

impl StandIn {
    fn take(&self, text: String) -> Result<Option<u64>, String> {
        if self.refuses.load(Ordering::SeqCst) && text.contains(REMINDER) {
            return Err("made up".to_string());
        }
        let mut taken = self.taken.lock().unwrap();
        taken.push(text);
        Ok(Some(taken.len() as u64))
    }
}

fn words(parts: &Value) -> String {
    let parts = parts.as_array().into_iter().flatten();
    parts
        .map(|p| p["content"].as_str().unwrap_or_default().to_string() + &words(&p["components"]))
        .collect()
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.take(msg.text).map(|_| ())
    }
    async fn send_note(&self, _: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        self.take(msg.text)
    }
    async fn edit(&self, _: u64, _: u64, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(|_| ())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        self.take(words(&msg.components)).map_err(LaidError::Failed)
    }
    async fn edit_laid(&self, _: u64, _: u64, _: Laid) -> Result<(), LaidError> {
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
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
}

/// Answers with these words and both lines, with the word of the call.
struct Talks(&'static str);

impl Model for Talks {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        let at = prompt.find("mark-").expect("the prompt offers a mark");
        let word = &prompt[at..at + "mark-".len() + 12];
        Ok(format!("{}{LINES}", self.0).replace("{W}", word))
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

/// Runs with tokio's clock.
struct Wall(Timestamp, tokio::time::Instant);

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        let run = SignedDuration::try_from(self.1.elapsed()).unwrap();
        self.0.checked_add(run).unwrap()
    }
}

/// Lets `secs` of the paused clock pass; at each step the blocking pool gets a real moment.
async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2))).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_look_at_the_reminders_card_that_fails_brings_no_request_card_and_is_said_once() {
    // Without words of its own, all that is said to the message is what comes of the lines.
    for answer in ["an answer\n", ""] {
        let name = format!("request-unread-{}", answer.len());
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kureha.db");
        store::open(&path).unwrap();
        let record = Connection::open(&path).unwrap();
        record.busy_timeout(Duration::from_secs(5)).unwrap();
        let count = |sql: &str| -> i64 { record.query_row(sql, [], |r| r.get(0)).unwrap() };

        let discord = Arc::new(StandIn::default());
        discord.refuses.store(true, Ordering::SeqCst);
        let log = Arc::new(Lines::default());
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(300),
            stop_limit: Duration::from_secs(5),
        };
        let events = Arc::new(EventLog::open(&path).unwrap());
        let model = Talks(answer);
        let bot = Bot::with_events(config, discord.clone(), model, log.clone(), events);
        let zone = TimeZone::fixed(tz::offset(9));
        let ten = zone.to_timestamp("2026-12-26T10:00".parse().unwrap());
        let wall = Wall(ten.unwrap(), tokio::time::Instant::now());
        bot.set_clock(Arc::new(wall));
        bot.set_time_zone(zone);
        // No press comes, so that program is never started.
        let program = vec!["/nowhere/makiba".into()];
        let (key, limit) = ("/k/person.key".into(), Duration::from_secs(30));
        let makiba = ToMakiba::with(program, key, 10, limit, log.clone());
        bot.set_receiver(Some(Arc::new(makiba)));
        let (cards, reminders) = (bot.clone(), bot.clone());
        let tasks = [
            tokio::spawn(async move { cards.request_loop().await }),
            tokio::spawn(async move { reminders.promise_loop().await }),
        ];
        let taken = |words: &str| {
            let taken = discord.taken.lock().unwrap();
            taken.iter().filter(|t| t.contains(words)).count()
        };

        let message = Incoming::Message {
            channel: DM,
            guild: None,
            author: PERSON,
            text: ASK.into(),
        };
        bot.handle(message).await.unwrap();
        settle(4).await;
        let waiting = "SELECT count(*) FROM reminder WHERE state = 'asked'";
        assert_eq!(count(waiting), 1, "the reminder's card waits");
        assert_eq!(taken(OPEN) + taken(NO_CARD), 0, "and the request with it");

        // For a few looks the reminders cannot be read.
        let rename = |from: &str, to: &str| {
            let sql = format!("ALTER TABLE {from} RENAME TO {to}");
            record.execute_batch(&sql).unwrap();
        };
        rename("reminder", "reminder_away");
        settle(4).await;
        rename("reminder_away", "reminder");
        settle(20).await;
        assert_eq!(count(waiting), 1, "the reminder's card still waits");
        assert_eq!(taken(OPEN), 0, "no request card before it");
        assert_eq!(taken(NO_CARD), 1);

        // Discord takes the reminder's card now.
        discord.refuses.store(false, Ordering::SeqCst);
        settle(400).await;
        tasks.iter().for_each(|t| t.abort());
        let texts = discord.taken.lock().unwrap().clone();
        assert_eq!(taken(REMINDER), 1, "{texts:#?}");
        assert_eq!(taken(OPEN), 0, "{texts:#?}");
        assert_eq!(taken(NO_CARD), 1, "said once: {texts:#?}");
        let words = usize::from(!answer.is_empty());
        assert_eq!(texts.len(), 2 + words, "nothing else is said: {texts:#?}");
        assert_eq!(count("SELECT count(*) FROM request"), 0);
        let log = log.0.lock().unwrap();
        let why = |l: &&String| l.contains("a request gets no card") && l.contains("no such table");
        assert_eq!(log.iter().filter(why).count(), 1, "{log:#?}");
        assert!(log.iter().all(|l| !l.contains(ASK)), "{log:#?}");
    }
}
