//! kureha#375: a reminder that was told is open until the person says it is done. Its DM offers "done"
//! and three times to be told again; an open one stands in the morning list, with nothing connected
//! too.
//!
//! Driven through `Bot::handle`, `Bot::promise_loop`, `Bot::morning_loop`, the record and the
//! program's `forget`, with a Discord stand-in. No makiba, no network; every text is made up. The
//! person's zone is UTC+9, the start Saturday 2026-12-26 at 10:00, and the one list time 9:00.

use jiff::Timestamp;
use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use kureha::Error;
use kureha::bot::config::TimeWords;
use kureha::bot::{
    Bot, Button, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log,
    Model, ModelError, Outgoing, Source,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
/// How many migrations the version before had.
const BEFORE: i64 = 27;

/// A plain request, told at 15:00 of the first day.
const REQUEST: &str = "15:00に、振り込みのこと言って";
const OTHER: &str = "16:00に、電話のこと言って";
const BODY: &str = "振り込み";

const DONE: &str = "済んだ";
const HOUR: &str = "あとで：1時間後";
const EVENING: &str = "あとで：今日の夕方 17:00";
const MORNING: &str = "あとで：明日の朝 9:00";

/// What marks the DM of a reminder's time, its receipt and the list's part.
const DUE: &str = "のお知らせです。";
const RECEIPT: &str = "覚えました ・ お知らせ";
const OPEN: &str = "🔔 済んでいないお知らせ";
/// What a resume says of the DMs that go all the same.
const EXCEPT: &str = "頼まれていたお知らせとその確認";
const LATE: &str = "遅れてのお知らせです";

const IS_DONE: &str = "⚪ 済みにしました。朝の一覧にも、もう出しません。";
const WAS_DONE: &str = "⚪ もう済みにしてあります。";
const TAKEN: &str = "⚪ この操作は、もう受け取っています。";
const OVER: &str =
    "🟡 今日の夕方（17:00）は、もう過ぎています。何も変えていません。ほかの時間を選んでください。";
const TOO_LATE: &str = "⚪ このお知らせは、もう時刻になりました。取り消せません。";
const UNKNOWN: &str = "⚪ このボタンのお知らせは、kureha の記録にありません。";
const UNWRITTEN: &str =
    "🔴 記録に書けなかったため、何も変えていません。詳細は kureha のログにあります。";

// ---- the stand-ins

#[derive(Debug, Clone)]
struct Shown {
    text: String,
    buttons: Vec<Button>,
    /// The layout, as JSON; empty for a plain one.
    laid: String,
}

#[derive(Default)]
struct StandIn {
    /// The DMs Discord took, in order.
    sent: Mutex<Vec<Shown>>,
    /// The answers to presses.
    replies: Mutex<Vec<String>>,
    /// The next send with these words waits for `release`.
    hold: Mutex<Option<&'static str>>,
    release: tokio::sync::Notify,
    /// Discord takes the next send with these words, but its answer is lost.
    lose: Mutex<Option<&'static str>>,
}

fn take_if(words: &Mutex<Option<&'static str>>, text: &str) -> bool {
    let mut words = words.lock().unwrap();
    let there = words.is_some_and(|w| text.contains(w));
    if there {
        *words = None;
    }
    there
}

impl StandIn {
    async fn keep(&self, msg: Outgoing, laid: String) -> Result<Option<u64>, String> {
        if take_if(&self.hold, &msg.text) {
            self.release.notified().await;
        }
        let lost = take_if(&self.lose, &msg.text);
        let mut sent = self.sent.lock().unwrap();
        sent.push(Shown {
            text: msg.text,
            buttons: msg.buttons,
            laid,
        });
        match lost {
            true => Err("no answer".to_string()),
            false => Ok(Some(sent.len() as u64)),
        }
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.send_note(channel, msg).await.map(|_| ())
    }
    async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        assert_eq!(channel, DM);
        self.keep(msg, String::new()).await
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(|_| ())
    }
    async fn send_laid_note(&self, channel: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        assert_eq!(channel, DM);
        let laid = msg.components.to_string();
        self.keep(msg.plain, laid).await.map_err(LaidError::Failed)
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
}

struct Answers;
impl Model for Answers {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok("an answer".to_string())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// The wall clock: runs with tokio's, and is moved by [`Wall::set`].
struct Wall(Mutex<(Timestamp, tokio::time::Instant)>);

impl Wall {
    fn set(&self, local: &str) {
        *self.0.lock().unwrap() = (at(local), tokio::time::Instant::now());
    }
}

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        let (base, start) = *self.0.lock().unwrap();
        let elapsed = jiff::SignedDuration::try_from(start.elapsed()).unwrap();
        base.checked_add(elapsed).unwrap()
    }
}

type Meanwhile = Box<dyn FnOnce() + Send>;

/// makiba's screen; `None` cannot be read.
struct Screen {
    text: Option<String>,
    /// Done once, while the first read is under way.
    meanwhile: Mutex<Option<Meanwhile>>,
}

impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        if let Some(act) = self.meanwhile.lock().unwrap().take() {
            act();
        }
        let gone = || Error::Command("no such program".to_string());
        self.text.clone().ok_or_else(gone)
    }
}

fn screen(text: Option<String>) -> Arc<Screen> {
    Arc::new(Screen {
        text,
        meanwhile: Mutex::new(None),
    })
}

fn empty() -> String {
    r#"{"interface": 3, "model": {}}"#.to_string()
}

fn with_entry() -> String {
    let entry = serde_json::json!({"id": 7, "version": "v7", "task_id": "r1-7", "project": "a",
        "age_s": 60, "recommended_answer": "yes"});
    let model = serde_json::json!({"answers": {"entries": [entry]}});
    serde_json::json!({"interface": 3, "model": model}).to_string()
}

// ---- the rig

fn hours(n: i8) -> TimeZone {
    TimeZone::fixed(tz::offset(n))
}

fn zone() -> TimeZone {
    hours(9)
}

/// A clock time in the person's zone.
fn at(local: &str) -> Timestamp {
    zone().to_timestamp(local.parse().unwrap()).unwrap()
}

fn fresh_db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("reminder-open-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

/// A running bot. Its loops run only once they are started.
struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    wall: Arc<Wall>,
    bot: Bot<StandIn, Answers>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        for task in self.tasks.lock().unwrap().iter() {
            task.abort();
        }
    }
}

/// A bot with no loop on the record at `path`, at the local time `now`, with nothing connected.
fn still(path: PathBuf, now: &str) -> Rig {
    let discord = Arc::new(StandIn::default());
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), Answers, Arc::new(Quiet), events);
    let wall = Arc::new(Wall(Mutex::new((at(now), tokio::time::Instant::now()))));
    bot.set_clock(wall.clone());
    bot.set_time_zone(zone());
    bot.set_makiba_connected(false);
    bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    Rig {
        path,
        discord,
        wall,
        bot,
        tasks: Mutex::default(),
    }
}

/// The same with its promise loop.
fn rig_on(path: PathBuf, now: &str) -> Rig {
    let r = still(path, now);
    r.start_promises();
    r
}

/// A bot whose reminder of [`REQUEST`] was told at 15:00 of the first day.
async fn told(name: &str) -> Rig {
    let r = rig_on(fresh_db(name), "2026-12-26T10:00");
    r.remembered(REQUEST).await;
    r.come_to("2026-12-26T15:00").await;
    assert_eq!(r.taken(DUE), 1, "{:#?}", r.texts());
    let shown = r.sent().pop().unwrap();
    assert_eq!(labels(&shown), [DONE, HOUR, EVENING, MORNING], "{name}");
    r
}

/// Lets `secs` of the paused clock pass, a step at a time; after each step the blocking pool gets a
/// real moment.
async fn settle(secs: u64) {
    let step = if secs > 20 { 5 } else { 1 };
    let mut left = secs;
    while left > 0 {
        let now = left.min(step);
        tokio::time::sleep(Duration::from_secs(now)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2))).await;
        left -= now;
    }
}

/// An interaction id greater than all before it, and than those the cases choose themselves.
fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(10_000);
    NEXT.fetch_add(1, Ordering::SeqCst)
}

impl Rig {
    fn start_promises(&self) {
        let bot = self.bot.clone();
        let task = tokio::spawn(async move { bot.promise_loop().await });
        self.tasks.lock().unwrap().push(task);
    }

    fn start_lists(&self, source: &Arc<Screen>) {
        let (bot, source) = (self.bot.clone(), source.clone());
        let task = tokio::spawn(async move { bot.morning_loop(source).await });
        self.tasks.lock().unwrap().push(task);
    }

    /// The morning loop with nothing connected.
    fn start_own_lists(&self) {
        self.start_lists(&screen(None));
    }

    async fn say(&self, text: &str) {
        let message = Incoming::Message {
            channel: DM,
            guild: None,
            author: PERSON,
            text: text.into(),
        };
        self.bot.handle(message).await.unwrap();
        settle(3).await;
    }

    async fn remembered(&self, text: &str) {
        let before = self.taken(RECEIPT);
        self.say(text).await;
        assert_eq!(self.taken(RECEIPT), before + 1, "{:#?}", self.texts());
    }

    fn sent(&self) -> Vec<Shown> {
        self.discord.sent.lock().unwrap().clone()
    }

    fn texts(&self) -> Vec<String> {
        self.sent().into_iter().map(|s| s.text).collect()
    }

    /// How many DMs Discord took with `words`.
    fn taken(&self, words: &str) -> usize {
        self.texts().iter().filter(|t| t.contains(words)).count()
    }

    /// The newest DM that tells a reminder.
    fn due(&self) -> Shown {
        let sent = self.sent();
        let due = sent.into_iter().rev().find(|s| s.text.contains(DUE));
        due.expect("no reminder was told")
    }

    /// The morning lists that name an open reminder.
    fn lists(&self) -> Vec<Shown> {
        let sent = self.sent().into_iter();
        sent.filter(|s| s.text.contains(OPEN)).collect()
    }

    /// The button called `label` of the newest DM that has it.
    fn button(&self, label: &str) -> Button {
        let sent = self.sent();
        let mut all = sent.iter().rev().flat_map(|s| &s.buttons);
        let found = all.find(|b| b.label == label).cloned();
        found.unwrap_or_else(|| panic!("no button {label}: {sent:#?}"))
    }

    /// Presses `button` as the interaction `id`, and returns what is answered.
    async fn press_as(&self, id: u64, button: &Button) -> String {
        let press = Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id,
                token: format!("t{id}"),
            },
            custom_id: button.custom_id.clone(),
        };
        self.bot.handle(press).await.unwrap();
        settle(3).await;
        let replies = self.discord.replies.lock().unwrap();
        replies.last().cloned().unwrap_or_default()
    }

    async fn press(&self, button: &Button) -> String {
        self.press_as(next_id(), button).await
    }

    async fn press_label(&self, label: &str) -> String {
        self.press(&self.button(label)).await
    }

    fn states(&self) -> Vec<String> {
        let conn = Connection::open(&self.path).unwrap();
        let mut stmt = conn
            .prepare("SELECT state FROM reminder ORDER BY id")
            .unwrap();
        let states = stmt.query_map([], |r| r.get(0)).unwrap();
        states.map(Result::unwrap).collect()
    }

    fn sql(&self, sql: &str) {
        let conn = store::open(&self.path).unwrap();
        conn.execute_batch(sql).unwrap();
    }

    /// Moves the wall clock, and lets the loops wake.
    async fn come_to(&self, local: &str) {
        self.wall.set(local);
        settle(61).await;
    }

    /// How many notices of that day count to the day's cap.
    fn counted(&self, day: &str, next: &str) -> u32 {
        let day = store::DayCap {
            from: at(&format!("{day}T00:00")),
            to: at(&format!("{next}T00:00")),
            limit: 9,
        };
        store::non_urgent_count(&store::open(&self.path).unwrap(), day).unwrap()
    }
}

fn labels(shown: &Shown) -> Vec<&str> {
    shown.buttons.iter().map(|b| b.label.as_str()).collect()
}

/// The words of a DM that tells one, of the first day.
fn words(body: &str, at: &str) -> String {
    format!("-# 🔔 お知らせの時刻です\n## {body}\n12月26日（土）に頼まれた、{at} のお知らせです。")
}

fn words_late(body: &str, at: &str) -> String {
    format!(
        "-# 🔔 {LATE}\n## {body}\n12月26日（土）に頼まれた、{at} のお知らせです。\nその時刻にお届けできませんでした。"
    )
}

fn again(at: &str) -> String {
    format!("🔵 {at} に、もう一度お知らせします。")
}

/// Where the record holds `words`: every column of every table.
fn holding(path: &Path, words: &str) -> Vec<String> {
    let conn = Connection::open(path).unwrap();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut found = Vec::new();
    for table in tables {
        let mut stmt = conn.prepare(&format!("SELECT * FROM {table}")).unwrap();
        let names: Vec<String> = stmt.column_names().map(|n| n.to_string()).collect();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for (i, name) in names.iter().enumerate() {
                let value: rusqlite::types::Value = row.get(i).unwrap();
                if matches!(&value, rusqlite::types::Value::Text(t) if t.contains(words)) {
                    found.push(format!("{table}.{name}"));
                }
            }
        }
    }
    found
}

// ---- 1. the DM

#[tokio::test(start_paused = true)]
async fn the_dm_of_a_reminder_offers_done_and_later() {
    let r = told("buttons").await;
    let shown = r.due();
    assert_eq!(shown.text, words(BODY, "12月26日（土）15:00"));
    for button in &shown.buttons {
        assert!(shown.laid.contains(&button.custom_id), "{}", shown.laid);
        assert!(button.custom_id.len() <= 100, "{}", button.custom_id);
    }
    // The evening of one told in the evening is over.
    let r = rig_on(fresh_db("buttons-evening"), "2026-12-26T10:00");
    r.remembered("17:00に、振り込みのこと言って").await;
    r.come_to("2026-12-26T17:00").await;
    assert_eq!(labels(&r.due()), [DONE, HOUR, MORNING]);
}

#[tokio::test(start_paused = true)]
async fn a_button_does_what_it_shows_also_after_the_settings_changed() {
    let r = told("settings").await;
    let morning = r.button(MORNING);
    r.bot.set_time_words(TimeWords {
        morning: Time::constant(7, 5, 0, 0),
        evening: Time::constant(19, 30, 0, 0),
        ..TimeWords::default()
    });
    assert_eq!(r.press_label(EVENING).await, again("12月26日（土）17:00"));
    r.come_to("2026-12-26T17:00").await;
    assert_eq!(r.taken(DUE), 2);
    let new = [
        DONE,
        HOUR,
        "あとで：今日の夕方 19:30",
        "あとで：明日の朝 7:05",
    ];
    assert_eq!(labels(&r.due()), new);
    assert_eq!(r.press(&morning).await, again("12月27日（日）9:00"));
    let next = r.button("あとで：明日の朝 7:05");
    assert_eq!(r.press(&next).await, again("12月27日（日）7:05"));
}

// ---- 2. done

#[tokio::test(start_paused = true)]
async fn a_done_one_is_told_no_more_and_is_in_no_list() {
    let r = told("done").await;
    r.start_own_lists();
    let later = r.button(HOUR);
    assert_eq!(r.press_label(DONE).await, IS_DONE);
    assert_eq!(r.press_label(DONE).await, WAS_DONE);
    assert_eq!(r.states(), ["done"]);
    let sent = r.sent().len();
    r.come_to("2026-12-26T17:00").await;
    r.come_to("2026-12-27T09:00").await;
    assert_eq!(r.sent().len(), sent, "{:#?}", r.texts());
    // A time brings it back.
    assert_eq!(r.press(&later).await, again("12月27日（日）10:01"));
    r.come_to("2026-12-27T10:02").await;
    assert_eq!(r.taken(DUE), 2);
    // One that was put off can be done before its new time.
    r.press_label(HOUR).await;
    assert_eq!(r.press_label(DONE).await, IS_DONE);
    r.come_to("2026-12-27T12:00").await;
    r.come_to("2026-12-28T09:00").await;
    assert_eq!(r.taken(DUE), 2);
    assert_eq!(r.lists().len(), 0);
}

/// Discord took the DM and its answer was lost: a press takes back the second one.
#[tokio::test(start_paused = true)]
async fn a_press_takes_back_a_dm_that_waits_for_a_retry() {
    for (label, state) in [(DONE, "done"), (MORNING, "later")] {
        let r = rig_on(fresh_db(&format!("retry-{state}")), "2026-12-26T10:00");
        r.remembered(REQUEST).await;
        *r.discord.lose.lock().unwrap() = Some(DUE);
        r.wall.set("2026-12-26T15:00");
        for _ in 0..70 {
            if r.taken(DUE) > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        assert_eq!(r.taken(DUE), 1);
        r.press_label(label).await;
        settle(200).await;
        assert_eq!(r.taken(DUE), 1, "{state}: {:#?}", r.texts());
        assert_eq!(r.states(), [state]);
    }
}

// ---- 3. later

#[tokio::test(start_paused = true)]
async fn each_time_tells_it_once_more_then() {
    for (n, (label, shown, before, then)) in [
        (
            HOUR,
            "12月26日（土）16:10",
            "2026-12-26T16:08",
            "2026-12-26T16:10",
        ),
        (
            EVENING,
            "12月26日（土）17:00",
            "2026-12-26T16:58",
            "2026-12-26T17:00",
        ),
        (
            MORNING,
            "12月27日（日）9:00",
            "2026-12-27T08:58",
            "2026-12-27T09:00",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let r = told(&format!("later-{n}")).await;
        r.wall.set("2026-12-26T15:10");
        assert_eq!(r.press_label(label).await, again(shown));
        assert_eq!(r.states(), ["later"]);
        r.come_to(before).await;
        assert_eq!(r.taken(DUE), 1, "{label}: too early");
        r.come_to(then).await;
        settle(130).await;
        assert_eq!(r.taken(DUE), 2, "{label}: {:#?}", r.texts());
        assert_eq!(r.due().text, words(BODY, shown));
        assert_eq!(r.states(), ["told"]);
        assert_eq!(r.taken(RECEIPT), 1, "{label}: no second receipt");
    }
}

/// Five minutes after its time it is a late one.
#[tokio::test(start_paused = true)]
async fn a_new_time_that_passed_meanwhile_is_told_after_a_stop_and_a_restart() {
    let time = "12月26日（土）16:10";
    for (now, text) in [
        ("2026-12-26T16:12", words(BODY, time)),
        ("2026-12-26T16:20", words_late(BODY, time)),
    ] {
        for restart in [false, true] {
            let case = format!("{} {restart}", now.replace(':', ""));
            let r = told(&format!("meanwhile-{case}")).await;
            r.wall.set("2026-12-26T15:10");
            r.press_label(HOUR).await;
            let r = if restart {
                let path = r.path.clone();
                drop(r);
                rig_on(path, now)
            } else {
                r.say("stop").await;
                r.come_to(now).await;
                assert_eq!(r.taken(DUE), 1, "nothing goes while the gate is closed");
                r.say("resume").await;
                assert_eq!(r.taken(EXCEPT), 1, "{:#?}", r.texts());
                r
            };
            settle(61).await;
            assert_eq!(r.due().text, text, "{case}");
            assert_eq!(r.taken(&text), 1, "{case}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_evening_that_is_over_changes_nothing() {
    let r = told("over").await;
    r.wall.set("2026-12-26T17:30");
    assert_eq!(r.press_label(EVENING).await, OVER);
    assert_eq!(r.states(), ["told"]);
    r.come_to("2026-12-27T17:00").await;
    assert_eq!(r.taken(DUE), 1);
}

/// 17:00 two hours further east is the instant at which it was told the first time.
#[tokio::test(start_paused = true)]
async fn a_new_time_on_an_instant_that_was_told_is_told() {
    let r = told("same-instant").await;
    assert_eq!(r.press_label(EVENING).await, again("12月26日（土）17:00"));
    r.bot.set_time_zone(hours(11));
    settle(130).await;
    assert_eq!(r.taken(DUE), 2, "{:#?}", r.texts());
    assert_eq!(r.due().text, words_late(BODY, "12月26日（土）17:00"));
}

/// The zone changes and nothing has woken the loop since.
#[tokio::test(start_paused = true)]
async fn a_put_off_one_keeps_its_clock_time_before_the_first_wake() {
    // The words of a resume.
    let r = told("zone-resume").await;
    r.press_label(EVENING).await;
    r.say("stop").await;
    r.bot.set_time_zone(hours(10));
    r.come_to("2026-12-26T16:30").await;
    r.say("resume").await;
    assert_eq!(r.taken(EXCEPT), 1, "{:#?}", r.texts());

    // The same request.
    let r = told("zone-same").await;
    r.press_label(EVENING).await;
    r.bot.set_time_zone(hours(10));
    r.say("17:00に、振り込みのこと言って").await;
    let there = "同じお知らせを、もう覚えています：12月26日（土）17:00";
    assert_eq!(r.taken(there), 1, "{:#?}", r.texts());
    assert_eq!(r.taken(RECEIPT), 1);

    // An old card's button.
    let r = rig_on(fresh_db("zone-card"), "2026-12-26T10:00");
    r.say("夕方に、振り込みのこと言って").await;
    let take = r.button("12月26日（土）17:00 に知らせる");
    r.press(&take).await;
    r.come_to("2026-12-26T17:00").await;
    r.press_label(MORNING).await;
    r.wall.set("2026-12-27T07:00");
    r.bot.set_time_zone(hours(12));
    let past = "🟡 この時刻はもう過ぎています。覚えていません。";
    assert_eq!(r.press(&take).await, past);
}

// ---- 4. the last press holds

#[tokio::test(start_paused = true)]
async fn the_last_press_holds_in_whatever_order_they_come() {
    // The later press was "done".
    let r = told("order-done").await;
    let (done, hour) = (r.button(DONE), r.button(HOUR));
    r.wall.set("2026-12-26T15:10");
    assert_eq!(r.press_as(900, &done).await, IS_DONE);
    assert_eq!(r.press_as(800, &hour).await, WAS_DONE);
    assert_eq!(r.press_as(900, &done).await, WAS_DONE);
    assert_eq!(r.states(), ["done"]);
    // A later one yet, and those before it delivered again.
    r.wall.set("2026-12-26T15:20");
    let then = again("12月26日（土）16:20");
    assert_eq!(r.press_as(1000, &hour).await, then);
    r.wall.set("2026-12-26T15:40");
    assert_eq!(r.press_as(900, &done).await, then);
    assert_eq!(r.press_as(1000, &hour).await, then);
    assert_eq!(r.states(), ["later"]);
    r.come_to("2026-12-26T16:20").await;
    assert_eq!(r.taken(DUE), 2);
    // Told again meanwhile: the old press does not put it off once more.
    assert_eq!(r.press_as(1000, &hour).await, TAKEN);
    assert_eq!(r.press_as(900, &done).await, TAKEN);
    assert_eq!(r.states(), ["told"]);
}

#[tokio::test(start_paused = true)]
async fn a_refused_evening_delivered_again_after_midnight_is_still_refused() {
    let r = told("midnight").await;
    let evening = r.button(EVENING);
    r.wall.set("2026-12-26T17:30");
    assert_eq!(r.press_as(900, &evening).await, OVER);
    r.wall.set("2026-12-27T00:30");
    assert_eq!(r.press_as(900, &evening).await, TAKEN);
    assert_eq!(r.states(), ["told"]);
}

// ---- 5. the buttons of older DMs

#[tokio::test(start_paused = true)]
async fn the_receipt_and_the_card_change_nothing_any_more() {
    let r = told("receipt").await;
    let cancel = r.button("取り消す");
    r.press_label(MORNING).await;
    assert_eq!(r.press(&cancel).await, TOO_LATE);
    assert_eq!(r.states(), ["later"]);
    r.press_label(DONE).await;
    assert_eq!(r.press(&cancel).await, TOO_LATE);
    assert_eq!(r.states(), ["done"]);

    let r = rig_on(fresh_db("card"), "2026-12-26T10:00");
    r.say("夕方に、振り込みのこと言って").await;
    let (take, no) = (
        r.button("12月26日（土）17:00 に知らせる"),
        r.button("やめる"),
    );
    r.press(&take).await;
    r.come_to("2026-12-26T17:00").await;
    assert_eq!(r.taken(DUE), 1);
    r.press_label(MORNING).await;
    for old in [&take, &no] {
        let there = "🔵 もう覚えています：12月27日（日）9:00";
        assert_eq!(r.press(old).await, there);
    }
    assert_eq!(r.states(), ["later"]);
    // Done before the time it was put off to.
    r.press_label(DONE).await;
    for old in [&take, &no] {
        assert_eq!(r.press(old).await, WAS_DONE);
    }
    assert_eq!(r.states(), ["done"]);
}

// ---- 6. the morning list

#[tokio::test(start_paused = true)]
async fn an_open_one_stands_in_the_list_each_day_with_nothing_connected() {
    let r = told("list").await;
    r.start_own_lists();
    r.remembered(OTHER).await;
    r.come_to("2026-12-26T16:00").await;
    for (n, day) in ["2026-12-27", "2026-12-28"].into_iter().enumerate() {
        r.come_to(&format!("{day}T08:55")).await;
        assert_eq!(r.lists().len(), n, "before the list time");
        r.come_to(&format!("{day}T09:00")).await;
        settle(130).await;
        let lists = r.lists();
        assert_eq!(lists.len(), n + 1, "{:#?}", r.texts());
        let list = lists.last().unwrap();
        assert_eq!(list.buttons, []);
        for shown in [&list.text, &list.laid] {
            for part in [
                "🔔 済んでいないお知らせ 2件",
                BODY,
                "12月26日（土）15:00 のお知らせ",
                "電話",
                "12月26日（土）16:00 のお知らせ",
            ] {
                assert!(shown.contains(part), "{part}: {shown}");
            }
        }
        let about = "済んだら、そのお知らせの DM で「済んだ」を押してください。";
        assert!(list.laid.contains(about), "{}", list.laid);
    }
}

#[tokio::test(start_paused = true)]
async fn it_is_listed_when_makiba_cannot_be_read_and_beside_its_entries() {
    let r = told("unreadable").await;
    r.bot.set_makiba_connected(true);
    r.start_lists(&screen(None));
    r.come_to("2026-12-27T09:00").await;
    assert_eq!(r.lists().len(), 1, "{:#?}", r.texts());

    let r = told("entry").await;
    let mut conn = store::open(&r.path).unwrap();
    store::import(&mut conn, &with_entry(), at("2026-12-26T09:00")).unwrap();
    r.bot.set_makiba_connected(true);
    r.start_lists(&screen(Some(with_entry())));
    r.come_to("2026-12-27T09:00").await;
    let lists = r.lists();
    assert_eq!(lists.len(), 1, "{:#?}", r.texts());
    assert!(lists[0].text.contains("r1-7"), "{}", lists[0].text);
    let laid = &lists[0].laid;
    let place = |words: &str| laid.find(words).unwrap_or_else(|| panic!("{laid}"));
    assert!(place(OPEN) < place("#7 "), "{laid}");
    let put_off = labels(&lists[0]);
    assert!(put_off.iter().any(|l| l.contains("1時間後")), "{put_off:?}");
}

#[tokio::test(start_paused = true)]
async fn one_put_off_is_listed_with_its_new_time() {
    let r = told("list-later").await;
    r.start_own_lists();
    r.wall.set("2026-12-27T08:30");
    assert_eq!(r.press_label(HOUR).await, again("12月27日（日）9:30"));
    r.come_to("2026-12-27T09:00").await;
    let lists = r.lists();
    assert_eq!(lists.len(), 1, "{:#?}", r.texts());
    let row = "12月27日（日）9:30 に、もう一度お知らせします";
    assert!(lists[0].text.contains(row), "{}", lists[0].text);
    r.come_to("2026-12-27T09:30").await;
    assert_eq!(r.taken(DUE), 2);
    assert_eq!(r.lists().len(), 1);
}

/// The DM of the list time itself says it already, whichever loop comes first.
#[tokio::test(start_paused = true)]
async fn one_told_at_the_list_time_is_listed_the_next_day() {
    for lists_first in [false, true] {
        // The clock comes to 9:00, or kureha starts after it, or a new zone puts it into the past.
        for case in ["clock", "start", "zone"] {
            let name = format!("same-minute-{case}-{lists_first}");
            let r = told(&name).await;
            assert_eq!(r.press_label(MORNING).await, again("12月27日（日）9:00"));
            let path = r.path.clone();
            drop(r);
            let now = match case {
                "clock" => "2026-12-27T09:00",
                "start" => "2026-12-27T11:00",
                // 10:30 there.
                _ => "2026-12-27T08:30",
            };
            let r = still(path, now);
            if case == "zone" {
                r.bot.set_time_zone(hours(11));
            }
            if lists_first {
                r.start_own_lists();
                settle(3).await;
                r.start_promises();
            } else {
                r.start_promises();
                settle(3).await;
                r.start_own_lists();
            }
            settle(130).await;
            assert_eq!(r.taken(DUE), 1, "{name}: {:#?}", r.texts());
            assert_eq!(r.lists().len(), 0, "{name}: {:#?}", r.texts());
            r.come_to("2026-12-28T09:00").await;
            assert_eq!(r.lists().len(), 1, "{name}: {:#?}", r.texts());
        }
    }
}

/// What changes while the list is made is in it as it is then.
#[tokio::test(start_paused = true)]
async fn a_list_made_meanwhile_is_made_again() {
    let done = "UPDATE reminder SET state = 'done' WHERE body = '振り込み';";
    let forgotten = "DELETE FROM reminder WHERE body = '振り込み';";
    for (n, change) in [done, forgotten].into_iter().enumerate() {
        let r = told(&format!("meanwhile-{n}")).await;
        r.remembered(OTHER).await;
        r.come_to("2026-12-26T16:00").await;
        r.bot.set_makiba_connected(true);
        let (path, source) = (r.path.clone(), screen(Some(empty())));
        *source.meanwhile.lock().unwrap() = Some(Box::new(move || {
            let conn = store::open(&path).unwrap();
            conn.execute_batch(change).unwrap();
        }));
        r.wall.set("2026-12-27T09:00");
        r.start_lists(&source);
        settle(130).await;
        let lists = r.lists();
        assert_eq!(lists.len(), 1, "{change}: {:#?}", r.texts());
        assert!(lists[0].text.contains("電話"), "{}", lists[0].text);
        assert!(!lists[0].text.contains(BODY), "{}", lists[0].text);
    }
}

// ---- 7. the day's cap

#[tokio::test(start_paused = true)]
async fn a_list_with_a_reminder_goes_out_past_the_cap_and_alone_is_not_counted() {
    let r = told("cap-alone").await;
    r.bot.set_non_urgent_cap(0);
    r.start_own_lists();
    r.come_to("2026-12-27T09:00").await;
    assert_eq!(r.lists().len(), 1, "{:#?}", r.texts());
    assert_eq!(r.counted("2026-12-27", "2026-12-28"), 0);

    let r = told("cap-entry").await;
    let mut conn = store::open(&r.path).unwrap();
    store::import(&mut conn, &with_entry(), at("2026-12-26T09:00")).unwrap();
    r.bot.set_non_urgent_cap(0);
    r.bot.set_makiba_connected(true);
    r.start_lists(&screen(Some(with_entry())));
    r.come_to("2026-12-27T09:00").await;
    let lists = r.lists();
    assert_eq!(lists.len(), 1, "{:#?}", r.texts());
    assert!(lists[0].text.contains("r1-7"), "{}", lists[0].text);
    assert_eq!(r.counted("2026-12-27", "2026-12-28"), 1);
}

// ---- 8. a record of the version before

#[tokio::test(start_paused = true)]
async fn one_told_before_this_version_is_done_and_one_undelivered_is_open() {
    let r = rig_on(fresh_db("upgrade"), "2026-12-26T10:00");
    r.remembered(REQUEST).await;
    r.remembered(OTHER).await;
    r.come_to("2026-12-26T15:00").await;
    assert_eq!(r.taken(DUE), 1);
    // Discord never takes the second one.
    *r.discord.hold.lock().unwrap() = Some(DUE);
    r.come_to("2026-12-26T16:00").await;
    assert_eq!(r.taken(DUE), 1);
    assert_eq!(r.states(), ["told", "told"]);
    r.sql(&format!(
        "DROP TABLE IF EXISTS reminder_press; DROP TABLE IF EXISTS reminder_listed;
         PRAGMA user_version = {BEFORE};"
    ));
    let path = r.path.clone();
    drop(r);

    let r = rig_on(path, "2026-12-26T16:30");
    r.start_own_lists();
    settle(130).await;
    assert_eq!(r.states(), ["done", "told"]);
    assert_eq!(r.texts(), [words_late("電話", "12月26日（土）16:00")]);
    assert_eq!(labels(&r.due()), [DONE, HOUR, EVENING, MORNING]);
    r.come_to("2026-12-27T09:00").await;
    let lists = r.lists();
    assert_eq!(lists.len(), 1, "{:#?}", r.texts());
    assert!(lists[0].text.contains("電話"), "{}", lists[0].text);
    assert!(!lists[0].text.contains(BODY), "{}", lists[0].text);
}

// ---- 9. forget

/// The built program with a cleared environment.
// It ends by itself: `forget` works on the record alone.
#[allow(clippy::disallowed_methods)]
fn forget(db: &Path, before: &str) -> String {
    let dir = db.parent().unwrap();
    let token = dir.join("discord-token");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(&token, "token\n").unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .args(["forget", "--before", before])
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir.join("home"))
        .env("TMPDIR", std::env::temp_dir())
        .env("KUREHA_DB", db)
        .env("KUREHA_DISCORD_TOKEN_FILE", &token)
        .env("KUREHA_PERSON_ID", "1")
        .env("KUREHA_MODEL", r#"["/bin/echo"]"#)
        .env("KUREHA_MODEL_NO_TOOLS", "/bin/echo")
        .output()
        .unwrap();
    let said = String::from_utf8(out.stdout).unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}{err}");
    said
}

const MAY_ARRIVE: &str = "送信中の朝の一覧があれば、それだけは届くことがあります。";

#[tokio::test(start_paused = true)]
async fn forget_reaches_it_in_every_state_and_in_the_lists() {
    let r = told("forget").await;
    r.start_own_lists();
    let old = r.button(DONE);
    // A list that was sent names it, and one that waits behind another DM.
    r.come_to("2026-12-27T09:00").await;
    assert_eq!(r.lists().len(), 1, "{:#?}", r.texts());
    r.wall.set("2026-12-27T10:00");
    r.remembered("11:00に、電話のこと言って").await;
    r.come_to("2026-12-27T11:00").await;
    *r.discord.hold.lock().unwrap() = Some("an answer");
    r.wall.set("2026-12-28T08:50");
    r.say("hi").await;
    r.come_to("2026-12-28T09:00").await;
    assert_eq!(r.lists().len(), 1);
    assert!(!holding(&r.path, BODY).is_empty());

    let said = forget(&r.path, "2026-12-27T00:00:00Z");
    assert!(
        said.lines().any(|l| l == "お知らせ 1件も削除しました。"),
        "{said}"
    );
    assert!(said.lines().any(|l| l == MAY_ARRIVE), "{said}");
    assert_eq!(holding(&r.path, BODY), Vec::<String>::new());
    r.discord.release.notify_one();
    settle(130).await;
    // The list that waited is made again, without it.
    let lists = r.lists();
    assert_eq!(lists.len(), 2, "{:#?}", r.texts());
    assert!(lists[1].text.contains("電話"), "{}", lists[1].text);
    assert!(!lists[1].text.contains(BODY), "{}", lists[1].text);
    assert_eq!(r.press(&old).await, UNKNOWN);

    // Put off to a time to come, and done: both are counted; no list waits.
    r.sql(
        "INSERT INTO reminder (account, name, body, state, choices, due_at, late, made_at) VALUES
         (1, 'n1', 'WORDS', 'later', '', '2099-01-01T00:00:00Z', 0, '2000-01-01T00:00:00Z'),
         (1, 'n2', 'WORDS', 'done', '', '2001-01-01T00:00:00Z', 0, '2000-01-01T00:00:00Z');",
    );
    let said = forget(&r.path, "2000-01-02T00:00:00Z");
    let line = "お知らせ 2件も削除しました。このうち 1件は、まだ時刻が来ていませんでした。もうお知らせしません（いま送信中の DM があれば、それだけは届くことがあります）。";
    assert!(said.lines().any(|l| l == line), "{said}");
    assert!(!said.contains(MAY_ARRIVE), "{said}");
    assert_eq!(holding(&r.path, "WORDS"), Vec::<String>::new());
}

// ---- 10. a record that cannot be written, and a closed gate

#[tokio::test(start_paused = true)]
async fn a_press_that_cannot_be_written_is_said_and_can_be_made_again() {
    let r = told("unwritten").await;
    r.sql(
        "CREATE TRIGGER no_change BEFORE UPDATE ON reminder
         BEGIN SELECT RAISE(ABORT, 'no change'); END;",
    );
    let (done, morning) = (r.button(DONE), r.button(MORNING));
    assert_eq!(r.press_as(900, &done).await, UNWRITTEN);
    assert_eq!(r.press_as(901, &morning).await, UNWRITTEN);
    assert_eq!(r.states(), ["told"]);
    r.sql("DROP TRIGGER no_change;");
    // Nothing of the failed ones was kept.
    assert_eq!(r.press_as(900, &done).await, IS_DONE);
}

#[tokio::test(start_paused = true)]
async fn a_press_counts_while_kureha_is_stopped() {
    let r = told("stopped").await;
    let (done, morning) = (r.button(DONE), r.button(MORNING));
    r.say("stop").await;
    let sent = r.sent().len();
    assert_eq!(r.press(&done).await, IS_DONE);
    assert_eq!(r.press(&morning).await, again("12月27日（日）9:00"));
    r.come_to("2026-12-26T18:00").await;
    assert_eq!(r.sent().len(), sent);
    assert_eq!(r.states(), ["later"]);
}
