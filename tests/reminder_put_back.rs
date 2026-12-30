//! kureha#480: once an older record was put back, a reminder that was told and is still open gets its
//! DM once more, with buttons that work: the ones from before are refused (kureha#460). One that was
//! put off comes at its time, a done one not at all, and an ordinary restart sends nothing again.
//!
//! Driven through the program's own start (`kureha::bot::start`), with a stand-in for Discord and
//! nothing connected, on a record in a folder of its own. No case needs a port; every text is made
//! up. The wall clock starts on Saturday 2026-12-26 at 10:00 in the person's zone (UTC+9).

use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::Error;
use kureha::bot::no_model::Why;
use kureha::bot::{
    Bot, Clock, Config, Discord, ForBot, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing, Source, StartedModel,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinSet;

const PERSON: u64 = 1;
const DM: u64 = 1001;

const OLD: &str = "このボタンは、古い記録を戻す前か、kureha を更新する前のものなので、もう使えません。何もしていません。いまの状態を見るには「screen」か「画面」と送ってください。";

/// What marks the DM of a reminder's time, a late one, and the list's part.
const DUE: &str = "のお知らせです。";
const LATE: &str = "遅れてのお知らせです";
const OPEN: &str = "🔔 済んでいないお知らせ";
const RECEIPT: &str = "覚えました ・ お知らせ";

const DONE: &str = "kureha:remind:done:";
const TOMORROW: &str = "kureha:remind:+n0900:";

// ---- the stand-ins

#[derive(Debug, Clone, Default)]
struct Shown {
    text: String,
    /// The custom id of each button.
    buttons: Vec<String>,
}

fn plain(msg: Outgoing) -> Shown {
    Shown {
        text: msg.text,
        buttons: msg.buttons.into_iter().map(|b| b.custom_id).collect(),
    }
}

fn laid(msg: Laid) -> Shown {
    fn walk(parts: &Value, out: &mut Shown) {
        for p in parts.as_array().into_iter().flatten() {
            if let Some(text) = p["content"].as_str() {
                out.text.push_str(text);
                out.text.push('\n');
            }
            if let Some(id) = p["custom_id"].as_str() {
                out.buttons.push(id.to_string());
            }
            walk(&p["components"], out);
        }
    }
    let mut out = Shown::default();
    walk(&msg.components, &mut out);
    out
}

/// Discord, the same one for every run of a case.
#[derive(Default)]
struct StandIn {
    messages: Mutex<Vec<Shown>>,
    replies: Mutex<Vec<String>>,
}

impl StandIn {
    fn take(&self, msg: Shown) -> u64 {
        let mut messages = self.messages.lock().unwrap();
        messages.push(msg);
        5000 + messages.len() as u64
    }
    fn reply(&self, msg: Shown) {
        self.replies
            .lock()
            .unwrap()
            .push(msg.text.trim().to_string());
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.take(plain(msg));
        Ok(())
    }
    async fn send_note(&self, _: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        Ok(Some(self.take(plain(msg))))
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        self.take(laid(msg));
        Ok(())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        Ok(Some(self.take(laid(msg))))
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.reply(plain(msg));
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.reply(plain(msg));
        Ok(())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// Runs with tokio's paused clock, and is moved by [`Wall::set`].
struct Wall(Mutex<(Timestamp, tokio::time::Instant)>);

impl Wall {
    fn set(&self, local: &str) {
        *self.0.lock().unwrap() = (at(local), tokio::time::Instant::now());
    }
}

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        let (base, start) = *self.0.lock().unwrap();
        base + SignedDuration::try_from(start.elapsed()).unwrap()
    }
}

/// makiba is not connected: nothing is to read it.
struct NoScreen;
impl Source for NoScreen {
    fn read(&self) -> Result<String, Error> {
        Err(Error::Command("no such program".to_string()))
    }
}

/// For the record of a kureha without kureha#460, which is not started through `kureha::bot::start`.
struct Idle;
impl Model for Idle {
    async fn ask(&self, _: &Arc<kureha::bot::Children>, _: String) -> Result<String, ModelError> {
        Err(ModelError::Failed("not used".into()))
    }
}

// ---- the rig

fn zone() -> TimeZone {
    TimeZone::fixed(tz::offset(9))
}

fn at(local: &str) -> Timestamp {
    zone().to_timestamp(local.parse().unwrap()).unwrap()
}

/// Lets `secs` of the paused clock pass; the blocking pool gets a real moment at each.
async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2))).await;
    }
}

/// One record, and Discord over all runs on it.
struct World {
    dir: PathBuf,
    db: PathBuf,
    discord: Arc<StandIn>,
}

fn config() -> Config {
    Config {
        person: PERSON,
        defer_after: Duration::from_secs(60),
        stop_limit: Duration::from_secs(5),
    }
}

impl World {
    fn new(name: &str) -> World {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("reminder-back-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("kureha.db");
        drop(store::open(&db).unwrap());
        World {
            dir,
            db,
            discord: Arc::default(),
        }
    }

    /// A start of `kureha bot` on the record, at the local time `now`.
    fn start(&self, now: &str) -> Run<StartedModel> {
        let isolated = ForBot::NoModel {
            why: Why::Unset,
            said: "made up".to_string(),
            person_key: None,
        };
        let bot = kureha::bot::start(
            isolated,
            |_| panic!("a start with no model made one"),
            config(),
            self.discord.clone(),
            &self.db,
            Arc::new(Quiet),
            Arc::new(EventLog::open(&self.db).unwrap()),
        )
        .unwrap();
        self.run(bot, now)
    }

    /// A run of a kureha without kureha#460: its buttons carry nothing.
    fn start_before(&self, now: &str) -> Run<Idle> {
        let events = Arc::new(EventLog::open(&self.db).unwrap());
        let discord = self.discord.clone();
        let bot = Bot::with_events(config(), discord, Idle, Arc::new(Quiet), events);
        self.run(bot, now)
    }

    fn run<M: Model>(&self, bot: Bot<StandIn, M>, now: &str) -> Run<M> {
        let wall = Arc::new(Wall(Mutex::new((at(now), tokio::time::Instant::now()))));
        bot.set_clock(wall.clone());
        bot.set_time_zone(zone());
        bot.set_makiba_connected(false);
        bot.set_list_times(vec![Time::constant(8, 0, 0, 0)]);
        let mut loops = JoinSet::new();
        let b = bot.clone();
        loops.spawn(async move { b.promise_loop().await });
        Run {
            bot,
            db: self.db.clone(),
            discord: self.discord.clone(),
            wall,
            loops,
        }
    }

    fn copy(&self) -> PathBuf {
        let to = self.dir.join("older.db");
        std::fs::copy(&self.db, &to).unwrap();
        to
    }

    /// The way back of `docs/release.md`, section 5.
    fn put_back(&self, older: &PathBuf) {
        std::fs::rename(&self.db, self.dir.join("kureha.db.newer")).unwrap();
        std::fs::copy(older, &self.db).unwrap();
    }
}

/// One run of the bot. Its loops end with it.
struct Run<M: Model> {
    bot: Bot<StandIn, M>,
    db: PathBuf,
    discord: Arc<StandIn>,
    wall: Arc<Wall>,
    loops: JoinSet<()>,
}

impl<M: Model> Run<M> {
    async fn end(self) {
        drop(self);
        settle(2).await;
    }

    async fn come_to(&self, local: &str) {
        self.wall.set(local);
        settle(130).await;
    }

    /// The person's word after a start on a record that was put back, which begins stopped
    /// (kureha#475). No time passes.
    async fn resume(&self) {
        let said = Incoming::Message {
            channel: DM,
            guild: None,
            author: PERSON,
            text: "再開".to_string(),
        };
        self.bot.handle(said).await.unwrap();
        assert!(self.bot.children().is_open());
    }

    /// The morning lists, from here on.
    fn start_lists(&mut self) {
        let b = self.bot.clone();
        self.loops
            .spawn(async move { b.morning_loop(Arc::new(NoScreen)).await });
    }

    /// Asks to be told of `what` at 12:00.
    async fn ask(&self, what: &str) {
        let before = self.taken(RECEIPT);
        let said = Incoming::Message {
            channel: DM,
            guild: None,
            author: PERSON,
            text: format!("12:00に、{what}のこと言って"),
        };
        self.bot.handle(said).await.unwrap();
        settle(4).await;
        assert_eq!(self.taken(RECEIPT), before + 1, "{:#?}", self.messages());
    }

    /// Presses the button `id` and gives what is answered.
    async fn press(&self, id: &str) -> String {
        static NEXT: AtomicU64 = AtomicU64::new(10_000);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let press = Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id: n,
                token: format!("t{n}"),
            },
            custom_id: id.to_string(),
        };
        self.bot.handle(press).await.unwrap();
        settle(3).await;
        let replies = self.discord.replies.lock().unwrap();
        replies.last().cloned().unwrap_or_default()
    }

    fn messages(&self) -> Vec<Shown> {
        self.discord.messages.lock().unwrap().clone()
    }

    fn taken(&self, words: &str) -> usize {
        let all = self.messages();
        all.iter().filter(|m| m.text.contains(words)).count()
    }

    /// The DMs that told the time of the reminder of `what`.
    fn told(&self, what: &str) -> Vec<Shown> {
        let title = format!("## {what}\n");
        let all = self.messages().into_iter();
        all.filter(|m| m.text.contains(DUE) && m.text.contains(&title))
            .collect()
    }

    /// The button beginning with `prefix` of the newest DM that told of `what`.
    fn button(&self, what: &str, prefix: &str) -> String {
        let told = self.told(what).pop().expect("not told");
        let found = told.buttons.into_iter().find(|id| id.starts_with(prefix));
        found.unwrap_or_else(|| panic!("no {prefix} for {what}: {:#?}", self.messages()))
    }

    /// The morning lists that name an open reminder.
    fn lists(&self) -> Vec<String> {
        let all = self.messages().into_iter().map(|m| m.text);
        all.filter(|t| t.contains(OPEN)).collect()
    }

    fn states(&self) -> Vec<String> {
        let conn = Connection::open(&self.db).unwrap();
        let mut stmt = conn
            .prepare("SELECT state FROM reminder ORDER BY id")
            .unwrap();
        let states = stmt.query_map([], |r| r.get(0)).unwrap();
        states.map(Result::unwrap).collect()
    }
}

/// Four reminders told at 12:00: two left open, one put off to the next morning, one done.
async fn four_told<M: Model>(run: &Run<M>) {
    for what in ["振り込み", "電話", "家賃", "本"] {
        run.ask(what).await;
    }
    run.come_to("2026-12-26T12:00").await;
    assert_eq!(run.taken(DUE), 4, "{:#?}", run.messages());
    run.press(&run.button("家賃", TOMORROW)).await;
    run.press(&run.button("本", DONE)).await;
    assert_eq!(run.states(), ["told", "told", "later", "done"]);
}

/// The start at 14:00 that finds the record put back, or is the first one with kureha#460: the old
/// buttons are refused, each open one comes once more, done takes one out of the next morning list,
/// and one more restart sends nothing.
async fn comes_once_more<M: Model>(world: &World, old: &Run<M>) {
    let done: Vec<String> = ["振り込み", "電話"].map(|w| old.button(w, DONE)).to_vec();
    let later = old.button("電話", TOMORROW);
    let mut run = world.start("2026-12-26T14:00");
    run.resume().await;
    settle(130).await;
    for button in done.iter().chain([&later]) {
        assert_eq!(run.press(button).await, OLD);
    }
    assert_eq!(run.states(), ["told", "told", "later", "done"]);
    for (what, times) in [("振り込み", 2), ("電話", 2), ("家賃", 1), ("本", 1)] {
        assert_eq!(run.told(what).len(), times, "{what}: {:#?}", run.messages());
    }
    // Each was told at its time, so the DM sent once more does not say that it was missed.
    assert_eq!(run.taken(LATE), 0, "{:#?}", run.messages());

    run.press(&run.button("振り込み", DONE)).await;
    assert_eq!(run.states(), ["done", "told", "later", "done"]);
    run.wall.set("2026-12-27T08:00");
    run.start_lists();
    settle(130).await;
    let lists = run.lists();
    assert_eq!(lists.len(), 1, "{:#?}", run.messages());
    assert!(
        lists[0].contains("電話") && lists[0].contains("家賃"),
        "{lists:#?}"
    );
    assert!(
        !lists[0].contains("振り込み") && !lists[0].contains('本'),
        "{lists:#?}"
    );
    // The one put off comes at its time, once.
    run.come_to("2026-12-27T09:00").await;
    assert_eq!(run.told("家賃").len(), 2, "{:#?}", run.messages());
    let sent = run.messages().len();
    run.end().await;
    let run = world.start("2026-12-27T09:30");
    assert!(run.bot.children().is_open(), "nothing holds a DM back");
    settle(130).await;
    assert_eq!(run.messages().len(), sent, "{:#?}", run.messages());
}

#[tokio::test(start_paused = true)]
async fn a_told_reminder_that_is_open_comes_once_more_after_an_older_record_was_put_back() {
    let world = World::new("put-back");
    let run = world.start("2026-12-26T10:00");
    four_told(&run).await;
    run.end().await;
    let older = world.copy();
    // An ordinary restart sends nothing.
    let mut run = world.start("2026-12-26T13:00");
    assert!(run.bot.children().is_open(), "nothing holds a DM back");
    let sent = run.messages().len();
    settle(130).await;
    assert_eq!(run.messages().len(), sent, "{:#?}", run.messages());
    run.loops.shutdown().await;
    world.put_back(&older);
    comes_once_more(&world, &run).await;
}

#[tokio::test(start_paused = true)]
async fn a_told_reminder_that_is_open_comes_once_more_at_the_first_start_with_put_back_checks() {
    let world = World::new("update");
    let mut run = world.start_before("2026-12-26T10:00");
    four_told(&run).await;
    run.loops.shutdown().await;
    comes_once_more(&world, &run).await;
}

/// The morning list made right at that start still names the open one.
#[tokio::test(start_paused = true)]
async fn the_morning_list_of_that_start_names_the_open_reminder() {
    let world = World::new("list");
    let run = world.start("2026-12-26T10:00");
    run.ask("電話").await;
    run.come_to("2026-12-26T12:00").await;
    assert_eq!(run.told("電話").len(), 1, "{:#?}", run.messages());
    run.end().await;
    let older = world.copy();
    world.start("2026-12-26T13:00").end().await;
    world.put_back(&older);
    let mut run = world.start("2026-12-27T08:00");
    run.resume().await;
    run.start_lists();
    settle(130).await;
    assert_eq!(run.told("電話").len(), 2, "{:#?}", run.messages());
    let lists = run.lists();
    assert_eq!(lists.len(), 1, "{:#?}", run.messages());
    assert!(lists[0].contains("電話"), "{lists:#?}");
}
