//! kureha#40: each model call is an event with its duration; past the daily cap the "why now"
//! of the pending DM is skipped silently and the DM still goes.

use kureha::Error;
use kureha::bot::{Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Outgoing, Source};
use kureha::store::{self, EventLog};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

const PERSON: u64 = 1;

struct StandIn(mpsc::UnboundedSender<(u64, Outgoing)>);

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        let _ = self.0.send((channel, msg));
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

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// Answers an empty list of proposals after a short while, counting its calls.
struct Counted(Arc<AtomicUsize>);
impl Model for Counted {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(30)).await;
        Ok("[]".to_string())
    }
}

struct Pending(Mutex<String>);
impl Source for Pending {
    fn read(&self) -> Result<String, Error> {
        Ok(self.0.lock().unwrap().clone())
    }
}

const SCREEN: &str = r#"{"interface": 3, "model": {"answers": {"entries": [
    {"id": 1, "version": "v1", "task_id": "r1-11", "project": "a", "age_s": 60, "recommended_answer": "yes"}]}}}"#;

fn config() -> Config {
    Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    }
}

fn db(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("kureha-cap-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    dir.join("kureha.db")
}

#[tokio::test]
async fn a_model_call_is_an_event_with_its_duration() {
    let path = db("event");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let bot = Bot::with_events(
        config(),
        Arc::new(StandIn(tx)),
        Counted(calls.clone()),
        Arc::new(Quiet),
        Arc::new(EventLog::open(&path).unwrap()),
    );
    let mut conn = store::open(&path).unwrap();
    let source = Arc::new(Pending(Mutex::new(SCREEN.to_string())));
    bot.announce_pending(&source, &mut conn).await.unwrap();
    rx.recv().await.unwrap();
    let seen: Vec<_> = store::events(&conn, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == store::kind::MODEL_CALL)
        .collect();
    assert_eq!(seen.len(), 1);
    let ms: u64 = seen[0]
        .detail
        .split_whitespace()
        .find_map(|w| w.strip_prefix("duration_ms="))
        .expect("a duration in the detail")
        .parse()
        .unwrap();
    assert!(ms >= 30, "{}", seen[0].detail);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[tokio::test]
async fn past_the_cap_the_why_now_is_skipped_and_the_dm_still_goes() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let bot = Bot::new(
        config(),
        Arc::new(StandIn(tx)),
        Counted(calls.clone()),
        Arc::new(Quiet),
    );
    bot.set_daily_cap(0);
    let mut conn = store::open(std::path::Path::new(":memory:")).unwrap();
    let source = Arc::new(Pending(Mutex::new(SCREEN.to_string())));
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
    let (_, msg) = rx.recv().await.unwrap();
    assert!(msg.text.contains("r1-11"), "{}", msg.text);
    assert!(!msg.text.contains("なぜ今"), "{}", msg.text);
    assert!(!msg.text.contains("上限"), "silent: {}", msg.text);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}
