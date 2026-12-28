//! kureha#378: what one run of kureha remembers of its own press must not touch, or speak for, another
//! press: that of a second run on the same record, or one of another request that got the same number.
//! Stand-ins only.

use kureha::bot::request::{NotStarted, Outcome, Receiver, Waiting, Words};
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const DM: u64 = 1001;
const ALREADY: &str = "この頼みごとは、もう押されています。";
const NOT_NOW: &str = "いまは渡せません。何も渡していません。";
const UNREAD: &str = "頼みごと 1 が渡されたかどうか、いまは分かりません。";
const WATCHDOG: Duration = Duration::from_secs(30);

#[derive(Default)]
struct StandIn {
    cards: Mutex<Vec<String>>,
    replies: Mutex<Vec<String>>,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn send_laid(&self, _: u64, _: Laid) -> Result<(), LaidError> {
        Ok(())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let mut cards = self.cards.lock().unwrap();
        cards.push(msg.components.to_string());
        Ok(Some(cards.len() as u64))
    }
    async fn edit_laid(&self, _: u64, _: u64, _: Laid) -> Result<(), LaidError> {
        Ok(())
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
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
}

impl StandIn {
    fn replied(&self) -> Vec<String> {
        std::mem::take(&mut *self.replies.lock().unwrap())
    }
}

struct NoModel;
impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Err(ModelError::Failed("not used".into()))
    }
}

/// Counts the tries to write the end of a press that failed.
#[derive(Default)]
struct Tries(AtomicUsize);
impl Log for Tries {
    fn line(&self, line: &str) {
        if line.contains("could not write that it ended") {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// Takes every text; a hand-over ends once `true` is put here.
#[derive(Clone, Default)]
struct Desk(Arc<(Mutex<bool>, Condvar)>);

impl Waiting for Desk {
    fn finish(self: Box<Self>) -> Outcome {
        let (done, moved) = &*self.0;
        let done = done.lock().unwrap();
        let (_done, late) = moved.wait_timeout_while(done, WATCHDOG, |d| !*d).unwrap();
        assert!(!late.timed_out(), "watchdog: never let through");
        Outcome::Held
    }
}

impl Desk {
    fn let_through(&self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }
}

impl Receiver for Desk {
    fn words(&self) -> Words {
        Words {
            word: "desk".to_string(),
            name: "机".to_string(),
            then: "机 の係が読みます。".to_string(),
            care: "名前が入っていないか見てください。".to_string(),
        }
    }
    fn start(
        &self,
        _: &str,
        _: &str,
        may: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted> {
        if !may() {
            return Err(NotStarted::Stopped);
        }
        Ok(Box::new(self.clone()))
    }
}

type Kureha = Bot<StandIn, NoModel>;

fn fresh(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("two-runs-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn bot(path: &Path, discord: &Arc<StandIn>, desk: &Desk) -> Kureha {
    logging(path, discord, desk, &Arc::default())
}

fn logging(path: &Path, discord: &Arc<StandIn>, desk: &Desk, tries: &Arc<Tries>) -> Kureha {
    let config = Config {
        person: 1,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), NoModel, tries.clone(), events);
    bot.set_receiver(Some(Arc::new(desk.clone())));
    bot
}

fn one(path: &Path, sql: &str) -> String {
    let conn = Connection::open(path).unwrap();
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Asks through `bot` and returns the button that hands the first request of the record over. The loop
/// that sends the card runs only until the card is written down.
async fn ask(bot: &Kureha, path: &Path, discord: &StandIn) -> String {
    bot.handle(Incoming::Message {
        channel: DM,
        guild: None,
        author: 1,
        text: "desk：短くして".to_string(),
    })
    .await
    .unwrap();
    let looper = bot.clone();
    let shows = tokio::spawn(async move { looper.request_loop().await });
    let began = Instant::now();
    while one(path, "SELECT drawn FROM request WHERE id = 1").is_empty() {
        assert!(began.elapsed() < WATCHDOG, "watchdog: no card");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    shows.abort();
    let _ = shows.await;
    let card = discord.cards.lock().unwrap().last().unwrap().clone();
    let from = card.find("kureha:request:take:").unwrap();
    card[from..].split('"').next().unwrap().to_string()
}

async fn until(what: &str, done: impl Fn() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < WATCHDOG, "watchdog: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn press(custom_id: &str) -> Incoming {
    Incoming::Button {
        author: 1,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id: 1,
            token: "t".to_string(),
        },
        custom_id: custom_id.to_string(),
    }
}

/// The first run could not write its press and goes on trying to end the card. Meanwhile the second run
/// hands the text over: that one is not turned into "nothing was handed over".
#[tokio::test]
async fn a_press_that_could_not_be_written_does_not_end_the_hand_over_of_another_run() {
    let path = fresh("settle");
    let (discord, desk) = (Arc::new(StandIn::default()), Desk::default());
    let tries = Arc::new(Tries::default());
    let first = logging(&path, &discord, &desk, &tries);
    let second = bot(&path, &discord, &desk);
    let take = ask(&first, &path, &discord).await;
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER full BEFORE UPDATE ON request BEGIN SELECT RAISE(ABORT, 'full'); END;",
    )
    .unwrap();
    first.handle(press(&take)).await.unwrap();
    assert_eq!(discord.replied(), [NOT_NOW]);
    // It waits twice as long after each try: 3.2 seconds after the sixth, for the other press.
    until("no sixth try", || tries.0.load(Ordering::SeqCst) == 6).await;
    conn.execute_batch("DROP TRIGGER full;").unwrap();
    let handed = second.handle(press(&take));
    let state = "SELECT trim(state || ' ' || why) FROM request WHERE id = 1";
    until("not handed over", || one(&path, state) == "calling").await;
    // Longer than that wait. The try writes nothing now, so there is no other sign of it.
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(one(&path, state), "calling");
    desk.let_through();
    handed.await.unwrap();
    assert_eq!(one(&path, state), "held");
    assert_eq!(discord.replied(), Vec::<String>::new());
}

/// An older copy of the record was put back and the number used again. The new request was pressed in this
/// run and its row cannot be read: that says nothing of the lost one.
#[tokio::test]
async fn a_press_this_run_remembers_does_not_speak_for_a_lost_request_with_its_number() {
    let (discord, desk) = (Arc::new(StandIn::default()), Desk::default());
    desk.let_through();
    let lost_path = fresh("lost");
    let lost = ask(&bot(&lost_path, &discord, &desk), &lost_path, &discord).await;
    let path = fresh("put-back");
    let next = bot(&path, &discord, &desk);
    let new = ask(&next, &path, &discord).await;
    next.handle(press(&new)).await.unwrap();
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("ALTER TABLE request RENAME TO away;")
        .unwrap();
    next.handle(press(&lost)).await.unwrap();
    let replied = discord.replied();
    assert!(
        replied.len() == 1 && replied[0].starts_with(UNREAD),
        "{replied:?}"
    );
    next.handle(press(&new)).await.unwrap();
    assert_eq!(discord.replied(), [ALREADY]);
}

/// Its start takes until `go`, and it notes that its end was waited for.
#[derive(Clone, Default)]
struct Slow {
    starting: Arc<AtomicBool>,
    go: Arc<AtomicBool>,
    waited: Arc<AtomicBool>,
}

impl Waiting for Slow {
    fn finish(self: Box<Self>) -> Outcome {
        self.waited.store(true, Ordering::SeqCst);
        Outcome::Held
    }
}

impl Receiver for Slow {
    fn words(&self) -> Words {
        Desk::default().words()
    }
    fn start(
        &self,
        _: &str,
        _: &str,
        _: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted> {
        self.starting.store(true, Ordering::SeqCst);
        let began = Instant::now();
        while !self.go.load(Ordering::SeqCst) {
            assert!(began.elapsed() < WATCHDOG, "watchdog: never let through");
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(Box::new(self.clone()))
    }
}

/// Whoever waits for its end also ends it at its deadline and reaps it, so that never depends on the task
/// of the press.
#[tokio::test]
async fn a_started_hand_over_is_waited_for_also_when_the_press_is_broken_off() {
    let path = fresh("broken-off");
    let (discord, slow) = (Arc::new(StandIn::default()), Slow::default());
    let bot = bot(&path, &discord, &Desk::default());
    let take = ask(&bot, &path, &discord).await;
    bot.set_receiver(Some(Arc::new(slow.clone())));
    let task = bot.handle(press(&take));
    until("no start", || slow.starting.load(Ordering::SeqCst)).await;
    task.abort();
    let _ = task.await;
    slow.go.store(true, Ordering::SeqCst);
    until("nobody waits for its end", || {
        slow.waited.load(Ordering::SeqCst)
    })
    .await;
}
