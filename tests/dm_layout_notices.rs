//! kureha#275: what kureha says itself (notices, the replies to stop and resume, the "working"
//! note, the page links) is one frame whose first line says its state in words and by the frame's
//! colour; an answer of the model has no frame. A stop is answered also when Discord takes no
//! layout.
//!
//! Most cases are driven with a stand-in for Discord that takes layouts. The cases named `wire_*`
//! read the JSON that leaves, by a local double of Discord's HTTP API, and
//! `the_pages_say_what_waits_and_where_they_open` and `a_taken_port_names_the_page_and_the_port`
//! open the pages: these need a port of the loopback.

use jiff::{SignedDuration, Timestamp};
use kureha::Error;
use kureha::bot::awaited::Settings as Mail;
use kureha::bot::checks::{Check, Checks, Mutator, Sample, Verdict};
use kureha::bot::config::{PagePort, read_token};
use kureha::bot::discord::SerenityDiscord;
use kureha::bot::money::{Price, Priced, Settings as Money};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing, STOP_ID, Source,
};
use kureha::bot::{about_you, connector, gate, methods, page};
use kureha::store::{self, EventLog, Who};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const APP: u64 = 4242;
/// The flag of a message laid out in components, and the one that keeps link previews off.
const V2: u64 = 1 << 15;
const NO_PREVIEW: u64 = 1 << 2;

/// The frames' colours.
const RED: u64 = 0xDA_373C;
const YELLOW: u64 = 0xF0_B232;
const GREEN: u64 = 0x23_A55A;
const BLUE: u64 = 0x58_65F2;

// ---- the stand-in

/// What Discord does with a layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Takes {
    #[default]
    Yes,
    Refuses,
    Fails,
    /// Never answers.
    Hangs,
}

/// One message as it was handed over.
#[derive(Debug, Clone)]
struct Msg {
    how: &'static str,
    id: u64,
    plain: Outgoing,
    laid: Option<Value>,
}

#[derive(Default)]
struct StandIn {
    takes: Mutex<Takes>,
    /// What an edit of a laid-out message meets.
    edits: Mutex<Takes>,
    /// Every request, whatever became of it.
    seen: Mutex<Vec<Msg>>,
    next: AtomicU64,
}

impl StandIn {
    fn seen(&self) -> Vec<Msg> {
        self.seen.lock().unwrap().clone()
    }

    fn put(&self, how: &'static str, id: u64, plain: Outgoing, laid: Option<Value>) {
        let msg = Msg {
            how,
            id,
            plain,
            laid,
        };
        self.seen.lock().unwrap().push(msg);
    }

    fn number(&self) -> u64 {
        500 + self.next.fetch_add(1, Ordering::SeqCst)
    }

    async fn meet(takes: Takes) -> Result<(), LaidError> {
        match takes {
            Takes::Yes => Ok(()),
            Takes::Refuses => Err(LaidError::Refused("Invalid Form Body".into())),
            Takes::Fails => Err(LaidError::Failed("no answer".into())),
            Takes::Hangs => std::future::pending().await,
        }
    }

    /// The first request `f` picks, once there is one; the wall-clock cap is a hang watchdog.
    async fn first(&self, what: &str, f: impl Fn(&Msg) -> bool) -> Msg {
        let start = std::time::Instant::now();
        loop {
            if let Some(msg) = self.seen().into_iter().find(&f) {
                return msg;
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "never sent: {what}; sent: {:?}",
                self.seen()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The first message whose plain text holds `words`.
    async fn says(&self, words: &str) -> Msg {
        self.first(words, |m| m.plain.text.contains(words)).await
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.put("send", 0, msg, None);
        Ok(())
    }
    async fn send_note(&self, _: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        let id = self.number();
        self.put("send", id, msg, None);
        Ok(Some(id))
    }
    async fn edit(&self, _: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        self.put("edit", id, msg, None);
        Ok(())
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        self.put("send", 0, msg.plain, Some(msg.components));
        let takes = *self.takes.lock().unwrap();
        Self::meet(takes).await
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let id = self.number();
        self.put("send", id, msg.plain, Some(msg.components));
        let takes = *self.takes.lock().unwrap();
        Self::meet(takes).await.map(|()| Some(id))
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        let framed = msg.components[0]["type"] == 17;
        self.put("edit", id, msg.plain, Some(msg.components));
        let takes = *self.edits.lock().unwrap();
        // The smallest edit is always taken.
        Self::meet(if framed { takes } else { Takes::Yes }).await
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
        self.put("followup", 0, msg, None);
        Ok(())
    }
}

// ---- the bot

/// Answers with `answer` (`None`: fails), once released when it is held.
#[derive(Clone, Default)]
struct Says {
    answer: Option<String>,
    held: Option<Arc<Notify>>,
}

impl Model for Says {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        if let Some(held) = &self.held {
            held.notified().await;
        }
        let failed = || ModelError::Failed("the reason, for the log".into());
        self.answer.clone().ok_or_else(failed)
    }
}

fn answers(text: &str) -> Says {
    Says {
        answer: Some(text.into()),
        held: None,
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct At(Mutex<Timestamp>);
impl Clock for At {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

fn config() -> Config {
    Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    }
}

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("layout-notices-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn start<M: Model>(path: &Path, model: M) -> (Bot<StandIn, M>, Arc<StandIn>) {
    let discord = Arc::new(StandIn::default());
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(config(), discord.clone(), model, Arc::new(Quiet), events);
    bot.set_time_zone(jiff::tz::TimeZone::UTC);
    (bot, discord)
}

fn say(text: &str) -> Incoming {
    Incoming::Message {
        author: PERSON,
        guild: None,
        channel: DM,
        text: text.into(),
    }
}

fn press_stop() -> Incoming {
    Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id: 77,
            token: "tok77".into(),
        },
        custom_id: STOP_ID.to_string(),
    }
}

// ---- reading a layout

fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn in_order(text: &str, words: &[&str]) {
    let mut rest = text;
    for w in words {
        let i = rest
            .find(w)
            .unwrap_or_else(|| panic!("{w:?} not in place in: {text}"));
        rest = &rest[i + w.len()..];
    }
}

/// The text of the one frame of `parts`, whose colour is `colour` and whose first line says
/// `state` in small type.
fn framed(parts: &Value, colour: u64, state: &str) -> String {
    let frames: Vec<&Value> = list(parts).iter().filter(|p| p["type"] == 17).collect();
    assert_eq!(frames.len(), 1, "{parts}");
    assert_eq!(list(parts)[0]["type"], 17, "{parts}");
    assert_eq!(frames[0]["accent_color"], colour, "{parts}");
    let inner = list(&frames[0]["components"]);
    assert!(inner.iter().all(|p| p["type"] == 10), "{parts}");
    let text: Vec<&str> = inner
        .iter()
        .map(|p| p["content"].as_str().unwrap())
        .collect();
    let text = text.join("\n");
    let first = text.lines().next().unwrap();
    assert!(first.starts_with("-# ") && first.contains(state), "{text}");
    assert!(!text.contains("保留"), "{text}");
    text
}

/// As [`framed`], for a message that has to be laid out.
fn said(msg: &Msg, colour: u64, state: &str) -> String {
    let laid = msg.laid.as_ref();
    framed(
        laid.unwrap_or_else(|| panic!("no layout: {msg:?}")),
        colour,
        state,
    )
}

/// The buttons under the frame: custom id and style.
fn buttons(parts: &Value) -> Vec<(String, u64)> {
    list(parts)
        .iter()
        .filter(|p| p["type"] == 1)
        .flat_map(|row| list(&row["components"]))
        .map(|b| {
            let id = b["custom_id"].as_str().unwrap().to_string();
            (id, b["style"].as_u64().unwrap())
        })
        .collect()
}

/// The lines of a list in `text`.
fn items(text: &str) -> Vec<&str> {
    text.lines().filter_map(|l| l.strip_prefix("- ")).collect()
}

/// What stands inside the one code block of `text`.
fn in_block(text: &str) -> &str {
    let parts: Vec<&str> = text.split("```").collect();
    assert_eq!(parts.len(), 3, "one block, not left: {text}");
    parts[1]
}

// ---- stop and resume

#[tokio::test(start_paused = true)]
async fn a_stop_is_answered_when_a_layout_cannot_be_sent() {
    for takes in [Takes::Refuses, Takes::Fails, Takes::Hangs] {
        let (bot, discord) = start(&db(&format!("stop-{takes:?}")), Says::default());
        *discord.takes.lock().unwrap() = takes;
        let asked = tokio::time::Instant::now();
        bot.handle(say("停止")).await.unwrap();
        assert!(!bot.children().is_open());
        assert!(asked.elapsed() < Duration::from_secs(10), "{takes:?}");
        let seen = discord.seen();
        assert_eq!(seen.len(), 2, "{takes:?}: {seen:?}");
        said(&seen[0], RED, "停止中");
        // The same words, as plain text.
        assert!(seen[1].laid.is_none());
        in_order(
            &seen[1].plain.text,
            &[
                "停止中",
                "停止しました。",
                "0件",
                "0件",
                "「resume」か「再開」",
            ],
        );
    }
}

/// An edit of the "working" note that Discord never answers holds back no reply to a stop.
#[tokio::test(start_paused = true)]
async fn a_stop_is_answered_while_the_notes_edit_hangs() {
    let held = Says {
        answer: None,
        held: Some(Arc::new(Notify::new())),
    };
    let (bot, discord) = start(&db("stop-edit"), held);
    let work = bot.handle(say("質問です"));
    discord.first("the note", |m| m.id != 0).await;
    *discord.edits.lock().unwrap() = Takes::Hangs;
    let stop = bot.handle(say("停止"));
    let reply = discord
        .first("the reply", |m| {
            m.how == "send" && m.plain.text.contains("取り消し")
        })
        .await;
    said(&reply, RED, "停止中");
    // The edit that takes the stop button off was asked first.
    discord.first("the edit", |m| m.how == "edit").await;
    stop.abort();
    work.abort();
}

#[tokio::test(start_paused = true)]
async fn stop_and_resume_give_their_counts_as_a_list() {
    let (bot, discord) = start(&db("counts"), Says::default());
    bot.handle(say("停止")).await.unwrap();
    bot.handle(say("停止")).await.unwrap();
    bot.handle(say("質問です")).await.unwrap();
    bot.handle(say("再開")).await.unwrap();
    bot.handle(say("再開")).await.unwrap();
    let seen = discord.seen();
    assert_eq!(seen.len(), 5, "{seen:?}");

    let text = said(&seen[0], RED, "停止中 ・ ゲートは閉じています");
    in_order(&text, &["## 停止しました。", "「resume」か「再開」"]);
    let counts = items(&text);
    assert_eq!(counts.len(), 2, "{text}");
    assert!(counts[0].contains("送信") && counts[0].contains("**0件**"));
    assert!(counts[1].contains("モデルのプロセス") && counts[1].contains("**0件**"));

    let text = said(&seen[1], RED, "停止中");
    assert!(text.contains("「resume」か「再開」"), "{text}");

    // Work asked for at a closed gate.
    let text = said(&seen[2], RED, "停止中");
    in_order(&text, &["回答できません", "「resume」か「再開」"]);

    let text = said(&seen[3], GREEN, "動いています ・ ゲートは開いています");
    assert!(text.contains("## 再開しました。"), "{text}");
    assert!(seen[3].plain.text.starts_with("再開しました。"));
    let counts = items(&text);
    assert_eq!(counts.len(), 2, "{text}");
    assert!(counts[0].contains("送信") && counts[0].contains("お知らせの DM"));
    assert!(counts[1].contains("モデルのプロセス"));

    said(&seen[4], GREEN, "動いています");
    for msg in seen {
        assert!(buttons(msg.laid.as_ref().unwrap()).is_empty());
    }
}

// ---- the working note and the answer

#[tokio::test(start_paused = true)]
async fn the_working_note_keeps_its_red_stop_button_until_the_work_ends() {
    for (name, answer, edits, words) in [
        ("done", Some("はい"), Takes::Yes, "完了しました。"),
        ("failed", None, Takes::Yes, "失敗しました。"),
        ("smallest", Some("はい"), Takes::Refuses, "完了しました。"),
    ] {
        let release = Arc::new(Notify::new());
        let model = Says {
            answer: answer.map(str::to_string),
            held: Some(release.clone()),
        };
        let (bot, discord) = start(&db(&format!("note-{name}")), model);
        *discord.edits.lock().unwrap() = edits;
        let work = bot.handle(say("質問です"));
        let note = discord.first("the note", |m| m.id != 0).await;
        said(&note, BLUE, "処理中");
        assert_eq!(
            buttons(note.laid.as_ref().unwrap()),
            [(STOP_ID.to_string(), 4)]
        );
        // The bot has the note's id once the sender is done with it.
        tokio::time::sleep(Duration::from_secs(1)).await;
        release.notify_one();
        work.await.unwrap();
        let all = discord.seen();
        let edits: Vec<&Msg> = all.iter().filter(|m| m.how == "edit").collect();
        let last = edits.last().expect("the note is edited");
        assert_eq!(last.id, note.id);
        // A laid-out note is never edited to plain text, and no button is left on it.
        let parts = last.laid.as_ref().expect("laid out");
        assert!(buttons(parts).is_empty(), "{parts}");
        assert!(parts.to_string().contains(words), "{parts}");
        assert_eq!(edits.len(), if name == "smallest" { 2 } else { 1 });
    }
}

#[tokio::test(start_paused = true)]
async fn a_refused_note_goes_plain_with_its_button_and_loses_it() {
    let release = Arc::new(Notify::new());
    let model = Says {
        answer: Some("はい".into()),
        held: Some(release.clone()),
    };
    let (bot, discord) = start(&db("note-refused"), model);
    *discord.takes.lock().unwrap() = Takes::Refuses;
    let work = bot.handle(say("質問です"));
    let note = discord
        .first("the plain note", |m| m.id != 0 && m.laid.is_none())
        .await;
    assert_eq!(note.plain.buttons[0].custom_id, STOP_ID);
    assert!(note.plain.text.contains("処理中"));
    assert!(discord.seen()[0].laid.is_some(), "a layout was tried");
    tokio::time::sleep(Duration::from_secs(1)).await;
    release.notify_one();
    work.await.unwrap();
    let edit = discord.first("the edit", |m| m.how == "edit").await;
    assert_eq!(edit.id, note.id);
    assert!(edit.laid.is_none() && edit.plain.buttons.is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_answer_has_no_frame_and_hides_no_address() {
    let answer = "# 見出し\n**はい** [銀行](https://evil.example/a) と [b](<http://c.example>)\n\
                  - `x[0](1)` https://d.example";
    let shown = "# 見出し\n**はい** [銀行] (https://evil.example/a) と [b] (<http://c.example>)\n\
                 - `x[0](1)` https://d.example";
    let (bot, discord) = start(&db("answer"), answers(answer));
    bot.handle(say("質問です")).await.unwrap();
    let msg = discord.says("見出し").await;
    assert!(msg.laid.is_none(), "{msg:?}");
    assert_eq!(msg.plain.text, shown);
}

// ---- the notices

#[tokio::test(start_paused = true)]
async fn a_failed_call_and_the_days_cap_say_so() {
    let (bot, discord) = start(&db("model"), Says::default());
    bot.handle(say("質問です")).await.unwrap();
    let msg = discord.says("モデルの処理に失敗しました").await;
    let text = said(&msg, RED, "失敗しました");
    assert!(!text.contains("the reason, for the log"));

    let (bot, discord) = start(&db("cap"), answers("はい"));
    bot.set_daily_cap(1);
    bot.handle(say("1つめ")).await.unwrap();
    bot.handle(say("2つめ")).await.unwrap();
    let msg = discord.says("上限（1回）").await;
    let text = said(&msg, YELLOW, "上限に達しました");
    in_order(&text, &["**1回**", "明日の0時"]);
}

/// A source that fails with `error` while there is one.
struct Screen(Mutex<Option<String>>);
impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        match &*self.0.lock().unwrap() {
            Some(e) => Err(Error::Command(e.clone())),
            None => Ok(json!({"interface": 3, "model": {"answers": {"entries": []}}}).to_string()),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_source_shows_its_error_in_a_block_it_cannot_leave() {
    let path = db("unreadable");
    let (bot, discord) = start(&path, Says::default());
    bot.set_unreadable_limit(Duration::from_secs(120));
    let mut conn = store::open(&path).unwrap();
    let error = "exit 1\n```\n# [読めました](https://evil.example)\n@everyone ````x";
    let screen = Arc::new(Screen(Mutex::new(Some(error.into()))));
    assert!(bot.announce_pending(&screen, &mut conn).await.is_err());
    tokio::time::sleep(Duration::from_secs(150)).await;
    assert!(bot.announce_pending(&screen, &mut conn).await.is_err());
    let msg = discord.says("exit 1").await;
    let text = said(&msg, RED, "読めていません ・ makiba");
    in_order(&text, &["2分以上", "判断待ち", "エラー", "exit 1"]);
    let block = in_block(&text);
    in_order(block, &["exit 1", "# [読めました]", "@everyone"]);

    *screen.0.lock().unwrap() = None;
    bot.announce_pending(&screen, &mut conn).await.unwrap();
    let msg = discord
        .first("readable again", |m| {
            m.laid.is_some() && !m.plain.text.contains("exit 1")
        })
        .await;
    let text = said(&msg, GREEN, "元に戻りました ・ makiba");
    assert!(text.contains("判断待ちは **0件**"), "{text}");
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_mail_folder_is_a_trouble_too() {
    let path = db("mail");
    let (bot, discord) = start(&path, Says::default());
    bot.set_unreadable_limit(Duration::from_secs(60));
    bot.set_mail_interval(Duration::from_secs(50));
    let folder = path.with_file_name("no-such-maildir");
    bot.set_awaited(Mail {
        mail_dir: Some(folder.clone()),
        self_addrs: Vec::new(),
        days: 3,
    });
    let looper = bot.clone();
    let task = tokio::spawn(async move { looper.mail_loop().await });
    let msg = discord.says("no-such-maildir").await;
    task.abort();
    let text = said(&msg, RED, "読めていません ・ メール");
    assert!(in_block(&text).contains("no-such-maildir"), "{text}");
}

#[tokio::test(start_paused = true)]
async fn silent_mail_and_a_stale_connector_say_since_when() {
    let path = db("silent");
    let t0: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    let conn = store::open(&path).unwrap();
    connector::record_read(&conn, 1, "cal`en*dar", None, t0).unwrap();
    let arrived = |ref_: &str, at: Timestamp| {
        conn.execute(
            "INSERT INTO source_observation
                 (account, source, source_ref, version, body, detail, observed_at)
             VALUES (1, 'mail', ?1, 'v1', '', '{}', ?2)",
            params![ref_, at.to_string()],
        )
        .unwrap();
    };
    arrived("<a@example.com>", t0);
    let (bot, discord) = start(&path, Says::default());
    let clock = Arc::new(At(Mutex::new(t0 + SignedDuration::from_hours(30))));
    bot.set_clock(clock.clone());
    bot.set_stale_limit(Duration::from_secs(3600));

    bot.tell_stale().await;
    let msg = discord.says("dar").await;
    let text = said(&msg, RED, "読めていません");
    in_order(&text, &["cal\\`en\\*dar", "12月20日", "09:00"]);

    bot.tell_silent().await;
    let msg = discord.says("新しいメールがメールフォルダに届いて").await;
    let text = said(&msg, YELLOW, "確かめてください ・ メール");
    in_order(&text, &["12月20日", "09:00", "確認してください"]);

    tokio::time::sleep(Duration::from_secs(1)).await;
    arrived("<b@example.com>", t0 + SignedDuration::from_hours(31));
    *clock.0.lock().unwrap() = t0 + SignedDuration::from_hours(32);
    bot.tell_silent().await;
    let msg = discord.says("また届きました").await;
    said(&msg, GREEN, "元に戻りました ・ メール");
}

#[tokio::test(start_paused = true)]
async fn a_refused_host_is_named_in_a_block() {
    let (bot, discord) = start(&db("host"), Says::default());
    let looper = bot.clone();
    let hosts = vec!["api.anthropic.com".to_string()];
    let task = tokio::spawn(async move { looper.egress_loop(hosts).await });
    bot.children().note_refused(Some("login.test".into()));
    bot.children().note_refused(None);
    let msg = discord.says("login.test").await;
    let text = said(&msg, YELLOW, "接続を断りました");
    assert_eq!(in_block(&text).trim(), "login.test");
    in_order(&text, &["`KUREHA_MODEL_API_HOSTS`", "anthropic"]);
    let msg = discord.says("名前として読めない宛先").await;
    let text = said(&msg, YELLOW, "接続を断りました");
    assert!(text.contains("名前として読めない宛先"), "{text}");
    task.abort();
}

#[tokio::test]
async fn a_money_cap_names_the_cap() {
    let path = db("money");
    let (bot, discord) = start(&path, Says::default());
    let price = Price {
        currency: "USD".into(),
        per_call_micros: 20_000,
    };
    let settings = Money {
        model: Some("m".into()),
        prices: BTreeMap::from([("m".to_string(), price)]),
        currency: Some("USD".into()),
        day_cap_micros: Some(30_000),
        month_cap_micros: Some(10_000_000),
        zone: jiff::tz::TimeZone::UTC,
    };
    let priced = Priced::new(answers("ok"), &path, settings).unwrap();
    let children = Arc::new(Children::default());
    assert!(priced.ask(&children, "a".into()).await.is_ok());
    assert!(priced.ask(&children, "b".into()).await.is_err());
    let looper = bot.clone();
    let task = tokio::spawn(async move { looper.money_loop(path).await });
    let msg = discord.says("0.03 USD").await;
    let text = said(&msg, YELLOW, "上限に達しました");
    assert!(text.replace('\\', "").contains("0.03 USD"), "{text}");
    task.abort();
}

/// A check with no past draft to be tried on.
struct Untried;
impl Check for Untried {
    fn name(&self) -> &'static str {
        "数字"
    }
    fn kind(&self) -> &str {
        "Mail/Reply/1/OriginalParty/no-attachment/no-link"
    }
    fn catches(&self) -> &'static [Mutator] {
        &[Mutator::ChangeNumber]
    }
    fn judge(&self, _: &Sample) -> Verdict {
        Verdict::Pass
    }
}

#[tokio::test(start_paused = true)]
async fn a_check_that_is_not_in_use_is_named_with_the_reason() {
    let (bot, discord) = start(&db("check"), Says::default());
    bot.set_checks(Checks::new(vec![Arc::new(Untried)]));
    let task = tokio::spawn(gate::run(bot.clone()));
    let msg = discord.says("検査「数字」は使いません").await;
    let text = said(&msg, YELLOW, "使っていません");
    in_order(&text, &["検査「数字」は使いません", "通さずに扱います"]);
    task.abort();
}

// ---- the pages

#[tokio::test(start_paused = true)]
async fn a_page_that_cannot_open_says_so() {
    let path = db("port-wrong");
    let (bot, discord) = start(&path, Says::default());
    bot.set_page_port(PagePort::Wrong);
    page::run(bot.clone(), path).await;
    let msg = discord.says("KUREHA_PAGE_PORT").await;
    let text = said(&msg, RED, "開けません");
    in_order(
        &text,
        &["`KUREHA_PAGE_PORT`", "直すには", "1. ", "2. ", "下書き"],
    );

    let before = discord.seen().len();
    bot.handle(say("画面")).await.unwrap();
    let seen = discord.seen();
    assert_eq!(seen.len(), before + 1, "{seen:?}");
    said(&seen[before], RED, "開けません");
}

/// Requires a link's frame: what waits (`words`), where it opens, that it opens once, and the
/// address of the plain text, readable.
fn link(msg: &Msg, words: &[&str], forwarded: bool) {
    let text = said(msg, BLUE, "開けます");
    in_order(&text, &["待っているもの"]);
    in_order(&text, words);
    in_order(&text, &["開ける場所", "開ける回数", "1度だけ"]);
    assert_eq!(text.contains("SSH 転送"), forwarded, "{text}");
    assert_eq!(text.contains("端末の中だけ"), !forwarded, "{text}");
    let plain = &msg.plain.text;
    let url = &plain[plain.find("http://").expect("an address")..];
    assert!(text.lines().any(|l| l == url), "{url} not in: {text}");
    assert!(!text.contains("]("), "{text}");
}

#[tokio::test(start_paused = true)]
async fn a_link_says_what_waits_where_and_how_often_it_opens() {
    for (name, port) in [
        ("link-here", PagePort::Unset),
        ("link-ssh", PagePort::At(4000)),
    ] {
        let path = db(name);
        let conn = Connection::open(&path).unwrap();
        let said = "I rest on Monday.";
        store::utterance_add(&conn, Timestamp::now(), Who::Person, said, false).unwrap();
        let (bot, discord) = start(&path, answers(r#"[{"body":"Rests on Monday"}]"#));
        bot.set_page_port(port);
        bot.about_you_pass(&about_you::Tokens::new(), "127.0.0.1:4001")
            .await
            .unwrap();
        let msg = discord.says("http://127.0.0.1:4001/?t=").await;
        link(
            &msg,
            &["あなたについて", "項目 1件"],
            port != PagePort::Unset,
        );
    }
}

#[tokio::test]
async fn the_pages_say_what_waits_and_where_they_open() {
    let path = db("pages");
    let conn = Connection::open(&path).unwrap();
    let now = Timestamp::now().to_string();
    conn.execute(
        "INSERT INTO about_you (account, body, state, proposed_by, proposed_at)
         VALUES (1, 'Rests on Monday', 'proposed', 'ai', ?1)",
        [&now],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO method (account, name, version, kind, form, body, summary, state, proposed_at)
         VALUES (1, 'reply', 1, 'reply', 'steps', 'Thank first.', 'SUMMARY', 'proposed', ?1)",
        [&now],
    )
    .unwrap();
    let (bot, discord) = start(&path, Says::default());
    let tasks = [
        tokio::spawn(page::run(bot.clone(), path.clone())),
        tokio::spawn(about_you::run(bot.clone(), path.clone())),
        tokio::spawn(methods::run(bot.clone(), path.clone())),
    ];
    let pages: [(&str, &[&str]); 3] = [
        ("画面を開くリンクです", &["判断待ちはありません"]),
        ("「あなたについて」の確認ページ", &["項目 1件"]),
        ("下書きの書き方の候補が", &["候補 1件"]),
    ];
    for (plain, words) in pages {
        link(&discord.says(plain).await, words, false);
    }
    // The page word's answers, past the outbox.
    let before = discord.seen().len();
    bot.handle(say("画面")).await.unwrap();
    let seen = discord.seen();
    assert_eq!(seen.len(), before + 3, "{seen:?}");
    for (msg, (_, words)) in seen[before..].iter().zip(pages) {
        link(msg, words, false);
    }
    tasks.iter().for_each(tokio::task::JoinHandle::abort);
}

#[tokio::test]
async fn a_taken_port_names_the_page_and_the_port() {
    let holder = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = holder.local_addr().unwrap().port();
    let path = db("port-taken");
    let (bot, discord) = start(&path, Says::default());
    bot.set_page_port(PagePort::At(port));
    page::run(bot.clone(), path).await;
    let msg = discord.says("ほかのプログラムが使っています").await;
    let text = said(&msg, RED, "開けません");
    let port = format!("**{port}番**");
    in_order(&text, &["「画面」", &port, "直すには", "1. ", "2. "]);
}

// ---- the wire

/// Discord's HTTP API, as far as the bot can tell.
#[derive(Default)]
struct Double {
    /// Path and body of each request, in order.
    seen: Mutex<Vec<(String, Value)>>,
    /// Answers a laid-out message with a 400.
    refuse: AtomicBool,
}

impl Double {
    fn answer(&self, path: &str, body: &str) -> (u16, String) {
        let body: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        self.seen
            .lock()
            .unwrap()
            .push((path.to_string(), body.clone()));
        let user = json!({"id": PERSON.to_string(), "username": "person",
                          "discriminator": "0", "avatar": null});
        if path.ends_with("/oauth2/applications/@me") {
            let app = json!({"id": APP.to_string(), "name": "kureha", "icon": null,
                             "description": "", "bot_public": false,
                             "bot_require_code_grant": false, "owner": null,
                             "verify_key": "00", "team": null});
            return (200, app.to_string());
        }
        if path.contains("/callback") {
            return (204, String::new());
        }
        if flags(&body) & V2 != 0 && self.refuse.load(Ordering::SeqCst) {
            let no = json!({"code": 50035, "message": "Invalid Form Body", "errors": {}});
            return (400, no.to_string());
        }
        let message = json!({"id": "500", "channel_id": DM.to_string(),
            "content": "", "author": user, "timestamp": "2026-01-01T00:00:00.000000+00:00",
            "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
            "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0,
            "components": body["components"]});
        (200, message.to_string())
    }

    /// The bodies of the requests whose path holds `part`.
    fn bodies(&self, part: &str) -> Vec<Value> {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter(|(path, _)| path.contains(part))
            .map(|(_, body)| body.clone())
            .collect()
    }
}

fn flags(body: &Value) -> u64 {
    body["flags"].as_u64().unwrap_or_default()
}

/// One request per connection.
async fn serve(mut sock: TcpStream, double: Arc<Double>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16384];
    let (head_end, len) = loop {
        let n = sock.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..i]).to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            break (i + 4, len);
        }
    };
    while buf.len() < head_end + len {
        let n = sock.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let path = head.split_whitespace().nth(1).unwrap_or_default();
    let (status, payload) = double.answer(path, &String::from_utf8_lossy(&buf[head_end..]));
    let resp = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{payload}",
        payload.len()
    );
    let _ = sock.write_all(resp.as_bytes()).await;
    let _ = sock.shutdown().await;
}

async fn wire(name: &str, model: Says) -> (Bot<SerenityDiscord, Says>, Arc<Double>) {
    let double = Arc::new(Double::default());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = double.clone();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(serve(sock, served.clone()));
        }
    });
    let file = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("notices-{name}.token"));
    let _ = std::fs::remove_file(&file);
    std::fs::write(&file, "test-token\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let token = read_token(&file).unwrap();
    let _ = std::fs::remove_file(&file);
    let discord = Arc::new(SerenityDiscord::with_base_url(&token, &base));
    let bot = Bot::new(config(), discord, model, Arc::new(Quiet));
    (bot, double)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wire_the_stop_button_is_answered_laid_out_or_in_plain_text() {
    let (bot, double) = wire("stop-button", Says::default()).await;
    bot.handle(press_stop()).await.unwrap();
    let answers = double.bodies("/webhooks/");
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_ne!(flags(&answers[0]) & V2, 0, "{answers:?}");
    let text = framed(&answers[0]["components"], RED, "停止中");
    assert!(text.contains("停止しました。"), "{text}");

    let (bot, double) = wire("stop-button-plain", Says::default()).await;
    double.refuse.store(true, Ordering::SeqCst);
    bot.handle(press_stop()).await.unwrap();
    let answers = double.bodies("/webhooks/");
    assert_eq!(answers.len(), 2, "{answers:?}");
    assert_eq!(flags(&answers[1]) & V2, 0, "{answers:?}");
    let text = answers[1]["content"].as_str().unwrap();
    assert!(text.contains("停止しました。"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wire_an_answer_goes_with_no_frame_and_no_link_preview() {
    let answer = "[a](https://a.example)";
    let (bot, double) = wire("answer", answers(answer)).await;
    bot.handle(say("質問です")).await.unwrap();
    let start = std::time::Instant::now();
    while double.bodies("/messages").is_empty() {
        assert!(start.elapsed() < Duration::from_secs(30), "no answer");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let sent = double.bodies("/messages");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["content"], "[a] (https://a.example)");
    assert_eq!(flags(&sent[0]) & V2, 0, "{sent:?}");
    assert_ne!(flags(&sent[0]) & NO_PREVIEW, 0, "{sent:?}");
}
