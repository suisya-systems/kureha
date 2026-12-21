//! kureha#125: a connector gone stale is told to the person through the outbox's sender: one DM
//! per stale spell, none after a restart, one more after a new read and a new stale spell. A DM
//! Discord refused marks nothing, so the next look tells it again.
//!
//! Each wait is on a mark (a DM the stand-in took); the time cap only catches a hang.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::{Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Outgoing, connector};
use kureha::store::{self, EventLog};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ACCOUNT: i64 = 1;
const LIMIT: Duration = Duration::from_secs(3600);

struct StandIn {
    sent: Mutex<Vec<String>>,
    refuse: AtomicBool,
}

impl StandIn {
    fn texts(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }
}

impl Discord for StandIn {
    async fn send(&self, _channel: u64, msg: Outgoing) -> Result<(), String> {
        if self.refuse.load(Ordering::SeqCst) {
            return Err("refused".into());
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
        Err(ModelError::Failed("not used".into()))
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct At(Mutex<Timestamp>);
impl Clock for At {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

fn start(path: &Path, now: Timestamp) -> (Bot<StandIn, NoModel>, Arc<StandIn>, Arc<At>) {
    let discord = Arc::new(StandIn {
        sent: Mutex::new(Vec::new()),
        refuse: AtomicBool::new(false),
    });
    let config = Config {
        person: 1,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), NoModel, Arc::new(Quiet), events);
    bot.set_stale_limit(LIMIT);
    let clock = Arc::new(At(Mutex::new(now)));
    bot.set_clock(clock.clone());
    (bot, discord, clock)
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("connector-stale-dm-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("kureha.db")
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// A marker sent after the act: one sender sends the queue in order, so once it is seen nothing
/// the act queued is still waiting.
async fn settled(bot: &Bot<StandIn, NoModel>, discord: &StandIn) {
    bot.outbox().enqueue(1001, Outgoing::model_answer("marker"));
    until("the marker", || {
        discord.texts().iter().any(|t| t == "marker")
    })
    .await;
    discord.sent.lock().unwrap().retain(|t| t != "marker");
}

fn stale_dms(discord: &StandIn) -> usize {
    discord
        .texts()
        .iter()
        .filter(|t| t.contains("mail") && t.contains("2026"))
        .count()
}

#[tokio::test]
async fn one_dm_per_stale_spell_and_none_after_a_restart() {
    let path = scratch("spell");
    let t0: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    let late = t0 + SignedDuration::from_hours(2);
    {
        let conn = store::open(&path).unwrap();
        connector::record_read(&conn, ACCOUNT, "mail", None, t0).unwrap();
    }
    let (bot, discord, clock) = start(&path, t0 + SignedDuration::from_mins(30));

    // Within the limit: nothing.
    bot.tell_stale().await;
    settled(&bot, &discord).await;
    assert_eq!(stale_dms(&discord), 0);

    // Past it: one DM, however often it is looked at.
    *clock.0.lock().unwrap() = late;
    bot.tell_stale().await;
    until("the stale DM", || stale_dms(&discord) == 1).await;
    bot.tell_stale().await;
    bot.tell_stale().await;
    settled(&bot, &discord).await;
    assert_eq!(stale_dms(&discord), 1);

    // A restart: the mark is in the record, so nothing is told again.
    let (bot2, discord2, _clock2) = start(&path, late);
    bot2.tell_stale().await;
    settled(&bot2, &discord2).await;
    assert_eq!(stale_dms(&discord2), 0);

    // A new read, then a new stale spell: one more.
    let read_again = late + SignedDuration::from_mins(5);
    {
        let conn = store::open(&path).unwrap();
        connector::record_read(&conn, ACCOUNT, "mail", None, read_again).unwrap();
    }
    *_clock2.0.lock().unwrap() = read_again + SignedDuration::from_hours(2);
    bot2.tell_stale().await;
    until("the second stale DM", || stale_dms(&discord2) == 1).await;
    bot2.tell_stale().await;
    settled(&bot2, &discord2).await;
    assert_eq!(stale_dms(&discord2), 1);
}

#[tokio::test]
async fn a_dm_discord_refused_marks_nothing_and_is_told_again() {
    let path = scratch("refused");
    let t0: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    {
        let conn = store::open(&path).unwrap();
        connector::record_read(&conn, ACCOUNT, "mail", None, t0).unwrap();
    }
    let (bot, discord, _clock) = start(&path, t0 + SignedDuration::from_hours(2));
    discord.refuse.store(true, Ordering::SeqCst);
    bot.tell_stale().await;
    settled_refused().await;
    let conn = store::open(&path).unwrap();
    let due = connector::stale(&conn, ACCOUNT, LIMIT, t0 + SignedDuration::from_hours(2)).unwrap();
    assert_eq!(due.len(), 1, "a refused DM marks nothing");

    // Discord takes DMs again: the next look tells it.
    discord.refuse.store(false, Ordering::SeqCst);
    bot.tell_stale().await;
    until("the stale DM", || stale_dms(&discord) >= 1).await;
}

/// The sender tries the refused DM once at once; give it that moment (its retry waits longer).
async fn settled_refused() {
    tokio::time::sleep(Duration::from_millis(200)).await;
}
