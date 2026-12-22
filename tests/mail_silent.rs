//! kureha#233: the program that fills the mail folders can stop while the folders still read well,
//! so the person is told when no new mail has been read in for a set time (24 hours unless set
//! otherwise): one DM per silent spell, over all folders together, and one more when mail arrives
//! again.
//!
//! Time is paused, and each wait is on a mark (the time of a read in the record, a DM the stand-in
//! took); the time cap only catches a hang.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::awaited::Settings;
use kureha::bot::{Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Outgoing, forget, mail};
use kureha::store::{self, EventLog};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(60);
const SILENT: &str = "届いていません";
const BACK: &str = "また届きました";

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<String>>,
    refuse: AtomicBool,
    refused: AtomicUsize,
}

impl StandIn {
    fn holding(&self, text: &str) -> Vec<String> {
        let sent = self.sent.lock().unwrap();
        sent.iter().filter(|t| t.contains(text)).cloned().collect()
    }
}

impl Discord for StandIn {
    async fn send(&self, _channel: u64, msg: Outgoing) -> Result<(), String> {
        if self.refuse.load(Ordering::SeqCst) {
            self.refused.fetch_add(1, Ordering::SeqCst);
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

fn t0() -> Timestamp {
    "2026-12-20T09:00:00Z".parse().unwrap()
}

fn after(hours: i64) -> Timestamp {
    t0() + SignedDuration::from_hours(hours)
}

/// The record and two empty mail folders, fresh.
struct World {
    path: PathBuf,
    inbox: PathBuf,
    sent: PathBuf,
}

impl World {
    fn new(name: &str) -> Self {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mail-silent-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        let (inbox, sent) = (root.join("inbox"), root.join("sent"));
        for dir in [&inbox, &sent] {
            std::fs::create_dir_all(dir.join("cur")).unwrap();
            std::fs::create_dir_all(dir.join("new")).unwrap();
        }
        World {
            path: root.join("kureha.db"),
            inbox,
            sent,
        }
    }

    /// A bot over the record, its mail timer running on both folders.
    fn start(&self, now: Timestamp) -> Running {
        let discord = Arc::new(StandIn::default());
        let bot = Bot::with_events(
            Config {
                person: 1,
                defer_after: Duration::from_secs(3),
                stop_limit: Duration::from_secs(5),
            },
            discord.clone(),
            NoModel,
            Arc::new(Quiet),
            Arc::new(EventLog::open(&self.path).unwrap()),
        );
        let clock = Arc::new(At(Mutex::new(now)));
        bot.set_clock(clock.clone());
        bot.set_mail_interval(EVERY);
        bot.set_awaited(Settings {
            mail_dir: Some(PathBuf::from(format!(
                "{},{}",
                self.inbox.display(),
                self.sent.display()
            ))),
            self_addrs: Vec::new(),
            days: 3,
        });
        tokio::spawn(async move { bot.mail_loop().await });
        Running {
            discord,
            clock,
            path: self.path.clone(),
        }
    }
}

struct Running {
    discord: Arc<StandIn>,
    clock: Arc<At>,
    path: PathBuf,
}

impl Running {
    /// Moves the clock to `now` and waits for the timer to have read both folders there, and for
    /// what it said after the read.
    async fn read_at(&self, now: Timestamp) {
        *self.clock.0.lock().unwrap() = now;
        until("a read of both folders", || {
            let conn = store::open(&self.path).unwrap();
            let read: i64 = conn
                .query_row(
                    "SELECT count(*) FROM connector_read WHERE last_read_at = ?1",
                    [now.to_string()],
                    |r| r.get(0),
                )
                .unwrap();
            read == 2
        })
        .await;
        tokio::time::sleep(EVERY * 3).await;
    }
}

fn put(dir: &Path, id: &str) {
    let text = format!(
        "From: bob@example.com\r\nSubject: About {id}\r\nDate: 20 Dec 2026 09:00:00 +0000\r\n\
         Message-ID: <{id}@example.com>\r\n\r\nWill you come?\r\n"
    );
    std::fs::write(dir.join("new").join(id), text).unwrap();
}

fn block_on<F: Future>(f: F) -> F::Output {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let out = rt.block_on(f);
    rt.shutdown_background();
    out
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(EVERY).await;
    }
}

#[test]
fn a_folder_that_gets_no_new_mail_is_told_once() {
    let world = World::new("once");
    // The folders never held a message.
    block_on(async {
        let bot = world.start(t0());
        bot.read_at(t0()).await;
        bot.read_at(after(23)).await;
        assert!(bot.discord.holding(SILENT).is_empty());
        bot.read_at(after(25)).await;
        bot.read_at(after(26)).await;
        let told = bot.discord.holding(SILENT);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("12月20日"), "{told:?}");
    });
    // A restart tells nothing again; mail that arrives is told once, and a new silence again.
    block_on(async {
        let bot = world.start(after(50));
        bot.read_at(after(50)).await;
        assert!(bot.discord.holding(SILENT).is_empty());
        assert!(bot.discord.holding(BACK).is_empty());

        put(&world.inbox, "first");
        bot.read_at(after(51)).await;
        bot.read_at(after(52)).await;
        assert_eq!(bot.discord.holding(BACK).len(), 1);

        bot.read_at(after(74)).await;
        assert!(bot.discord.holding(SILENT).is_empty());
        bot.read_at(after(76)).await;
        bot.read_at(after(77)).await;
        let told = bot.discord.holding(SILENT);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("12月22日"), "{told:?}");
    });
}

#[test]
fn mail_in_one_folder_is_enough_and_a_forgotten_mail_still_arrived() {
    let world = World::new("folders");
    block_on(async {
        let bot = world.start(t0());
        bot.read_at(t0()).await;
        // Only the inbox gets mail; the sent folder rests.
        put(&world.inbox, "later");
        bot.read_at(after(20)).await;
        bot.read_at(after(30)).await;
        assert!(bot.discord.holding(SILENT).is_empty());

        let mut conn = store::open(&world.path).unwrap();
        forget::forget(&mut conn, 1, mail::SOURCE, "later", after(31)).unwrap();
        bot.read_at(after(40)).await;
        assert!(bot.discord.holding(SILENT).is_empty());
        bot.read_at(after(45)).await;
        assert_eq!(bot.discord.holding(SILENT).len(), 1);
    });
}

#[test]
fn a_dm_discord_refused_marks_nothing_and_is_told_again() {
    let world = World::new("refused");
    block_on(async {
        let bot = world.start(t0());
        bot.read_at(t0()).await;
        bot.discord.refuse.store(true, Ordering::SeqCst);
        bot.read_at(after(25)).await;
        assert!(bot.discord.refused.load(Ordering::SeqCst) > 0);
    });
    // Nothing was marked, so after a restart it is told.
    block_on(async {
        let bot = world.start(after(26));
        bot.read_at(after(26)).await;
        until("the warning", || bot.discord.holding(SILENT).len() == 1).await;
    });
}
