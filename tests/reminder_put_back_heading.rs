//! kureha#492: the DM of a reminder that is sent once more after an older record was put back says in
//! its heading that the reminder is still open. It was told before, so it says neither that its time
//! is now nor that it is late. A reminder's first DM keeps its heading, on time or late.
//!
//! Driven through the program's own start (`kureha::bot::start`), with a stand-in for Discord and
//! nothing connected, on a record in a folder of its own. No case needs a port; every text is made
//! up. The wall clock starts on Saturday 2026-12-26 at 10:00 in the person's zone (UTC+9).

use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::bot::no_model::Why;
use kureha::bot::{
    Bot, Clock, Config, Discord, ForBot, Incoming, InteractionRef, Laid, LaidError, Log, Outgoing,
    StartedModel,
};
use kureha::store::{self, EventLog};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinSet;

const PERSON: u64 = 1;
const DM: u64 = 1001;

const ON_TIME: &str = "-# 🔔 お知らせの時刻です";
const LATE: &str = "-# 🔔 遅れてのお知らせです";
const OPEN: &str = "-# 🔔 まだ済んでいないお知らせです";
/// The line under the title, and the one a late one has besides.
const BODY: &str = "## 電話\n12月26日（土）に頼まれた、";
const MISSED: &str = "その時刻にお届けできませんでした。";

const BUTTONS: [&str; 2] = ["kureha:remind:done:", "kureha:remind:+n0900:"];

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
}

impl StandIn {
    fn take(&self, msg: Shown) -> u64 {
        let mut messages = self.messages.lock().unwrap();
        messages.push(msg);
        5000 + messages.len() as u64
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

impl World {
    fn new(name: &str) -> World {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("still-open-{name}"));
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
    fn start(&self, now: &str) -> Run {
        let isolated = ForBot::NoModel {
            why: Why::Unset,
            said: "made up".to_string(),
            person_key: None,
        };
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(60),
            stop_limit: Duration::from_secs(5),
        };
        let bot = kureha::bot::start(
            isolated,
            |_| panic!("a start with no model made one"),
            config,
            self.discord.clone(),
            &self.db,
            Arc::new(Quiet),
            Arc::new(EventLog::open(&self.db).unwrap()),
        )
        .unwrap();
        let wall = Arc::new(Wall(Mutex::new((at(now), tokio::time::Instant::now()))));
        bot.set_clock(wall.clone());
        bot.set_time_zone(zone());
        bot.set_makiba_connected(false);
        let mut loops = JoinSet::new();
        let b = bot.clone();
        loops.spawn(async move { b.promise_loop().await });
        Run {
            bot,
            discord: self.discord.clone(),
            wall,
            _loops: loops,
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
struct Run {
    bot: Bot<StandIn, StartedModel>,
    discord: Arc<StandIn>,
    wall: Arc<Wall>,
    _loops: JoinSet<()>,
}

impl Run {
    async fn end(self) {
        drop(self);
        settle(2).await;
    }

    async fn come_to(&self, local: &str) {
        self.wall.set(local);
        settle(130).await;
    }

    async fn say(&self, text: &str) {
        let said = Incoming::Message {
            channel: DM,
            guild: None,
            author: PERSON,
            text: text.to_string(),
        };
        self.bot.handle(said).await.unwrap();
        settle(4).await;
    }

    /// The DMs that told the time of the reminder.
    fn told(&self) -> Vec<Shown> {
        let all = self.discord.messages.lock().unwrap().clone();
        all.into_iter().filter(|m| m.text.contains(BODY)).collect()
    }

    fn sent(&self) -> usize {
        self.discord.messages.lock().unwrap().len()
    }
}

/// The heading of `dm` is `heading`, and neither of the other two is in it.
fn headed(dm: &Shown, heading: &str) {
    assert!(dm.text.starts_with(&format!("{heading}\n")), "{dm:#?}");
    for other in [ON_TIME, LATE, OPEN] {
        assert_eq!(dm.text.contains(other), other == heading, "{dm:#?}");
    }
}

fn buttons(dm: &Shown) {
    for prefix in BUTTONS {
        assert!(dm.buttons.iter().any(|b| b.starts_with(prefix)), "{dm:#?}");
    }
}

/// Copies the record, sees that an ordinary restart sends nothing, puts the copy back the next day,
/// and gives the DM that comes then.
async fn once_more(world: &World, run: Run) -> Shown {
    let before = run.told().len();
    run.end().await;
    let older = world.copy();
    let run = world.start("2026-12-26T15:00");
    let sent = run.sent();
    settle(130).await;
    assert_eq!(run.sent(), sent);
    run.end().await;
    world.put_back(&older);
    let run = world.start("2026-12-27T15:00");
    run.say("再開").await;
    settle(130).await;
    let mut told = run.told();
    assert_eq!(told.len(), before + 1, "{told:#?}");
    told.pop().unwrap()
}

#[tokio::test(start_paused = true)]
async fn one_told_on_time_comes_once_more_as_still_open() {
    let world = World::new("on-time");
    let run = world.start("2026-12-26T10:00");
    run.say("12:00に、電話のこと言って").await;
    run.come_to("2026-12-26T12:00").await;
    let first = run.told();
    assert_eq!(first.len(), 1, "{first:#?}");
    headed(&first[0], ON_TIME);

    let dm = once_more(&world, run).await;
    headed(&dm, OPEN);
    let line = format!("{BODY}12月26日（土）12:00 のお知らせです。");
    assert!(dm.text.contains(&line), "{dm:#?}");
    assert!(!dm.text.contains(MISSED), "{dm:#?}");
    buttons(&dm);
}

#[tokio::test(start_paused = true)]
async fn one_told_late_keeps_its_heading_and_comes_once_more_as_still_open() {
    let world = World::new("late");
    let run = world.start("2026-12-26T10:00");
    run.say("12:00に、電話のこと言って").await;
    run.end().await;
    // Nothing runs at its time.
    let run = world.start("2026-12-26T14:00");
    settle(130).await;
    let first = run.told();
    assert_eq!(first.len(), 1, "{first:#?}");
    headed(&first[0], LATE);
    assert!(first[0].text.contains(MISSED), "{first:#?}");

    let dm = once_more(&world, run).await;
    headed(&dm, OPEN);
    // The body stays as it was: it was not delivered at its time.
    assert!(dm.text.contains(MISSED), "{dm:#?}");
    buttons(&dm);
}
