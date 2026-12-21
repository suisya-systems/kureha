//! kureha#75: a pending DM carries the put-off buttons only while some entry it announced still
//! waits. When a read records `gone` for the last of them, the message is edited to the same
//! text with no buttons, once, also across a restart.
//!
//! The bot runs on a runtime of its own with tokio's paused time; dropping the runtime with
//! `shutdown_background` is the kill.

use kureha::Error;
use kureha::bot::{Bot, Children, Config, Discord, InteractionRef, Log};
use kureha::bot::{Model, ModelError, Outgoing, Source};
use kureha::store::{self, EventLog};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;

/// A Discord that gives each note a message id and keeps every send and every edit.
struct StandIn {
    sent: Mutex<Vec<(u64, u64, Outgoing)>>,
    edits: Mutex<Vec<(u64, u64, Outgoing)>>,
    next_id: Mutex<u64>,
}

impl StandIn {
    fn new() -> Arc<Self> {
        Arc::new(StandIn {
            sent: Mutex::new(Vec::new()),
            edits: Mutex::new(Vec::new()),
            next_id: Mutex::new(500),
        })
    }
    /// (channel, message id, message) of every send.
    fn sent(&self) -> Vec<(u64, u64, Outgoing)> {
        self.sent.lock().unwrap().clone()
    }
    /// (channel, message id, new message) of every edit.
    fn edits(&self) -> Vec<(u64, u64, Outgoing)> {
        self.edits.lock().unwrap().clone()
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.send_note(channel, msg).await.map(|_| ())
    }
    async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        let id = {
            let mut next = self.next_id.lock().unwrap();
            *next += 1;
            *next
        };
        self.sent.lock().unwrap().push((channel, id, msg));
        Ok(Some(id))
    }
    async fn edit(&self, channel: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        self.edits.lock().unwrap().push((channel, id, msg));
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

/// makiba's screen with one answer entry per id.
struct Screen(Mutex<String>);

impl Screen {
    fn new(ids: &[i64]) -> Arc<Self> {
        let screen = Arc::new(Screen(Mutex::new(String::new())));
        screen.set(ids);
        screen
    }
    fn set(&self, ids: &[i64]) {
        let list: Vec<String> = ids
            .iter()
            .map(|id| {
                format!(
                    r#"{{"id": {id}, "version": "v{id}", "task_id": "t{id}", "project": "p", "age_s": 60, "recommended_answer": "yes"}}"#
                )
            })
            .collect();
        *self.0.lock().unwrap() = format!(
            r#"{{"interface": 3, "model": {{"answers": {{"entries": [{}]}}}}}}"#,
            list.join(",")
        );
    }
}

impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        Ok(self.0.lock().unwrap().clone())
    }
}

fn fresh_db(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("not-yet-gone-{name}.db"));
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    path
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
}

fn start_bot(path: &Path, discord: Arc<StandIn>) -> Bot<StandIn, NoModel> {
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(path).unwrap());
    Bot::with_events(config, discord, NoModel, Arc::new(Quiet), events)
}

/// Waits until `done` holds; the cap only catches a hang.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..10_000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("watchdog: never {what}");
}

/// Lets the bot's tasks run for a while, to show that something does not happen.
async fn settle() {
    tokio::time::sleep(Duration::from_secs(5)).await;
}

/// Reads the screen once and, when that announced something, waits for the send.
async fn read(bot: &Bot<StandIn, NoModel>, d: &StandIn, path: &Path, screen: &Arc<Screen>) {
    let mut conn = store::open(path).unwrap();
    let before = d.sent().len();
    let new = bot.announce_pending(screen, &mut conn).await.unwrap();
    if new > 0 {
        until("the pending DM is sent", || d.sent().len() > before).await;
    }
    settle().await;
}

fn has_buttons(msg: &Outgoing) -> bool {
    !msg.buttons.is_empty()
}

#[test]
fn buttons_leave_a_dm_whose_entries_are_gone() {
    let path = fresh_db("gone");
    let discord = StandIn::new();
    let screen = Screen::new(&[7, 8]);

    // One DM announces both entries and carries the buttons.
    let rt = runtime();
    let (channel, message, dm) = rt.block_on(async {
        let bot = start_bot(&path, discord.clone());
        read(&bot, &discord, &path, &screen).await;
        let sent = discord.sent();
        assert_eq!(sent.len(), 1, "one DM for both entries");
        assert!(has_buttons(&sent[0].2));
        // Still one entry waiting: the buttons stay.
        screen.set(&[8]);
        read(&bot, &discord, &path, &screen).await;
        assert!(discord.edits().is_empty(), "entry 8 still waits");
        sent[0].clone()
    });
    assert_eq!(channel, DM);
    // The kill: the runtime goes away with what it held.
    rt.shutdown_background();

    // A new run reads that the last entry is gone: the DM is edited to the same text, with no
    // buttons.
    let rt = runtime();
    rt.block_on(async {
        let bot = start_bot(&path, discord.clone());
        screen.set(&[]);
        read(&bot, &discord, &path, &screen).await;
        let edits = discord.edits();
        assert_eq!(edits.len(), 1, "{edits:?}");
        assert_eq!((edits[0].0, edits[0].1), (DM, message));
        assert_eq!(edits[0].2.text, dm.text);
        assert!(!has_buttons(&edits[0].2));
        // Read again: edited once only.
        read(&bot, &discord, &path, &screen).await;
        assert_eq!(discord.edits().len(), 1);
    });
    rt.shutdown_background();

    // Also across a restart.
    let rt = runtime();
    rt.block_on(async {
        let bot = start_bot(&path, discord.clone());
        read(&bot, &discord, &path, &screen).await;
        assert_eq!(discord.edits().len(), 1);
    });
    rt.shutdown_background();
}
