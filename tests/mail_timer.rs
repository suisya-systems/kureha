//! kureha#129: the bot reads the Maildir folder on a timer when `KUREHA_MAIL_DIR` is set, and
//! not at all when it is unset. A read that fails is told to the person once, naming the
//! setting, and again only after a good read in between.
//!
//! Time is paused: the timer and the unreadable limit run on tokio's clock, and each wait is on
//! a mark (a row in the record, a DM the stand-in took); the time cap only catches a hang.

use kureha::bot::awaited::Settings;
use kureha::bot::text::Text;
use kureha::bot::{Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Outgoing, mail};
use kureha::store::{self, EventLog};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PERSON: u64 = 1;
const EVERY: Duration = Duration::from_secs(60);
const LIMIT: Duration = Duration::from_secs(120);

struct StandIn(Mutex<Vec<String>>);

impl StandIn {
    fn texts(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
    fn warnings(&self) -> usize {
        self.texts()
            .iter()
            .filter(|t| t.contains(mail::SETTING))
            .count()
    }
    fn recoveries(&self) -> usize {
        let back = Text::MailRecovered.render();
        self.texts().iter().filter(|t| **t == back).count()
    }
}

impl Discord for StandIn {
    async fn send(&self, _channel: u64, msg: Outgoing) -> Result<(), String> {
        self.0.lock().unwrap().push(msg.text);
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

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mail-timer-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn maildir(dir: &std::path::Path) {
    std::fs::create_dir_all(dir.join("new")).unwrap();
    std::fs::create_dir_all(dir.join("cur")).unwrap();
}

fn message(dir: &std::path::Path, id: &str) {
    let text = format!("Message-ID: <{id}>\nFrom: a@example.com\nSubject: s\n\nbody\n");
    std::fs::write(dir.join("new").join(id), text).unwrap();
}

/// A bot over a fresh record, with its mail timer running on `mail_dir`; also the record's path.
fn world(name: &str, mail_dir: Option<PathBuf>) -> (Bot<StandIn, NoModel>, Arc<StandIn>, PathBuf) {
    let path = scratch(name).join("kureha.db");
    let discord = Arc::new(StandIn(Mutex::new(Vec::new())));
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), NoModel, Arc::new(Quiet), events);
    bot.set_unreadable_limit(LIMIT);
    bot.set_mail_interval(EVERY);
    bot.set_awaited(Settings {
        mail_dir,
        ..Settings::default()
    });
    (bot, discord, path)
}

fn rows(path: &std::path::Path) -> i64 {
    let conn = store::open(path).unwrap();
    conn.query_row("SELECT COUNT(*) FROM source_observation", [], |r| r.get(0))
        .unwrap()
}

/// Waits until `done` holds, stepping paused time one timer tick at a time (so a tick costs one
/// check, not thousands); the cap only catches a hang.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(EVERY).await;
    }
}

#[test]
fn the_timer_reads_the_folder_when_the_setting_is_set() {
    let rt = runtime();
    rt.block_on(async {
        let dir = scratch("folder-a").join("mail");
        maildir(&dir);
        message(&dir, "m1");
        let (bot, _discord, path) = world("timer", Some(dir.clone()));
        let looper = bot.clone();
        tokio::spawn(async move { looper.mail_loop().await });
        until("the first message", || rows(&path) == 1).await;
        // A message that arrives later is read by a later tick, with no morning list.
        message(&dir, "m2");
        until("the second message", || rows(&path) == 2).await;
    });
    rt.shutdown_background();
}

#[test]
fn nothing_is_read_when_the_setting_is_unset() {
    let rt = runtime();
    rt.block_on(async {
        let (bot, discord, path) = world("unset", None);
        // The loop has nothing to do and ends; a read of no folder tells no one anything.
        tokio::time::timeout(Duration::from_secs(5), bot.mail_loop())
            .await
            .expect("the loop returns when no folder is set");
        tokio::time::sleep(EVERY * 5).await;
        assert_eq!(rows(&path), 0);
        assert!(discord.texts().is_empty());
    });
    rt.shutdown_background();
}

#[test]
fn an_unreadable_folder_is_told_once_and_again_only_after_a_good_read() {
    let rt = runtime();
    rt.block_on(async {
        let dir = scratch("folder-c").join("missing");
        let (bot, discord, _path) = world("told", Some(dir.clone()));
        let looper = bot.clone();
        tokio::spawn(async move { looper.mail_loop().await });

        // Failed reads past the limit: one DM, naming the setting.
        until("the warning", || discord.warnings() == 1).await;
        tokio::time::sleep(EVERY * 8).await;
        assert_eq!(discord.warnings(), 1, "{:?}", discord.texts());
        assert_eq!(discord.recoveries(), 0);

        // A good read: one DM says it reads again.
        maildir(&dir);
        until("the recovery", || discord.recoveries() == 1).await;

        // Unreadable again: a new spell is told once more.
        std::fs::remove_dir_all(&dir).unwrap();
        until("the second warning", || discord.warnings() == 2).await;
        tokio::time::sleep(EVERY * 8).await;
        assert_eq!(discord.warnings(), 2, "{:?}", discord.texts());
    });
    rt.shutdown_background();
}
