//! kureha#379: the person sees in the DM what is remembered, marks it done there, corrects it and
//! deletes it, and can take a deletion back for 24 hours.
//!
//! Driven through `Bot::handle`, `Bot::promise_loop`, `Bot::morning_loop`, the record and the
//! program's `forget`, with a Discord stand-in. No makiba, no network; every text is made up. The
//! person's zone is UTC+9, the start Saturday 2026-12-26 at 10:00, and the one list time 9:00.

use jiff::Timestamp;
use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use kureha::Error;
use kureha::bot::{
    Bot, Button, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log,
    Model, ModelError, Outgoing, Source, WordsForm,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const START: &str = "2026-12-26T10:00";

/// Plain requests, told at 15:00 and 16:00 of the first day.
const REQUEST: &str = "15:00に、振り込みのこと言って";
const OTHER: &str = "16:00に、電話のこと言って";
const BODY: &str = "振り込み";
/// Words that a form brings, and that no other text here has.
const NEW: &str = "家賃の支払い";
const AT: &str = "12月26日（土）15:00";

/// What marks the DM of a reminder's time, its receipt, the morning list's part and this list.
const DUE: &str = "のお知らせです。";
const LATE: &str = "遅れてのお知らせです";
const RECEIPT: &str = "覚えました ・ お知らせ";
const MORNING_LIST: &str = "🔔 済んでいないお知らせ";
const LIST: &str = "🔔 お知らせ ";
const EMPTY: &str = "覚えているお知らせはありません。\n例：金曜の夕方に、振り込みのこと言って";

const IS_DONE: &str = "⚪ 済みにしました。朝の一覧にも、もう出しません。";
const WAS_DONE: &str = "⚪ もう済みにしてあります。";
const WAS_DELETED: &str = "⚪ このお知らせは、もう消してあります。";
const UNKNOWN: &str = "⚪ このボタンのお知らせは、kureha の記録にありません。";
const OVER: &str = "🟡 24時間を過ぎたため、元に戻せません。";
const USED: &str = "⚪ このボタンは、もう使えません。";
const WORDS_ONLY: &str = "🔵 直しました。日時はそのままです。";
const SAME: &str = "⚪ 変わったところはありません。";
const ASKED: &str = "🟡 まだ何も変えていません。日時を確かめるカードを送ります。";
const GONE: &str =
    "⚪ この入力欄は、もう使えません。何も変えていません。一覧の「直す」からやり直してください。";
const STOPPED: &str =
    "🔴 直していません。kureha は停止していました。「再開」と送ったあとで、もう一度お願いします。";
const AT_FIVE: &str = "12月26日（土）17:00 に知らせる";

fn deleted(at: &str) -> String {
    format!("⚪ 消しました：{at} のお知らせ。24時間は元に戻せます。")
}

fn back(at: &str) -> String {
    format!("🔵 元に戻しました：{at} のお知らせ")
}

fn fixed(at: &str) -> String {
    format!("🔵 直しました：{at} にお知らせします")
}

fn there(at: &str) -> String {
    format!("🔵 もう覚えています：{at}")
}

// ---- the stand-ins

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    Sent,
    /// In the place of the message whose button was pressed.
    Edited,
    /// A new message that answers a press.
    Reply,
}

#[derive(Debug, Clone)]
struct Shown {
    how: How,
    text: String,
    buttons: Vec<Button>,
    /// The layout, as JSON; empty for a plain one.
    laid: String,
}

#[derive(Default)]
struct StandIn {
    /// What Discord took, in order.
    all: Mutex<Vec<Shown>>,
    forms: Mutex<Vec<WordsForm>>,
    acknowledged: AtomicUsize,
    deferred: AtomicUsize,
    /// Discord refuses every layout, every acknowledgement, every form.
    no_layout: AtomicBool,
    no_acknowledge: AtomicBool,
    no_form: AtomicBool,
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
    async fn keep(&self, how: How, msg: Outgoing, laid: String) -> Result<Option<u64>, String> {
        if take_if(&self.hold, &msg.text) {
            self.release.notified().await;
        }
        let lost = take_if(&self.lose, &msg.text);
        let mut all = self.all.lock().unwrap();
        all.push(Shown {
            how,
            text: msg.text,
            buttons: msg.buttons,
            laid,
        });
        match lost {
            true => Err("no answer".to_string()),
            false => Ok(Some(all.len() as u64)),
        }
    }

    async fn keep_laid(&self, how: How, msg: Laid) -> Result<Option<u64>, LaidError> {
        if self.no_layout.load(Ordering::SeqCst) {
            return Err(LaidError::Refused("no layout".to_string()));
        }
        let laid = msg.components.to_string();
        let kept = self.keep(how, msg.plain, laid).await;
        kept.map_err(LaidError::Failed)
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.send_note(channel, msg).await.map(|_| ())
    }
    async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        assert_eq!(channel, DM);
        self.keep(How::Sent, msg, String::new()).await
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(|_| ())
    }
    async fn send_laid_note(&self, channel: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        assert_eq!(channel, DM);
        self.keep_laid(How::Sent, msg).await
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.keep(How::Reply, msg, String::new()).await.map(|_| ())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        self.deferred.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
        if self.no_acknowledge.load(Ordering::SeqCst) {
            return Err("unknown interaction".to_string());
        }
        self.acknowledged.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn ask_words(&self, _: &InteractionRef, form: WordsForm) -> Result<(), String> {
        if self.no_form.load(Ordering::SeqCst) {
            return Err("no form".to_string());
        }
        self.forms.lock().unwrap().push(form);
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.keep(How::Reply, msg, String::new()).await.map(|_| ())
    }
    async fn followup_laid(&self, _: &InteractionRef, msg: Laid) -> Result<(), LaidError> {
        self.keep_laid(How::Reply, msg).await.map(|_| ())
    }
    async fn answer_deferred(&self, _: &InteractionRef, msg: Laid) -> Result<(), LaidError> {
        self.keep_laid(How::Edited, msg).await.map(|_| ())
    }
}

/// Counts what it is asked.
struct Answers(Arc<AtomicUsize>);
impl Model for Answers {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok("an answer".to_string())
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);
impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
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

/// makiba's screen, which cannot be read.
struct NoScreen;
impl Source for NoScreen {
    fn read(&self) -> Result<String, Error> {
        Err(Error::Command("no such program".to_string()))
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

/// A running bot with nothing connected.
struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    wall: Arc<Wall>,
    log: Arc<Lines>,
    asked: Arc<AtomicUsize>,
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

/// A bot with its promise loop on the record at `path`, at the local time `now`.
fn rig_on(path: PathBuf, now: &str) -> Rig {
    let (discord, log) = (Arc::new(StandIn::default()), Arc::new(Lines::default()));
    let asked = Arc::new(AtomicUsize::new(0));
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let model = Answers(asked.clone());
    let bot = Bot::with_events(config, discord.clone(), model, log.clone(), events);
    let wall = Arc::new(Wall(Mutex::new((at(now), tokio::time::Instant::now()))));
    bot.set_clock(wall.clone());
    bot.set_time_zone(zone());
    bot.set_makiba_connected(false);
    bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    let promises = bot.clone();
    let task = tokio::spawn(async move { promises.promise_loop().await });
    Rig {
        path,
        discord,
        wall,
        log,
        asked,
        bot,
        tasks: Mutex::new(vec![task]),
    }
}

fn rig(name: &str) -> Rig {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("reminder-list-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    rig_on(path, START)
}

/// One that remembers [`REQUEST`], with its list in the DM.
async fn waiting(name: &str) -> Rig {
    let r = rig(name);
    r.remembered(REQUEST).await;
    r.list().await;
    r
}

/// One whose reminder of [`REQUEST`] was told at 15:00, with its list in the DM.
async fn told(name: &str) -> Rig {
    let r = rig(name);
    r.remembered(REQUEST).await;
    r.come_to("2026-12-26T15:00").await;
    assert_eq!(r.taken(DUE), 1, "{:#?}", r.all());
    r.list().await;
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

fn interaction(id: u64) -> InteractionRef {
    InteractionRef {
        id,
        token: format!("t{id}"),
    }
}

fn message(text: &str) -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: PERSON,
        text: text.into(),
    }
}

/// The form that was opened, sent back with `when` and `what`.
fn filled(form: &WordsForm, id: u64, when: &str, what: &str) -> Incoming {
    Incoming::Words {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: interaction(id),
        custom_id: form.custom_id.clone(),
        when: when.into(),
        what: what.into(),
    }
}

impl Rig {
    async fn say(&self, text: &str) {
        self.bot.handle(message(text)).await.unwrap();
        settle(3).await;
    }

    async fn remembered(&self, text: &str) {
        let before = self.taken(RECEIPT);
        self.say(text).await;
        assert_eq!(self.taken(RECEIPT), before + 1, "{:#?}", self.all());
    }

    /// Asks for the list, and gives it.
    async fn list(&self) -> Shown {
        let before = self.all().len();
        self.say("お知らせ").await;
        let new = self.all().split_off(before);
        assert_eq!(new.len(), 1, "{new:#?}");
        assert_eq!(new[0].how, How::Sent);
        new[0].clone()
    }

    fn all(&self) -> Vec<Shown> {
        self.discord.all.lock().unwrap().clone()
    }

    /// The texts of the new DMs with `words`.
    fn with(&self, words: &str) -> Vec<Shown> {
        let sent = self.all().into_iter().filter(|s| s.how == How::Sent);
        sent.filter(|s| s.text.contains(words)).collect()
    }

    fn taken(&self, words: &str) -> usize {
        self.with(words).len()
    }

    /// The newest list, wherever it stands.
    fn newest(&self) -> Shown {
        let of_list = |s: &Shown| s.text.starts_with(LIST) || s.text == EMPTY;
        let found = self.all().into_iter().rev().find(of_list);
        found.expect("no list")
    }

    /// The button called `label` of the newest message that has it.
    fn button(&self, label: &str) -> Button {
        let all = self.all();
        let mut buttons = all.iter().rev().flat_map(|s| &s.buttons);
        let found = buttons.find(|b| b.label == label).cloned();
        found.unwrap_or_else(|| panic!("no button {label}: {all:#?}"))
    }

    async fn handle(&self, ev: Incoming) -> String {
        let before = self.all().len();
        self.bot.handle(ev).await.unwrap();
        settle(3).await;
        let new = self.all().split_off(before).into_iter();
        let replies = new.filter(|s| s.how == How::Reply).map(|s| s.text);
        replies.collect::<Vec<_>>().join("\n--\n")
    }

    /// Presses `button` as the interaction `id`, and returns what is answered.
    async fn press_as(&self, id: u64, button: &Button) -> String {
        self.handle(Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: interaction(id),
            custom_id: button.custom_id.clone(),
        })
        .await
    }

    async fn press(&self, label: &str) -> String {
        self.press_as(next_id(), &self.button(label)).await
    }

    /// Opens the form of number `n` of the newest list.
    async fn open(&self, n: usize) -> WordsForm {
        let before = self.discord.forms.lock().unwrap().len();
        assert_eq!(self.press(&format!("{n} 直す")).await, "");
        let forms = self.discord.forms.lock().unwrap();
        assert_eq!(forms.len(), before + 1);
        forms[before].clone()
    }

    async fn fill_as(&self, id: u64, form: &WordsForm, when: &str, what: &str) -> String {
        self.handle(filled(form, id, when, what)).await
    }

    /// Corrects number 1 of the newest list.
    async fn correct(&self, when: &str, what: &str) -> String {
        let form = self.open(1).await;
        self.fill_as(next_id(), &form, when, what).await
    }

    fn column(&self, sql: &str) -> Vec<String> {
        let conn = Connection::open(&self.path).unwrap();
        let mut stmt = conn.prepare(sql).unwrap();
        let found = stmt.query_map([], |r| r.get(0)).unwrap();
        found.map(Result::unwrap).collect()
    }

    fn states(&self) -> Vec<String> {
        self.column("SELECT state FROM reminder ORDER BY id")
    }

    fn bodies(&self) -> Vec<String> {
        self.column("SELECT body FROM reminder ORDER BY id")
    }

    /// Moves the wall clock, and lets the loops wake.
    async fn come_to(&self, local: &str) {
        self.wall.set(local);
        settle(61).await;
    }

    fn start_morning_lists(&self) {
        let bot = self.bot.clone();
        let task = tokio::spawn(async move { bot.morning_loop(Arc::new(NoScreen)).await });
        self.tasks.lock().unwrap().push(task);
    }

    /// Comes to 15:00, where Discord takes the DM of [`REQUEST`] and its answer is lost.
    async fn lose_the_dm(&self) {
        *self.discord.lose.lock().unwrap() = Some(DUE);
        self.wall.set("2026-12-26T15:00");
        for _ in 0..70 {
            if self.taken(DUE) > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        assert_eq!(self.taken(DUE), 1);
    }
}

fn labels(shown: &Shown) -> Vec<&str> {
    shown.buttons.iter().map(|b| b.label.as_str()).collect()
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

const NOWHERE: Vec<String> = Vec::new();

// ---- 1. the word

#[tokio::test(start_paused = true)]
async fn either_word_brings_the_list_with_no_model_call_also_while_stopped() {
    let r = rig("words");
    r.remembered(REQUEST).await;
    for (n, word) in ["お知らせ", " Reminders\n"].into_iter().enumerate() {
        r.say(word).await;
        assert_eq!(r.taken(LIST), n + 1, "{word}");
    }
    r.say("stop").await;
    r.say("お知らせ").await;
    assert_eq!(r.taken(LIST), 3, "{:#?}", r.all());
    r.say("resume").await;
    assert_eq!(r.asked.load(Ordering::SeqCst), 0);
    // With more words it is talk.
    r.say("お知らせって何ですか").await;
    assert_eq!(r.asked.load(Ordering::SeqCst), 1);
    assert_eq!(r.taken(LIST), 3);
}

#[tokio::test(start_paused = true)]
async fn with_nothing_remembered_it_says_so_and_how_to_ask() {
    let r = rig("empty");
    let list = r.list().await;
    assert_eq!(list.text, EMPTY);
    assert_eq!(list.buttons, []);
    assert!(list.laid.contains("例：金曜の夕方に"), "{}", list.laid);
}

// ---- 2. the list

/// Six open ones, not asked for in the order of their times: one told, one put off, four waiting.
async fn six(name: &str) -> Rig {
    let r = rig(name);
    for text in [
        "20:00に、洗濯のこと言って",
        OTHER,
        "18:00に、買い物のこと言って",
        "15:30に、宿題のこと言って",
        "21:00に、予約のこと言って",
        REQUEST,
        "19:00に、掃除のこと言って",
        "22:00に、手紙のこと言って",
    ] {
        r.remembered(text).await;
    }
    // One is cancelled, one done, one put off; a card still asks.
    r.press("取り消す").await;
    r.say("夕方に、散歩のこと言って").await;
    r.come_to("2026-12-26T15:00").await;
    r.come_to("2026-12-26T15:30").await;
    assert_eq!(r.press("済んだ").await, IS_DONE);
    r.come_to("2026-12-26T16:00").await;
    r.press("あとで：明日の朝 9:00").await;
    r
}

const PAGE_ONE: &str = "🔔 お知らせ 6件
**1.** 12月26日（土）15:00 のお知らせ ・ まだ済んでいません — 振り込み
**2.** 12月26日（土）18:00 にお知らせします — 買い物
**3.** 12月26日（土）19:00 にお知らせします — 掃除
**4.** 12月26日（土）20:00 にお知らせします — 洗濯
**5.** 12月26日（土）21:00 にお知らせします — 予約";

#[tokio::test(start_paused = true)]
async fn it_is_by_time_five_a_page_and_turns_in_its_place() {
    let r = six("pages").await;
    let first = r.list().await;
    assert_eq!(first.text, PAGE_ONE);
    let mut own = vec!["1 済んだ".to_string()];
    for n in 1..=5 {
        own.extend([format!("{n} 直す"), format!("{n} 消す")]);
    }
    own.push("次の5件".to_string());
    assert_eq!(labels(&first), own);
    for button in &first.buttons {
        assert!(first.laid.contains(&button.custom_id), "{}", first.laid);
        assert!(button.custom_id.len() <= 79, "{}", button.custom_id);
    }

    // A page turns with no word, and with no new DM.
    assert_eq!(r.press("次の5件").await, "");
    let second = r.all().pop().unwrap();
    assert_eq!(second.how, How::Edited);
    let last = "**6.** 12月27日（日）9:00 に、もう一度お知らせします — 電話";
    assert_eq!(second.text, format!("🔔 お知らせ 6件\n{last}"));
    assert_eq!(labels(&second), ["6 済んだ", "6 直す", "6 消す", "前の5件"]);
    r.press("前の5件").await;
    assert_eq!(r.newest().text, PAGE_ONE);
    r.press("次の5件").await;

    // The last page goes with its last one.
    assert_eq!(r.press("6 済んだ").await, IS_DONE);
    let list = r.newest();
    assert_eq!(list.how, How::Edited);
    assert_eq!(list.text, PAGE_ONE.replace("6件", "5件"));
    assert_eq!(list.buttons.len(), 11, "{:#?}", labels(&list));
}

// ---- 3. done

#[tokio::test(start_paused = true)]
async fn done_in_the_list_is_done_as_in_its_own_dm() {
    let r = told("done").await;
    let own = r.button("済んだ");
    assert_eq!(r.press("1 済んだ").await, IS_DONE);
    assert_eq!(r.newest().text, EMPTY);
    assert_eq!(r.newest().how, How::Edited);
    assert_eq!(r.states(), ["done"]);
    assert_eq!(r.press_as(next_id(), &own).await, WAS_DONE);
    assert_eq!(r.press("1 済んだ").await, WAS_DONE);
    r.start_morning_lists();
    r.come_to("2026-12-27T09:00").await;
    assert_eq!(r.taken(MORNING_LIST), 0);
    assert_eq!(r.taken(DUE), 1);
}

// ---- 4. delete, and back

#[tokio::test(start_paused = true)]
async fn a_deleted_one_is_told_no_more_and_comes_back_as_it_was() {
    let tomorrow = "12月27日（日）9:00";
    for was in ["waiting", "told", "later"] {
        let r = match was {
            "waiting" => waiting("back-waiting").await,
            _ => told(&format!("back-{was}")).await,
        };
        if was == "later" {
            r.press("あとで：明日の朝 9:00").await;
        }
        let time = if was == "later" { tomorrow } else { AT };
        let before = r.list().await.text;
        assert_eq!(r.press("1 消す").await, deleted(time), "{was}");
        assert_eq!(r.newest().text, EMPTY);
        assert_eq!(r.states(), ["deleted"]);
        assert_eq!(r.press("1 消す").await, WAS_DELETED);
        assert_eq!(r.press("取り消す").await, WAS_DELETED);

        assert_eq!(r.press("元に戻す").await, back(time), "{was}");
        assert_eq!(r.states(), [was]);
        assert_eq!(r.list().await.text, before);
        assert_eq!(r.press("元に戻す").await, USED);
        let (receipts, due) = (r.taken(RECEIPT), r.taken(DUE));
        r.come_to("2026-12-27T09:00").await;
        assert_eq!(r.taken(RECEIPT), receipts, "{was}");
        let new = if was == "told" { 0 } else { 1 };
        assert_eq!(r.taken(DUE), due + new, "{was}: {:#?}", r.all());
    }
    // And one that stays deleted.
    let r = waiting("stays").await;
    r.start_morning_lists();
    r.press("1 消す").await;
    r.come_to("2026-12-26T15:00").await;
    r.come_to("2026-12-27T09:00").await;
    assert_eq!((r.taken(DUE), r.taken(MORNING_LIST)), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn one_that_comes_back_after_its_time_is_told_at_once() {
    for (n, (now, late)) in [("2026-12-26T15:01", 0), ("2026-12-26T15:10", 1)]
        .into_iter()
        .enumerate()
    {
        let r = waiting(&format!("after-{n}")).await;
        r.press("1 消す").await;
        r.come_to("2026-12-26T14:59").await;
        r.wall.set(now);
        assert_eq!(r.press("元に戻す").await, back(AT));
        settle(5).await;
        assert_eq!(r.taken(DUE), 1, "{now}: {:#?}", r.all());
        assert_eq!(r.taken(LATE), late, "{now}");
    }
}

#[tokio::test(start_paused = true)]
async fn it_comes_back_for_24_hours_to_the_second_and_then_its_words_go() {
    let r = waiting("day-in").await;
    r.wall.set("2026-12-26T12:00");
    r.press("1 消す").await;
    r.wall.set("2026-12-27T11:59:59");
    assert_eq!(r.press("元に戻す").await, back(AT));

    let r = waiting("day-over").await;
    r.wall.set("2026-12-26T12:00");
    r.press("1 消す").await;
    r.come_to("2026-12-27T11:50").await;
    assert!(!holding(&r.path, BODY).is_empty());
    r.wall.set("2026-12-27T12:00");
    assert_eq!(r.press("元に戻す").await, OVER);
    settle(61).await;
    assert_eq!(holding(&r.path, BODY), NOWHERE);
    assert_eq!(r.press("元に戻す").await, OVER);
    assert_eq!(r.taken(DUE), 0);

    // With no press either, at its own time.
    let r = waiting("day-alone").await;
    r.wall.set("2026-12-26T12:00");
    r.press("1 消す").await;
    r.come_to("2026-12-27T12:00").await;
    assert_eq!(holding(&r.path, BODY), NOWHERE);
}

#[tokio::test(start_paused = true)]
async fn the_button_of_an_earlier_deletion_takes_back_no_later_one() {
    let r = waiting("twice").await;
    r.press("1 消す").await;
    let first = r.button("元に戻す");
    r.press("元に戻す").await;
    r.list().await;
    r.press("1 消す").await;
    let second = r.button("元に戻す");
    assert_ne!(first, second);
    assert_eq!(r.press_as(next_id(), &first).await, USED);
    assert_eq!(r.states(), ["deleted"]);
    r.come_to("2026-12-27T11:00").await;
    assert_eq!(r.press_as(next_id(), &first).await, USED);
    assert_eq!(r.press_as(next_id(), &second).await, OVER);
}

// ---- 5. the last press holds

#[tokio::test(start_paused = true)]
async fn an_older_press_that_comes_late_changes_nothing() {
    // A deletion delivered twice, and once more after it was taken back.
    let r = waiting("order-delete").await;
    let delete = r.button("1 消す");
    assert_eq!(r.press_as(900, &delete).await, deleted(AT));
    assert_eq!(r.press_as(900, &delete).await, WAS_DELETED);
    let undo = r.button("元に戻す");
    assert_eq!(r.press_as(950, &undo).await, back(AT));
    assert_eq!(r.press_as(900, &delete).await, there(AT));
    // The receipt's "cancel", pressed before that.
    let cancel = r.button("取り消す");
    assert_eq!(r.press_as(940, &cancel).await, there(AT));
    assert_eq!(r.states(), ["waiting"]);

    // And one pressed before a correction.
    let form = r.open(1).await;
    let five = "12月26日（土）17:00";
    let done = r.fill_as(1000, &form, "17:00", NEW).await;
    assert_eq!(done, fixed(five));
    assert_eq!(r.press_as(990, &cancel).await, there(five));
    assert_eq!(r.press_as(990, &delete).await, there(five));
    assert_eq!(r.states(), ["waiting"]);
    // A newer one cancels it.
    r.press_as(1010, &cancel).await;
    assert_eq!(r.states(), ["cancelled"]);
    assert_eq!(holding(&r.path, NEW), NOWHERE);
}

// ---- 6. the form

#[tokio::test(start_paused = true)]
async fn the_form_shows_what_is_there_and_words_alone_keep_the_time() {
    let r = waiting("form").await;
    let before = r.discord.acknowledged.load(Ordering::SeqCst);
    let form = r.open(1).await;
    // The form is the first answer to the press.
    assert_eq!(r.discord.acknowledged.load(Ordering::SeqCst), before);
    assert!(form.title.chars().count() <= 45);
    let (when, what) = (&form.when, &form.what);
    assert_eq!((&*when.label, &*when.value), ("いつ", "12月26日15:00"));
    assert_eq!((&*what.label, &*what.value), ("何を", BODY));

    let done = r.fill_as(next_id(), &form, &form.when.value, NEW).await;
    assert_eq!(done, WORDS_ONLY);
    let list = r.newest();
    assert_eq!(list.how, How::Edited);
    let row = format!("{AT} にお知らせします — {NEW}");
    assert!(list.text.contains(&row), "{}", list.text);
    assert_eq!(r.correct("12月26日15:00", NEW).await, SAME);
    r.come_to("2026-12-26T15:00").await;
    let due = r.with(DUE);
    assert_eq!(due.len(), 1);
    assert!(due[0].text.contains(NEW), "{}", due[0].text);
    assert!(!due[0].text.contains(BODY), "{}", due[0].text);
    assert_eq!(r.taken(RECEIPT), 1);
}

#[tokio::test(start_paused = true)]
async fn a_plain_time_replaces_the_old_one_at_once() {
    let r = waiting("time").await;
    let five = "12月26日（土）17:00";
    assert_eq!(r.correct("17:00に", BODY).await, fixed(five));
    r.come_to("2026-12-26T15:00").await;
    assert_eq!(r.taken(DUE), 0, "{:#?}", r.all());
    r.come_to("2026-12-26T17:00").await;
    assert_eq!(r.taken(DUE), 1);
    assert_eq!(r.taken(RECEIPT), 1, "no second receipt");

    // One that was told is told again, and stays open.
    r.list().await;
    let done = r.correct("明日9:00", NEW).await;
    assert_eq!(done, fixed("12月27日（日）9:00"));
    assert_eq!(r.states(), ["later"]);
    let row = format!("12月27日（日）9:00 に、もう一度お知らせします — {NEW}");
    assert!(r.newest().text.contains(&row), "{}", r.newest().text);
    r.come_to("2026-12-27T09:00").await;
    let due = r.with(DUE);
    assert_eq!(due.len(), 2);
    assert!(due[1].text.contains(NEW), "{}", due[1].text);
    assert_eq!(r.states(), ["told"]);
}

#[tokio::test(start_paused = true)]
async fn a_time_that_is_not_settled_changes_nothing_until_a_press_on_its_card() {
    let r = waiting("card").await;
    assert_eq!(r.correct("夕方", NEW).await, ASKED);
    assert_eq!(r.states(), ["waiting", "asked"]);
    assert_eq!(r.bodies(), [BODY, NEW]);
    let means = "まだ何も変えていません。日時のボタンを押すと、このお知らせに直します。";
    assert_eq!(r.taken(means), 1, "{:#?}", r.all());
    assert!(r.list().await.text.contains("1件"));
    let declined = "⚪ 直していません。お知らせは、もとのままです。";
    assert_eq!(r.press("やめる").await, declined);
    assert_eq!(r.bodies(), [BODY, ""]);
    assert_eq!(holding(&r.path, NEW), NOWHERE);

    // A newer correction ends the card of the one before.
    r.correct("夕方", "古い言葉").await;
    let old = r.button(AT_FIVE);
    assert_eq!(r.correct("夕方", NEW).await, ASKED);
    assert_eq!(holding(&r.path, "古い言葉"), NOWHERE);
    let ended = "🟡 この確認は、もう使えません。これでは何も変えていません。";
    assert_eq!(r.press_as(next_id(), &old).await, ended);
    assert_eq!(r.bodies()[0], BODY);

    let take = r.button(AT_FIVE);
    assert_ne!(take, old);
    assert_eq!(r.press(AT_FIVE).await, fixed("12月26日（土）17:00"));
    assert_eq!(r.bodies(), [NEW, "", "", ""]);
    let before = "⚪ この確認の日時には、もう直してあります。";
    assert_eq!(r.press_as(next_id(), &take).await, before);
    assert_eq!(r.states()[0], "waiting");
    r.come_to("2026-12-26T15:00").await;
    r.come_to("2026-12-26T17:00").await;
    assert_eq!(r.taken(DUE), 1, "{:#?}", r.all());
}

#[tokio::test(start_paused = true)]
async fn what_cannot_be_taken_changes_nothing_and_says_which() {
    let r = waiting("refused").await;
    let long = "長".repeat(301);
    let unread = "🟡 日時を読み取れなかったため、何も変えていません。「1月5日9:00」や「金曜の夕方」のように書いてください。";
    let no_date = "🟡 その日付はないため、何も変えていません。";
    let no_words = "🟡 お知らせする言葉がないため、何も変えていません。";
    let too_long = "🟡 お知らせする言葉が300文字を超えているため、何も変えていません。";
    let lines = "🟡 お知らせする言葉が2行以上あるため、何も変えていません。1行にしてください。";
    let hidden = "🟡 お知らせする言葉に見えない文字があるため、何も変えていません。";
    let digits = "🟡 数字だけの言葉は PIN かもしれないため、何も変えていません。";
    for (when, what, line) in [
        ("週末", BODY, unread),
        ("", BODY, unread),
        ("明日9:00に振込", BODY, unread),
        ("2月30日9:00", BODY, no_date),
        ("17:00", " ", no_words),
        ("17:00", "！？", no_words),
        ("17:00", &long, too_long),
        ("17:00", "一\n二", lines),
        ("17:00", "一\u{1d159}二", hidden),
        ("17:00", "482913", digits),
    ] {
        assert_eq!(r.correct(when, what).await, line, "{when} / {what}");
        assert_eq!(r.bodies(), [BODY]);
    }
    assert_eq!(holding(&r.path, "482913"), NOWHERE);
    r.come_to("2026-12-26T15:00").await;
    assert_eq!(r.taken(DUE), 1);
}

#[tokio::test(start_paused = true)]
async fn a_form_counts_once_and_only_in_the_run_that_opened_it() {
    let r = waiting("once").await;
    let form = r.open(1).await;
    let done = r.fill_as(900, &form, "17:00", BODY).await;
    assert_eq!(done, fixed("12月26日（土）17:00"));
    assert_eq!(r.fill_as(900, &form, "18:00", NEW).await, GONE);
    let form = r.open(1).await;
    let path = r.path.clone();
    drop(r);
    let r = rig_on(path, "2026-12-26T10:30");
    // Whatever a start does with the gate, it is open when the form comes.
    r.say("resume").await;
    assert_eq!(r.fill_as(next_id(), &form, "18:00", NEW).await, GONE);
    assert_eq!(r.bodies(), [BODY]);
}

#[tokio::test(start_paused = true)]
async fn nothing_is_corrected_over_a_stop() {
    let r = waiting("stop").await;
    let (one, two) = (r.open(1).await, r.open(1).await);
    // A stop that comes after the form and before its write, and is over by then.
    let task = r.bot.handle(filled(&one, next_id(), "17:00", NEW));
    r.bot.children().set_open(false);
    r.bot.children().set_open(true);
    task.await.unwrap();
    assert_eq!(r.bodies(), [BODY]);
    let replies = r.all().into_iter().filter(|s| s.text == STOPPED);
    assert_eq!(replies.count(), 1, "{:#?}", r.all());

    r.say("stop").await;
    assert_eq!(r.fill_as(next_id(), &two, "17:00", NEW).await, STOPPED);
    assert_eq!(r.press("1 直す").await, STOPPED);
    assert_eq!(r.discord.forms.lock().unwrap().len(), 2);
    assert_eq!(holding(&r.path, NEW), NOWHERE);
    // The other presses work.
    assert_eq!(r.press("1 消す").await, deleted(AT));
    assert_eq!(r.press("元に戻す").await, back(AT));
}

/// Its words come into no table, and an open card of a deleted one is emptied.
#[tokio::test(start_paused = true)]
async fn a_form_that_comes_after_the_end_of_its_reminder_writes_nothing() {
    for (n, when) in ["夕方", "17:00", "12月26日15:00"].into_iter().enumerate() {
        let r = waiting(&format!("gone-deleted-{n}")).await;
        let form = r.open(1).await;
        r.press("1 消す").await;
        assert_eq!(r.fill_as(next_id(), &form, when, NEW).await, WAS_DELETED);
        assert_eq!(holding(&r.path, NEW), NOWHERE);
        assert_eq!(r.states(), ["deleted"]);
    }
    let r = told("gone-done").await;
    let form = r.open(1).await;
    r.press("1 済んだ").await;
    assert_eq!(r.fill_as(next_id(), &form, "夕方", NEW).await, WAS_DONE);
    assert_eq!(holding(&r.path, NEW), NOWHERE);

    let r = waiting("gone-forgotten").await;
    let form = r.open(1).await;
    forget(&r.path, "2026-12-26T12:00:00Z");
    assert_eq!(r.fill_as(next_id(), &form, "夕方", NEW).await, UNKNOWN);
    assert_eq!(holding(&r.path, NEW), NOWHERE);

    let r = waiting("gone-card").await;
    assert_eq!(r.correct("夕方", NEW).await, ASKED);
    let take = r.button(AT_FIVE);
    r.press("1 消す").await;
    assert_eq!(r.states(), ["deleted", "lapsed"]);
    assert_eq!(holding(&r.path, NEW), NOWHERE);
    r.press("元に戻す").await;
    r.press_as(next_id(), &take).await;
    assert_eq!(r.bodies(), [BODY, ""]);
}

// ---- 7. what is on its way

/// The morning list waits behind another DM while its reminder changes.
#[tokio::test(start_paused = true)]
async fn a_morning_list_that_waits_goes_out_without_the_old_words() {
    for change in ["1 済んだ", "1 消す", "直す"] {
        let r = told(&format!("morning-{}", change.len())).await;
        r.start_morning_lists();
        r.remembered(OTHER).await;
        r.come_to("2026-12-26T16:00").await;
        r.list().await;
        let form = r.open(1).await;
        *r.discord.hold.lock().unwrap() = Some("an answer");
        r.wall.set("2026-12-27T08:50");
        r.say("hi").await;
        r.come_to("2026-12-27T09:00").await;
        assert_eq!(r.taken(MORNING_LIST), 0);
        if change == "直す" {
            let done = r.fill_as(next_id(), &form, &form.when.value, NEW).await;
            assert_eq!(done, WORDS_ONLY);
        } else {
            r.press(change).await;
        }
        r.discord.release.notify_one();
        settle(130).await;
        let lists = r.with(MORNING_LIST);
        assert_eq!(lists.len(), 1, "{change}: {:#?}", r.all());
        assert!(lists[0].text.contains("電話"), "{}", lists[0].text);
        assert!(!lists[0].text.contains(BODY), "{}", lists[0].text);
        assert_eq!(lists[0].text.contains(NEW), change == "直す");
    }
}

/// Discord took the DM of its time and its answer was lost, so it waits for a retry.
#[tokio::test(start_paused = true)]
async fn a_dm_that_waits_for_a_retry_goes_no_more_with_the_old_words() {
    let r = waiting("retry-deleted").await;
    r.lose_the_dm().await;
    r.press("1 消す").await;
    settle(200).await;
    assert_eq!(r.taken(DUE), 1, "{:#?}", r.all());

    // Taken back, and corrected: the new one goes at the next wake.
    let r = waiting("retry-back").await;
    r.lose_the_dm().await;
    r.press("1 消す").await;
    r.press("元に戻す").await;
    settle(5).await;
    assert_eq!(r.taken(DUE), 2, "{:#?}", r.all());
    settle(200).await;
    assert_eq!(r.taken(DUE), 2);

    let r = waiting("retry-words").await;
    let form = r.open(1).await;
    r.lose_the_dm().await;
    let done = r.fill_as(next_id(), &form, &form.when.value, NEW).await;
    assert_eq!(done, WORDS_ONLY);
    settle(5).await;
    let due = r.with(DUE);
    assert_eq!(due.len(), 2, "{:#?}", r.all());
    assert!(due[1].text.contains(NEW), "{}", due[1].text);
    settle(200).await;
    assert_eq!(r.taken(DUE), 2);
}

// ---- 8. what Discord does not take

#[tokio::test(start_paused = true)]
async fn a_list_whose_layout_is_refused_comes_plain_with_all_its_buttons() {
    let r = six("plain").await;
    r.discord.no_layout.store(true, Ordering::SeqCst);
    let list = r.list().await;
    assert_eq!((&*list.text, &*list.laid), (PAGE_ONE, ""));
    assert_eq!(list.buttons.len(), 12, "{:#?}", labels(&list));
    let deferred = r.discord.deferred.load(Ordering::SeqCst);
    let second = r.press("次の5件").await;
    assert!(second.contains("**6.** "), "{second}");
    assert!(r.press("6 消す").await.contains("⚪ 消しました"));
    assert_eq!(r.newest().text, PAGE_ONE.replace("6件", "5件"));
    assert_eq!(r.discord.deferred.load(Ordering::SeqCst), deferred);
}

#[tokio::test(start_paused = true)]
async fn a_press_that_discord_no_longer_knows_still_counts_and_is_said_in_the_dm() {
    let r = waiting("ack").await;
    r.discord.no_acknowledge.store(true, Ordering::SeqCst);
    assert_eq!(r.press("1 消す").await, "");
    assert_eq!(r.taken(&deleted(AT)), 1, "{:#?}", r.all());
    assert_eq!(r.states(), ["deleted"]);

    let r = waiting("no-form").await;
    r.discord.no_form.store(true, Ordering::SeqCst);
    assert_eq!(r.press("1 直す").await, "");
    let unopened = "🔴 入力欄を開けませんでした。";
    assert_eq!(r.taken(unopened), 1, "{:#?}", r.all());
}

// ---- 9. the morning list's line, and the words in no other place

#[tokio::test(start_paused = true)]
async fn the_morning_list_names_the_word() {
    let r = told("about").await;
    r.start_morning_lists();
    r.come_to("2026-12-27T09:00").await;
    let lists = r.with(MORNING_LIST);
    assert_eq!(lists.len(), 1, "{:#?}", r.all());
    let line = "「お知らせ」と送ると出る一覧からも押せます。";
    assert!(lists[0].laid.contains(line), "{}", lists[0].laid);
}

#[tokio::test(start_paused = true)]
async fn no_words_are_in_an_event_or_the_log() {
    let r = waiting("private").await;
    r.discord.no_layout.store(true, Ordering::SeqCst);
    r.correct("17:00", NEW).await;
    r.correct("夕方", "別の言葉").await;
    r.press(AT_FIVE).await;
    r.press("1 消す").await;
    r.press("元に戻す").await;
    let lines = r.log.0.lock().unwrap().join("\n");
    assert!(lines.contains("the list of the reminders"), "{lines}");
    for words in [BODY, NEW, "別の言葉"] {
        assert!(!lines.contains(words), "{lines}");
        let held = holding(&r.path, words);
        assert!(!held.iter().any(|h| h.starts_with("event.")), "{held:?}");
    }
}

// ---- 10. forget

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

/// The cards are made a day after the time of the forget.
#[tokio::test(start_paused = true)]
async fn forget_reaches_it_with_every_card_that_corrects_it() {
    for case in ["corrected", "deleted", "asked", "declined", "lapsed"] {
        let r = told(&format!("forget-{case}")).await;
        r.wall.set("2026-12-27T10:00");
        let mut undo = None;
        match case {
            "corrected" => {
                r.correct("明日9:00", NEW).await;
            }
            "deleted" => {
                r.press("1 消す").await;
                undo = Some(r.button("元に戻す"));
            }
            _ => {
                assert_eq!(r.correct("夕方", NEW).await, ASKED);
                match case {
                    "declined" => {
                        r.press("やめる").await;
                    }
                    "lapsed" => {
                        r.correct("夕方", NEW).await;
                    }
                    _ => {}
                }
            }
        }
        let said = forget(&r.path, "2026-12-26T12:00:00Z");
        let line = "お知らせ 1件も削除しました。";
        assert!(said.lines().any(|l| l.starts_with(line)), "{case}: {said}");
        for words in [BODY, NEW] {
            assert_eq!(holding(&r.path, words), NOWHERE, "{case}");
        }
        assert_eq!(r.states(), Vec::<String>::new(), "{case}");
        if let Some(undo) = undo {
            assert_eq!(r.press_as(next_id(), &undo).await, USED);
        }
        assert_eq!(r.list().await.text, EMPTY, "{case}");
    }
}
