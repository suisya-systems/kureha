//! kureha#45: entries still unanswered are recalled in one morning list at the set time, within
//! the day's cap of non-urgent notices. A new entry is told at once and is not counted; a morning
//! list is, and so is the return of a put-off entry. Past the cap a notice is not sent and is a
//! `capped` event.
//!
//! The bot runs on a runtime with tokio's paused time, and its wall clock is a stand-in that
//! moves with it. The person's zone is UTC+9.

use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::Error;
use kureha::bot::text::Text;
use kureha::bot::{Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Log};
use kureha::bot::{Model, ModelError, Outgoing, Source};
use kureha::store::{self, EventLog};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;

/// A Discord that keeps every send.
struct StandIn {
    sent: Mutex<Vec<(u64, Outgoing)>>,
}

impl StandIn {
    fn new() -> Arc<Self> {
        Arc::new(StandIn {
            sent: Mutex::new(Vec::new()),
        })
    }
    fn sent(&self) -> Vec<(u64, Outgoing)> {
        self.sent.lock().unwrap().clone()
    }
    /// The morning lists sent to the person.
    fn lists(&self) -> Vec<Outgoing> {
        let head = Text::MorningHeadUnordered { total: 0 }.render();
        let head = head.split("0件").next().unwrap().to_string();
        self.sent()
            .into_iter()
            .filter(|(channel, msg)| *channel == DM && msg.text.starts_with(&head))
            .map(|(_, msg)| msg)
            .collect()
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push((channel, msg));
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

/// Wall time that moves with tokio's (paused) time, from `base`.
struct TestClock {
    base: Timestamp,
    start: tokio::time::Instant,
}

impl TestClock {
    fn new(base: Timestamp) -> Arc<Self> {
        Arc::new(TestClock {
            base,
            start: tokio::time::Instant::now(),
        })
    }
}

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        let elapsed = SignedDuration::try_from(self.start.elapsed()).unwrap();
        self.base.checked_add(elapsed).unwrap()
    }
}

/// makiba's screen with one answer entry per (id, project, task); it can change.
struct Screen(Mutex<String>);

impl Screen {
    fn new(entries: &[(i64, &str, &str)]) -> Arc<Self> {
        let screen = Arc::new(Screen(Mutex::new(String::new())));
        screen.set(entries);
        screen
    }
    fn set(&self, entries: &[(i64, &str, &str)]) {
        let list: Vec<String> = entries
            .iter()
            .map(|(id, project, task)| {
                format!(
                    r#"{{"id": {id}, "task_id": "{task}", "project": "{project}", "age_s": 60, "recommended_answer": "yes"}}"#
                )
            })
            .collect();
        *self.0.lock().unwrap() = format!(
            r#"{{"interface": 2, "model": {{"answers": {{"entries": [{}]}}}}}}"#,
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
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("morning-list-{name}.db"));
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

fn at(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn hour(h: i8) -> Time {
    Time::constant(h, 0, 0, 0)
}

/// 08:00 on 2026-12-19 in the person's zone.
const EIGHT: &str = "2026-12-18T23:00:00Z";

/// A bot with the given list times and cap, its morning loop running.
fn start_bot(
    path: &Path,
    discord: &Arc<StandIn>,
    clock: &Arc<TestClock>,
    screen: &Arc<Screen>,
    times: Vec<Time>,
    cap: u32,
) -> Bot<StandIn, NoModel> {
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), NoModel, Arc::new(Quiet), events);
    bot.set_clock(clock.clone());
    bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
    bot.set_list_times(times);
    bot.set_non_urgent_cap(cap);
    let looper = bot.clone();
    let source = screen.clone();
    tokio::spawn(async move { looper.morning_loop(source).await });
    bot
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

/// Sleeps until the bot's wall clock reads `t`.
async fn sleep_until(clock: &TestClock, t: Timestamp) {
    let left = clock.now().duration_until(t);
    assert!(left.is_positive(), "{t} is already past");
    tokio::time::sleep(left.unsigned_abs()).await;
}

fn count(path: &Path, kind: &str) -> usize {
    let conn = store::open(path).unwrap();
    store::events(&conn, None)
        .unwrap()
        .iter()
        .filter(|e| e.kind == kind)
        .count()
}

/// Announces the screen's entries as new and returns the pending DM, once it is sent.
async fn announce(
    bot: &Bot<StandIn, NoModel>,
    discord: &StandIn,
    path: &Path,
    screen: &Arc<Screen>,
) -> Outgoing {
    let mut conn = store::open(path).unwrap();
    let before = discord.sent().len();
    assert_eq!(bot.announce_pending(screen, &mut conn).await.unwrap(), 1);
    until("the pending DM is sent", || discord.sent().len() > before).await;
    discord.sent()[before].1.clone()
}

#[test]
fn fourth_non_urgent_notice_of_the_day_is_capped() {
    let path = fresh_db("fourth");
    let discord = StandIn::new();
    let rt = runtime();
    rt.block_on(async {
        let clock = TestClock::new(at(EIGHT));
        let screen = Screen::new(&[(7, "a", "r1-7")]);
        // Four list times, and the default cap of three.
        let bot = start_bot(
            &path,
            &discord,
            &clock,
            &screen,
            vec![hour(9), hour(10), hour(11), hour(12)],
            3,
        );
        // The new entry is told at once; the list times have not come: no list.
        announce(&bot, &discord, &path, &screen).await;
        tokio::time::sleep(Duration::from_secs(300)).await;
        assert!(discord.lists().is_empty(), "{:?}", discord.sent());

        for (n, h) in [(1, "00"), (2, "01"), (3, "02")] {
            sleep_until(&clock, at(&format!("2026-12-19T{h}:00:30Z"))).await;
            until("the list is sent", || discord.lists().len() == n).await;
        }
        let lists = discord.lists();
        assert!(lists.iter().all(|l| l.text.contains("#7 ")), "{lists:?}");
        assert_eq!(count(&path, "capped"), 0);

        // 12:00: the fourth is not sent, and is an event.
        sleep_until(&clock, at("2026-12-19T03:00:30Z")).await;
        until("the fourth is capped", || count(&path, "capped") == 1).await;
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert_eq!(discord.lists().len(), 3, "{:?}", discord.sent());
        assert_eq!(count(&path, "capped"), 1, "capped once, not at every wake");

        // A new entry is told at once all the same: it is not counted.
        screen.set(&[(7, "a", "r1-7"), (8, "a", "r1-8")]);
        let dm = announce(&bot, &discord, &path, &screen).await;
        assert!(dm.text.contains("#8 "), "{dm:?}");
        assert_eq!(discord.lists().len(), 3);

        // The next day the cap starts again.
        sleep_until(&clock, at("2026-12-20T00:00:30Z")).await;
        until("the next day's list", || discord.lists().len() == 4).await;
    });
    rt.shutdown_background();
    assert_eq!(count(&path, "capped"), 1);
}

#[test]
fn nothing_pending_sends_nothing_and_the_slot_is_not_tried_again() {
    let path = fresh_db("empty");
    let discord = StandIn::new();
    let rt = runtime();
    rt.block_on(async {
        let clock = TestClock::new(at(EIGHT));
        let screen = Screen::new(&[]);
        let _bot = start_bot(&path, &discord, &clock, &screen, vec![hour(9)], 3);
        sleep_until(&clock, at("2026-12-19T00:05:00Z")).await;
        // An entry that comes later waits for the next list time.
        screen.set(&[(7, "a", "r1-7")]);
        sleep_until(&clock, at("2026-12-19T06:00:00Z")).await;
        assert!(discord.sent().is_empty(), "{:?}", discord.sent());
        assert_eq!(count(&path, "capped"), 0);
        assert_eq!(count(&path, "notice_queued"), 0);
    });
    rt.shutdown_background();
}

#[test]
fn a_put_off_entry_is_not_in_the_morning_list() {
    let path = fresh_db("put-off");
    let discord = StandIn::new();
    let rt = runtime();
    rt.block_on(async {
        let clock = TestClock::new(at(EIGHT));
        let screen = Screen::new(&[(7, "a", "r1-7")]);
        let bot = start_bot(&path, &discord, &clock, &screen, vec![hour(9)], 3);
        let dm = announce(&bot, &discord, &path, &screen).await;
        let id = dm
            .buttons
            .iter()
            .find(|b| b.label == Text::LaterMorningLabel.render())
            .unwrap()
            .custom_id
            .clone();
        bot.handle(Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id: 900,
                token: "t".into(),
            },
            custom_id: id,
        })
        .await
        .unwrap();
        screen.set(&[(7, "a", "r1-7"), (8, "a", "r1-8")]);
        announce(&bot, &discord, &path, &screen).await;

        sleep_until(&clock, at("2026-12-19T00:00:30Z")).await;
        until("the list is sent", || !discord.lists().is_empty()).await;
        let lists = discord.lists();
        assert_eq!(lists.len(), 1);
        assert!(lists[0].text.contains("#8 "), "{lists:?}");
        assert!(!lists[0].text.contains("#7 "), "{lists:?}");
        assert!(lists[0].text.contains("1件"), "{lists:?}");
    });
    rt.shutdown_background();
}

#[test]
fn twice_put_off_entry_is_marked_stalled() {
    let path = fresh_db("stalled");
    let discord = StandIn::new();
    let rt = runtime();
    rt.block_on(async {
        let clock = TestClock::new(at(EIGHT));
        // Entry 7 is young (60 s): only its two put-offs can make it stalled. Entry 8 is not
        // put off at all.
        let screen = Screen::new(&[(7, "a", "r1-7")]);
        let bot = start_bot(&path, &discord, &clock, &screen, vec![hour(10)], 3);
        let looper = bot.clone();
        tokio::spawn(async move { looper.promise_loop().await });
        let dm = announce(&bot, &discord, &path, &screen).await;
        let id = dm
            .buttons
            .iter()
            .find(|b| b.label == Text::LaterHourLabel.render())
            .unwrap()
            .custom_id
            .clone();
        for interaction in [900, 901] {
            bot.handle(Incoming::Button {
                author: PERSON,
                guild: None,
                channel: DM,
                interaction: InteractionRef {
                    id: interaction,
                    token: "t".into(),
                },
                custom_id: id.clone(),
            })
            .await
            .unwrap();
        }
        screen.set(&[(7, "a", "r1-7"), (8, "a", "r1-8")]);
        announce(&bot, &discord, &path, &screen).await;

        sleep_until(&clock, at("2026-12-19T01:00:30Z")).await;
        until("the list is sent", || !discord.lists().is_empty()).await;
        let lists = discord.lists();
        assert_eq!(lists.len(), 1, "{lists:?}");
        let text = &lists[0].text;
        let entry = |n: &str, next: &str| {
            let start = text.find(n).unwrap_or_else(|| panic!("no {n} in {text}"));
            let rest = &text[start..];
            let end = rest.find(next).unwrap_or(rest.len());
            rest[..end].to_string()
        };
        // The list is in arrival order: #7, then #8.
        let seven = entry("#7 ", "#8 ");
        assert!(seven.contains("滞留"), "{text}");
        assert!(seven.contains("2回先送り"), "{text}");
        assert!(!entry("#8 ", "\u{0}").contains("滞留"), "{text}");
    });
    rt.shutdown_background();
}
