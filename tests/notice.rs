//! kureha#95: at the list times the program hands the partner rows it chose, and the partner may
//! return a notice that names the rows it rests on. A notice naming a row it was not handed, or
//! one no longer current, is dropped and counted; the kept ones go out batched as one notice,
//! within the day's cap of non-urgent notices, with a "useful" and a "not needed" button. The
//! press is recorded and the buttons are gone once pressed.
//!
//! The bot runs on a runtime with tokio's paused time, and its wall clock is a stand-in that
//! moves with it. The person's zone is UTC+9.

use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::Error;
use kureha::bot::{Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Log};
use kureha::bot::{Model, ModelError, Outgoing, Source};
use kureha::store::{self, EventLog};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;

/// A Discord that keeps every send, edit and followup.
struct StandIn {
    sent: Mutex<Vec<(u64, Outgoing)>>,
    edits: Mutex<Vec<(u64, u64, Outgoing)>>,
    replies: Mutex<Vec<Outgoing>>,
}

impl StandIn {
    fn new() -> Arc<Self> {
        Arc::new(StandIn {
            sent: Mutex::new(Vec::new()),
            edits: Mutex::new(Vec::new()),
            replies: Mutex::new(Vec::new()),
        })
    }
    fn sent(&self) -> Vec<(u64, Outgoing)> {
        self.sent.lock().unwrap().clone()
    }
    fn edits(&self) -> Vec<(u64, u64, Outgoing)> {
        self.edits.lock().unwrap().clone()
    }
    fn replies(&self) -> Vec<Outgoing> {
        self.replies.lock().unwrap().clone()
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push((channel, msg));
        Ok(())
    }
    async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        let mut sent = self.sent.lock().unwrap();
        sent.push((channel, msg));
        Ok(Some(500 + sent.len() as u64))
    }
    async fn edit(&self, channel: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        self.edits.lock().unwrap().push((channel, id, msg));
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
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg);
        Ok(())
    }
}

/// A change of the screen to (id, project, task) entries.
type Change = (Arc<Screen>, Vec<(i64, &'static str, &'static str)>);

/// A model that gives the scripted answer and keeps each prompt it was asked. Its call can
/// change the screen, as the world does while the partner thinks.
struct Partner {
    answer: Mutex<String>,
    prompts: Mutex<Vec<String>>,
    after: Mutex<Option<Change>>,
}

impl Partner {
    fn new(answer: &str) -> Arc<Self> {
        Arc::new(Partner {
            answer: Mutex::new(answer.to_string()),
            prompts: Mutex::new(Vec::new()),
            after: Mutex::new(None),
        })
    }
    fn set(&self, answer: &str) {
        *self.answer.lock().unwrap() = answer.to_string();
    }
    fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }
}

struct Handle(Arc<Partner>);

impl Model for Handle {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.0.prompts.lock().unwrap().push(prompt);
        if let Some((screen, entries)) = self.0.after.lock().unwrap().take() {
            screen.set(&entries);
        }
        Ok(self.0.answer.lock().unwrap().clone())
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
                    r#"{{"id": {id}, "version": "v{id}", "task_id": "{task}", "project": "{project}", "age_s": 60, "recommended_answer": "yes"}}"#
                )
            })
            .collect();
        *self.0.lock().unwrap() = format!(
            r#"{{"interface": 3, "model": {{"answers": {{"entries": [{}]}}}}}}"#,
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
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("notice-{name}.db"));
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

/// The answer of a partner whose one notice rests on `ids`.
fn notice_on(ids: &[i64]) -> String {
    format!(
        r#"[{{"decide": "Answer the question of r1", "why_now": "It blocks two others.", "observation_ids": {ids:?}}}]"#
    )
}

/// A bot with the given list times and cap, its notice loop running.
fn start_bot(
    path: &Path,
    discord: &Arc<StandIn>,
    clock: &Arc<TestClock>,
    screen: &Arc<Screen>,
    partner: &Arc<Partner>,
    times: Vec<Time>,
    cap: u32,
) -> Bot<StandIn, Handle> {
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(
        config,
        discord.clone(),
        Handle(partner.clone()),
        Arc::new(Quiet),
        events,
    );
    bot.set_clock(clock.clone());
    bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
    bot.set_list_times(times);
    bot.set_non_urgent_cap(cap);
    let looper = bot.clone();
    let source = screen.clone();
    let db = path.to_path_buf();
    tokio::spawn(async move { looper.notice_loop(source, db).await });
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

fn events_of(path: &Path, kind: &str) -> Vec<store::Event> {
    let conn = store::open(path).unwrap();
    store::events(&conn, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == kind)
        .collect()
}

/// The notices sent to the person.
fn notices(discord: &StandIn) -> Vec<Outgoing> {
    discord
        .sent()
        .into_iter()
        .filter(|(channel, _)| *channel == DM)
        .map(|(_, msg)| msg)
        .collect()
}

fn press(
    bot: &Bot<StandIn, Handle>,
    custom_id: &str,
    interaction: u64,
) -> tokio::task::JoinHandle<()> {
    bot.handle(Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id: interaction,
            token: "t".into(),
        },
        custom_id: custom_id.to_string(),
    })
}

#[test]
fn notice_naming_an_unhanded_row_is_dropped() {
    let path = fresh_db("unhanded");
    let discord = StandIn::new();
    let partner = Partner::new(&notice_on(&[99]));
    let rt = runtime();
    rt.block_on(async {
        let clock = TestClock::new(at(EIGHT));
        let screen = Screen::new(&[(7, "a", "r1-7")]);
        let _bot = start_bot(&path, &discord, &clock, &screen, &partner, vec![hour(9)], 3);
        sleep_until(&clock, at("2026-12-19T00:00:30Z")).await;
        until("the drop is counted", || {
            !events_of(&path, "partner_notice_dropped").is_empty()
        })
        .await;
        // The partner was handed row 7 and no other; it named 99.
        assert_eq!(partner.prompts().len(), 1);
        assert!(
            partner.prompts()[0].contains("\"id\":7"),
            "{:?}",
            partner.prompts()
        );
        let dropped = events_of(&path, "partner_notice_dropped");
        assert_eq!(dropped.len(), 1, "{dropped:?}");
        assert!(dropped[0].detail.contains("99"), "{dropped:?}");
        // Nothing reached the person, and no notice was queued.
        tokio::time::sleep(Duration::from_secs(120)).await;
        assert!(notices(&discord).is_empty(), "{:?}", discord.sent());
        assert!(events_of(&path, "notice_queued").is_empty());
    });
}

#[test]
fn notice_naming_a_row_no_longer_current_is_dropped() {
    let path = fresh_db("not-current");
    let discord = StandIn::new();
    let partner = Partner::new(&notice_on(&[7]));
    // While the partner thinks, row 7 is answered and gone.
    let rt = runtime();
    rt.block_on(async {
        let clock = TestClock::new(at(EIGHT));
        let screen = Screen::new(&[(7, "a", "r1-7"), (8, "a", "r1-8")]);
        *partner.after.lock().unwrap() = Some((screen.clone(), vec![(8, "a", "r1-8")]));
        let _bot = start_bot(&path, &discord, &clock, &screen, &partner, vec![hour(9)], 3);
        sleep_until(&clock, at("2026-12-19T00:00:30Z")).await;
        until("the drop is counted", || {
            !events_of(&path, "partner_notice_dropped").is_empty()
        })
        .await;
        let dropped = events_of(&path, "partner_notice_dropped");
        assert_eq!(dropped.len(), 1, "{dropped:?}");
        tokio::time::sleep(Duration::from_secs(120)).await;
        assert!(notices(&discord).is_empty(), "{:?}", discord.sent());
    });
}

#[test]
fn notice_resting_on_handed_rows_is_sent_with_two_buttons_and_names_them() {
    let path = fresh_db("sent");
    let discord = StandIn::new();
    let partner = Partner::new(&notice_on(&[7]));
    let rt = runtime();
    rt.block_on(async {
        let clock = TestClock::new(at(EIGHT));
        let screen = Screen::new(&[(7, "a", "r1-7")]);
        let _bot = start_bot(&path, &discord, &clock, &screen, &partner, vec![hour(9)], 3);
        sleep_until(&clock, at("2026-12-19T00:00:30Z")).await;
        until("the notice is sent", || !notices(&discord).is_empty()).await;
        let sent = notices(&discord);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(
            sent[0].text.contains("Answer the question of r1"),
            "{sent:?}"
        );
        assert_eq!(sent[0].buttons.len(), 2, "{sent:?}");
        assert_ne!(sent[0].buttons[0].label, sent[0].buttons[1].label);
        // The rows it rests on are written down with the queueing.
        let queued = events_of(&path, "notice_queued");
        assert_eq!(queued.len(), 1, "{queued:?}");
        assert!(queued[0].detail.contains('7'), "{queued:?}");
        assert!(events_of(&path, "partner_notice_dropped").is_empty());
        // The slot is dealt with once.
        tokio::time::sleep(Duration::from_secs(300)).await;
        assert_eq!(partner.prompts().len(), 1);
        assert_eq!(notices(&discord).len(), 1);
    });
}

#[test]
fn notices_stay_within_the_days_cap() {
    let path = fresh_db("cap");
    let discord = StandIn::new();
    let partner = Partner::new(&notice_on(&[7]));
    let rt = runtime();
    rt.block_on(async {
        let clock = TestClock::new(at(EIGHT));
        let screen = Screen::new(&[(7, "a", "r1-7")]);
        let _bot = start_bot(
            &path,
            &discord,
            &clock,
            &screen,
            &partner,
            vec![hour(9), hour(10)],
            1,
        );
        sleep_until(&clock, at("2026-12-19T00:00:30Z")).await;
        until("the first notice is sent", || notices(&discord).len() == 1).await;
        // 10:00: the cap of one is used up; nothing more is sent, and it is a `capped` event.
        sleep_until(&clock, at("2026-12-19T01:00:30Z")).await;
        until("the second is capped", || {
            !events_of(&path, "capped").is_empty()
        })
        .await;
        tokio::time::sleep(Duration::from_secs(120)).await;
        assert_eq!(notices(&discord).len(), 1, "{:?}", discord.sent());
        assert_eq!(events_of(&path, "capped").len(), 1);
        // The capped slot did not spend a model call.
        assert_eq!(partner.prompts().len(), 1);
    });
}

#[test]
fn a_press_is_recorded_once_and_the_buttons_are_gone() {
    let path = fresh_db("press");
    let discord = StandIn::new();
    let partner = Partner::new(&notice_on(&[7]));
    let rt = runtime();
    rt.block_on(async {
        let clock = TestClock::new(at(EIGHT));
        let screen = Screen::new(&[(7, "a", "r1-7")]);
        let bot = start_bot(&path, &discord, &clock, &screen, &partner, vec![hour(9)], 3);
        sleep_until(&clock, at("2026-12-19T00:00:30Z")).await;
        until("the notice is sent", || !notices(&discord).is_empty()).await;
        let sent = notices(&discord).remove(0);
        // The sender keeps the message id once Discord took the notice.
        until("the message is kept", || {
            let conn = store::open(&path).unwrap();
            conn.query_row("SELECT COUNT(*) FROM notice_message", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
                == 1
        })
        .await;

        press(&bot, &sent.buttons[0].custom_id, 11).await.unwrap();
        let recorded = events_of(&path, "partner_notice_feedback");
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        assert!(recorded[0].detail.contains("useful"), "{recorded:?}");
        // The message is edited to the same text with no buttons.
        let edits = discord.edits();
        assert_eq!(edits.len(), 1, "{edits:?}");
        assert_eq!(edits[0].2.text, sent.text);
        assert!(edits[0].2.buttons.is_empty());
        assert_eq!(discord.replies().len(), 1);

        // A second press, of either button, writes nothing more.
        press(&bot, &sent.buttons[1].custom_id, 12).await.unwrap();
        assert_eq!(events_of(&path, "partner_notice_feedback").len(), 1);
        assert_eq!(discord.edits().len(), 1);
        assert_eq!(discord.replies().len(), 2);
        assert_ne!(discord.replies()[0].text, discord.replies()[1].text);
    });
}

#[test]
fn a_not_needed_press_is_recorded_as_such() {
    let path = fresh_db("not-needed");
    let discord = StandIn::new();
    let partner = Partner::new(&notice_on(&[7]));
    let rt = runtime();
    rt.block_on(async {
        let clock = TestClock::new(at(EIGHT));
        let screen = Screen::new(&[(7, "a", "r1-7")]);
        let bot = start_bot(&path, &discord, &clock, &screen, &partner, vec![hour(9)], 3);
        sleep_until(&clock, at("2026-12-19T00:00:30Z")).await;
        until("the notice is sent", || !notices(&discord).is_empty()).await;
        let sent = notices(&discord).remove(0);
        until("the message is kept", || {
            let conn = store::open(&path).unwrap();
            conn.query_row("SELECT COUNT(*) FROM notice_message", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
                == 1
        })
        .await;
        press(&bot, &sent.buttons[1].custom_id, 13).await.unwrap();
        let recorded = events_of(&path, "partner_notice_feedback");
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        assert!(recorded[0].detail.contains("not_needed"), "{recorded:?}");
    });
}

#[test]
fn an_answer_that_is_not_a_notice_is_dropped_and_counted() {
    let path = fresh_db("unreadable");
    let discord = StandIn::new();
    let partner = Partner::new("I think row 7 matters.");
    let rt = runtime();
    rt.block_on(async {
        let clock = TestClock::new(at(EIGHT));
        let screen = Screen::new(&[(7, "a", "r1-7")]);
        let _bot = start_bot(&path, &discord, &clock, &screen, &partner, vec![hour(9)], 3);
        sleep_until(&clock, at("2026-12-19T00:00:30Z")).await;
        until("the drop is counted", || {
            !events_of(&path, "partner_notice_dropped").is_empty()
        })
        .await;
        partner.set("[]");
        tokio::time::sleep(Duration::from_secs(120)).await;
        assert!(notices(&discord).is_empty(), "{:?}", discord.sent());
        assert_eq!(partner.prompts().len(), 1);
    });
}
