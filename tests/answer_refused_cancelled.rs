//! kureha#79: an answer of two parts whose first part Discord refuses, while a stop cancels the
//! second part still in the queue, leaves no kureha row: the refusal settles it, the cancel of
//! the other part must not record it as stopped.

use kureha::bot::{Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Incoming, Outgoing};
use kureha::store::EventLog;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;

/// Holds the first answer send until released, then refuses it.
struct RefusesAfterHold {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    refused: Mutex<bool>,
    hold: std::sync::atomic::AtomicBool,
}

impl Discord for RefusesAfterHold {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        if msg.text.starts_with("answer to")
            && self.hold.swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            self.entered.notify_one();
            self.release.notified().await;
            *self.refused.lock().unwrap() = true;
            return Err("refused".to_string());
        }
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

struct Echo;
impl Model for Echo {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        Ok(format!("answer to {prompt}"))
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

fn rows(path: &PathBuf) -> Vec<(String, bool)> {
    let conn = rusqlite::Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT who, stopped FROM utterance ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get::<_, bool>(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
}

#[test]
fn a_refused_part_and_a_cancelled_part_leave_no_kureha_row() {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("answer-refused-cancelled.db");
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    let discord = Arc::new(RefusesAfterHold {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
        refused: Mutex::new(false),
        hold: std::sync::atomic::AtomicBool::new(true),
    });
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let d = discord.clone();
    let p = path.clone();
    rt.block_on(async move {
        let events = Arc::new(EventLog::open(&p).unwrap());
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(30),
            stop_limit: Duration::from_secs(5),
        };
        let bot = Bot::with_events(config, d.clone(), Echo, Arc::new(Quiet), events);
        let work = bot.handle(Incoming::Message {
            channel: DM,
            guild: None,
            author: PERSON,
            text: "x".repeat(2500),
        });
        d.entered.notified().await;
        work.await.unwrap();
        // The second part waits in the queue; the stop cancels it, then the first is refused.
        bot.handle(Incoming::Message {
            channel: DM,
            guild: None,
            author: PERSON,
            text: "stop".into(),
        })
        .await
        .unwrap();
        d.release.notify_one();
        let start = Instant::now();
        while !*d.refused.lock().unwrap() {
            assert!(start.elapsed() < Duration::from_secs(10), "no refusal");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Let the sender finish with the refused part.
        tokio::time::sleep(Duration::from_millis(300)).await;
    });
    rt.shutdown_background();
    assert_eq!(rows(&path), [("person".to_string(), false)]);
}
