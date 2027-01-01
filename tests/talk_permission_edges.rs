//! kureha#354, beside `talk_permission.rs`: what comes while Discord has not answered yet for the DM about
//! a permission, and how the page shows the desk's folder. Stand-ins only, and offers written by the test;
//! every text is made up; no case needs a port.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::approval::{self, Tokens};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::watch;

const DM: u64 = 1001;
/// What the DM about a permission says, and no other.
const TOLD: &str = "画面で許可しました";
/// Two spaces stand together in it.
const FOLDER: &str = "/made-up/two  words";

/// Discord. While `held`, it answers for no layout of the DM about a permission.
struct StandIn {
    laid: Mutex<usize>,
    /// The texts that went as plain ones.
    plain: Mutex<Vec<String>>,
    held: watch::Sender<bool>,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        if msg.text.contains(TOLD) {
            self.plain.lock().unwrap().push(msg.text);
        }
        Ok(())
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        if format!("{:?}", msg.components).contains(TOLD) {
            *self.laid.lock().unwrap() += 1;
            let _ = self.held.subscribe().wait_for(|held| !held).await;
        }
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
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
}

/// Closes the gate of the bot it is given, if any, as the bot logs that a layout was not taken.
#[derive(Default)]
struct Closes(OnceLock<Arc<Children>>);
impl Log for Closes {
    fn line(&self, line: &str) {
        if line.contains("layout was not taken")
            && let Some(children) = self.0.get()
        {
            children.set_open(false);
        }
    }
}

struct Shifted(SignedDuration);
impl Clock for Shifted {
    fn now(&self) -> Timestamp {
        Timestamp::now() + self.0
    }
}

struct NoModel;
impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        panic!("a model was asked")
    }
}

/// Lets `secs` of the paused clock pass; what blocks gets a real moment at each.
async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(1))).await;
    }
}

struct World {
    db: PathBuf,
    discord: Arc<StandIn>,
}

impl World {
    fn new(name: &str) -> World {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("talk-edges-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("kureha.db");
        store::open(&db).unwrap();
        let discord = Arc::new(StandIn {
            laid: Mutex::default(),
            plain: Mutex::default(),
            held: watch::Sender::new(true),
        });
        World { db, discord }
    }

    fn bot(&self) -> Bot<StandIn, NoModel> {
        self.bot_with(Arc::default())
    }

    fn bot_with(&self, log: Arc<Closes>) -> Bot<StandIn, NoModel> {
        let config = Config {
            person: 1,
            defer_after: Duration::from_secs(60),
            stop_limit: Duration::from_secs(5),
        };
        let events = Arc::new(EventLog::open(&self.db).unwrap());
        let discord = self.discord.clone();
        Bot::with_events(config, discord, NoModel, log, events)
    }

    /// An offer that can be pressed for an hour, as its permission holds.
    fn offer(&self) {
        self.offer_until(Timestamp::now() + SignedDuration::from_hours(1));
    }

    fn offer_until(&self, until: Timestamp) {
        let conn = Connection::open(&self.db).unwrap();
        conn.execute(
            "INSERT INTO talk_permission (account, kind, terms, desk, folder, currency, minutes,
                 cost_micros, month_micros, chars, last_day, made_at, offer_until, until)
             VALUES (1, 'talk', 1, 'made-up', ?1, 'USD', 3, 500000, 10000000, 8000, '2027-01-01',
                 '2027-01-01T00:00:00Z', ?2, ?2)",
            [FOLDER.to_string(), until.to_string()],
        )
        .unwrap();
    }

    fn respond(&self, tokens: &Tokens, request: &str) -> (u16, String) {
        let r = approval::respond(&self.db, tokens, true, request, Timestamp::now());
        (r.status, r.body)
    }

    fn page(&self, tokens: &Tokens) -> String {
        let link = tokens.issue();
        let get = format!("GET /talk?t={link} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\n\r\n");
        let (status, page) = self.respond(tokens, &get);
        assert_eq!(status, 200, "{page}");
        page
    }

    /// The request of a press on the offer that waits.
    fn press(&self, tokens: &Tokens) -> String {
        let page = self.page(tokens);
        let (_, rest) = page.split_once("name=\"n\" value=\"").unwrap();
        let form = format!("n={}", rest.split('"').next().unwrap());
        format!(
            "POST /talk HTTP/1.1\r\nHost: 127.0.0.1:4000\r\nContent-Length: {}\r\n\r\n{form}",
            form.len()
        )
    }

    /// The person's press on a new offer.
    fn give(&self) {
        self.give_until(Timestamp::now() + SignedDuration::from_hours(1));
    }

    fn give_until(&self, until: Timestamp) {
        self.offer_until(until);
        let tokens = Tokens::new();
        let post = self.press(&tokens);
        assert_eq!(self.respond(&tokens, &post).0, 200);
    }

    /// Another process writes from now on, until this is dropped.
    fn lock(&self) -> Connection {
        let other = Connection::open(&self.db).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        other
    }

    /// Whether the first permission was told, and how it ended.
    fn first(&self) -> (bool, Option<String>) {
        let conn = Connection::open(&self.db).unwrap();
        let sql = "SELECT told_at IS NOT NULL, ended_why FROM talk_permission WHERE id = 1";
        conn.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
    }

    /// Gives a permission and waits until Discord has its DM and does not answer.
    async fn on_its_way(&self) {
        self.give();
        while *self.discord.laid.lock().unwrap() == 0 {
            settle(1).await;
        }
    }
}

fn message(text: &str) -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: 1,
        text: text.into(),
    }
}

#[tokio::test(start_paused = true)]
async fn a_layout_without_an_answer_goes_again_as_plain_text() {
    let w = World::new("plain");
    let _bot = w.bot();
    w.on_its_way().await;
    settle(4).await;
    assert_eq!(w.first(), (true, None));
    let plain = w.discord.plain.lock().unwrap();
    assert_eq!(plain.len(), 1);
    assert!(plain[0].contains("two␣␣words"), "{plain:#?}");
}

#[tokio::test(start_paused = true)]
async fn after_a_stop_or_a_withdrawal_it_does_not_go_again() {
    for (name, text, end) in [
        ("stop", "停止", None),
        ("word", "外に聞かない", Some("word")),
    ] {
        let w = World::new(name);
        let bot = w.bot();
        w.on_its_way().await;
        // Its answer may wait for the DM that is on its way.
        let _answer = bot.handle(message(text));
        settle(8).await;
        assert_eq!(w.discord.plain.lock().unwrap().len(), 0, "{name}");
        assert_eq!(w.first(), (false, end.map(String::from)), "{name}");
    }
}

/// On the real clock: the look at the record blocks its thread while the stop comes on another.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_during_the_look_at_the_record_holds_it_back_too() {
    let w = World::new("lock");
    let bot = w.bot();
    w.give();
    // Not tokio's sleep: its timers can stand still while a thread of it is blocked.
    let wait = |ms| std::thread::sleep(Duration::from_millis(ms));
    while *w.discord.laid.lock().unwrap() == 0 {
        wait(20);
    }
    // Another process writes as the wait for the layout ends, 3 s after it began.
    let other = w.lock();
    wait(3700);
    // What a stop does first. The rest of it waits for the record too.
    bot.children().stop_all(Duration::from_secs(1)).await;
    assert!(!bot.children().is_open());
    drop(other);
    wait(1000);
    assert_eq!(w.discord.plain.lock().unwrap().len(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_stop_as_the_log_is_written_holds_it_back_too() {
    let w = World::new("log");
    let log = Arc::new(Closes::default());
    let bot = w.bot_with(log.clone());
    let _ = log.0.set(bot.children().clone());
    w.on_its_way().await;
    settle(4).await;
    assert!(!bot.children().is_open());
    assert_eq!(w.discord.plain.lock().unwrap().len(), 0);
}

/// Waits until the real clock is past `until`.
fn wait_past(until: Timestamp) {
    while Timestamp::now() <= until {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// On the real clock: the first look comes after 5 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_look_that_waits_past_the_last_day_tells_of_nothing() {
    let w = World::new("lock-day");
    let _bot = w.bot();
    let until = Timestamp::now() + SignedDuration::from_millis(6500);
    w.give_until(until);
    let other = w.lock();
    wait_past(until);
    drop(other);
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!(*w.discord.laid.lock().unwrap(), 0);
    assert_eq!(w.first(), (false, Some("day".to_string())));
}

#[test]
fn a_press_that_waits_past_the_end_of_the_offer_gives_nothing() {
    let w = World::new("lock-press");
    let until = Timestamp::now() + SignedDuration::from_millis(1500);
    w.offer_until(until);
    let tokens = Tokens::new();
    let post = w.press(&tokens);
    let other = w.lock();
    std::thread::scope(|s| {
        let pressed = s.spawn(|| w.respond(&tokens, &post).0);
        wait_past(until);
        drop(other);
        assert_eq!(pressed.join().unwrap(), 409);
    });
    assert_eq!(w.first(), (false, Some("day".to_string())));
}

#[tokio::test(start_paused = true)]
async fn a_permission_that_was_replaced_is_not_told_again() {
    let w = World::new("newer");
    let _bot = w.bot();
    w.on_its_way().await;
    w.give();
    settle(3).await;
    assert_eq!(w.discord.plain.lock().unwrap().len(), 0);
    assert_eq!(w.first(), (false, Some("newer".to_string())));
}

#[tokio::test(start_paused = true)]
async fn an_answer_after_the_last_day_opens_nothing_when_the_clock_is_set_back() {
    let w = World::new("day");
    let bot = w.bot();
    w.on_its_way().await;
    bot.set_clock(Arc::new(Shifted(SignedDuration::from_hours(2))));
    w.discord.held.send_replace(false);
    settle(1).await;
    bot.set_clock(Arc::new(Shifted(SignedDuration::ZERO)));
    settle(8).await;
    assert_eq!(w.first(), (false, Some("day".to_string())));
}

#[test]
fn the_page_shows_each_space_of_the_folder() {
    let w = World::new("spaces");
    w.offer();
    let page = w.page(&Tokens::new());
    let (before, _) = page.split_once(FOLDER).expect("the folder, whole");
    let (_, item) = before.rsplit_once("<li").unwrap();
    assert!(item.contains("white-space:pre-wrap"), "{page}");
}
