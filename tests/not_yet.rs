//! kureha#44: the person puts a pending entry off with a button on its DM, and it comes back at
//! its time. The press is answered within 3 s, also while the gate is closed, and writes one
//! `promise` row per interaction; the clock rebuilds itself from that table after a restart.
//!
//! Each bot runs on a runtime of its own with tokio's paused time; `shutdown_background` of that
//! runtime is the kill. The bot's wall clock is a stand-in that moves with the paused time, and
//! goes on from where the killed run left it.

use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::Error;
use kureha::bot::text::Text;
use kureha::bot::{Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Log};
use kureha::bot::{Model, ModelError, Outgoing, Source};
use kureha::store::{self, EventLog};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;

/// A Discord that keeps every send and every answer to an interaction, and can refuse to open
/// the DM.
struct StandIn {
    sent: Mutex<Vec<(u64, Outgoing)>>,
    /// Each call made on an interaction, in order: `defer` or the followup's text.
    answers: Mutex<Vec<String>>,
    open_ok: AtomicBool,
    opens_failed: AtomicUsize,
}

impl StandIn {
    fn new(open_ok: bool) -> Arc<Self> {
        Arc::new(StandIn {
            sent: Mutex::new(Vec::new()),
            answers: Mutex::new(Vec::new()),
            open_ok: AtomicBool::new(open_ok),
            opens_failed: AtomicUsize::new(0),
        })
    }
    fn sent(&self) -> Vec<(u64, Outgoing)> {
        self.sent.lock().unwrap().clone()
    }
    fn answers(&self) -> Vec<String> {
        self.answers.lock().unwrap().clone()
    }
    /// The DMs that return entry `id` to the person.
    fn returns_of(&self, id: i64) -> Vec<Outgoing> {
        let returned = Text::ReturnedHead.render();
        self.sent()
            .into_iter()
            .filter(|(channel, msg)| {
                *channel == DM
                    && msg.text.starts_with(&returned)
                    && msg.text.contains(&format!("#{id} "))
            })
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
        if self.open_ok.load(Ordering::SeqCst) {
            Ok(1000 + user)
        } else {
            self.opens_failed.fetch_add(1, Ordering::SeqCst);
            Err("the stand-in refuses to open the DM".into())
        }
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.answers.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        self.answers.lock().unwrap().push("defer".into());
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.answers.lock().unwrap().push(msg.text);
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
    /// Made inside the runtime whose time it follows.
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

/// makiba's screen with one answer entry per (id, project, task).
struct Screen(Mutex<String>);

impl Screen {
    fn new(entries: &[(i64, &str, &str)]) -> Arc<Self> {
        let list: Vec<String> = entries
            .iter()
            .map(|(id, project, task)| {
                format!(
                    r#"{{"id": {id}, "version": "v{id}", "task_id": "{task}", "project": "{project}", "age_s": 60, "recommended_answer": "yes"}}"#
                )
            })
            .collect();
        Arc::new(Screen(Mutex::new(format!(
            r#"{{"interface": 3, "model": {{"answers": {{"entries": [{}]}}}}}}"#,
            list.join(",")
        ))))
    }
}

impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        Ok(self.0.lock().unwrap().clone())
    }
}

fn fresh_db(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("not-yet-{name}.db"));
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

/// The person's zone in these tests: UTC+9, with no daylight saving time.
fn zone() -> TimeZone {
    TimeZone::fixed(tz::offset(9))
}

fn at(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn start_bot(path: &Path, discord: Arc<StandIn>, clock: Arc<TestClock>) -> Bot<StandIn, NoModel> {
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(config, discord, NoModel, Arc::new(Quiet), events);
    bot.set_clock(clock);
    bot.set_time_zone(zone());
    bot
}

fn message(text: &str) -> Incoming {
    Incoming::Message {
        author: PERSON,
        guild: None,
        channel: DM,
        text: text.into(),
    }
}

fn press(interaction: u64, custom_id: &str) -> Incoming {
    Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id: interaction,
            token: "interaction-token".into(),
        },
        custom_id: custom_id.into(),
    }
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

/// The custom id of the button labelled `label`.
fn button(msg: &Outgoing, label: Text) -> String {
    let label = label.render();
    msg.buttons
        .iter()
        .find(|b| b.label == label)
        .unwrap_or_else(|| panic!("no button {label:?} on {msg:?}"))
        .custom_id
        .clone()
}

/// The two put-off buttons, by label, and nothing else.
fn assert_put_off_buttons(msg: &Outgoing) {
    let mut labels: Vec<String> = msg.buttons.iter().map(|b| b.label.clone()).collect();
    labels.sort();
    let mut want = vec![
        Text::LaterHourLabel.render(),
        Text::LaterMorningLabel.render(),
    ];
    want.sort();
    assert_eq!(labels, want, "{msg:?}");
}

/// (observation id, review_at, state, made_by) of every promise row, oldest first.
fn promises(path: &Path) -> Vec<(i64, String, String, String)> {
    let conn = rusqlite::Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT observation_id, review_at, state, made_by FROM promise ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn observation_of(path: &Path, source_id: i64) -> i64 {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT MAX(id) FROM observation WHERE source_id = ?1",
            [source_id],
            |r| r.get(0),
        )
        .unwrap()
}

fn count(path: &Path, kind: &str) -> usize {
    let conn = store::open(path).unwrap();
    store::events(&conn, None)
        .unwrap()
        .iter()
        .filter(|e| e.kind == kind)
        .count()
}

/// Announces the screen's entries and returns the pending DM, once it is sent.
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
    let (channel, dm) = discord.sent()[before].clone();
    assert_eq!(channel, DM);
    dm
}

#[test]
fn put_off_entry_returns_at_its_time_across_a_restart() {
    let path = fresh_db("returns");
    let discord = StandIn::new(true);
    // 12:00 in the person's zone.
    let start = at("2026-12-19T03:00:00Z");

    let rt = runtime();
    let stopped_at = rt.block_on(async {
        let clock = TestClock::new(start);
        let bot = start_bot(&path, discord.clone(), clock.clone());
        let dm = announce(&bot, &discord, &path, &Screen::new(&[(7, "a", "r1-7")])).await;
        assert_put_off_buttons(&dm);
        let morning = button(&dm, Text::LaterMorningLabel);

        // The gate closes; the press still writes its row and is answered.
        bot.handle(message("stop")).await.unwrap();
        assert!(!bot.children().is_open());
        let said = Text::LaterMade {
            n: 1,
            at: "12月20日 09:00".into(),
        }
        .render();
        for _ in 0..2 {
            // The same interaction delivered twice.
            tokio::time::timeout(Duration::from_secs(3), bot.handle(press(900, &morning)))
                .await
                .expect("the press is answered within 3 s")
                .unwrap();
        }
        assert_eq!(
            discord.answers(),
            vec!["defer".to_string(), said.clone(), "defer".into(), said],
        );
        clock.now()
    });
    rt.shutdown_background();

    let obs = observation_of(&path, 7);
    assert_eq!(
        promises(&path),
        vec![(
            obs,
            "2026-12-20T00:00:00Z".to_string(),
            "waiting".to_string(),
            "person".to_string()
        )],
        "one row for the one interaction"
    );
    assert_eq!(count(&path, "promise_made"), 1);

    // A new run on the same file: nothing in memory carries the promise over.
    let rt = runtime();
    rt.block_on(async {
        let clock = TestClock::new(stopped_at);
        let bot = start_bot(&path, discord.clone(), clock.clone());
        assert!(
            !bot.children().is_open(),
            "the stop's gate outlives the kill"
        );
        let looper = bot.clone();
        tokio::spawn(async move { looper.promise_loop().await });
        bot.handle(message("resume")).await.unwrap();
        assert!(bot.children().is_open());

        // 08:59 in the person's zone: not yet.
        sleep_until(&clock, at("2026-12-19T23:59:00Z")).await;
        assert!(discord.returns_of(7).is_empty(), "{:?}", discord.sent());
        assert_eq!(promises(&path)[0].2, "waiting");

        // Past 09:00: the entry comes back, once, and can be put off again.
        sleep_until(&clock, at("2026-12-20T00:00:30Z")).await;
        until("the entry returns", || !discord.returns_of(7).is_empty()).await;
        tokio::time::sleep(Duration::from_secs(600)).await;
        let returned = discord.returns_of(7);
        assert_eq!(returned.len(), 1, "{returned:?}");
        assert_put_off_buttons(&returned[0]);
        assert!(returned[0].text.chars().count() <= 2000);
    });
    rt.shutdown_background();

    assert_eq!(promises(&path)[0].2, "returned");
    assert_eq!(count(&path, "promise_due"), 1);
    assert_eq!(count(&path, "promise_made"), 1);
}

#[test]
fn a_return_whose_dm_cannot_be_opened_is_sent_once_it_can() {
    let path = fresh_db("dm_refused");
    let start = at("2026-12-19T03:00:00Z");

    // A first run announces the entry and takes the press.
    let first = StandIn::new(true);
    let rt = runtime();
    let killed_at = rt.block_on(async {
        let clock = TestClock::new(start);
        let bot = start_bot(&path, first.clone(), clock.clone());
        let dm = announce(&bot, &first, &path, &Screen::new(&[(8, "a", "r1-8")])).await;
        let hour = button(&dm, Text::LaterHourLabel);
        bot.handle(press(901, &hour)).await.unwrap();
        assert_eq!(
            first.answers().last().unwrap(),
            &Text::LaterMade {
                n: 1,
                at: "12月19日 13:00".into()
            }
            .render()
        );
        clock.now()
    });
    rt.shutdown_background();
    // An hour from the press, which came a moment after 12:00 (the wait for the DM to be sent).
    let review_at = at(&promises(&path)[0].1);
    assert!(
        review_at >= at("2026-12-19T04:00:00Z") && review_at < at("2026-12-19T04:01:00Z"),
        "{review_at}"
    );

    // A fresh run, whose DM cannot be opened at first.
    let discord = StandIn::new(false);
    let rt = runtime();
    rt.block_on(async {
        let clock = TestClock::new(killed_at);
        let bot = start_bot(&path, discord.clone(), clock.clone());
        let looper = bot.clone();
        tokio::spawn(async move { looper.promise_loop().await });

        sleep_until(&clock, at("2026-12-19T04:00:30Z")).await;
        until("the promise is returned", || {
            promises(&path)[0].2 == "returned"
        })
        .await;
        until("an open of the DM was tried", || {
            discord.opens_failed.load(Ordering::SeqCst) > 0
        })
        .await;
        assert!(discord.sent().is_empty(), "{:?}", discord.sent());

        // The DM opens again: the return is sent in this same run, once.
        discord.open_ok.store(true, Ordering::SeqCst);
        until("the entry returns", || !discord.returns_of(8).is_empty()).await;
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert_eq!(discord.returns_of(8).len(), 1, "{:?}", discord.sent());
    });
    rt.shutdown_background();
    assert_eq!(count(&path, "promise_due"), 1);
}

#[test]
fn a_long_entry_returns_in_one_dm_within_the_limit() {
    let path = fresh_db("long");
    let discord = StandIn::new(true);
    let long_project = "p".repeat(3000);
    let long_task = "t".repeat(3000);
    let rt = runtime();
    rt.block_on(async {
        let clock = TestClock::new(at("2026-12-19T03:00:00Z"));
        let bot = start_bot(&path, discord.clone(), clock.clone());
        let screen = Screen::new(&[(9, &long_project, &long_task)]);
        let dm = announce(&bot, &discord, &path, &screen).await;
        let hour = button(&dm, Text::LaterHourLabel);
        bot.handle(press(902, &hour)).await.unwrap();
        let looper = bot.clone();
        tokio::spawn(async move { looper.promise_loop().await });

        sleep_until(&clock, at("2026-12-19T04:00:30Z")).await;
        until("the entry returns", || !discord.returns_of(9).is_empty()).await;
        let returned = discord.returns_of(9);
        assert_eq!(returned.len(), 1);
        assert!(
            returned[0].text.chars().count() <= 2000,
            "{} characters",
            returned[0].text.chars().count()
        );
        assert_put_off_buttons(&returned[0]);
    });
    rt.shutdown_background();
}
