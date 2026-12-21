//! kureha#71: one owner writes whether the person was told a source is unreadable. The mark
//! changes only once Discord took the warning or the recovery, never when it is queued, so a stop
//! that cancels one, a closed gate that refuses one or Discord refusing one leaves no mark to
//! undo, and stop and resume never touch it.
//!
//! A Discord stand-in holds one send (a blocker), so health DMs queued behind it are still
//! waiting when the stop cancels them; a source stand-in holds one read, so a stop can close the
//! gate while it runs. Every wait is on such a mark; the time cap only catches a hang. "Nothing
//! more was sent" is shown by a marker queued after the act and seen sent: one sender sends the
//! queue in order.

use kureha::bot::text::{self, Text};
use kureha::bot::{Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model};
use kureha::bot::{ModelError, Outgoing, Source};
use kureha::{Error, store};
use rusqlite::Connection;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const ERROR: &str = "makiba: not found on PATH";
const BLOCKER: &str = "blocker";

/// Discord stand-in: records each send it accepts. A send of [`BLOCKER`] is held until the test
/// releases it; while `refuse_warnings` is set, a warning is refused.
struct StandIn {
    sent: Mutex<Vec<String>>,
    holding: AtomicBool,
    release: Semaphore,
    refuse_warnings: AtomicBool,
}

impl StandIn {
    fn new() -> Arc<Self> {
        Arc::new(StandIn {
            sent: Mutex::new(Vec::new()),
            holding: AtomicBool::new(false),
            release: Semaphore::new(0),
            refuse_warnings: AtomicBool::new(false),
        })
    }
    fn texts(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }
    fn warnings(&self) -> usize {
        self.texts().iter().filter(|t| t.contains(ERROR)).count()
    }
    fn recoveries(&self) -> usize {
        let recovered = Text::SourceRecovered { pending: 1 }.render();
        self.texts().iter().filter(|t| **t == recovered).count()
    }
}

impl Discord for StandIn {
    async fn send(&self, _channel: u64, msg: Outgoing) -> Result<(), String> {
        if msg.text == BLOCKER {
            self.holding.store(true, Ordering::SeqCst);
            self.release.acquire().await.unwrap().forget();
            self.holding.store(false, Ordering::SeqCst);
        }
        if self.refuse_warnings.load(Ordering::SeqCst) && msg.text.contains(ERROR) {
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

/// A source that is good or failing, and can hold its next read until the test releases it.
struct Screen {
    failing: AtomicBool,
    hold: Mutex<Option<mpsc::Receiver<()>>>,
    held: AtomicBool,
}

impl Screen {
    fn new(failing: bool) -> Arc<Self> {
        Arc::new(Screen {
            failing: AtomicBool::new(failing),
            hold: Mutex::new(None),
            held: AtomicBool::new(false),
        })
    }
    fn set_failing(&self, failing: bool) {
        self.failing.store(failing, Ordering::SeqCst);
    }
    /// The next read waits inside the source until the returned sender sends.
    fn hold_next(&self) -> mpsc::Sender<()> {
        let (tx, rx) = mpsc::channel();
        *self.hold.lock().unwrap() = Some(rx);
        tx
    }
}

impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        let hold = self.hold.lock().unwrap().take();
        if let Some(rx) = hold {
            self.held.store(true, Ordering::SeqCst);
            let _ = rx.recv();
        }
        if self.failing.load(Ordering::SeqCst) {
            return Err(Error::Command(ERROR.into()));
        }
        Ok(r#"{"interface": 3, "model": {"answers": {"entries": [
            {"id": 1, "version": "v1", "task_id": "r1-11", "project": "a", "age_s": 5}]}}}"#
            .to_string())
    }
}

struct World {
    bot: Bot<StandIn, NoModel>,
    discord: Arc<StandIn>,
    source: Arc<Screen>,
    conn: Option<Connection>,
    flushes: AtomicUsize,
}

/// A bot with no event log whose sources are due a warning at their first failed read.
fn world(failing: bool) -> World {
    let discord = StandIn::new();
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::new(config, discord.clone(), NoModel, Arc::new(Quiet));
    bot.set_unreadable_limit(Duration::ZERO);
    World {
        bot,
        discord,
        source: Screen::new(failing),
        conn: Some(store::open(std::path::Path::new(":memory:")).unwrap()),
        flushes: AtomicUsize::new(0),
    }
}

/// Waits until `done` holds; the cap only catches a hang.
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

fn dm(text: &str) -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: PERSON,
        text: text.into(),
    }
}

impl World {
    /// One read of the source, as the announce loop makes it.
    async fn read(&mut self) {
        let conn = self.conn.as_mut().unwrap();
        let _ = self.bot.announce_pending(&self.source, conn).await;
    }

    /// Everything queued so far has been through the sender.
    async fn flush(&self) {
        let marker = format!("flush {}", self.flushes.fetch_add(1, Ordering::SeqCst));
        assert!(
            self.bot
                .outbox()
                .enqueue(DM, Outgoing::model_answer(marker.clone())),
            "the gate is open"
        );
        until(&marker, || self.discord.texts().contains(&marker)).await;
    }

    /// The sender is busy with a held send: whatever is queued now waits behind it.
    async fn hold_sender(&self) {
        assert!(
            self.bot
                .outbox()
                .enqueue(DM, Outgoing::model_answer(BLOCKER))
        );
        until("the held send", || {
            self.discord.holding.load(Ordering::SeqCst)
        })
        .await;
    }

    async fn release_sender(&self) {
        self.discord.release.add_permits(1);
        until("the blocker sent", || {
            self.discord.texts().iter().any(|t| t == BLOCKER)
        })
        .await;
    }

    async fn stop(&self) {
        self.bot.handle(dm(text::STOP_WORDS[0])).await.unwrap();
        assert!(!self.bot.children().is_open());
    }

    async fn resume(&self) {
        self.bot.handle(dm(text::RESUME_WORDS[0])).await.unwrap();
        assert!(self.bot.children().is_open());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_warning_cancelled_by_a_stop_is_sent_after_resume() {
    let mut w = world(true);
    w.hold_sender().await;
    w.read().await;
    w.stop().await;
    w.release_sender().await;
    w.resume().await;
    w.flush().await;
    assert_eq!(w.discord.warnings(), 0, "{:?}", w.discord.texts());

    w.read().await;
    w.flush().await;
    assert_eq!(w.discord.warnings(), 1, "{:?}", w.discord.texts());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recovery_cancelled_by_a_stop_is_sent_after_resume() {
    let mut w = world(true);
    w.read().await;
    w.flush().await;
    assert_eq!(w.discord.warnings(), 1, "{:?}", w.discord.texts());

    w.source.set_failing(false);
    w.hold_sender().await;
    w.read().await;
    w.stop().await;
    w.release_sender().await;
    w.resume().await;
    w.flush().await;
    assert_eq!(w.discord.recoveries(), 0, "{:?}", w.discord.texts());

    w.read().await;
    w.flush().await;
    assert_eq!(w.discord.recoveries(), 1, "{:?}", w.discord.texts());
    assert_eq!(w.discord.warnings(), 1, "{:?}", w.discord.texts());
}

/// The warning waits; a good read comes before it goes, so no recovery is due; the stop cancels
/// the warning. The source is unmarked: a later good read says nothing, a later failure warns.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_warning_and_its_recovery_both_cancelled_leave_the_source_unmarked() {
    let mut w = world(true);
    w.hold_sender().await;
    w.read().await;
    w.source.set_failing(false);
    w.read().await;
    w.stop().await;
    w.release_sender().await;
    w.resume().await;

    w.read().await;
    w.flush().await;
    assert_eq!(w.discord.warnings(), 0, "{:?}", w.discord.texts());
    assert_eq!(w.discord.recoveries(), 0, "{:?}", w.discord.texts());

    w.source.set_failing(true);
    w.read().await;
    w.flush().await;
    assert_eq!(w.discord.warnings(), 1, "{:?}", w.discord.texts());
    assert_eq!(w.discord.recoveries(), 0, "{:?}", w.discord.texts());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delivered_warning_is_not_repeated_after_resume() {
    let mut w = world(true);
    w.read().await;
    w.flush().await;
    assert_eq!(w.discord.warnings(), 1, "{:?}", w.discord.texts());

    w.stop().await;
    w.resume().await;
    w.read().await;
    w.read().await;
    w.flush().await;
    assert_eq!(w.discord.warnings(), 1, "{:?}", w.discord.texts());
}

/// A good read is running when a stop closes the gate: its recovery is refused, and the mark
/// stays "told", so the recovery goes after resume.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recovery_refused_at_a_closed_gate_leaves_the_mark_as_it_was() {
    let mut w = world(true);
    w.read().await;
    w.flush().await;
    assert_eq!(w.discord.warnings(), 1, "{:?}", w.discord.texts());

    w.source.set_failing(false);
    let go = w.source.hold_next();
    let (bot, source, mut conn) = (w.bot.clone(), w.source.clone(), w.conn.take().unwrap());
    let reading = tokio::spawn(async move {
        let _ = bot.announce_pending(&source, &mut conn).await;
        conn
    });
    until("the held read", || w.source.held.load(Ordering::SeqCst)).await;
    w.stop().await;
    go.send(()).unwrap();
    w.conn = Some(reading.await.unwrap());
    assert_eq!(w.discord.recoveries(), 0, "{:?}", w.discord.texts());

    w.resume().await;
    w.flush().await;
    assert_eq!(w.discord.recoveries(), 0, "{:?}", w.discord.texts());
    w.read().await;
    w.flush().await;
    assert_eq!(w.discord.recoveries(), 1, "{:?}", w.discord.texts());
    assert_eq!(w.discord.warnings(), 1, "{:?}", w.discord.texts());
}

/// The mark changes only once Discord took the DM: a warning Discord refused is told again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_warning_discord_refused_is_told_at_the_next_failed_read() {
    let mut w = world(true);
    w.discord.refuse_warnings.store(true, Ordering::SeqCst);
    w.read().await;
    w.flush().await;
    assert_eq!(w.discord.warnings(), 0, "{:?}", w.discord.texts());

    w.discord.refuse_warnings.store(false, Ordering::SeqCst);
    w.read().await;
    w.flush().await;
    assert_eq!(w.discord.warnings(), 1, "{:?}", w.discord.texts());
}

/// A waiting warning that a good read and a newer failure under the limit overtook is not sent:
/// it is checked again just before it goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_warning_overtaken_by_a_good_read_is_not_sent() {
    let mut w = world(true);
    w.hold_sender().await;
    w.read().await;
    w.source.set_failing(false);
    w.read().await;
    w.bot.set_unreadable_limit(Duration::from_secs(3600));
    w.source.set_failing(true);
    w.read().await;
    w.release_sender().await;
    w.flush().await;
    assert_eq!(w.discord.warnings(), 0, "{:?}", w.discord.texts());
    assert_eq!(w.discord.recoveries(), 0, "{:?}", w.discord.texts());
}
