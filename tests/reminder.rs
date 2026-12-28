//! kureha#359: the person asks in the DM, in everyday words, to be told of something at a time. The
//! program reads the request itself: a plain one is remembered at once, any other becomes a card
//! that only a press remembers. It is told at its time, once, whatever comes between.
//!
//! Driven through `Bot::handle`, `Bot::promise_loop` and the record, with a Discord stand-in and a
//! model whose calls are counted. No makiba, no network; every text is made up. The wall clock starts
//! on Saturday 2026-12-26 at 10:00 in the person's zone (UTC+9) and is moved by the tests.

use jiff::Timestamp;
use jiff::tz::{self, TimeZone};
use kureha::Error;
use kureha::bot::no_model::Why;
use kureha::bot::{
    Bot, Button, Children, Clock, Config, Discord, ForBot, Incoming, InteractionRef, Log, Model,
    ModelError, Outgoing, Source, awaited,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

#[path = "common/note.rs"]
mod note;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const TEN: &str = "2026-12-26T10:00";

const PLAIN: &str = "金曜の夕方に、振り込みのこと言って";
const AT: &str = "2027年1月1日（金）17:00";
/// A plain request for later the same day.
const TODAY: &str = "18:00に、振り込みのこと言って";

const STOPPED: &str =
    "🔴 覚えていません。kureha は停止していました。「再開」と送ったあとで、もう一度お願いします。";
const CLOSED: &str = "ゲートが閉じています：kureha は停止しました";
const EXAMPLE: &str = "例：金曜の夕方に、振り込みのこと言って";
/// What a resume says of the DMs that go all the same.
const EXCEPT: &str = "頼まれていたお知らせとその確認";
const FAILING: &str = "頼まれていたお知らせを、いまお届けできません";

/// What marks the three kinds of DM among the sends.
const CARD: &str = "確かめてください ・ お知らせ";
const RECEIPT: &str = "覚えました ・ お知らせ";
const DUE: &str = "のお知らせです。";

// ---- the stand-ins

#[derive(Debug, Clone, PartialEq, Eq)]
struct Shown {
    text: String,
    buttons: Vec<Button>,
}

#[derive(Default)]
struct StandIn {
    /// The DMs Discord took, in order; a message's id is its place from 1.
    sent: Mutex<Vec<Shown>>,
    /// The answers to presses.
    replies: Mutex<Vec<String>>,
    /// The DM channel cannot be opened.
    shut: AtomicBool,
    /// The next send with these words waits for `release`.
    hold: Mutex<Option<&'static str>>,
    held: AtomicUsize,
    release: tokio::sync::Notify,
    /// The held send fails once it is released.
    fail: AtomicBool,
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

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.send_note(channel, msg).await.map(|_| ())
    }
    async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        assert_eq!(channel, DM);
        if take_if(&self.hold, &msg.text) {
            self.held.fetch_add(1, Ordering::SeqCst);
            self.release.notified().await;
            if self.fail.swap(false, Ordering::SeqCst) {
                return Err("not taken".to_string());
            }
        }
        let lost = take_if(&self.lose, &msg.text);
        let mut sent = self.sent.lock().unwrap();
        sent.push(Shown {
            text: msg.text,
            buttons: msg.buttons,
        });
        if lost {
            return Err("no answer".to_string());
        }
        Ok(Some(sent.len() as u64))
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        if self.shut.load(Ordering::SeqCst) {
            return Err("cannot be opened".to_string());
        }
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

/// Keeps every prompt and answers with `answer`.
#[derive(Default)]
struct Asked {
    prompts: Mutex<Vec<String>>,
    answer: Mutex<String>,
    /// The record whose every row is forgotten while the model answers.
    forget: Mutex<Option<PathBuf>>,
}

struct Talks(Arc<Asked>);

impl Model for Talks {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.0.prompts.lock().unwrap().push(prompt);
        if let Some(path) = self.0.forget.lock().unwrap().take() {
            forget(&path);
        }
        Ok(self.0.answer.lock().unwrap().clone())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// The wall clock: runs with tokio's, and is moved by [`Wall::set`].
struct Wall {
    base: Mutex<(Timestamp, tokio::time::Instant)>,
    /// Opens this gate at the next read: a resume that comes while an event is being taken in.
    resumes: Mutex<Option<Arc<Children>>>,
}

impl Wall {
    fn set(&self, local: &str) {
        *self.base.lock().unwrap() = (at(local), tokio::time::Instant::now());
    }
}

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        if let Some(gate) = self.resumes.lock().unwrap().take() {
            gate.set_open(true);
        }
        let (base, start) = *self.base.lock().unwrap();
        base.checked_add(jiff::SignedDuration::try_from(start.elapsed()).unwrap())
            .unwrap()
    }
}

/// makiba's screen with one entry that recommends `0`.
struct Screen(String);

impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        let entry = serde_json::json!({"id": 7, "version": "v7", "task_id": "r1-7", "project": "a",
            "age_s": 60, "recommended_answer": self.0});
        let model = serde_json::json!({"answers": {"entries": [entry]}});
        Ok(serde_json::json!({"interface": 3, "model": model}).to_string())
    }
}

// ---- the rig

fn zone() -> TimeZone {
    TimeZone::fixed(tz::offset(9))
}

/// A clock time in the person's zone.
fn at(local: &str) -> Timestamp {
    zone().to_timestamp(local.parse().unwrap()).unwrap()
}

fn fresh_db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("reminder-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn config() -> Config {
    Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    }
}

/// A running bot with its promise loop.
struct Rig<M: Model = Talks> {
    path: PathBuf,
    discord: Arc<StandIn>,
    asked: Arc<Asked>,
    wall: Arc<Wall>,
    bot: Bot<StandIn, M>,
    task: JoinHandle<()>,
}

impl<M: Model> Drop for Rig<M> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn rig(name: &str) -> Rig {
    rig_on(fresh_db(name), at(TEN), zone())
}

/// A bot on the record at `path`, started at `now`.
fn rig_on(path: PathBuf, now: Timestamp, zone: TimeZone) -> Rig {
    let discord = Arc::new(StandIn::default());
    let asked = Arc::new(Asked::default());
    *asked.answer.lock().unwrap() = "an answer".to_string();
    let events = Arc::new(EventLog::open(&path).unwrap());
    let model = Talks(asked.clone());
    let bot = Bot::with_events(config(), discord.clone(), model, Arc::new(Quiet), events);
    run(bot, path, discord, asked, now, zone)
}

fn run<M: Model>(
    bot: Bot<StandIn, M>,
    path: PathBuf,
    discord: Arc<StandIn>,
    asked: Arc<Asked>,
    now: Timestamp,
    zone: TimeZone,
) -> Rig<M> {
    let wall = Arc::new(Wall {
        base: Mutex::new((now, tokio::time::Instant::now())),
        resumes: Mutex::new(None),
    });
    bot.set_clock(wall.clone());
    bot.set_time_zone(zone);
    let looper = bot.clone();
    let task = tokio::spawn(async move { looper.promise_loop().await });
    Rig {
        path,
        discord,
        asked,
        wall,
        bot,
        task,
    }
}

fn dm(text: &str) -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: PERSON,
        text: text.into(),
    }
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

impl<M: Model> Rig<M> {
    async fn say(&self, text: &str) {
        self.bot.handle(dm(text)).await.unwrap();
        settle(3).await;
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

    fn prompts(&self) -> Vec<String> {
        self.asked.prompts.lock().unwrap().clone()
    }

    /// The button called `label` of the newest DM that has it.
    fn button(&self, label: &str) -> Button {
        let sent = self.sent();
        let mut all = sent.iter().rev().flat_map(|s| &s.buttons);
        let found = all.find(|b| b.label == label).cloned();
        found.unwrap_or_else(|| panic!("no button {label}: {sent:#?}"))
    }

    fn press_event(&self, button: &Button) -> Incoming {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let id = NEXT.fetch_add(1, Ordering::SeqCst) as u64;
        Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id,
                token: format!("t{id}"),
            },
            custom_id: button.custom_id.clone(),
        }
    }

    /// Presses `button` and returns what is answered.
    async fn press(&self, button: &Button) -> String {
        self.bot.handle(self.press_event(button)).await.unwrap();
        settle(3).await;
        self.reply()
    }

    fn reply(&self) -> String {
        let replies = self.discord.replies.lock().unwrap();
        replies.last().cloned().unwrap_or_default()
    }

    /// The states and words in the record.
    fn reminders(&self) -> Vec<(String, String)> {
        reminders(&self.path)
    }

    fn states(&self) -> Vec<String> {
        self.reminders().into_iter().map(|r| r.0).collect()
    }

    fn sql(&self, sql: &str) {
        let conn = store::open(&self.path).unwrap();
        conn.execute_batch(sql).unwrap();
    }

    /// Moves the wall clock, and lets the loop wake.
    async fn come_to(&self, local: &str) {
        self.wall.set(local);
        settle(61).await;
    }

    /// Asks plainly, and holds that it is remembered: what every case here rests on.
    async fn remembered(&self, text: &str) {
        let before = self.taken(RECEIPT);
        self.say(text).await;
        let sent = self.texts();
        assert_eq!(self.taken(RECEIPT), before + 1, "no receipt: {sent:#?}");
    }
}

/// Empty also where the record has no such table.
fn reminders(path: &Path) -> Vec<(String, String)> {
    let conn = Connection::open(path).unwrap();
    let Ok(mut stmt) = conn.prepare("SELECT state, body FROM reminder ORDER BY id") else {
        return Vec::new();
    };
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn forget(path: &Path) {
    let mut conn = store::open(path).unwrap();
    store::forget_before(&mut conn, at("2100-01-01T00:00"), Timestamp::now()).unwrap();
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

fn labels(shown: &Shown) -> Vec<&str> {
    shown.buttons.iter().map(|b| b.label.as_str()).collect()
}

fn receipt(at: &str, body: &str) -> String {
    format!(
        "-# 🔵 覚えました ・ お知らせ\n## {at} にお知らせします\n> {body}\nこの DM で、あなただけにお知らせします。"
    )
}

fn card(title: &str, body: &str) -> String {
    format!(
        "-# 🟡 確かめてください ・ お知らせ\n## {title}\n> {body}\nまだ覚えていません。ボタンを押すと覚えて、この DM で、あなただけにお知らせします。"
    )
}

fn maybe(body: &str) -> String {
    format!(
        "-# ⚪ お知らせの頼みでしたか？\n## この日時にお知らせすることもできます\n> {body}\nまだ覚えていません。いらないときは、そのままでかまいません。"
    )
}

fn due(body: &str, asked: &str, at: &str) -> String {
    format!("-# 🔔 お知らせの時刻です\n## {body}\n{asked}に頼まれた、{at} のお知らせです。")
}

fn due_late(body: &str, asked: &str, at: &str) -> String {
    format!(
        "-# 🔔 遅れてのお知らせです\n## {body}\n{asked}に頼まれた、{at} のお知らせです。\nその時刻にお届けできませんでした。"
    )
}

// ---- 1. the sentences

#[tokio::test(start_paused = true)]
async fn the_owners_example_is_remembered_and_told_once_at_its_time() {
    for (n, text) in [
        PLAIN,
        "金曜の夕方に振り込みのこと言って",
        "金曜の夕方、振り込みのこと言って",
        "金曜の夕方 振り込みのこと言って",
        "金曜の夕方に、振り込みの件を言って",
        "金曜の夕方に、振り込みのことを教えて",
        "金曜の夕方に、振り込みのこと知らせて",
        "振り込みのこと、金曜の夕方に言って",
        "金曜の夕方に振り込みを知らせて",
        "金曜の夕方に薬飲んでって言って",
    ]
    .into_iter()
    .enumerate()
    {
        let r = rig(&format!("example-{n}"));
        let body = if text.contains("薬") {
            "薬飲んで"
        } else {
            "振り込み"
        };
        r.say(text).await;
        assert_eq!(r.texts(), [receipt(AT, body)], "{text}");
        assert_eq!(labels(&r.sent()[0]), ["取り消す"]);
        // 16:58:30: not before its time.
        r.wall.set("2027-01-01T16:58:30");
        settle(65).await;
        assert_eq!(r.sent().len(), 1, "{text}: too early");
        settle(90).await;
        let told = due(body, "2026年12月26日（土）", "1月1日（金）17:00");
        assert_eq!(r.texts()[1..], [told], "{text}");
        r.come_to("2027-01-02T17:00").await;
        assert_eq!(r.sent().len(), 2, "{text}: told once");
        assert_eq!(r.prompts(), Vec::<String>::new(), "{text}: no model");
    }
}

#[tokio::test(start_paused = true)]
async fn what_is_not_plain_is_asked_about_and_nothing_is_remembered() {
    let friday = "2027年1月1日（金）17:00 に知らせる";
    let one = "この日時にお知らせしますか？";
    let answer = || "an answer".to_string();
    let lacks = "-# 🟡 まだ覚えていません ・ お知らせ\n## ";
    // The model could read it (kureha#373), and here handed nothing in.
    let not_yet =
        "⚪ お知らせは、まだ覚えていません。いつ、何をお知らせするか、そのまま話しかけてください。"
            .to_string();
    type Row<'a> = (&'a str, Vec<String>, Vec<&'a str>);
    let cards: Vec<Row> = vec![
        (
            "金曜の夕方振り込みのこと言って",
            vec![card(one, "振り込み")],
            vec![friday, "やめる"],
        ),
        (
            "金曜の夕方に振り込みを教えて",
            vec![card(one, "振り込み")],
            vec![friday, "やめる"],
        ),
        (
            "金曜の夕方に田中さんに遅れるって言って",
            vec![card(one, "田中さんに遅れる")],
            vec![friday, "やめる"],
        ),
        (
            "金曜に、振り込みのこと言って",
            vec![card("いつお知らせしますか？", "振り込み")],
            vec!["2027年1月1日（金）9:00 に知らせる", friday, "やめる"],
        ),
        (
            "夕方に、振り込みのこと言って",
            vec![card(one, "振り込み")],
            vec!["12月26日（土）17:00 に知らせる", "やめる"],
        ),
        (
            "今日9:00に振込をリマインドして",
            vec![card(
                "12月26日（土）9:00 は、もう過ぎています。次の日時にしますか？",
                "振込",
            )],
            vec!["12月27日（日）9:00 に知らせる", "やめる"],
        ),
        (
            "金曜の夕方の振り込みのこと教えて",
            vec![maybe("振り込み"), answer()],
            vec![friday, "やめる"],
        ),
        (
            "明日9:00の会議の場所を教えて",
            vec![maybe("会議の場所"), answer()],
            vec!["12月27日（日）9:00 に知らせる", "やめる"],
        ),
        (
            "金曜の夕方に言って",
            vec![format!(
                "{lacks}何をお知らせしますか？\n内容と日時をいっしょに送ってください。\n{EXAMPLE}"
            )],
            vec![],
        ),
        (
            "2月30日9:00に、振り込みのこと言って",
            vec![format!(
                "{lacks}いつお知らせしますか？\nその日付はありません。内容と日時をいっしょに送ってください。\n{EXAMPLE}"
            )],
            vec![],
        ),
        (
            "会議の10分前にリマインドして",
            vec![not_yet.clone(), answer()],
            vec![],
        ),
    ];
    for (n, (text, mut expected, buttons)) in cards.into_iter().enumerate() {
        let r = rig(&format!("asked-{n}"));
        r.say(text).await;
        // The card and the ordinary answer go their own ways.
        let mut texts = r.texts();
        texts.sort();
        expected.sort();
        assert_eq!(texts, expected, "{text}");
        let shown: Vec<&str> = buttons;
        let sent = r.sent();
        let all: Vec<&str> = sent.iter().flat_map(labels).collect();
        assert_eq!(all, shown, "{text}");
        assert!(!r.states().contains(&"waiting".to_string()), "{text}");
        let talks = expected.contains(&answer());
        assert_eq!(r.prompts().len(), usize::from(talks), "{text}");
        for prompt in r.prompts() {
            assert!(prompt.contains(text), "{prompt}");
            let told = prompt.contains("Do not say that you will remind");
            let offered = note::word(&prompt).is_some() && note::without(&prompt) == text;
            let open = expected.contains(&not_yet);
            assert_eq!((told, offered), (!open, open), "{prompt}");
        }
        // Nothing comes of it by itself.
        r.come_to("2027-01-01T17:01").await;
        assert_eq!(r.taken(DUE), 0, "{text}");
    }
}

#[tokio::test(start_paused = true)]
async fn ordinary_talk_shows_nothing_and_only_the_persons_own_message_asks() {
    let r = rig("talk");
    let talk = [
        "明日の天気を教えて",
        "金曜の夕方に、振り込みのことよろしく",
        "金曜の夕方に、振り込みのこと教えてもらえると助かる",
        "金曜の夕方に振り込みしなきゃ",
        "振り込みのこと言って",
        "週末に、振り込みのこと言って",
        "来月の頭に、振り込みのこと言って",
        "昨日の夕方の振り込みのこと言って",
        "言って、金曜の夕方に振り込みのこと",
        // Several pasted lines.
        "お世話になります。\n金曜の夕方に、振り込みのこと言って",
    ];
    for (n, text) in talk.into_iter().enumerate() {
        r.say(text).await;
        assert_eq!(r.texts(), vec!["an answer"; n + 1], "{text}");
        assert!(!r.prompts()[n].contains("Do not say that you will remind"));
    }
    // A model that answers with a request asks for nothing.
    *r.asked.answer.lock().unwrap() = PLAIN.to_string();
    r.say("hi").await;
    *r.asked.answer.lock().unwrap() = "[]".to_string();
    // Another user, and the person in a guild.
    for (author, guild) in [(2, None), (PERSON, Some(5))] {
        let ev = Incoming::Message {
            channel: DM,
            guild,
            author,
            text: PLAIN.into(),
        };
        r.bot.handle(ev).await.unwrap();
    }
    // makiba's screen.
    let mut conn = store::open(&r.path).unwrap();
    let screen = Arc::new(Screen(PLAIN.to_string()));
    r.bot.announce_pending(&screen, &mut conn).await.unwrap();
    // A mail.
    let mail = r.path.with_file_name("mail");
    for dir in ["new", "cur", "tmp"] {
        std::fs::create_dir_all(mail.join(dir)).unwrap();
    }
    let raw = format!(
        "From: ann@example.com\r\nTo: me@example.com\r\nSubject: {PLAIN}\r\nMessage-ID: <m1@example.com>\r\nDate: {}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{PLAIN}\r\n",
        jiff::fmt::rfc2822::to_string(&Timestamp::now().in_tz("UTC").unwrap()).unwrap()
    );
    std::fs::write(mail.join("new/1.m1.host"), raw).unwrap();
    r.bot.set_awaited(awaited::Settings {
        mail_dir: Some(mail),
        self_addrs: vec!["me@example.com".to_string()],
        days: 3,
    });
    let reader = r.bot.clone();
    let reading = tokio::spawn(async move { reader.mail_loop().await });
    settle(130).await;
    reading.abort();
    let there = holding(&r.path, PLAIN);
    assert!(there.iter().any(|t| t.starts_with("source_observation")));
    assert_eq!(r.reminders(), Vec::new());
    assert_eq!(r.taken("お知らせします"), 0);
    // The same words from the person are a request.
    r.remembered(PLAIN).await;
    assert_eq!(
        r.reminders(),
        [("waiting".to_string(), "振り込み".to_string())]
    );
}

// ---- 2. the crossings

/// A request that a stop ends: on its way, closed, over before the message was read, or come and gone
/// before its task runs. Nothing is remembered, and the person is told so.
#[tokio::test(start_paused = true)]
async fn a_request_is_not_remembered_against_a_stop() {
    for case in [
        "on its way",
        "closed",
        "resumed in between",
        "come and gone",
    ] {
        let r = rig(&format!("stop-request-{}", case.replace(' ', "-")));
        r.remembered("明日の夕方に、電話のこと言って").await;
        let said: &[&str] = match case {
            "on its way" => {
                let stop = r.bot.handle(dm("stop"));
                r.bot.handle(dm(TODAY)).await.unwrap();
                stop.await.unwrap();
                // The gate may be closed by the time its task runs.
                &[STOPPED, CLOSED]
            }
            "closed" => {
                r.say("stop").await;
                r.say(TODAY).await;
                &[CLOSED]
            }
            "resumed in between" => {
                r.say("stop").await;
                *r.wall.resumes.lock().unwrap() = Some(r.bot.children().clone());
                r.say(TODAY).await;
                &[STOPPED]
            }
            _ => {
                let task = r.bot.handle(dm(TODAY));
                r.bot.children().set_open(false);
                r.bot.children().set_open(true);
                task.await.unwrap();
                &[STOPPED]
            }
        };
        settle(5).await;
        let told: usize = said.iter().map(|s| r.taken(s)).sum();
        assert_eq!(told, 1, "{case}: {:#?}", r.texts());
        assert_eq!(r.states(), ["waiting"], "{case}: {:?}", r.reminders());
        r.say("resume").await;
        settle(130).await;
        assert_eq!(r.states(), ["waiting"], "{case}: a resume brings it back");
        assert_eq!(r.taken(RECEIPT), 1, "{case}");
        // Once more, as the answer says.
        r.remembered(TODAY).await;
    }
}

/// The same for a press on a card's time: the card stays and works afterwards.
#[tokio::test(start_paused = true)]
async fn a_press_on_a_time_is_not_taken_against_a_stop() {
    for case in ["closed", "resumed in between", "come and gone"] {
        let r = rig(&format!("stop-press-{}", case.replace(' ', "-")));
        r.say("夕方に、振り込みのこと言って").await;
        assert_eq!(r.taken(CARD), 1, "{:#?}", r.texts());
        let take = r.button("12月26日（土）17:00 に知らせる");
        if case != "come and gone" {
            r.say("stop").await;
        }
        if case == "resumed in between" {
            // The gate opens again between the press and its task.
            let task = r.bot.handle(r.press_event(&take));
            r.bot.children().set_open(true);
            task.await.unwrap();
        } else if case == "come and gone" {
            let task = r.bot.handle(r.press_event(&take));
            r.bot.children().set_open(false);
            r.bot.children().set_open(true);
            task.await.unwrap();
        } else {
            r.press(&take).await;
        }
        assert_eq!(r.reply(), STOPPED, "{case}");
        assert_eq!(r.states(), ["asked"], "{case}");
        r.say("resume").await;
        let took = "🔵 覚えました：12月26日（土）17:00";
        assert_eq!(r.press(&take).await, took, "{case}");
        assert_eq!(r.taken(RECEIPT), 1, "{case}");
    }
}

/// A stop that arrives while the write waits for another process's is still in time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_during_the_wait_for_the_record_is_in_time() {
    let r = rig("stop-write");
    // Real time here: the paused clock would run ahead of the other process.
    let until = |what: &'static str, done: Box<dyn Fn() -> bool>| async move {
        let start = std::time::Instant::now();
        while !done() {
            assert!(start.elapsed().as_secs() < 60, "watchdog: {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    r.bot.handle(dm(PLAIN)).await.unwrap();
    let discord = r.discord.clone();
    let receipts = move || {
        let sent = discord.sent.lock().unwrap();
        sent.iter().any(|s| s.text.contains(RECEIPT))
    };
    until("the first receipt", Box::new(receipts)).await;

    let other = Connection::open(&r.path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let request = r.bot.handle(dm(TODAY));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stop = r.bot.handle(dm("stop"));
    other.execute_batch("ROLLBACK").unwrap();
    request.await.unwrap();
    stop.await.unwrap();
    assert_eq!(r.states(), ["waiting"], "{:?}", r.reminders());
    let told = r.taken(STOPPED) + r.taken(CLOSED);
    assert_eq!(told, 1, "{:#?}", r.texts());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Card,
    Receipt,
    Due,
}

impl Kind {
    fn mark(self) -> &'static str {
        match self {
            Kind::Card => CARD,
            Kind::Receipt => RECEIPT,
            Kind::Due => DUE,
        }
    }

    /// Up to where the next step writes this kind's DM.
    async fn before(self, r: &Rig) {
        if self == Kind::Due {
            r.remembered(TODAY).await;
        }
    }

    /// Lets it be written and tried.
    async fn bring(self, r: &Rig) {
        match self {
            Kind::Card => r.say("夕方に、振り込みのこと言って").await,
            Kind::Receipt => r.say(TODAY).await,
            Kind::Due => r.come_to("2026-12-26T18:00").await,
        }
    }
}

const KINDS: [Kind; 3] = [Kind::Card, Kind::Receipt, Kind::Due];

/// A DM of `kind` that waits in the outbox behind a send Discord does not answer for.
async fn waiting_behind(kind: Kind, name: &str) -> Rig {
    let r = rig(&format!("{name}-{kind:?}"));
    kind.before(&r).await;
    *r.discord.hold.lock().unwrap() = Some("an answer");
    r.say("hi").await;
    kind.bring(&r).await;
    assert_eq!(r.taken(kind.mark()), 0);
    assert!(!r.reminders().is_empty(), "{kind:?}: nothing was kept");
    r
}

#[tokio::test(start_paused = true)]
async fn a_dm_that_a_stop_dropped_comes_once_after_the_resume() {
    for kind in KINDS {
        let r = waiting_behind(kind, "stop-queued").await;
        r.say("stop").await;
        settle(130).await;
        r.say("resume").await;
        let said = r.texts().into_iter().find(|t| t.contains(EXCEPT));
        assert!(said.is_some(), "{kind:?}: {:#?}", r.texts());
        r.discord.release.notify_one();
        settle(200).await;
        assert_eq!(r.taken(kind.mark()), 1, "{kind:?}: {:#?}", r.texts());
    }
}

#[tokio::test(start_paused = true)]
async fn a_dm_that_was_not_sent_comes_once_after_a_restart() {
    for kind in KINDS {
        let r = waiting_behind(kind, "restart").await;
        let (path, now) = (r.path.clone(), r.wall.now());
        drop(r);
        let r = rig_on(path, now, zone());
        settle(200).await;
        assert_eq!(r.taken(kind.mark()), 1, "{kind:?}: {:#?}", r.texts());
    }
}

#[tokio::test(start_paused = true)]
async fn a_forgotten_dm_is_not_sent_and_leaves_no_words() {
    for kind in KINDS {
        let r = waiting_behind(kind, "forget").await;
        assert!(!holding(&r.path, "振り込み").is_empty());
        forget(&r.path);
        r.discord.release.notify_one();
        settle(200).await;
        assert_eq!(r.taken(kind.mark()), 0, "{kind:?}");
        assert_eq!(r.reminders(), Vec::new(), "{kind:?}");
        assert_eq!(holding(&r.path, "振り込み"), Vec::<String>::new());
        r.come_to("2026-12-26T19:00").await;
        assert_eq!(r.taken(DUE), 0, "{kind:?}");
    }
    // One whose DM was sent: its button finds nothing.
    let r = rig("forget-sent");
    r.remembered(TODAY).await;
    let cancel = r.button("取り消す");
    r.say("夕方に、電話のこと言って").await;
    let take = r.button("12月26日（土）17:00 に知らせる");
    forget(&r.path);
    let unknown = "⚪ このボタンのお知らせは、kureha の記録にありません。";
    assert_eq!(r.press(&cancel).await, unknown);
    assert_eq!(r.press(&take).await, unknown);
    r.come_to("2026-12-26T18:01").await;
    assert_eq!(r.taken(DUE), 0);
}

/// A stop while Discord is taking the DM: what it takes counts, also while the resume is over
/// before it answers; what it does not take comes again.
#[tokio::test(start_paused = true)]
async fn a_dm_in_flight_at_a_stop_comes_once() {
    for kind in KINDS {
        for (fails, resumed_first) in [(false, false), (false, true), (true, false), (true, true)] {
            let r = rig(&format!("flight-{kind:?}-{fails}-{resumed_first}"));
            let case = format!("{kind:?} fails={fails} resumed_first={resumed_first}");
            kind.before(&r).await;
            *r.discord.hold.lock().unwrap() = Some(kind.mark());
            kind.bring(&r).await;
            assert_eq!(r.discord.held.load(Ordering::SeqCst), 1, "{case}");
            r.discord.fail.store(fails, Ordering::SeqCst);
            r.say("stop").await;
            if resumed_first {
                r.say("resume").await;
                settle(130).await;
                assert_eq!(r.taken(kind.mark()), 0, "{case}: its end is waited for");
                r.discord.release.notify_one();
            } else {
                r.discord.release.notify_one();
                settle(5).await;
                r.say("resume").await;
            }
            settle(200).await;
            assert_eq!(r.taken(kind.mark()), 1, "{case}: {:#?}", r.texts());
        }
    }
}

/// Discord took the DM and the record cannot say so: no second one goes, not even after a stop has
/// marked the row `dropped`.
#[tokio::test(start_paused = true)]
async fn a_dm_whose_mark_failed_is_not_sent_again() {
    for kind in KINDS {
        for stop in [false, true] {
            let r = rig(&format!("mark-{kind:?}-{stop}"));
            kind.before(&r).await;
            *r.discord.hold.lock().unwrap() = Some(kind.mark());
            kind.bring(&r).await;
            r.sql(
                "CREATE TRIGGER no_mark BEFORE UPDATE OF state ON notice
                 WHEN NEW.state = 'sent' BEGIN SELECT RAISE(ABORT, 'no mark'); END;",
            );
            r.discord.release.notify_one();
            settle(2).await;
            assert_eq!(r.taken(kind.mark()), 1, "{kind:?} stop={stop}");
            if stop {
                r.say("stop").await;
            }
            r.sql("DROP TRIGGER no_mark;");
            if stop {
                r.say("resume").await;
            }
            settle(200).await;
            assert_eq!(r.taken(kind.mark()), 1, "{kind:?} stop={stop}");
            let conn = Connection::open(&r.path).unwrap();
            let left: i64 = conn
                .query_row(
                    "SELECT count(*) FROM notice WHERE state <> 'sent'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(left, 0, "{kind:?} stop={stop}: the mark is written later");
        }
    }
}

/// Rather twice than never; both name the one row.
#[tokio::test(start_paused = true)]
async fn a_dm_whose_answer_was_lost_may_come_twice_and_is_one_reminder() {
    for kind in KINDS {
        let r = rig(&format!("lost-{kind:?}"));
        kind.before(&r).await;
        *r.discord.lose.lock().unwrap() = Some(kind.mark());
        kind.bring(&r).await;
        settle(200).await;
        let sent = r.sent();
        let both: Vec<&Shown> = sent
            .iter()
            .filter(|s| s.text.contains(kind.mark()))
            .collect();
        assert_eq!(both.len(), 2, "{kind:?}");
        assert_eq!(both[0], both[1], "{kind:?}");
        assert_eq!(r.reminders().len(), 1, "{kind:?}");
    }
}

/// A time that passes while kureha is stopped or not running is told afterwards, as a late one.
#[tokio::test(start_paused = true)]
async fn a_time_that_passed_meanwhile_is_told_late_and_once() {
    let late = due_late("振り込み", "12月26日（土）", "12月26日（土）18:00");
    // Stopped.
    let r = rig("late-stop");
    r.remembered(TODAY).await;
    r.say("stop").await;
    r.come_to("2026-12-26T19:30").await;
    assert_eq!(r.taken(DUE), 0, "nothing goes while the gate is closed");
    r.say("resume").await;
    assert!(r.texts().iter().any(|t| t.contains(EXCEPT)));
    settle(130).await;
    assert_eq!(r.texts().iter().filter(|t| **t == late).count(), 1);
    assert_eq!(r.taken(DUE), 1);
    // With nothing left to tell, a resume says what it always said.
    r.say("stop").await;
    let before = r.taken(EXCEPT);
    r.say("resume").await;
    assert_eq!(r.taken(EXCEPT), before);

    // Not running; and a kill right after the time was found, before its DM went.
    let r = rig("late-restart");
    r.remembered(TODAY).await;
    let path = r.path.clone();
    drop(r);
    let r = rig_on(path.clone(), at("2026-12-26T18:30"), zone());
    r.discord.shut.store(true, Ordering::SeqCst);
    settle(130).await;
    assert_eq!(r.states(), ["told"], "found while no DM can be opened");
    drop(r);
    let r = rig_on(path, at("2026-12-26T18:31"), zone());
    settle(130).await;
    assert_eq!(r.texts(), [late]);
}

/// A write that fails remembers nothing and changes nothing, and is said.
#[tokio::test(start_paused = true)]
async fn a_write_that_fails_is_said() {
    let r = rig("unwritten");
    r.say("夕方に、振り込みのこと言って").await;
    assert_eq!(r.taken(CARD), 1, "{:#?}", r.texts());
    r.remembered(TODAY).await;
    let take = r.button("12月26日（土）17:00 に知らせる");
    let (no, cancel) = (r.button("やめる"), r.button("取り消す"));
    let before = r.reminders();
    r.sql(
        "CREATE TRIGGER no_new BEFORE INSERT ON reminder
         BEGIN SELECT RAISE(ABORT, 'no new'); END;
         CREATE TRIGGER no_change BEFORE UPDATE ON reminder
         BEGIN SELECT RAISE(ABORT, 'no change'); END;",
    );
    for text in [PLAIN, "金曜に、振り込みのこと言って"] {
        r.say(text).await;
        assert_eq!(
            r.texts().pop().unwrap(),
            "-# 🔴 覚えられませんでした ・ お知らせ\n## お知らせを記録できませんでした\nもう一度送ってください。詳細は kureha のログにあります。"
        );
    }
    for button in [&take, &no, &cancel] {
        assert_eq!(
            r.press(button).await,
            "🔴 記録に書けなかったため、何も変えていません。詳細は kureha のログにあります。"
        );
    }
    assert_eq!(r.reminders(), before);
    r.sql("DROP TRIGGER no_new; DROP TRIGGER no_change;");
    let took = "🔵 覚えました：12月26日（土）17:00";
    assert_eq!(r.press(&take).await, took);
}

/// The loop that cannot write says so once, and the reminder comes when it can.
#[tokio::test(start_paused = true)]
async fn a_record_that_fails_at_the_time_is_said_once_and_the_reminder_comes() {
    let r = rig("failing");
    r.remembered(TODAY).await;
    r.sql(
        "CREATE TRIGGER not_told BEFORE UPDATE ON reminder WHEN NEW.state = 'told'
         BEGIN SELECT RAISE(ABORT, 'not told'); END;",
    );
    r.come_to("2026-12-26T18:00").await;
    settle(600).await;
    assert_eq!(r.taken(FAILING), 1, "{:#?}", r.texts());
    assert_eq!(r.taken(DUE), 0);
    r.sql("DROP TRIGGER not_told;");
    settle(130).await;
    assert_eq!(r.taken(DUE), 1);
    assert_eq!(r.taken("遅れてのお知らせです"), 1);
    assert_eq!(r.taken(FAILING), 1);
}

// ---- 3. the presses

#[tokio::test(start_paused = true)]
async fn any_time_of_a_card_can_be_pressed_once() {
    let morning = "2027年1月1日（金）9:00";
    for (n, chosen) in [morning, AT].into_iter().enumerate() {
        let r = rig(&format!("press-{n}"));
        r.say("金曜に、振り込みのこと言って").await;
        assert_eq!(r.taken(CARD), 1, "{:#?}", r.texts());
        let first = r.button(&format!("{chosen} に知らせる"));
        let other = r.button(&format!("{} に知らせる", [AT, morning][n]));
        assert_eq!(r.press(&first).await, format!("🔵 覚えました：{chosen}"));
        assert_eq!(r.texts()[1..], [receipt(chosen, "振り込み")]);
        // The second press, on any button, changes nothing.
        let again = format!("🔵 もう覚えています：{chosen}");
        assert_eq!(r.press(&first).await, again);
        assert_eq!(r.press(&other).await, again);
        assert_eq!(r.press(&r.button("やめる")).await, again);
        assert_eq!(r.states(), ["waiting"]);
        settle(130).await;
        assert_eq!(r.taken(RECEIPT), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn declined_cancelled_and_old_ones_leave_no_words_and_are_not_told() {
    let r = rig("over");
    let nowhere = || assert_eq!(holding(&r.path, "振り込み"), Vec::<String>::new());
    r.say("夕方に、振り込みのこと言って").await;
    assert_eq!(r.taken(CARD), 1, "{:#?}", r.texts());
    let take = r.button("12月26日（土）17:00 に知らせる");
    let declined = "⚪ 覚えていません。この確認は終わりにしました。";
    assert_eq!(r.press(&r.button("やめる")).await, declined);
    nowhere();
    assert_eq!(r.press(&take).await, declined);

    // Cancelled, also while kureha is stopped.
    r.remembered(TODAY).await;
    r.say("stop").await;
    let cancel = r.button("取り消す");
    assert_eq!(
        r.press(&cancel).await,
        "⚪ 取り消しました。12月26日（土）18:00 のお知らせはしません。"
    );
    nowhere();
    let before = "⚪ このお知らせは、もう取り消してあります。";
    assert_eq!(r.press(&cancel).await, before);
    r.say("resume").await;

    // A day old: found by the loop, or by a press right after a resume.
    r.say("夕方に、振り込みのこと言って").await;
    let take = r.button("12月26日（土）17:00 に知らせる");
    let old = "🟡 この確認は古くなりました（24時間）。覚えていません。";
    r.come_to("2026-12-27T10:30").await;
    nowhere();
    assert_eq!(r.press(&take).await, old);
    r.say("夕方に、振り込みのこと言って").await;
    let take = r.button("12月27日（日）17:00 に知らせる");
    r.say("stop").await;
    r.wall.set("2026-12-28T12:00");
    let resume = r.bot.handle(dm("resume"));
    r.bot.children().set_open(true);
    assert_eq!(r.press(&take).await, old);
    resume.await.unwrap();
    nowhere();

    r.come_to("2026-12-29T00:00").await;
    assert_eq!(r.taken(DUE), 0, "{:#?}", r.texts());
}

#[tokio::test(start_paused = true)]
async fn a_time_that_is_over_is_neither_taken_nor_cancelled() {
    let r = rig("past");
    r.say("今日、振り込みのこと言って").await;
    assert_eq!(r.taken(CARD), 1, "{:#?}", r.texts());
    let take = r.button("12月26日（土）17:00 に知らせる");
    r.remembered(TODAY).await;
    let cancel = r.button("取り消す");
    r.come_to("2026-12-26T18:00").await;
    assert_eq!(r.taken(DUE), 1);
    let past = "🟡 この時刻はもう過ぎています。覚えていません。";
    assert_eq!(r.press(&take).await, past);
    let late = "⚪ このお知らせは、もう時刻になりました。取り消せません。";
    assert_eq!(r.press(&cancel).await, late);
    settle(130).await;
    assert_eq!(r.taken(DUE), 1);
}

#[tokio::test(start_paused = true)]
async fn the_same_words_and_time_are_one_reminder() {
    let r = rig("same");
    r.remembered(PLAIN).await;
    r.say(PLAIN).await;
    let there =
        format!("-# 🔵 覚えています ・ お知らせ\n## 同じお知らせを、もう覚えています：{AT}");
    assert_eq!(r.texts().pop().unwrap(), there);
    // Two cards for one time.
    let ask = "金曜の夕方に振り込みを教えて";
    r.say(ask).await;
    let take = r.button(&format!("{AT} に知らせる"));
    let again = format!("🔵 もう覚えています：{AT}");
    assert_eq!(r.press(&take).await, again);
    assert_eq!(r.press(&take).await, again);
    r.come_to("2027-01-01T17:00").await;
    settle(130).await;
    assert_eq!(r.taken(DUE), 1);
    assert_eq!(r.taken(RECEIPT), 1);
}

// ---- 4. forget

/// A forget while the model answers a message that was a card too, with an answer that repeats the
/// words.
#[tokio::test(start_paused = true)]
async fn a_forget_during_the_answer_leaves_no_words() {
    let r = rig("forget-answer");
    r.remembered("明日の夕方に、電話のこと言って").await;
    *r.asked.answer.lock().unwrap() = "振り込みは銀行です。".to_string();
    *r.asked.forget.lock().unwrap() = Some(r.path.clone());
    r.say("金曜の夕方の振り込みのこと教えて").await;
    settle(130).await;
    assert_eq!(r.prompts().len(), 1);
    assert_eq!(r.taken("振り込みは銀行です。"), 1);
    assert_eq!(holding(&r.path, "振り込み"), Vec::<String>::new());
    assert_eq!(r.reminders(), Vec::new());
}

/// The built program with a cleared environment and made-up files.
// Each command here ends by itself: `forget` works on the record alone, and every start has a wrong
// setting.
#[allow(clippy::disallowed_methods)]
fn kureha(db: &Path, args: &[&str], env: &[(&str, &str)]) -> std::process::Output {
    let dir = db.parent().unwrap();
    let token = dir.join("token/discord");
    std::fs::create_dir_all(token.parent().unwrap()).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(&token, "token\n").unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    Command::new(env!("CARGO_BIN_EXE_kureha"))
        .args(args)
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
        .envs(env.iter().copied())
        .output()
        .unwrap()
}

/// `kureha forget --before` counts what waited or was told, and what had not come yet; it takes what
/// was asked for before that time, in any state, and nothing newer.
#[tokio::test(start_paused = true)]
async fn forget_counts_the_reminders_and_those_still_to_come() {
    let r = rig("forget-counts");
    r.remembered(TODAY).await;
    let row = |state: &str, due: Option<&str>, made: &str| {
        let conn = store::open(&r.path).unwrap();
        conn.execute(
            "INSERT INTO reminder (account, name, body, state, choices, due_at, late, made_at)
             VALUES (1, lower(hex(randomblob(16))), 'WORDS', ?1, '', ?2, 0, ?3)",
            params![state, due, made],
        )
        .unwrap();
    };
    r.sql("DELETE FROM reminder;");
    let (over, to_come) = (Some("2001-01-01T00:00:00Z"), Some("2099-01-01T00:00:00Z"));
    let made = "2000-01-01T00:00:00Z";
    row("waiting", to_come, made);
    row("waiting", over, made);
    row("told", over, made);
    row("asked", None, made);
    row("cancelled", to_come, made);
    row("declined", None, made);
    row("lapsed", to_come, made);
    row("waiting", to_come, "2000-01-03T00:00:00Z");
    let out = kureha(
        &r.path,
        &["forget", "--before", "2000-01-02T00:00:00Z"],
        &[],
    );
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{said}");
    let line = "お知らせ 3件も削除しました。このうち 1件は、まだ時刻が来ていませんでした。もうお知らせしません（いま送信中の DM があれば、それだけは届くことがあります）。";
    assert!(said.lines().any(|l| l == line), "{said}");
    assert_eq!(r.reminders().len(), 1, "the newer one stays");
}

// ---- 6. the channel and the cap

#[tokio::test(start_paused = true)]
async fn it_comes_once_the_dm_can_be_opened_and_whatever_the_days_cap_is() {
    let r = rig("channel");
    r.bot.set_non_urgent_cap(0);
    r.discord.shut.store(true, Ordering::SeqCst);
    r.say(TODAY).await;
    settle(130).await;
    assert_eq!(r.sent(), Vec::new());
    r.discord.shut.store(false, Ordering::SeqCst);
    settle(130).await;
    assert_eq!(r.taken(RECEIPT), 1, "{:#?}", r.texts());
    r.come_to("2026-12-26T18:00").await;
    assert_eq!(r.taken(DUE), 1);
    let day = store::DayCap {
        from: at("2026-12-26T00:00"),
        to: at("2026-12-27T00:00"),
        limit: 9,
    };
    let conn = store::open(&r.path).unwrap();
    assert_eq!(store::non_urgent_count(&conn, day).unwrap(), 0);
}

// ---- 7. a run with no model

#[tokio::test(start_paused = true)]
async fn a_run_with_no_model_remembers_proposes_and_tells() {
    let path = fresh_db("no-model");
    let discord = Arc::new(StandIn::default());
    let isolated = ForBot::NoModel {
        why: Why::Unset,
        said: "made up".to_string(),
        person_key: None,
    };
    let bot = kureha::bot::start(
        isolated,
        |_| panic!("a start with no model made one"),
        config(),
        discord.clone(),
        &path,
        Arc::new(Quiet),
        Arc::new(EventLog::open(&path).unwrap()),
    )
    .unwrap();
    let r = run(bot, path, discord, Arc::default(), at(TEN), zone());
    r.remembered(TODAY).await;
    r.say("夕方に、電話のこと言って").await;
    assert_eq!(r.taken(CARD), 1);
    let take = r.button("12月26日（土）17:00 に知らせる");
    let took = "🔵 覚えました：12月26日（土）17:00";
    assert_eq!(r.press(&take).await, took);
    // The question gets the answer of such a run, the request its card.
    r.say("明日9:00の会議の場所を教えて").await;
    assert_eq!(r.taken("お知らせの頼みでしたか？"), 1);
    assert_eq!(r.taken("いまはモデルを動かしていないため"), 1);
    r.come_to("2026-12-26T17:00").await;
    r.come_to("2026-12-26T18:00").await;
    assert_eq!(r.taken(DUE), 2);
}

// ---- 8. the zone

#[tokio::test(start_paused = true)]
async fn a_changed_zone_keeps_the_clock_time_and_a_distance_its_instant() {
    let r = rig("zone");
    r.remembered(TODAY).await;
    r.remembered("10時間後に、電話のこと言って").await;
    // An hour behind: its 18:00 is 19:00 of the first zone.
    r.bot.set_time_zone(TimeZone::fixed(tz::offset(8)));
    r.come_to("2026-12-26T18:30").await;
    assert_eq!(r.taken(DUE), 0, "{:#?}", r.texts());
    assert_eq!(r.taken(RECEIPT), 2, "no second receipt");
    r.come_to("2026-12-26T19:00").await;
    let told = due("振り込み", "12月26日（土）", "12月26日（土）18:00");
    assert_eq!(r.texts().pop().unwrap(), told);
    r.come_to("2026-12-26T19:57").await;
    assert_eq!(r.taken(DUE), 1);
    r.come_to("2026-12-26T20:00").await;
    assert_eq!(r.taken(DUE), 2);
    assert_eq!(r.taken(RECEIPT), 2);
    assert_eq!(r.taken("遅れてのお知らせです"), 0);
}

/// A minute past by the new zone alone is late, also when kureha is killed before its DM goes.
#[tokio::test(start_paused = true)]
async fn a_time_that_a_new_zone_puts_in_the_past_is_late() {
    let r = rig("zone-past");
    r.remembered(TODAY).await;
    let path = r.path.clone();
    drop(r);
    let half = tz::Offset::from_seconds(9 * 3600 + 1800).unwrap();
    let ahead = TimeZone::fixed(half);
    // 18:01 there.
    let r = rig_on(path.clone(), at("2026-12-26T17:31"), ahead.clone());
    r.discord.shut.store(true, Ordering::SeqCst);
    settle(61).await;
    assert_eq!(r.states(), ["told"]);
    drop(r);
    let r = rig_on(path, at("2026-12-26T17:32"), ahead);
    settle(61).await;
    let late = due_late("振り込み", "12月26日（土）", "12月26日（土）18:00");
    assert_eq!(r.texts(), [late]);
}

// ---- 9. the settings

#[test]
fn a_wrong_clock_time_ends_the_start_and_is_named() {
    for (name, value) in [
        ("KUREHA_TIME_MORNING", "nine"),
        ("KUREHA_TIME_NOON", "25:00"),
        ("KUREHA_TIME_EVENING", "11:00"),
        ("KUREHA_TIME_NIGHT", "17:00"),
    ] {
        let db = fresh_db(&format!("setting-{name}"));
        // The amount ends a start that takes the clock time, before it connects to anything.
        let env = [(name, value), ("KUREHA_MONEY_CAP_DAY", "much")];
        let out = kureha(&db, &["bot"], &env);
        let said = String::from_utf8(out.stderr).unwrap();
        assert!(!out.status.success(), "{name}: the bot started: {said}");
        assert!(said.contains(name), "{name}: {said}");
    }
}

// ---- 10. a record of the version before

#[tokio::test(start_paused = true)]
async fn a_record_of_the_version_before_keeps_its_put_off_entries() {
    let path = fresh_db("upgrade");
    let rows = |path: &Path| -> Vec<String> {
        let conn = Connection::open(path).unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT id || ' ' || observation_id || ' ' || review_at || ' ' || state || ' '
                     || made_by || ' ' || coalesce(interaction, '') FROM promise ORDER BY id",
            )
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let put_off = {
        let mut conn = store::open(&path).unwrap();
        let entry = Screen("yes".to_string()).read().unwrap();
        store::import(&mut conn, &entry, at("2026-12-26T09:00")).unwrap();
        conn.execute(
            "INSERT INTO promise (observation_id, review_at, state, made_by, interaction)
             SELECT id, ?1, 'waiting', 'person', 5 FROM observation",
            params![at("2026-12-26T18:00").to_string()],
        )
        .unwrap();
        // The version before had 23 migrations, and neither table.
        conn.execute_batch(
            "DROP TABLE IF EXISTS reminder; DROP TABLE IF EXISTS reminder_notice;
             PRAGMA user_version = 23;",
        )
        .unwrap();
        drop(conn);
        rows(&path)
    };
    assert_eq!(put_off.len(), 1);
    drop(store::open(&path).unwrap());
    assert_eq!(rows(&path), put_off);
    let r = rig_on(path.clone(), at(TEN), zone());
    r.remembered(TODAY).await;
    r.come_to("2026-12-26T18:00").await;
    assert_eq!(r.taken("r1-7"), 1, "{:#?}", r.texts());
    assert_eq!(r.taken(DUE), 1);
    assert!(rows(&path)[0].contains("returned"));
}
