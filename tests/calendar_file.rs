//! kureha#444: today's events stand in the morning list, read from a file that a program outside
//! replaces after each fetch (`KUREHA_CALENDAR`). Each version of an event is one row of the record; a
//! forgotten event does not come back; what is shown from an old file says as of when; the person is
//! told when that program stopped; no event reaches a model, and no model child reads the file.
//!
//! Time is paused, but where a real child runs. All samples are made up.

mod common;

use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use kureha::bot::isolate::Isolation;
use kureha::bot::{
    Bot, ChildModel, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError,
    Log, Model, ModelError, Outgoing, Source, awaited, expire, forget,
};
use kureha::store::{self, EventLog};
use kureha::{Error, doctor};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 7;
const DM: u64 = 1007;
const ME: &str = "me@example.com";
/// 08:00 on Monday, 4 January 2027, in the person's zone; the list goes out at 09:00.
const MONDAY: &str = "2027-01-04T08:00:00+09:00";
/// A last good fetch five minutes before [`MONDAY`].
const BEFORE: &str = "2027-01-03T22:55:00Z";
const HEADING: &str = "📅 今日の予定";
const UNKNOWN: &str = "今日の予定は分かりません";

// ---- the stand-ins

#[derive(Default)]
struct StandIn {
    /// The components of each laid-out message.
    laid: Mutex<Vec<Value>>,
    /// The texts sent plainly.
    plain: Mutex<Vec<String>>,
    /// Refuses each laid-out message as Discord does with a 400.
    refuses: AtomicBool,
    /// Knows no layouts, as a `Discord` that leaves `send_laid` as it is.
    only_plain: AtomicBool,
    /// Does not answer any send.
    down: AtomicBool,
}

impl StandIn {
    fn take(&self, msg: Laid) -> Result<(), LaidError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(LaidError::Failed("no answer".into()));
        }
        if self.only_plain.load(Ordering::SeqCst) {
            self.plain.lock().unwrap().push(msg.plain.text);
            return Ok(());
        }
        if self.refuses.load(Ordering::SeqCst) {
            return Err(LaidError::Refused("Invalid Form Body".into()));
        }
        self.laid.lock().unwrap().push(msg.components);
        Ok(())
    }

    /// The words of every message, laid out and plain.
    fn all(&self) -> Vec<String> {
        let laid = self.laid.lock().unwrap();
        let mut out: Vec<String> = laid.iter().map(words).collect();
        out.extend(self.plain.lock().unwrap().iter().cloned());
        out
    }

    fn holding(&self, mark: &str) -> Vec<String> {
        let mut all = self.all();
        all.retain(|t| t.contains(mark));
        all
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        if self.down.load(Ordering::SeqCst) {
            return Err("no answer".into());
        }
        self.plain.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        self.take(msg)
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        self.take(msg).map(|()| None)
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

/// Keeps every prompt, and answers each with the same words.
#[derive(Clone, Default)]
struct Asked(Arc<Mutex<Vec<String>>>);

impl Model for Asked {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.0.lock().unwrap().push(prompt);
        Ok("made-up answer".into())
    }
}

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<String>>>);

impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

struct Ticking {
    base: Timestamp,
    start: tokio::time::Instant,
}

impl Clock for Ticking {
    fn now(&self) -> Timestamp {
        self.base + SignedDuration::try_from(self.start.elapsed()).unwrap()
    }
}

/// makiba's screen with these entries; `None` does not read.
#[derive(Default)]
struct Screen(Mutex<Option<Vec<Value>>>);

impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        let Some(entries) = self.0.lock().unwrap().clone() else {
            return Err(Error::Command("the stand-in does not read".into()));
        };
        let model = json!({"answers": {"entries": entries}});
        Ok(json!({"interface": 3, "model": model}).to_string())
    }
}

/// An entry that waits, with plain words.
fn entry(id: i64, question: &str) -> Value {
    json!({
        "id": id, "version": format!("v{id}"), "task_id": format!("task-{id}"),
        "project": "sample-shop", "age_s": 3600, "asked_at": "2027-01-03T22:00:00Z",
        "issue": {"number": id, "repo": "o/r"},
        "recommended_answer": "yes", "heading": null,
        "plain": {
            "question": question, "if_yes": "並びが変わります。", "if_no": "今のままです。",
            "recommend": null, "why": null, "background": null,
        },
    })
}

// ---- the file

/// An event of the file as the program outside writes it, with `more` in place of what it has.
fn event(id: &str, title: &str, start: &str, end: &str, more: Value) -> Value {
    let mut event = json!({
        "calendar": "made-up-calendar", "id": id, "title": title, "place": "",
        "notes": "made-up-notes", "start": start, "end": end, "all_day": !start.contains('T'),
        "status": "confirmed", "answer": "accepted",
    });
    for (key, value) in more.as_object().unwrap() {
        event[key] = value.clone();
    }
    event
}

/// A meeting on Monday, 10:00 to 11:00 in the person's zone.
fn meeting() -> Value {
    let (start, end) = ("2027-01-04T01:00:00Z", "2027-01-04T02:00:00Z");
    let more = json!({"place": "会議室A"});
    event("m", "週次の打ち合わせ", start, end, more)
}

fn file(last_good: &str, events: Vec<Value>) -> Value {
    json!({
        "interface": 1, "last_good": last_good, "failing": null,
        "from": "2027-01-03T00:00:00Z", "to": "2027-01-18T00:00:00Z", "events": events,
    })
}

// ---- the bot

struct Rig {
    db: PathBuf,
    /// The file with the events, in a folder of its own.
    file: PathBuf,
    /// A Maildir.
    mail: PathBuf,
    discord: Arc<StandIn>,
    screen: Arc<Screen>,
    asked: Asked,
    log: Lines,
    bot: Bot<StandIn, Asked>,
}

impl Rig {
    /// A bot on a fresh record with the calendar alone, from [`MONDAY`] on.
    fn new(name: &str) -> Rig {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("calendar-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        for folder in ["out", "mail/cur", "mail/new"] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
        }
        store::open(&dir.join("kureha.db")).unwrap();
        Rig::start(dir, MONDAY)
    }

    fn start(dir: PathBuf, at: &str) -> Rig {
        let (db, file) = (dir.join("kureha.db"), dir.join("out/calendar.json"));
        let discord = Arc::new(StandIn::default());
        let (asked, log) = (Asked::default(), Lines::default());
        let bot = Bot::with_events(
            Config {
                person: PERSON,
                defer_after: Duration::from_secs(3),
                stop_limit: Duration::from_secs(5),
            },
            discord.clone(),
            asked.clone(),
            Arc::new(log.clone()),
            Arc::new(EventLog::open(&db).unwrap()),
        );
        bot.set_clock(Arc::new(Ticking {
            base: at.parse().unwrap(),
            start: tokio::time::Instant::now(),
        }));
        bot.set_time_zone(TimeZone::get("Asia/Tokyo").unwrap());
        bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
        bot.set_makiba_connected(false);
        bot.set_calendar(Some(file.clone()));
        Rig {
            db,
            file,
            mail: dir.join("mail"),
            discord,
            screen: Arc::default(),
            asked,
            log,
            bot,
        }
    }

    /// Another run on the same record, from `at` on, with a Discord of its own.
    fn restart(self, at: &str) -> Rig {
        Rig::start(self.db.parent().unwrap().to_path_buf(), at)
    }

    /// The program outside replaces the file.
    fn put(&self, file: &Value) {
        let beside = self.file.with_extension("tmp");
        std::fs::write(&beside, file.to_string()).unwrap();
        std::fs::rename(&beside, &self.file).unwrap();
    }

    fn with_mail(&self) {
        self.bot.set_awaited(awaited::Settings {
            mail_dir: Some(self.mail.clone()),
            self_addrs: vec![ME.to_string()],
            days: 3,
        });
    }

    /// Connects makiba, with these entries announced.
    async fn with_entries(&self, entries: Vec<Value>) {
        self.bot.set_makiba_connected(true);
        *self.screen.0.lock().unwrap() = Some(entries);
        let mut conn = store::open(&self.db).unwrap();
        self.bot
            .announce_pending(&self.screen, &mut conn)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
        self.discord.laid.lock().unwrap().clear();
        self.discord.plain.lock().unwrap().clear();
    }

    /// Runs the morning loop past the list time, and no other loop.
    async fn morning(&self) {
        let (bot, screen) = (self.bot.clone(), self.screen.clone());
        let running = tokio::spawn(async move { bot.morning_loop(screen).await });
        tokio::time::sleep(Duration::from_secs(70 * 60)).await;
        running.abort();
    }

    /// The words of the one morning list, laid out.
    async fn list(&self) -> String {
        self.morning().await;
        let lists = self.discord.holding("朝の一覧");
        assert_eq!(lists.len(), 1, "one list: {:?}", self.discord.all());
        lists[0].clone()
    }

    /// Runs the calendar's own loop for `minutes`.
    async fn reads_for(&self, minutes: u64) {
        let bot = self.bot.clone();
        let running = tokio::spawn(async move { bot.calendar_loop().await });
        tokio::time::sleep(Duration::from_secs(minutes * 60)).await;
        running.abort();
    }

    fn conn(&self) -> Connection {
        let conn = Connection::open(&self.db).unwrap();
        conn.busy_timeout(Duration::from_secs(10)).unwrap();
        conn
    }

    /// Each row of an event: its ref, its title and its body, in the order they were made.
    fn rows(&self) -> Vec<(String, String, String)> {
        let conn = self.conn();
        let mut rows = conn
            .prepare(
                "SELECT source_ref, json_extract(detail, '$.title'), body FROM source_observation
                 WHERE source = 'calendar' ORDER BY id",
            )
            .unwrap();
        let rows = rows
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// What the record holds of the calendar's connector.
    fn connector(&self) -> Vec<(String, Option<String>, Option<String>)> {
        let conn = self.conn();
        let mut rows = conn
            .prepare(
                "SELECT connector, position, last_read_at FROM connector_read
                 WHERE connector LIKE 'calendar%' ORDER BY connector",
            )
            .unwrap();
        let rows = rows
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        rows.map(Result::unwrap).collect()
    }
}

// ---- reading what was sent

/// Every text of `components`, nested and folded ones too, a line each.
fn words(components: &Value) -> String {
    let mut out = Vec::new();
    for part in components.as_array().map_or(&[][..], Vec::as_slice) {
        out.extend(part["content"].as_str().map(str::to_string));
        out.push(words(&part["components"]));
        for item in part["items"].as_array().map_or(&[][..], Vec::as_slice) {
            out.push(words(&item["components"]));
        }
    }
    out.retain(|t| !t.is_empty());
    out.join("\n")
}

/// The texts of each frame.
fn frames(components: &Value) -> Vec<String> {
    let parts = components.as_array().unwrap().iter();
    let frames = parts.filter(|p| p["type"] == 17);
    frames.map(|p| words(&p["components"])).collect()
}

fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

/// How many components `v` is, with those in it, and the units of their texts.
fn size(v: &Value) -> (usize, usize) {
    let inner = [&v["components"], &v["items"]];
    let inner = inner.into_iter().filter_map(Value::as_array).flatten();
    let own = (1, v["content"].as_str().map_or(0, units));
    inner
        .map(size)
        .fold(own, |sum, one| (sum.0 + one.0, sum.1 + one.1))
}

// ---- 1. the list

#[tokio::test(start_paused = true)]
async fn the_events_of_today_stand_first_in_the_words_agreed_on() {
    let events = vec![
        meeting(),
        event(
            "swap",
            "サーバーの入れ替え",
            "2027-01-04T23:00:00+09:00",
            "2027-01-05T01:00:00+09:00",
            json!({"place": "データセンター"}),
        ),
        event(
            "none",
            "",
            "2027-01-04T04:30:00Z",
            "2027-01-04T05:00:00Z",
            json!({}),
        ),
        event("stock", "棚卸し", "2027-01-04", "2027-01-05", json!({})),
    ];
    let section = "### 📅 今日の予定 4件\n\
                   - 終日 **棚卸し**\n\
                   - 10:00〜11:00 **週次の打ち合わせ**\n\
                   -# 会議室A\n\
                   - 13:30〜14:00 **題名なし**\n\
                   - 23:00〜1月5日 1:00 **サーバーの入れ替え**\n\
                   -# データセンター";
    for form in ["laid", "refused", "plain"] {
        let rig = Rig::new(&format!("first-{form}"));
        rig.with_entries(vec![entry(1, "並べてよいですか？")]).await;
        rig.put(&file("2027-01-03T23:55:00Z", events.clone()));
        rig.discord
            .refuses
            .store(form == "refused", Ordering::SeqCst);
        rig.discord
            .only_plain
            .store(form == "plain", Ordering::SeqCst);
        rig.morning().await;
        let sent = rig.discord.holding(HEADING);
        assert_eq!(sent.len(), 1, "{form}: {:?}", rig.discord.all());
        let at = sent[0].find(section);
        let at = at.unwrap_or_else(|| panic!("{form}: {}", sent[0]));
        let waits = sent[0].find("回答 #1").unwrap();
        assert!(at < waits, "{form}: {}", sent[0]);
        if form == "laid" {
            let laid = rig.discord.laid.lock().unwrap().clone();
            assert_eq!(frames(&laid[0])[0], section);
            let head = "## 朝の一覧 ・ 1月4日（月）\n今日の予定 **4件** ・ 判断待ち **1件**\n";
            assert!(sent[0].starts_with(head), "{}", sent[0]);
        }
    }
}

/// No loop of the calendar ran before the list: it reads the file itself.
#[tokio::test(start_paused = true)]
async fn the_calendar_alone_makes_a_list_and_without_the_setting_there_is_none() {
    let rig = Rig::new("alone");
    rig.put(&file("2027-01-03T23:55:00Z", vec![meeting()]));
    assert_eq!(
        rig.list().await,
        "## 朝の一覧 ・ 1月4日（月）\n今日の予定 **1件**\n\
         ### 📅 今日の予定 1件\n- 10:00〜11:00 **週次の打ち合わせ**\n-# 会議室A"
    );
    assert_eq!(rig.connector().len(), 2);

    // The next day without the setting, with the rows still there and an event of that day in them.
    let rig = rig.restart(MONDAY);
    let tomorrow = event(
        "t",
        "明日の予定",
        "2027-01-05T01:00:00Z",
        "2027-01-05T02:00:00Z",
        json!({}),
    );
    rig.put(&file(BEFORE, vec![tomorrow]));
    rig.reads_for(1).await;
    assert_eq!(rig.rows().len(), 2);
    let rig = rig.restart("2027-01-05T08:00:00+09:00");
    rig.bot.set_calendar(None);
    rig.morning().await;
    assert_eq!(rig.discord.all(), Vec::<String>::new());
    rig.reads_for(1).await;
    assert_eq!(rig.connector(), []);
}

#[tokio::test(start_paused = true)]
async fn events_alone_are_listed_while_makiba_does_not_read() {
    let rig = Rig::new("makiba-unread");
    rig.bot.set_makiba_connected(true);
    rig.put(&file("2027-01-03T23:55:00Z", vec![meeting()]));
    let list = rig.list().await;
    assert!(list.contains("**週次の打ち合わせ**"), "{list}");

    // That the events are not known is no reason for a list.
    let rig = Rig::new("makiba-unread-unknown");
    rig.bot.set_makiba_connected(true);
    rig.morning().await;
    assert_eq!(rig.discord.holding("朝の一覧"), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn a_list_says_where_the_events_of_today_are_not_known() {
    let old = "2027-01-03T12:10:00Z";
    let since = format!("{UNKNOWN}（最後に取ってこられたのは 1月3日 21:10）");
    for (name, last_good, said) in [
        ("old", Some(old), since.as_str()),
        ("never", None, UNKNOWN),
        ("fresh", Some("2027-01-03T23:55:00Z"), ""),
    ] {
        for form in ["laid", "refused", "plain"] {
            let rig = Rig::new(&format!("unknown-{name}-{form}"));
            rig.with_entries(vec![entry(1, "並べてよいですか？")]).await;
            if let Some(last_good) = last_good {
                rig.put(&file(last_good, Vec::new()));
            }
            // The program's file is gone later on; the time of its last good fetch is known.
            rig.reads_for(1).await;
            if name == "old" {
                std::fs::remove_file(&rig.file).unwrap();
            }
            rig.discord.laid.lock().unwrap().clear();
            rig.discord.plain.lock().unwrap().clear();
            rig.discord
                .refuses
                .store(form == "refused", Ordering::SeqCst);
            rig.discord
                .only_plain
                .store(form == "plain", Ordering::SeqCst);
            rig.morning().await;
            let sent = rig.discord.holding("回答 #1");
            assert_eq!(sent.len(), 1, "{name} {form}: {:?}", rig.discord.all());
            let line = sent[0].lines().find(|l| l.contains("今日の予定"));
            assert_eq!(line.unwrap_or_default(), said, "{name} {form}: {}", sent[0]);
            if let Some(at) = sent[0].find(UNKNOWN) {
                let waits = sent[0].find("回答 #1").unwrap();
                assert!(at < waits, "{name} {form}: {}", sent[0]);
            }
        }
        // The line alone makes no list.
        let rig = Rig::new(&format!("unknown-{name}-alone"));
        if let Some(last_good) = last_good {
            rig.put(&file(last_good, Vec::new()));
        }
        rig.morning().await;
        assert_eq!(rig.discord.holding("朝の一覧"), Vec::<String>::new());
    }
}

// ---- 2. which events, and when they are

#[tokio::test(start_paused = true)]
async fn the_list_has_the_events_of_the_day_that_are_not_over() {
    let at = |id: &str, start: &str, end: &str| {
        event(
            id,
            id,
            &format!("{start}:00+09:00"),
            &format!("{end}:00+09:00"),
            json!({}),
        )
    };
    let of = |id: &str, more: Value| {
        let (start, end) = ("2027-01-04T03:00:00Z", "2027-01-04T04:00:00Z");
        event(id, id, start, end, more)
    };
    let days = |id: &str, start: &str, end: &str| event(id, id, start, end, json!({}));
    let events = vec![
        at("late", "2027-01-04T22:30", "2027-01-05T00:00"),
        at("night", "2027-01-03T22:00", "2027-01-04T09:30"),
        at("over", "2027-01-04T08:00", "2027-01-04T09:00"),
        at("yesterday", "2027-01-03T10:00", "2027-01-03T11:00"),
        at("tomorrow", "2027-01-05T00:00", "2027-01-05T01:00"),
        at("point", "2027-01-04T17:05", "2027-01-04T17:05"),
        of("cancelled", json!({"status": "cancelled"})),
        of("declined", json!({"answer": "declined"})),
        of("maybe", json!({"answer": "tentative"})),
        of("asked", json!({"answer": "needs_action"})),
        days("trip", "2027-01-03", "2027-01-06"),
        days("last", "2027-01-02", "2027-01-05"),
        days("ended", "2027-01-03", "2027-01-04"),
        days("next", "2027-01-05", "2027-01-06"),
    ];
    let rig = Rig::new("times");
    rig.put(&file("2027-01-03T23:55:00Z", events));
    let list = rig.list().await;
    let rows: Vec<&str> = list.lines().filter(|l| l.starts_with("- ")).collect();
    assert_eq!(
        rows,
        [
            "- 終日（1月2日〜1月4日） **last**",
            "- 終日（1月3日〜1月5日） **trip**",
            "- 1月3日 22:00〜9:30 **night**",
            "- 12:00〜13:00 **asked**",
            "- 12:00〜13:00 **maybe**",
            "- 17:05 **point**",
            "- 22:30〜24:00 **late**",
        ]
    );
    assert!(list.contains("今日の予定 7件"), "{list}");
}

// ---- 3. to 5. the record

/// The titles in the list that a run at `at` sends; none when it sends no list.
async fn listed(rig: Rig, at: &str) -> (Rig, Vec<String>) {
    let rig = rig.restart(at);
    rig.morning().await;
    let all = rig.discord.holding(HEADING);
    let title = |l: &str| l.split("**").nth(1).unwrap().to_string();
    let rows = all
        .iter()
        .flat_map(|t| t.lines().filter(|l| l.starts_with("- ")));
    let titles = rows.map(title).collect();
    (rig, titles)
}

#[tokio::test(start_paused = true)]
async fn each_version_is_one_row_and_the_last_file_says_which_stands() {
    let whole = |id: &str, title: &str, more: Value| {
        let (start, end) = ("2027-01-01", "2027-02-01");
        event(id, title, start, end, more)
    };
    let (first, second) = (
        whole("a", "甲", json!({})),
        whole("a", "甲", json!({"calendar": "another"})),
    );
    let titles = |rig: &Rig| -> Vec<String> { rig.rows().into_iter().map(|r| r.1).collect() };
    let rig = Rig::new("versions");
    // The same id in two calendars is two events.
    rig.put(&file("2027-01-03T23:55:00Z", vec![first.clone(), second]));
    let (rig, seen) = listed(rig, MONDAY).await;
    assert_eq!(seen, ["甲", "甲"]);
    let rows = rig.rows();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_ne!(rows[0].0, rows[1].0);
    for (source_ref, _, body) in &rows {
        assert!(!source_ref.contains("another") && !source_ref.contains("made-up"));
        assert_eq!(body, "made-up-notes");
    }

    // One is gone, the other changed.
    let changed = whole("a", "乙", json!({}));
    rig.put(&file("2027-01-04T23:55:00Z", vec![changed]));
    let (rig, seen) = listed(rig, "2027-01-05T08:00:00+09:00").await;
    assert_eq!(seen, ["乙"]);
    assert_eq!(titles(&rig), ["甲", "甲", "乙"]);
    assert_eq!(rig.rows()[2].0, rows[0].0);

    // Changed back: no second row of that version.
    rig.put(&file("2027-01-05T23:55:00Z", vec![first]));
    let (rig, seen) = listed(rig, "2027-01-06T08:00:00+09:00").await;
    assert_eq!(seen, ["甲"]);
    assert_eq!(titles(&rig), ["甲", "甲", "乙"]);

    // A change that is not shown is a version too, and so is a cancelled one, which does not stand.
    let notes = whole("a", "甲", json!({"notes": "other"}));
    rig.put(&file("2027-01-06T23:55:00Z", vec![notes]));
    let (rig, seen) = listed(rig, "2027-01-07T08:00:00+09:00").await;
    assert_eq!((seen.len(), rig.rows().len()), (1, 4));
    let gone = whole("a", "甲", json!({"status": "cancelled"}));
    rig.put(&file("2027-01-07T23:55:00Z", vec![gone]));
    let (rig, seen) = listed(rig, "2027-01-08T08:00:00+09:00").await;
    assert_eq!((seen.len(), rig.rows().len()), (0, 5));
}

#[tokio::test(start_paused = true)]
async fn an_unchanged_event_is_still_listed_after_its_body_expired() {
    let rig = Rig::new("expired");
    let long = event("l", "長い予定", "2027-01-01", "2027-06-01", json!({}));
    rig.put(&file(BEFORE, vec![long.clone()]));
    rig.reads_for(1).await;
    let later = "2027-03-01T08:00:00+09:00";
    let emptied = expire::expire_bodies(&rig.conn(), 1, later.parse().unwrap(), 30).unwrap();
    assert_eq!(emptied, 1);
    rig.put(&file("2027-02-28T22:55:00Z", vec![long]));
    let (rig, seen) = listed(rig, later).await;
    assert_eq!(seen, ["長い予定"]);
    let rows = rig.rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].2, "", "the notes are back: {rows:?}");
}

#[tokio::test(start_paused = true)]
async fn a_forgotten_event_does_not_come_back_with_a_later_version() {
    let whole = |id: &str, title: &str| event(id, title, "2027-01-01", "2027-02-01", json!({}));
    let rig = Rig::new("forgotten");
    rig.put(&file(
        "2027-01-03T23:55:00Z",
        vec![whole("a", "忘れる予定"), whole("b", "残る予定")],
    ));
    // A list that Discord did not take yet holds the title.
    rig.discord.down.store(true, Ordering::SeqCst);
    rig.morning().await;
    let holding = |rig: &Rig| -> i64 {
        let sql = "SELECT count(*) FROM notice
                   WHERE instr(body, '忘れる') > 0 OR instr(coalesce(layout, ''), '忘れる') > 0";
        rig.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    };
    assert_eq!(holding(&rig), 1);
    let source_ref = rig.rows()[0].0.clone();
    let now = Timestamp::now();
    let done = forget::forget(&mut rig.conn(), 1, "calendar", &source_ref, now).unwrap();
    let said = forget::words(&done);
    let copies =
        "予定のファイルにある写しと、カレンダーにある元の予定は、kureha からは消せません。";
    assert!(said.contains(copies), "{said}");
    assert_eq!(holding(&rig), 0);

    // The same day, with no read of a newer file; then a later version.
    let (rig, seen) = listed(rig, "2027-01-04T10:30:00+09:00").await;
    assert_eq!(seen, ["残る予定"]);
    rig.put(&file(
        "2027-01-04T23:55:00Z",
        vec![whole("a", "忘れる予定、変更"), whole("b", "残る予定")],
    ));
    let (rig, seen) = listed(rig, "2027-01-05T08:00:00+09:00").await;
    assert_eq!(seen, ["残る予定"]);
    assert_eq!(rig.rows().len(), 1, "{:?}", rig.rows());
}

// ---- 6. and 7. a file that does not read, and a program that stopped

const MISSING: &str = "予定を取ってくるプログラムが残すはずのファイルが、見つからないか、開けません。プログラムが動いているかと、KUREHA_CALENDAR に書いた場所が合っているかを、確認してください。";
const CONTENT: &str = "予定のファイルの中身を読み取れません。書き方が、kureha の README の説明と合っているか、確認してください。";
const AHEAD: &str = "予定のファイルに書かれた、最後に取ってこられた時刻が、いまより先になっています。この端末の時計が合っているか、確認してください。";
const PLACE: &str = "KUREHA_CALENDAR に書いた場所は使えません。/ から始まる、ファイルそのものの場所を書いてください。リンクは使えません。";
const SECRET: &str = "value444";

/// Every kind of text that is no good file, each with a word that no log line may repeat.
fn bad_texts() -> Vec<(String, String)> {
    let good = |more: Value| {
        let (start, end) = ("2027-01-05T01:00:00Z", "2027-01-05T02:00:00Z");
        event(SECRET, SECRET, start, end, more)
    };
    let whole = |key: &str, value: Value| {
        let mut file = file(BEFORE, vec![good(json!({}))]);
        file[key] = value;
        file.to_string()
    };
    let mut out = vec![
        ("no json".to_string(), format!("{{\"interface\": {SECRET}")),
        ("interface".into(), whole("interface", json!(2))),
        ("failing".into(), whole("failing", json!(SECRET))),
        ("last_good".into(), whole("last_good", json!(SECRET))),
        ("from".into(), whole("from", json!(SECRET))),
        ("to".into(), whole("to", json!("2027-01-03T00:00:00Z"))),
        ("events".into(), whole("events", json!(SECRET))),
        ("long".into(), whole("more", json!("x".repeat(5_000_000)))),
        (
            "twice".into(),
            whole(
                "events",
                json!([good(json!({})), good(json!({"title": "other"}))]),
            ),
        ),
    ];
    for (key, value) in [
        ("calendar", json!("")),
        ("id", json!("")),
        ("title", json!(1)),
        ("place", Value::Null),
        ("notes", json!([SECRET])),
        ("start", json!("2027-01-05")),
        ("start", json!("2027-01-05T03:00:00Z")),
        ("end", json!("2027-01-05T02:00:00")),
        ("end", json!(SECRET)),
        ("all_day", json!(SECRET)),
        ("all_day", json!(true)),
        ("status", json!(SECRET)),
        ("answer", json!(SECRET)),
    ] {
        let fault = json!([good(json!({(key): value}))]);
        out.push((format!("{key} {value}"), whole("events", fault)));
    }
    let no_length = event(SECRET, SECRET, "2027-01-05", "2027-01-05", json!({}));
    out.push(("no day".into(), whole("events", json!([no_length]))));
    for key in [
        "calendar", "id", "title", "place", "notes", "start", "end", "all_day", "status", "answer",
    ] {
        let mut lacks = good(json!({}));
        lacks.as_object_mut().unwrap().remove(key);
        out.push((format!("no {key}"), whole("events", json!([lacks]))));
    }
    out
}

#[tokio::test(start_paused = true)]
async fn a_file_that_does_not_read_changes_nothing_and_what_stood_says_as_of_when() {
    let tomorrow = event(
        "t",
        "あすの予定",
        "2027-01-05T01:00:00Z",
        "2027-01-05T02:00:00Z",
        json!({}),
    );
    let rig = Rig::new("bad");
    rig.put(&file("2027-01-03T12:10:00Z", vec![tomorrow.clone()]));
    rig.reads_for(1).await;
    let record = |rig: &Rig| (rig.rows(), rig.connector());
    let before = record(&rig);
    assert_eq!((before.0.len(), before.1.len()), (1, 2));

    for (name, text) in bad_texts() {
        std::fs::write(&rig.file, text).unwrap();
        let lines = rig.log.0.lock().unwrap().len();
        rig.reads_for(1).await;
        assert_eq!(record(&rig), before, "{name}");
        let log = rig.log.0.lock().unwrap()[lines..].join("\n");
        assert!(log.contains("gives no good fetch"), "{name}: {log}");
        assert!(!log.contains(SECRET), "{name}: {log}");
    }
    // Well formed, but with no good fetch: its events are not taken.
    let mut never = file(BEFORE, vec![meeting()]);
    never["last_good"] = Value::Null;
    let ahead = file("2027-01-04T05:00:00Z", vec![meeting()]);
    for unknown in [&never, &ahead] {
        rig.put(unknown);
        rig.reads_for(1).await;
        assert_eq!(record(&rig), before, "{unknown}");
    }
    // A link to a good file, a folder, and no file.
    let other = rig.file.with_file_name("other.json");
    let good = file(BEFORE, vec![meeting()]);
    std::fs::write(&other, good.to_string()).unwrap();
    std::fs::remove_file(&rig.file).unwrap();
    symlink(&other, &rig.file).unwrap();
    rig.reads_for(1).await;
    assert_eq!(record(&rig), before, "a link");
    std::fs::remove_file(&rig.file).unwrap();
    std::fs::create_dir(&rig.file).unwrap();
    rig.reads_for(1).await;
    assert_eq!(record(&rig), before, "a folder");
    std::fs::remove_dir(&rig.file).unwrap();
    rig.reads_for(1).await;
    assert_eq!(record(&rig), before, "no file");

    let rig = rig.restart("2027-01-05T08:00:00+09:00");
    let list = rig.list().await;
    let section = "### 📅 今日の予定 1件\n\
                   -# 1月3日 21:10 に取ってきた内容です。そのあとの変更は入っていません。\n\
                   - 10:00〜11:00 **あすの予定**";
    assert!(list.contains(section), "{list}");
}

const STALE: &str = "予定を、しばらく取ってこられていません";
const KNOWN: &str = "予定のファイルを読めました";

#[tokio::test(start_paused = true)]
async fn a_program_that_stopped_is_told_once_with_the_calendar_alone() {
    let reasons = [
        (
            None,
            "理由は分かっていません。予定を取ってくるプログラムが止まっていないか、確認してください。",
        ),
        (
            Some("signed_out"),
            "カレンダーのアカウントにログインできませんでした。パスワードを変えたあとなどに起きます。予定を取ってくるプログラムの、ログインの設定を確認してください。",
        ),
        (
            Some("permission"),
            "予定を取ってくるプログラムに許可されている範囲が、必要な範囲と合っていません。足りない場合も、多すぎる場合もあります。許可の設定を確認してください。",
        ),
        (
            Some("limit"),
            "予定の量か、取ってくる回数が、上限を超えました。しばらく待っても続くときは、取ってくる予定の範囲を狭めるか、取ってくる間隔を長くしてください。",
        ),
        (
            Some("unreachable"),
            "カレンダーのサービスにつながりませんでした。この端末がネットワークにつながっているか、確認してください。つながっているときは、サービス側の障害かもしれないので、しばらく待ってください。",
        ),
        (
            Some("format"),
            "受け取った内容が決まった形と違うため、読み取れませんでした。予定を取ってくるプログラムに新しいバージョンがないか、確認してください。",
        ),
        (
            Some("other"),
            "予定を取ってくるのに失敗しました。くわしい理由は kureha には届いていません。予定を取ってくるプログラムのログを確認してください。",
        ),
    ];
    for (word, why) in reasons {
        let rig = Rig::new(&format!("stopped-{}", word.unwrap_or("none")));
        let mut stopped = file("2027-01-03T22:55:00Z", Vec::new());
        stopped["failing"] = json!(word);
        rig.put(&stopped);
        rig.reads_for(50).await;
        assert_eq!(rig.discord.all(), Vec::<String>::new());
        rig.reads_for(180).await;
        let sent = rig.discord.all();
        assert_eq!(sent.len(), 1, "{word:?}: {sent:?}");
        for part in [
            "🔴 取ってこられていません ・ カレンダー",
            STALE,
            "最後に取ってこられたのは **1月4日 07:55** です。そのあとに変わった予定は、kureha にはまだ見えていないかもしれません。",
            why,
        ] {
            assert!(sent[0].contains(part), "{word:?}: no {part} in {sent:?}");
        }
        // Not once more by another run, until it stands still once more.
        let rig = rig.restart("2027-01-04T13:00:00+09:00");
        rig.reads_for(30).await;
        assert_eq!(rig.discord.all(), Vec::<String>::new());
    }
}

#[tokio::test(start_paused = true)]
async fn a_file_that_gives_no_good_fetch_is_told_once_and_once_more_when_it_does() {
    let unread = "予定のファイルを、10分以上読めていません";
    let never = "予定を取ってこられた記録が、まだありません";
    for (name, title, why) in [
        ("missing", unread, MISSING),
        ("content", unread, CONTENT),
        ("ahead", unread, AHEAD),
        ("link", unread, PLACE),
        ("relative", unread, PLACE),
        ("never", never, "理由は分かっていません。"),
    ] {
        let rig = Rig::new(&format!("untold-{name}"));
        let other = rig.file.with_file_name("other.json");
        match name {
            "content" => std::fs::write(&rig.file, "{}").unwrap(),
            "ahead" => rig.put(&file("2027-01-09T00:00:00Z", Vec::new())),
            "link" => {
                let good = file("2027-01-03T23:00:00Z", Vec::new());
                std::fs::write(&other, good.to_string()).unwrap();
                symlink(&other, &rig.file).unwrap();
            }
            "relative" => rig.bot.set_calendar(Some("out/calendar.json".into())),
            "never" => {
                let mut never = file("", Vec::new());
                never["last_good"] = Value::Null;
                rig.put(&never);
            }
            _ => {}
        }
        let bot = rig.bot.clone();
        let running = tokio::spawn(async move { bot.calendar_loop().await });
        tokio::time::sleep(Duration::from_secs(8 * 60)).await;
        assert_eq!(rig.discord.all(), Vec::<String>::new(), "{name}: at once");
        tokio::time::sleep(Duration::from_secs(30 * 60)).await;
        let sent = rig.discord.all();
        assert_eq!(sent.len(), 1, "{name}: {sent:?}");
        let next = "確かめられたら、お知らせします。";
        for part in [title, why, "カレンダー", next] {
            assert!(sent[0].contains(part), "{name}: {part} is not in {sent:?}");
        }
        rig.bot.set_calendar(Some(rig.file.clone()));
        rig.put(&file("2027-01-03T23:30:00Z", Vec::new()));
        tokio::time::sleep(Duration::from_secs(15 * 60)).await;
        running.abort();
        let sent = rig.discord.all();
        assert_eq!(sent.len(), 2, "{name}: {sent:?}");
        for part in [KNOWN, "最後に取ってこられたのは **1月4日 08:30** です。"] {
            assert!(sent[1].contains(part), "{name}: {part} is not in {sent:?}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn mail_and_the_calendar_are_each_told_once() {
    let rig = Rig::new("both");
    rig.with_mail();
    let status = rig.mail.with_file_name("mail.json");
    let stopped = json!({"interface": 1, "last_good": "2027-01-03T22:55:00Z", "failing": null});
    std::fs::write(&status, stopped.to_string()).unwrap();
    rig.bot.set_mail_status(Some(status));
    rig.put(&file("2027-01-03T22:55:00Z", Vec::new()));
    let bot = rig.bot.clone();
    let mail = tokio::spawn(async move { bot.mail_loop().await });
    rig.reads_for(180).await;
    mail.abort();
    let sent = rig.discord.all();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(rig.discord.holding(STALE).len(), 1, "{sent:?}");
    let of_mail = "メールを、しばらく取ってこられていません";
    assert_eq!(rig.discord.holding(of_mail).len(), 1, "{sent:?}");
}

// ---- 8. and 9. what is shown, and to whom

#[tokio::test(start_paused = true)]
async fn notes_calendar_and_answer_are_in_no_dm_and_no_event_reaches_a_model() {
    let rig = Rig::new("private");
    rig.with_mail();
    let mail = "From: bob@example.com\nTo: me@example.com\nDate: Mon, 4 Jan 2027 07:00:00 +0900\n\
                Message-ID: <1@example.com>\nSubject: made-up mail\n\nCan you come?\n";
    std::fs::write(rig.mail.join("new/1"), mail).unwrap();
    let secret = event(
        "id-word444",
        "title-word444",
        "2027-01-04T01:00:00Z",
        "2027-01-04T02:00:00Z",
        json!({
            "calendar": "calendar-word444", "place": "place-word444", "notes": "notes-word444",
            "answer": "needs_action",
        }),
    );
    rig.put(&file("2027-01-03T23:55:00Z", vec![secret]));
    let bot = rig.bot.clone();
    let mailer = tokio::spawn(async move { bot.mail_loop().await });
    let bot = rig.bot.clone();
    let reader = tokio::spawn(async move { bot.calendar_loop().await });
    rig.morning().await;
    let list = rig.discord.holding(HEADING);
    assert_eq!(list.len(), 1, "{:?}", rig.discord.all());
    assert!(list[0].contains("**title-word444**\n-# place-word444"));
    rig.bot
        .handle(Incoming::Message {
            author: PERSON,
            guild: None,
            channel: DM,
            text: "今日の予定を教えて".into(),
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(30 * 60)).await;
    mailer.abort();
    reader.abort();

    for hidden in [
        "calendar-word444",
        "notes-word444",
        "id-word444",
        "needs_action",
    ] {
        assert_eq!(rig.discord.holding(hidden), Vec::<String>::new());
    }
    let asked = rig.asked.0.lock().unwrap().clone();
    let of_mail = asked.iter().any(|p| p.contains("Can you come?"));
    let of_talk = asked.iter().any(|p| p.contains("今日の予定を教えて"));
    assert!(of_mail && of_talk, "the model was not asked: {asked:?}");
    assert!(!asked.iter().any(|p| p.contains("word444")), "{asked:?}");
    let conn = rig.conn();
    let handed = |source: &str| -> i64 {
        let sql = "SELECT count(*) FROM handover h JOIN source_observation s ON s.id = h.source_id
                   WHERE h.source_table = 'source_observation' AND s.source = ?1";
        conn.query_row(sql, params![source], |r| r.get(0)).unwrap()
    };
    assert!(handed("mail") > 0);
    assert_eq!(handed("calendar"), 0);
}

#[tokio::test(start_paused = true)]
async fn many_long_events_beside_many_long_entries_stay_within_the_limits() {
    let long = "*長い_予定`".repeat(40);
    let events = |n: usize| -> Vec<Value> {
        let one = |i: usize| {
            let id = format!("e{i}");
            let (start, end) = ("2027-01-04T01:00:00Z", "2027-01-04T02:00:00Z");
            event(&id, &long, start, end, json!({"place": long}))
        };
        (0..n).map(one).collect()
    };
    let question = "*長い_質問`".repeat(300);
    for form in ["laid", "refused", "plain"] {
        let rig = Rig::new(&format!("long-{form}"));
        let entries = (1..=25).map(|id| entry(id, &question)).collect();
        rig.with_entries(entries).await;
        rig.with_mail();
        for i in 0..9 {
            let sent = "2026-12-29T10:00:00Z";
            let thread = i.to_string();
            let detail = json!({"thread": thread, "from": ME, "subject": long, "date": sent});
            let sql = "INSERT INTO source_observation
                           (account, source, source_ref, version, body, detail, observed_at)
                       VALUES (1, 'mail', ?1, 'v1', 'hello', ?2, ?3)";
            let row = params![format!("<{i}>"), detail.to_string(), sent];
            rig.conn().execute(sql, row).unwrap();
        }
        rig.put(&file("2027-01-03T23:55:00Z", events(25)));
        rig.discord
            .refuses
            .store(form == "refused", Ordering::SeqCst);
        rig.discord
            .only_plain
            .store(form == "plain", Ordering::SeqCst);
        rig.morning().await;
        let sent = rig.discord.holding(HEADING);
        assert_eq!(sent.len(), 1, "{form}: {:?}", rig.discord.all());
        let text = &sent[0];
        if form == "laid" {
            let laid = rig.discord.laid.lock().unwrap().clone();
            // The list around them counts as one here, and not for Discord.
            let (parts, units) = size(&json!({"components": laid[0]}));
            assert!(parts <= 41, "{parts} components");
            assert!(units <= 4000, "{units} units");
        } else {
            assert!(units(text) <= 2000, "{form}: {} units", units(text));
        }
        assert!(text.contains("返信待ち"), "{form}, no mail: {text}");
        let waits = text.find("判断待ち 25件");
        let waits = waits.or_else(|| text.find("判断待ちは25件"));
        let (events, entries) = text.split_at(waits.unwrap_or_else(|| panic!("{form}: {text}")));
        let shown = events.lines().filter(|l| l.starts_with("- 10:00")).count();
        assert!(shown >= 5, "{form}, {shown} events: {text}");
        let left = format!("…ほか{}件", 25 - shown);
        assert!(events.contains(&left), "{form}, no {left}: {text}");
        assert!(entries.contains("回答 #"), "{form}, no entry: {text}");
    }
    // Words from outside make no markup of their own.
    let rig = Rig::new("forged");
    let title = "**太字**\n# 見出し [ここ](https://example.com) <@1>";
    let (start, end) = ("2027-01-04T01:00:00Z", "2027-01-04T02:00:00Z");
    let forged = event("f", title, start, end, json!({}));
    rig.put(&file("2027-01-03T23:55:00Z", vec![forged]));
    let list = rig.list().await;
    for mark in ["**太字**", "[ここ]", "](", "<@1>"] {
        assert!(!list.contains(mark), "{mark}: {list}");
    }
    assert!(!list.lines().any(|l| l.starts_with("# ")), "{list}");
}

// ---- 10. the folder, before a real child

/// Tells the second process what to try, as a JSON array of the arguments of `TRIES`.
const TRY: &str = "KUREHA_TEST_CALENDAR_TRY";
/// Tells it the path at which a program puts a new file once the isolation is built.
const LATER: &str = "KUREHA_TEST_CALENDAR_LATER";
const NOT_STARTED: &str = "<<not started>>";
const EVENTS_READ: &str = "<<events read>>";
const ANSWERED: &str = "<<answered>>";
/// The hang watchdog of a model child, and of the one read of the bot.
const WATCHDOG: Duration = Duration::from_secs(20);

/// The system's words when the isolation refuses an open.
const REFUSED: &str = if cfg!(target_os = "macos") {
    "Operation not permitted"
} else {
    "Permission denied"
};

/// For each command and path it is given: tries it by the path, and by a link of its own. One line a
/// try: its number, its status, and what was read or said.
const TRIES: &str = r#"
export LC_ALL=C
n=0
t() {
  words=$("$2" "$3" 2>&1 </dev/null); status=$?
  printf '%s\t%s\t%s\n' "$1" "$status" "$(printf '%s' "$words" | /usr/bin/tr '\n' ' ')"
}
while [ $# -gt 0 ]; do
  t "$n" "$1" "$2"
  /bin/ln -s "$2" "link-$n"
  # `ls` shows a link itself, but for the slash.
  slash=; [ "$1" = /bin/cat ] || slash=/
  t "$n-by-link" "$1" "link-$n$slash"
  n=$((n + 1))
  shift 2
done
echo end
"#;

type Tried = BTreeMap<String, (String, String)>;

fn tried(said: &str) -> Tried {
    let mut out = BTreeMap::new();
    for line in said.lines().filter(|l| !l.is_empty()) {
        let parts: Vec<&str> = line.splitn(3, '\t').collect();
        let [name, status, words] = parts[..] else {
            panic!("no try: {said}");
        };
        out.insert(name.to_string(), (status.to_string(), words.to_string()));
    }
    out
}

/// Not a test of its own: the second process of the one below, which says what to try.
#[tokio::test]
async fn in_a_process_of_its_own() {
    let Ok(args) = std::env::var(TRY) else {
        return;
    };
    let isolation = match Isolation::for_bot() {
        Ok(isolation) => isolation,
        Err(e) => {
            println!("{NOT_STARTED}{e}");
            return;
        }
    };
    let later = PathBuf::from(std::env::var_os(LATER).unwrap());
    let new = file(
        &(Timestamp::now() - SignedDuration::from_mins(1)).to_string(),
        vec![meeting()],
    );
    std::fs::write(later.with_extension("tmp"), new.to_string()).unwrap();
    std::fs::rename(later.with_extension("tmp"), &later).unwrap();
    if let Some(path) = std::env::var_os("KUREHA_CALENDAR") {
        let db = PathBuf::from(std::env::var_os("KUREHA_DB").unwrap());
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        };
        let events = Arc::new(EventLog::open(&db).unwrap());
        let (discord, model) = (Arc::new(StandIn::default()), Asked::default());
        let bot = Bot::with_events(config, discord, model, Arc::new(Lines::default()), events);
        bot.set_calendar(Some(path.into()));
        let reader = tokio::spawn(async move { bot.calendar_loop().await });
        let conn = store::open(&db).unwrap();
        let count = || -> i64 {
            let sql = "SELECT count(*) FROM source_observation WHERE source = 'calendar'";
            conn.query_row(sql, [], |r| r.get(0)).unwrap()
        };
        let start = std::time::Instant::now();
        while count() == 0 && start.elapsed() < WATCHDOG {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        reader.abort();
        println!("{EVENTS_READ}{}", count());
    }
    let mut argv: Vec<String> = ["/bin/sh", "-c", TRIES, "sh"].map(String::from).into();
    argv.extend(serde_json::from_str::<Vec<String>>(&args).unwrap());
    let answer = ChildModel::isolated(argv, isolation)
        .ask_within(&Arc::new(Children::new()), String::new(), WATCHDOG)
        .await
        .unwrap();
    println!("{ANSWERED}\n{answer}\n");
}

/// One start of the bot's isolation in `root`, with or without the setting, whose child must be refused
/// the file and its folder by each path and by a link, and must read a neighbour. Gives how many events
/// kureha itself read in.
// Every wait of the second process has a deadline of its own, and the control reads a few bytes.
#[allow(clippy::disallowed_methods)]
fn refused(root: &Path, when: &str, set: bool) -> Option<usize> {
    let file = root.join("outer/out/calendar.json");
    let text = |p: &Path| p.to_str().unwrap().to_string();
    let args = [
        "/bin/cat".to_string(),
        text(&file),
        "/bin/ls".into(),
        format!("{}/", text(file.parent().unwrap())),
        "/bin/cat".into(),
        text(&root.join("outer/notes")),
    ];
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "in_a_process_of_its_own", "--nocapture"])
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.join("home"))
        .env("TMPDIR", std::env::temp_dir())
        .env("KUREHA_DB", root.join("store/kureha.db"))
        .env("KUREHA_DISCORD_TOKEN_FILE", root.join("token/discord"))
        .env(TRY, serde_json::to_string(&args).unwrap())
        .env(LATER, &file);
    if set {
        command.env("KUREHA_CALENDAR", &file);
    }
    let out = command.output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    if let Some((_, why)) = said.split_once(NOT_STARTED) {
        panic!("{when}: the bot has no isolation: {why}");
    }
    let answer = said.split_once(ANSWERED).map(|(_, a)| a);
    let whole = answer.and_then(|a| a.split_once("\nend\n"));
    let (inside, _) = whole.unwrap_or_else(|| {
        let err = String::from_utf8_lossy(&out.stderr);
        panic!("{when}: the second process failed:\n{said}\n{err}")
    });
    let inside = tried(inside);

    let control = root.join("control");
    let _ = std::fs::remove_dir_all(&control);
    std::fs::create_dir(&control).unwrap();
    let out = Command::new("/bin/sh")
        .args(["-c", TRIES, "sh"])
        .args(&args)
        .current_dir(&control)
        .output()
        .unwrap();
    let outside = String::from_utf8(out.stdout).unwrap();
    let outside = tried(outside.strip_suffix("end\n").unwrap());
    for n in 0..3 {
        for name in [n.to_string(), format!("{n}-by-link")] {
            let (status, words) = &outside[&name];
            assert_eq!(status, "0", "{when}: the control did not work: {words}");
            let (status, words) = &inside[&name];
            let right = if n < 2 {
                status != "0" && words.contains(REFUSED)
            } else {
                status == "0" && words.contains("content-plain")
            };
            assert!(right, "{when}, the child's {name}: {status} {words}");
        }
    }
    let read = said.split_once(EVENTS_READ).map(|(_, n)| n);
    read.map(|n| n.lines().next().unwrap().parse().unwrap())
}

#[test]
fn a_model_child_cannot_read_the_file_and_kureha_can() {
    if !common::sandbox_gate("a_model_child_cannot_read_the_file_and_kureha_can") {
        return;
    }
    let root = std::env::temp_dir().join(format!("kureha-calendar-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for dir in ["home", "store", "outer/out", "token"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    let root = root.canonicalize().unwrap();
    drop(store::open(&root.join("store/kureha.db")).unwrap());
    let token = root.join("token/discord");
    std::fs::write(&token, "token\n").unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(root.join("outer/notes"), "content-plain\n").unwrap();
    std::fs::write(root.join("outer/out/calendar.json"), "{}").unwrap();

    let read = refused(&root, "with the setting", true);
    assert_eq!(read, Some(1), "the events kureha itself read in");
    // A file that comes when kureha is not told of it any more.
    let read = refused(&root, "with the setting gone", false);
    assert_eq!(read, None);
    std::fs::remove_dir_all(&root).unwrap();
}

// ---- 11. and 12. the commands

/// `kureha` with `args` on the record at `db`. It ends by itself: it reads the record alone.
#[allow(clippy::disallowed_methods)]
fn kureha(db: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .args(args)
        .env_clear()
        .env("HOME", db.parent().unwrap())
        .env("KUREHA_DB", db)
        .env("KUREHA_TIME_ZONE", "Asia/Tokyo")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let wrong = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{args:?}: {text}{wrong}");
    text
}

#[tokio::test(start_paused = true)]
async fn the_command_prints_the_ref_that_a_forget_takes_and_nothing_a_terminal_obeys() {
    let rig = Rig::new("command");
    assert_eq!(
        kureha(&rig.db, &["calendar"]),
        "記録している予定はありません。\n"
    );
    let title = "赤\u{1b}[31m字\u{9b}2J\u{202e}右";
    let forged = event(
        "x",
        title,
        "2027-01-04T14:00:00Z",
        "2027-01-04T16:00:00Z",
        json!({"place": "部屋\u{7}\u{200b}1"}),
    );
    let days = event("d", "旅行", "2027-01-03", "2027-01-06", json!({}));
    rig.put(&file("2027-01-03T22:55:00Z", vec![forged, days, meeting()]));
    rig.reads_for(1).await;
    // One that is not in the file any more can still be forgotten.
    rig.put(&file("2027-01-03T22:56:00Z", Vec::new()));
    rig.reads_for(1).await;
    let said = kureha(&rig.db, &["calendar"]);
    let hidden = |c: char| (c.is_control() && c != '\n') || "\u{202e}\u{200b}".contains(c);
    assert!(!said.contains(hidden), "{said:?}");
    let lines: Vec<&str> = said.lines().collect();
    assert_eq!(lines.len(), 6, "{said}");
    assert_eq!(lines[0], "2027年1月3日〜2027年1月5日 終日 旅行");
    assert_eq!(
        lines[2],
        "2027年1月4日 10:00〜11:00 週次の打ち合わせ ・ 会議室A"
    );
    let crossing = "2027年1月4日 23:00〜2027年1月5日 1:00 ";
    assert!(lines[4].starts_with(crossing), "{said}");

    let source_ref = lines[3].strip_prefix("  ref: ").unwrap();
    let args = ["forget", "--source", "calendar", "--ref", source_ref];
    let done = kureha(&rig.db, &args);
    assert!(done.contains("を削除しました"), "{done}");
    let said = kureha(&rig.db, &["calendar"]);
    assert_eq!(said.lines().count(), 4, "{said}");
    assert!(!said.contains("週次の打ち合わせ"), "{said}");
}

#[test]
fn doctor_names_the_calendar_among_what_the_service_is_connected_to() {
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("calendar-doctor");
    let _ = std::fs::remove_dir_all(&home);
    for dir in [".config/kureha", "model", "mail/cur", "mail/new"] {
        std::fs::create_dir_all(home.join(dir)).unwrap();
    }
    let with_mode = |path: PathBuf, text: &str, mode: u32| {
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    with_mode(home.join(".config/kureha/discord-token"), "t\n", 0o600);
    with_mode(home.join("model/wrapper"), "#!/bin/sh\n", 0o755);
    let service = |more: &str| {
        let text = format!(
            "KUREHA_PERSON_ID=1\nPATH={}\nKUREHA_MODEL=[\"wrapper\"]\n\
             KUREHA_MODEL_NO_TOOLS=wrapper\nKUREHA_MONEY_CURRENCY=USD\n\
             KUREHA_MONEY_CAP_DAY=1.00\nKUREHA_MONEY_CAP_MONTH=20.00\nKUREHA_MODEL_NAME=m1\n\
             KUREHA_MODEL_PRICES='{{\"m1\":{{\"currency\":\"USD\",\"per_call\":\"0.02\"}}}}'\n{more}",
            home.join("model").display()
        );
        let env = home.join("env");
        std::fs::write(&env, text).unwrap();
        doctor::service(Some(home.clone().into()), &env).line()
    };
    let calendar = "KUREHA_CALENDAR=/nowhere/out/calendar.json\n";
    let folder = home.join("mail").display().to_string();
    let mail = format!("KUREHA_MAIL_DIR={folder}\nKUREHA_MAIL_SELF=me@example.com\n");
    for (more, named) in [
        (String::new(), "。つないでいるもの：なし。"),
        (calendar.to_string(), "。つないでいるもの：カレンダー。"),
        (
            format!("{mail}{calendar}"),
            "。つないでいるもの：メール、カレンダー。",
        ),
    ] {
        let line = service(&more);
        assert!(line.contains(named), "{line}");
    }
}
