//! kureha#40: the day's count of model calls holds across a restart, and a call whose count
//! cannot be written down is not started.

use kureha::bot::text::Text;
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

#[path = "common/note.rs"]
mod note;

const PERSON: u64 = 1;

struct StandIn(mpsc::UnboundedSender<Outgoing>);

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        let _ = self.0.send(msg);
        Ok(())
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

struct Lines(Mutex<Vec<String>>);
impl Log for Lines {
    fn line(&self, l: &str) {
        self.0.lock().unwrap().push(l.to_string());
    }
}

struct Echo(Arc<AtomicUsize>);
impl Model for Echo {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(prompt)
    }
}

fn config() -> Config {
    Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    }
}

fn dm(text: &str) -> Incoming {
    Incoming::Message {
        author: PERSON,
        guild: None,
        channel: 10,
        text: text.to_string(),
    }
}

fn bot(
    path: &std::path::Path,
) -> (
    Bot<StandIn, Echo>,
    mpsc::UnboundedReceiver<Outgoing>,
    Arc<AtomicUsize>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let bot = Bot::with_events(
        config(),
        Arc::new(StandIn(tx)),
        Echo(calls.clone()),
        Arc::new(Lines(Mutex::new(Vec::new()))),
        Arc::new(EventLog::open(path).unwrap()),
    );
    (bot, rx, calls)
}

fn db(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("kureha-cap-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

#[tokio::test]
async fn a_call_made_before_a_restart_counts_after_it() {
    let path = db("restart");
    let (first, mut rx, _) = bot(&path);
    first.set_daily_cap(1);
    first.handle(dm("one")).await.unwrap();
    let answer = rx.recv().await.unwrap().text;
    assert_eq!(note::without_echoed(&answer), "one");

    // A new bot on the same database, as after a restart.
    let (second, mut rx, calls) = bot(&path);
    second.set_daily_cap(1);
    second.handle(dm("two")).await.unwrap();
    assert_eq!(
        rx.recv().await.unwrap().text,
        Text::CapReached { cap: 1 }.render()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[tokio::test]
async fn a_call_that_cannot_be_counted_is_not_started() {
    let path = db("uncounted");
    let (bot, mut rx, calls) = bot(&path);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("DROP TABLE model_start", [])
        .unwrap();
    bot.handle(dm("hello")).await.unwrap();
    assert_eq!(rx.recv().await.unwrap().text, Text::ModelFailed.render());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
