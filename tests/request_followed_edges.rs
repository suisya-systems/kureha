//! kureha#381, the orders that `tests/request_followed.rs` does not force: what the newest list says when a
//! late DM goes out at last, a DM whose mark is written during a repeat, and a repeat whose write failed
//! beside one that started. The receiver is made here, so that each test holds it where it needs to. No
//! network, no command; every text is made up.

use jiff::Timestamp;
use kureha::Error;
use kureha::bot::request::{NotStarted, Outcome, Receiver, Waiting, Words};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing, Source,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const DM: u64 = 1001;
const NOW: &str = "2026-11-24T10:00:00Z";
/// Longer ago than the limit.
const EARLIER: &str = "2026-11-24T09:00:00Z";

// ---- the stand-ins

type Act = Box<dyn FnOnce(String) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

#[derive(Default)]
struct Dms {
    card: Mutex<String>,
    /// The text and the buttons of each DM that is no card.
    told: Mutex<Vec<(String, Vec<String>)>>,
    replies: Mutex<Vec<String>>,
    down: AtomicBool,
    /// Done once with the button of the next DM, before Discord's answer is there.
    before_answer: Mutex<Option<Act>>,
}

impl Discord for Dms {
    async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(LaidError::Failed("no answer".to_string()));
        }
        let buttons: Vec<String> = msg.plain.buttons.into_iter().map(|b| b.custom_id).collect();
        let button = buttons.first().cloned().unwrap_or_default();
        self.told.lock().unwrap().push((msg.plain.text, buttons));
        let act = self.before_answer.lock().unwrap().take();
        if let Some(act) = act {
            act(button).await;
        }
        Ok(())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        *self.card.lock().unwrap() = msg.components.to_string();
        Ok(Some(1))
    }
    async fn edit_laid(&self, _: u64, _: u64, _: Laid) -> Result<(), LaidError> {
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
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

#[derive(Clone)]
struct Silent;
impl Model for Silent {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok("はい。".to_string())
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);
impl Lines {
    fn has(&self, words: &str) -> bool {
        self.0.lock().unwrap().iter().any(|l| l.contains(words))
    }
}
impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

/// The same time always; `look` is called at each look at it.
struct Wall(Box<dyn Fn() + Send + Sync>);
impl Clock for Wall {
    fn now(&self) -> Timestamp {
        (self.0)();
        NOW.parse().unwrap()
    }
}

/// The model of a screen; `None` is a read that fails.
struct Screen(Option<Value>);
impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        let failed = || Error::Command("no screen".to_string());
        let model = self.0.as_ref().ok_or_else(failed)?;
        Ok(json!({"interface": 3, "model": model}).to_string())
    }
}

type Start = Box<dyn FnOnce() -> Result<Box<dyn Waiting>, NotStarted> + Send>;

struct End(Box<dyn FnOnce() -> Outcome + Send>);
impl Waiting for End {
    fn finish(self: Box<Self>) -> Outcome {
        (self.0)()
    }
}

/// Loses the first hand-over, or does `first`, and does `again` at the repeat.
#[derive(Default)]
struct Taker {
    first: Mutex<Option<Start>>,
    again: Mutex<Option<Start>>,
}
impl Receiver for Taker {
    fn words(&self) -> Words {
        Words {
            word: "makiba".to_string(),
            name: "makiba".to_string(),
            then: "読まれます。".to_string(),
            care: "秘密を書かないでください。".to_string(),
        }
    }
    fn start(
        &self,
        _: &str,
        _: &str,
        _: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted> {
        let first = self.first.lock().unwrap().take();
        first.map_or_else(
            || Ok(Box::new(End(Box::new(|| Outcome::Unknown))) as Box<dyn Waiting>),
            |first| first(),
        )
    }
    fn takes_once(&self) -> bool {
        true
    }
    fn start_again(
        &self,
        _: &str,
        _: &str,
        _: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted> {
        self.again.lock().unwrap().take().expect("not expected")()
    }
}

// ---- a run

struct Rig {
    db: PathBuf,
    discord: Arc<Dms>,
    taker: Arc<Taker>,
    bot: Bot<Dms, Silent>,
}

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("followed-edges-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("kureha.db")
}

impl Rig {
    fn new(db: PathBuf, log: Arc<Lines>, look: Box<dyn Fn() + Send + Sync>) -> Rig {
        let config = Config {
            person: 1,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        };
        let discord = Arc::new(Dms::default());
        let events = Arc::new(EventLog::open(&db).unwrap());
        let bot = Bot::with_events(config, discord.clone(), Silent, log, events);
        bot.set_clock(Arc::new(Wall(look)));
        let taker = Arc::new(Taker::default());
        bot.set_receiver(Some(taker.clone() as Arc<dyn Receiver>));
        let loops = bot.clone();
        tokio::spawn(async move { loops.request_loop().await });
        Rig {
            db,
            discord,
            taker,
            bot,
        }
    }

    async fn quiet(&self) {
        tokio::time::sleep(Duration::from_secs(100)).await;
    }

    fn at_again(&self, start: Start) {
        *self.taker.again.lock().unwrap() = Some(start);
    }

    /// Hands request 1 over, whose end is not known then.
    async fn lose(&self) {
        let take = self.ask().await;
        self.bot.handle(button(&take)).await.unwrap();
        self.quiet().await;
    }

    /// Brings the card of request 1 and gives its button.
    async fn ask(&self) -> String {
        let message = Incoming::Message {
            channel: DM,
            guild: None,
            author: 1,
            text: "makiba：朝の一覧を短くして".to_string(),
        };
        self.bot.handle(message).await.unwrap();
        self.quiet().await;
        let card = self.discord.card.lock().unwrap().clone();
        let from = card.find("kureha:request:take:").unwrap();
        card[from..].split('"').next().unwrap().to_string()
    }

    /// makiba's row of request 1.
    fn listed(&self, state: &str) -> Value {
        json!({"ended_at": null, "issues": [], "key": self.row("key"), "received_at": EARLIER,
               "state": state, "taken_at": null, "words": null})
    }

    fn told(&self) -> Vec<(String, Vec<String>)> {
        std::mem::take(&mut *self.discord.told.lock().unwrap())
    }

    fn row(&self, what: &str) -> String {
        one(&self.db, what)
    }

    async fn read(&self, rows: Vec<Value>) {
        let model = Some(json!({"requests": rows}));
        self.read_of(model).await.unwrap();
        self.quiet().await;
    }

    async fn read_of(&self, model: Option<Value>) -> Result<usize, Error> {
        let mut conn = store::open(&self.db).unwrap();
        let screen = Arc::new(Screen(model));
        self.bot.announce_pending(&screen, &mut conn).await
    }
}

fn one(db: &Path, what: &str) -> String {
    let sql = format!("SELECT coalesce({what}, '') FROM request WHERE id = 1");
    let conn = Connection::open(db).unwrap();
    conn.query_row(&sql, [], |r| r.get(0)).unwrap()
}

fn button(custom_id: &str) -> Incoming {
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

/// Waits on a thread of its own for what another one does.
fn until(what: &str, is: impl Fn() -> bool) {
    let hang = Instant::now() + Duration::from_secs(30);
    while !is() {
        assert!(Instant::now() < hang, "watchdog: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

// ---- the tests

/// Discord was down while the request waited too long. What goes out at last is held to the newest list.
#[tokio::test(start_paused = true)]
async fn a_late_dm_goes_out_only_while_the_list_says_that_it_waits() {
    let rig = Rig::new(db("late"), Arc::default(), Box::new(|| {}));
    rig.lose().await;
    assert_eq!(rig.told().len(), 1, "the end that is not known");
    let row = |state: &str| rig.listed(state);
    // The newest read fails, or has no list; the one before it said that the request waits.
    for newest in [None, Some(json!({}))] {
        rig.discord.down.store(true, Ordering::SeqCst);
        rig.read(vec![row("waiting")]).await;
        assert_eq!(rig.row("trim(state || ' ' || why)"), "held late");
        assert_eq!(rig.read_of(newest.clone()).await.is_err(), newest.is_none());
        rig.discord.down.store(false, Ordering::SeqCst);
        // Longer than the longest wait for a next try.
        tokio::time::sleep(Duration::from_secs(2 * 3600)).await;
        let told = rig.told();
        let late = |(text, _): &&(String, Vec<String>)| text.contains("渡っていません");
        assert_eq!(told.iter().filter(late).count(), 0, "{told:?}");
    }
    // It is not in the list any more; then its row does not read.
    rig.read(vec![]).await;
    assert_eq!(rig.told(), []);
    rig.read(vec![row("closed")]).await;
    assert_eq!(rig.told(), []);
    // The limit was made longer since: it waits for an hour, and that is not long enough any more.
    let minutes = |n: u64| Duration::from_secs(n * 60);
    rig.bot.set_unreadable_limit(minutes(61));
    rig.read(vec![row("waiting")]).await;
    assert_eq!(rig.told(), []);
    rig.bot.set_unreadable_limit(minutes(60));
    rig.read(vec![row("waiting")]).await;
    let told = rig.told();
    assert_eq!(told.len(), 1, "{told:?}");
    let late = "60分以上たっても、秘書（AI）に渡っていません";
    assert!(told[0].0.contains(late), "{told:?}");
}

/// The screen shows the request before the command that handed it over ends, and that end is not known.
#[tokio::test(start_paused = true)]
async fn one_that_was_seen_during_the_hand_over_is_not_told_as_unknown() {
    let rig = Rig::new(db("seen"), Arc::default(), Box::new(|| {}));
    let take = rig.ask().await;
    // The end is held back, which would hold a paused time too.
    tokio::time::resume();
    let (end, ends) = mpsc::channel();
    let (at_start, started) = oneshot::channel();
    *rig.taker.first.lock().unwrap() = Some(Box::new(move || {
        at_start.send(()).unwrap();
        Ok(Box::new(End(Box::new(move || ends.recv().unwrap()))))
    }));
    let press = rig.bot.handle(button(&take));
    started.await.unwrap();
    let taken = json!({"requests": [rig.listed("taken")]});
    rig.read_of(Some(taken)).await.unwrap();
    assert_eq!(rig.row("state"), "calling");
    end.send(Outcome::Unknown).unwrap();
    press.await.unwrap();
    assert_eq!(rig.row("trim(state || ' ' || why)"), "held taken");
    tokio::time::pause();
    rig.quiet().await;
    assert_eq!(rig.told(), []);
}

/// The screen shows the request while its repeat is under way. However that ends, nobody is told that the
/// earlier hand-over is not known, and no button stays that hands it over again.
#[tokio::test(start_paused = true)]
async fn one_that_was_seen_during_its_repeat_is_held_however_that_ends() {
    for (name, outcome) in [
        ("seen-refused", Some(Outcome::Silent)),
        ("seen-lost", Some(Outcome::Unknown)),
        ("seen-not-started", None),
    ] {
        let rig = Rig::new(db(name), Arc::default(), Box::new(|| {}));
        rig.lose().await;
        let again = rig.told()[0].1[0].clone();
        tokio::time::resume();
        let (end, ends) = mpsc::channel::<Outcome>();
        let (at_start, started) = oneshot::channel();
        rig.at_again(Box::new(move || {
            at_start.send(()).unwrap();
            // Nothing started: the other end is dropped.
            if outcome.is_none() {
                assert!(ends.recv().is_err());
                return Err(NotStarted::Failed("made up".to_string()));
            }
            Ok(Box::new(End(Box::new(move || ends.recv().unwrap()))))
        }));
        let press = rig.bot.handle(button(&again));
        started.await.unwrap();
        let taken = json!({"requests": [rig.listed("taken")]});
        rig.read_of(Some(taken)).await.unwrap();
        assert_eq!(rig.row("state"), "calling");
        if let Some(outcome) = outcome {
            end.send(outcome).unwrap();
        }
        drop(end);
        press.await.unwrap();
        tokio::time::pause();
        assert_eq!(rig.row("trim(state || ' ' || why)"), "held taken", "{name}");
        rig.quiet().await;
        assert_eq!(rig.told(), [], "{name}");
        let replies = rig.discord.replies.lock().unwrap().clone();
        assert_eq!(replies, ["頼みごと 1：makiba が預かりました。"], "{name}");
    }
}

/// A run ended during a hand-over. The next one reads the screen before its loop comes to that row.
#[tokio::test(start_paused = true)]
async fn one_left_by_an_earlier_run_is_held_when_the_screen_was_read_first() {
    let rig = Rig::new(db("left"), Arc::default(), Box::new(|| {}));
    rig.lose().await;
    rig.told();
    let conn = Connection::open(&rig.db).unwrap();
    let left = |run: &str| {
        let sql = "UPDATE request SET state = 'calling', told_at = NULL, run = ?1";
        conn.execute(sql, [run]).unwrap();
    };
    // Of this run while the screen is read, and of an earlier one as the loop looks next.
    let run = rig.row("run");
    left(&run);
    let taken = json!({"requests": [rig.listed("taken")]});
    rig.read_of(Some(taken)).await.unwrap();
    assert_eq!(rig.row("state"), "calling");
    left("an earlier one");
    rig.quiet().await;
    assert_eq!(rig.row("trim(state || ' ' || why)"), "held taken");
    assert_eq!(rig.told(), []);
}

/// Discord answers while the repeat is being started: the mark of the DM is written then, and the start
/// fails only after it.
#[tokio::test(start_paused = true)]
async fn a_dm_is_marked_while_its_repeat_is_under_way() {
    let rig = Rig::new(db("mark"), Arc::default(), Box::new(|| {}));
    let (at_start, started) = oneshot::channel();
    let path = rig.db.clone();
    rig.at_again(Box::new(move || {
        assert_eq!(one(&path, "state"), "calling");
        assert_eq!(one(&path, "told_at"), "");
        at_start.send(()).unwrap();
        until("the DM has its mark", || !one(&path, "told_at").is_empty());
        assert_eq!(one(&path, "state"), "calling");
        Err(NotStarted::Failed("made up".to_string()))
    }));
    let bot = rig.bot.clone();
    *rig.discord.before_answer.lock().unwrap() = Some(Box::new(move |again| {
        Box::pin(async move {
            drop(bot.handle(button(&again)));
            started.await.unwrap();
        })
    }));
    rig.lose().await;
    rig.quiet().await;
    assert_eq!(rig.told().len(), 1, "a second DM of the same end");
    assert_eq!(rig.row("state"), "unknown");
    let replies = rig.discord.replies.lock().unwrap().clone();
    assert_eq!(replies.len(), 1);
    assert!(
        replies[0].starts_with("渡し直していません。"),
        "{replies:?}"
    );
}

/// The write of a repeat fails, and so does the look whether it is there all the same, until a second
/// press has started: that one is not taken back.
#[tokio::test(start_paused = true)]
async fn a_repeat_that_was_not_written_takes_nothing_of_the_next_one_back() {
    let (path, log) = (db("race"), Arc::<Lines>::default());
    let (there, seen, hidden) = (path.clone(), log.clone(), AtomicBool::new(false));
    // From the failed write on, before anything is taken back, the record does not read.
    let look = move || {
        if seen.has("not handed over again") && !hidden.swap(true, Ordering::SeqCst) {
            let conn = Connection::open(&there).unwrap();
            conn.execute_batch("ALTER TABLE request RENAME TO hidden")
                .unwrap();
        }
    };
    let rig = Rig::new(path, log.clone(), Box::new(look));
    rig.lose().await;
    let again = rig.told()[0].1[0].clone();
    let conn = Connection::open(&rig.db).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER refuse BEFORE UPDATE ON request WHEN NEW.state = 'calling'
         BEGIN SELECT RAISE(ABORT, 'made up'); END",
    )
    .unwrap();
    rig.bot.handle(button(&again)).await.unwrap();
    assert!(log.has("could not write that it ended as not started"));
    assert_eq!(rig.discord.replies.lock().unwrap().len(), 1);

    // The end of the second one is held back, which would hold a paused time too.
    tokio::time::resume();
    let (end, ends) = mpsc::channel();
    let (at_start, started) = oneshot::channel();
    rig.at_again(Box::new(move || {
        at_start.send(()).unwrap();
        Ok(Box::new(End(Box::new(move || ends.recv().unwrap()))))
    }));
    conn.execute_batch("ALTER TABLE hidden RENAME TO request; DROP TRIGGER refuse;")
        .unwrap();
    let second = rig.bot.handle(button(&again));
    started.await.unwrap();
    // The next look of the first one comes within a second.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(rig.row("state"), "calling");
    end.send(Outcome::Held).unwrap();
    second.await.unwrap();
    assert_eq!(rig.row("state"), "held");
    let taken_back: i64 = conn
        .query_row(
            "SELECT count(*) FROM event WHERE detail = 'unknown not_started'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(taken_back, 0, "it counts toward the day");
}
