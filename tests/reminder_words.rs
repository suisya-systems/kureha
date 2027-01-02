//! kureha#382: the person answers a reminder in words, and the answer is tied to the right one: to the one
//! whose DM the message replies to, or to the only open one. Where that is not certain kureha asks, and
//! nothing changes before a press. An answer that was taken at once can be taken back for 24 hours.
//!
//! Driven through `Bot::handle_reply`, `Bot::handle`, `Bot::promise_loop`, `Bot::morning_loop`, the record
//! and the program's `forget`, with stand-ins for Discord and the model. No makiba, no network; every text
//! is made up. Discord's ids grow with time, over messages and presses. The person's zone is UTC+9, the
//! start Saturday 2026-12-26 at 10:00, and the one list time 9:00.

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
use std::sync::atomic::{AtomicU64, Ordering};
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
const PHONE: &str = "電話";

/// What marks the DM of a reminder's time, a receipt, and the morning list's part.
const DUE: &str = "のお知らせです。";
const RECEIPT: &str = "覚えました ・ お知らせ";
const MORNING_LIST: &str = "🔔 済んでいないお知らせ";

const WHICH: &str = "### 🟡 どのお知らせのことですか？\n";
const THIS: &str = "### 🟡 このお知らせのことですか？\n";
const WHEN: &str = "### 🟡 いつ、もう一度お知らせしますか？\n";
const NOTHING: &str = "\nまだ何も変えていません。違うときは、そのままでかまいません。";
const TALK: &str = "\nAI への話だったときは、言葉を足して、もう一度送ってください。";
const MORE: &str = "\nほかにもあります。「お知らせ」と送ると、すべて見られます。";

const BACK: &str = "元に戻す";
const WAS_DONE: &str = "⚪ もう済みにしてあります。";
const WAS_DELETED: &str = "⚪ このお知らせは、もう消してあります。";
const USED: &str = "⚪ このボタンは、もう使えません。";
const OVER: &str = "🟡 24時間を過ぎたため、元に戻せません。";
const PAST: &str = "🟡 この時刻はもう過ぎています。何も変えていません。";
const CHANGED: &str = "⚪ そのあとで変わったため、元に戻していません。";
const SEE: &str = "「お知らせ」と送ると、いまの状態を見られます。";
const UNWRITTEN: &str =
    "🔴 記録に書けなかったため、何も変えていません。詳細は kureha のログにあります。";
const UNKNOWN: &str = "⚪ このボタンのお知らせは、kureha の記録にありません。";

fn done(body: &str) -> String {
    format!("-# ⚪ 済みにしました ・ お知らせ\n「{body}」")
}

fn later(body: &str, at: &str) -> String {
    format!("-# 🔵 もう一度お知らせします ・ お知らせ\n「{body}」\n{at} にお知らせします。")
}

fn undone(body: &str, now: &str) -> String {
    format!("-# 🔵 元に戻しました ・ お知らせ\n「{body}」\n{now}")
}

/// What a press on a time of a question is answered with.
fn pressed_later(at: &str) -> String {
    format!("🔵 {at} に、もう一度お知らせします。")
}

const IS_DONE: &str = "⚪ 済みにしました。朝の一覧にも、もう出しません。";

// ---- the stand-ins

/// Discord's next id, of a message of either side or of a press.
fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(10_000);
    NEXT.fetch_add(1, Ordering::SeqCst)
}

#[derive(Debug, Clone)]
struct Shown {
    id: u64,
    /// It answers a press.
    reply: bool,
    text: String,
    buttons: Vec<Button>,
}

#[derive(Default)]
struct StandIn {
    /// What Discord took, in order.
    all: Mutex<Vec<Shown>>,
    forms: Mutex<Vec<WordsForm>>,
    /// The next send with these words waits for `release`, before Discord has it.
    hold: Mutex<Option<&'static str>>,
    release: tokio::sync::Notify,
}

impl StandIn {
    async fn keep(&self, reply: bool, msg: Outgoing) -> u64 {
        let held = {
            let mut hold = self.hold.lock().unwrap();
            let held = hold.is_some_and(|w| msg.text.contains(w));
            if held {
                *hold = None;
            }
            held
        };
        if held {
            self.release.notified().await;
        }
        let id = next_id();
        self.all.lock().unwrap().push(Shown {
            id,
            reply,
            text: msg.text,
            buttons: msg.buttons,
        });
        id
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.send_note(channel, msg).await.map(|_| ())
    }
    async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        assert_eq!(channel, DM);
        Ok(Some(self.keep(false, msg).await))
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(|_| ())
    }
    async fn send_laid_note(&self, channel: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        assert_eq!(channel, DM);
        for button in &msg.plain.buttons {
            let laid = msg.components.to_string();
            assert!(laid.contains(&button.custom_id), "{laid}");
        }
        Ok(Some(self.keep(false, msg.plain).await))
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.keep(true, msg).await;
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn ask_words(&self, _: &InteractionRef, form: WordsForm) -> Result<(), String> {
        self.forms.lock().unwrap().push(form);
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.keep(true, msg).await;
        Ok(())
    }
    async fn answer_deferred(&self, _: &InteractionRef, _: Laid) -> Result<(), LaidError> {
        Ok(())
    }
}

/// Keeps what it is asked.
#[derive(Clone, Default)]
struct Answers(Arc<Mutex<Vec<String>>>);
impl Model for Answers {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.0.lock().unwrap().push(prompt);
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
    asked: Answers,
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
    let asked = Answers::default();
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), asked.clone(), log.clone(), events);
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

/// The time at which Discord took a DM and that of an answer are of the system's clock, the person's words of
/// the bot's, which are one in the running program. Here the bot's is set, so the record gives each DM the
/// time it was made at, and each answer that of the words before it.
const ONE_CLOCK: &str = "CREATE TRIGGER one_clock AFTER UPDATE OF state ON notice
    WHEN NEW.state = 'sent' BEGIN
        UPDATE notice SET sent_at = created_at WHERE id = NEW.id;
    END;
    CREATE TRIGGER one_clock_of_talk AFTER INSERT ON utterance WHEN NEW.who = 'kureha' BEGIN
        UPDATE utterance SET at = (SELECT max(at) FROM utterance WHERE who = 'person')
        WHERE id = NEW.id;
    END;";

fn rig(name: &str) -> Rig {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("reminder-words-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path)
        .unwrap()
        .execute_batch(ONE_CLOCK)
        .unwrap();
    rig_on(path, START)
}

/// One whose reminder of [`REQUEST`] was told at 15:00.
async fn one(name: &str) -> Rig {
    let r = rig(name);
    r.remembered(REQUEST).await;
    r.come_to("2026-12-26T15:00").await;
    assert_eq!(r.taken(DUE), 1, "{:#?}", r.all());
    r
}

/// One that was also told of [`OTHER`], at 16:00.
async fn two(name: &str) -> Rig {
    let r = rig(name);
    r.remembered(REQUEST).await;
    r.remembered(OTHER).await;
    r.come_to("2026-12-26T15:00").await;
    r.come_to("2026-12-26T16:00").await;
    assert_eq!(r.taken(DUE), 2, "{:#?}", r.all());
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

fn message(text: &str) -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: PERSON,
        text: text.into(),
    }
}

impl Rig {
    fn all(&self) -> Vec<Shown> {
        self.discord.all.lock().unwrap().clone()
    }

    /// What Discord took after the first `before`.
    fn since(&self, before: usize) -> Vec<Shown> {
        self.all().split_off(before)
    }

    /// Hands in the message `id`, Discord's reply to `to` if there is one; what comes of it.
    async fn say_as(&self, id: u64, to: Option<u64>, text: &str) -> Vec<Shown> {
        let before = self.all().len();
        self.bot.handle_reply(id, to, message(text)).await.unwrap();
        settle(3).await;
        self.since(before)
    }

    async fn say(&self, text: &str) -> Vec<Shown> {
        self.say_as(next_id(), None, text).await
    }

    /// Answers with `text`, which brings one DM and asks no model.
    async fn answer(&self, to: Option<u64>, text: &str) -> Shown {
        self.answer_as(next_id(), to, text).await
    }

    async fn answer_as(&self, id: u64, to: Option<u64>, text: &str) -> Shown {
        let asked = self.asked();
        let mut new = self.say_as(id, to, text).await;
        assert_eq!(new.len(), 1, "{text}: {new:#?}");
        assert_eq!(self.asked(), asked, "{text}: the model was asked");
        new.remove(0)
    }

    /// `text` is ordinary talk: the model answers it, and no reminder changes.
    async fn talks(&self, to: Option<u64>, text: &str) {
        let (asked, was) = (self.asked(), self.reminders());
        let new = self.say_as(next_id(), to, text).await;
        let texts: Vec<&str> = new.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, ["an answer"], "{text}");
        assert_eq!(self.asked(), asked + 1, "{text}");
        assert!(self.asked.0.lock().unwrap().last().unwrap().contains(text));
        assert_eq!(self.reminders(), was, "{text}");
    }

    fn asked(&self) -> usize {
        self.asked.0.lock().unwrap().len()
    }

    async fn remembered(&self, text: &str) {
        let before = self.taken(RECEIPT);
        self.say(text).await;
        assert_eq!(self.taken(RECEIPT), before + 1, "{:#?}", self.all());
    }

    /// The DMs with `words`, in order.
    fn with(&self, words: &str) -> Vec<Shown> {
        let sent = self.all().into_iter().filter(|s| !s.reply);
        sent.filter(|s| s.text.contains(words)).collect()
    }

    fn taken(&self, words: &str) -> usize {
        self.with(words).len()
    }

    /// The id of the newest DM that told of `body`.
    fn told(&self, body: &str) -> u64 {
        let mut told = self.with(DUE);
        told.retain(|s| s.text.contains(body));
        told.pop().expect("not told").id
    }

    /// Presses the button `label` of `shown` as the interaction `id`, and returns what is answered.
    async fn press_as(&self, id: u64, shown: &Shown, label: &str) -> String {
        let button = shown.buttons.iter().find(|b| b.label == label);
        let button = button.unwrap_or_else(|| panic!("no button {label}: {shown:#?}"));
        assert!(button.custom_id.len() <= 90, "{}", button.custom_id);
        let before = self.all().len();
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
        let new = self.since(before).into_iter().filter(|s| s.reply);
        new.map(|s| s.text).collect::<Vec<_>>().join("\n--\n")
    }

    async fn press(&self, shown: &Shown, label: &str) -> String {
        self.press_as(next_id(), shown, label).await
    }

    /// The newest message with the button `label`.
    fn having(&self, label: &str) -> Shown {
        let has = |s: &Shown| s.buttons.iter().any(|b| b.label == label);
        let found = self.all().into_iter().rev().find(has);
        found.unwrap_or_else(|| panic!("no button {label}"))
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

    /// Each reminder as it is.
    fn reminders(&self) -> Vec<String> {
        self.column(
            "SELECT id || ' ' || state || ' ' || body || ' ' || coalesce(due_at, '') || ' '
                 || coalesce(due_local, '') || ' ' || late FROM reminder ORDER BY id",
        )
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

    /// From now on a DM that Discord took is not marked as sent.
    fn no_marks(&self) {
        self.sql(
            "CREATE TRIGGER no_marks BEFORE UPDATE OF state ON notice WHEN NEW.state = 'sent'
             BEGIN SELECT raise(ABORT, 'no mark'); END;",
        );
    }

    fn start_morning_lists(&self) {
        let bot = self.bot.clone();
        let task = tokio::spawn(async move { bot.morning_loop(Arc::new(NoScreen)).await });
        self.tasks.lock().unwrap().push(task);
    }
}

fn labels(shown: &Shown) -> Vec<&str> {
    shown.buttons.iter().map(|b| b.label.as_str()).collect()
}

const PAID_AT: &str = "12月26日（土）15:00 のお知らせ ・ まだ済んでいません";
const PHONED_AT: &str = "12月26日（土）16:00 のお知らせ ・ まだ済んでいません";

/// The question about both reminders of [`two`].
fn which_of_two() -> String {
    format!("{WHICH}**1** 「{PHONE}」 {PHONED_AT}\n**2** 「{BODY}」 {PAID_AT}{NOTHING}{TALK}")
}

// ---- 1. Discord's reply

#[tokio::test(start_paused = true)]
async fn a_reply_answers_the_reminder_whose_dm_it_replies_to() {
    let r = two("reply").await;
    let paid = r.told(BODY);
    let shown = r.answer(Some(paid), "済んだ").await;
    assert_eq!(shown.text, done(BODY));
    assert_eq!(labels(&shown), [BACK]);
    assert_eq!(r.states(), ["done", "told"]);
    assert_eq!(r.answer(Some(paid), "済んだ").await.text, WAS_DONE);
    // A time brings it back, as its button does.
    let shown = r.answer(Some(paid), "18時").await;
    assert_eq!(shown.text, later(BODY, "12月26日（土）18:00"));
    assert_eq!(r.states(), ["later", "told"]);
    r.come_to("2026-12-26T18:00").await;
    assert_eq!(r.taken(DUE), 3);
    // The DM that told it first is still of it.
    assert_ne!(r.told(BODY), paid);
    assert_eq!(r.answer(Some(paid), "done").await.text, done(BODY));
    assert_eq!(r.states(), ["done", "told"]);
}

#[tokio::test(start_paused = true)]
async fn a_reply_to_what_told_no_reminder_is_talk() {
    let r = one("reply-other").await;
    let receipt = r.with(RECEIPT)[0].id;
    r.talks(Some(receipt), "済んだ").await;
    // As it is with no reply, a request stays one.
    let new = r.say_as(next_id(), Some(receipt), "明日の朝に言って").await;
    assert_eq!(r.states(), ["told"], "{new:#?}");
    assert!(new[0].text.contains("まだ覚えていません"), "{new:#?}");
}

#[tokio::test(start_paused = true)]
async fn a_reply_to_a_deleted_one_says_so_and_looks_at_no_other() {
    let r = two("reply-deleted").await;
    r.say("お知らせ").await;
    let list = r.having("1 消す");
    r.press(&list, "1 消す").await;
    assert_eq!(r.states(), ["deleted", "told"]);
    for text in ["済んだ", "18時", "あとで", "7時"] {
        let shown = r.answer(Some(r.told(BODY)), text).await;
        assert_eq!(shown.text, WAS_DELETED, "{text}");
    }
    assert_eq!(r.states(), ["deleted", "told"]);
}

#[tokio::test(start_paused = true)]
async fn a_reply_to_the_morning_list_or_to_an_unknown_message_is_asked_about() {
    let r = one("reply-list").await;
    r.start_morning_lists();
    r.come_to("2026-12-27T09:00").await;
    let list = r.with(MORNING_LIST)[0].id;
    for to in [list, 7] {
        let shown = r.answer(Some(to), "済んだ").await;
        let asked = format!("{THIS}**1** 「{BODY}」 {PAID_AT}{NOTHING}{TALK}");
        assert_eq!(shown.text, asked);
        assert_eq!(labels(&shown), ["1 済んだ"]);
        assert_eq!(r.states(), ["told"]);
    }
    r.press(&r.having("1 済んだ"), "1 済んだ").await;
    assert_eq!(r.states(), ["done"]);
    for to in [list, 7] {
        r.talks(Some(to), "済んだ").await;
    }
}

/// Discord takes the receipt while a correction withdraws it: it told nothing.
#[tokio::test(start_paused = true)]
async fn a_reply_to_a_receipt_that_was_withdrawn_on_its_way_is_talk() {
    let r = rig("withdrawn");
    *r.discord.hold.lock().unwrap() = Some(RECEIPT);
    r.say(REQUEST).await;
    assert_eq!(r.taken(RECEIPT), 0);
    r.say("お知らせ").await;
    r.press(&r.having("1 直す"), "1 直す").await;
    let form = r.discord.forms.lock().unwrap().pop().unwrap();
    let id = next_id();
    let corrected = Incoming::Words {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id,
            token: "t".into(),
        },
        custom_id: form.custom_id,
        when: "15:30".into(),
        what: form.what.value,
    };
    r.bot.handle(corrected).await.unwrap();
    r.discord.release.notify_one();
    settle(61).await;
    r.come_to("2026-12-26T15:30").await;
    assert_eq!(r.taken(DUE), 1, "{:#?}", r.all());
    let receipt = r.with(RECEIPT)[0].id;
    r.talks(Some(receipt), "済んだ").await;
    assert_eq!(r.states(), ["told"]);
}

// ---- 2. the words

#[tokio::test(start_paused = true)]
async fn each_word_for_done_is_taken_and_others_are_talk() {
    let r = one("words").await;
    let paid = r.told(BODY);
    for text in [
        "済んだ",
        "済んだよ",
        "済みました。",
        "済み",
        "終わった！",
        "終わったよ",
        "終わりました",
        "完了",
        "完了しました",
        "できた〜",
        "できました",
        "Done",
    ] {
        let shown = r.answer(Some(paid), text).await;
        assert_eq!(shown.text, done(BODY), "{text}");
        let back = undone(BODY, "まだ済んでいません。");
        assert_eq!(r.press(&shown, BACK).await, back, "{text}");
    }
    for text in [
        "OK",
        "はい",
        "了解",
        "ありがとう",
        "やった",
        "済んだ？",
        "請求書の件は済んだ",
        "明日の会議",
        "点数は13/40",
        "2月30日",
        "済んだ\n18時",
    ] {
        r.talks(Some(paid), text).await;
        r.talks(None, text).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_time_that_can_mean_one_time_is_taken() {
    let r = one("times").await;
    let paid = r.told(BODY);
    for (text, shown) in [
        ("18時", "12月26日（土）18:00"),
        ("18:30に", "12月26日（土）18:30"),
        ("明日の朝", "12月27日（日）9:00"),
        ("また明日の朝に言って", "12月27日（日）9:00"),
        (
            "もう一度、12月30日 9:00にお願いします",
            "12月30日（水）9:00",
        ),
    ] {
        r.wall.set("2026-12-26T15:10");
        let answer = r.answer(Some(paid), text).await;
        assert_eq!(answer.text, later(BODY, shown), "{text}");
    }
    r.wall.set("2026-12-26T15:10");
    let answer = r.answer(Some(paid), "30分後").await;
    assert_eq!(answer.text, later(BODY, "12月26日（土）15:40"));
    r.come_to("2026-12-26T15:38").await;
    assert_eq!(r.taken(DUE), 1);
    r.come_to("2026-12-26T15:40").await;
    assert_eq!(r.taken(DUE), 2);
}

#[tokio::test(start_paused = true)]
async fn a_time_that_can_mean_two_or_that_is_over_is_asked_about() {
    let r = one("times-asked").await;
    let paid = r.told(BODY);
    let entry = format!("**1** 「{BODY}」 {PAID_AT}{NOTHING}");
    // A reply is no talk with the AI.
    r.wall.set("2026-12-26T19:30");
    let shown = r.answer(Some(paid), "7時").await;
    assert_eq!(shown.text, format!("{WHEN}{entry}"));
    assert_eq!(
        labels(&shown),
        ["1 12月27日（日）7:00", "1 12月27日（日）19:00"]
    );
    assert_eq!(r.states(), ["told"]);

    r.wall.set("2026-12-26T18:30");
    let shown = r.answer(None, "18時").await;
    let over = "### 12月26日（土）18:00 は、もう過ぎています。次の日時にしますか？\n";
    assert_eq!(shown.text, format!("{over}{entry}{TALK}"));
    assert_eq!(labels(&shown), ["1 12月27日（日）18:00"]);

    r.wall.set("2026-12-27T03:00");
    let shown = r.answer(Some(paid), "明日の朝").await;
    assert_eq!(
        labels(&shown),
        ["1 12月27日（日）9:00", "1 12月28日（月）9:00"]
    );
    let label = "1 12月28日（月）9:00";
    let said = pressed_later("12月28日（月）9:00");
    assert_eq!(r.press(&shown, label).await, said);
    assert_eq!(r.states(), ["later"]);
    // A question is good until its time is over.
    r.wall.set("2026-12-27T09:30");
    assert_eq!(r.press(&shown, "1 12月27日（日）9:00").await, PAST);
    assert_eq!(r.states(), ["later"]);
}

#[tokio::test(start_paused = true)]
async fn later_with_no_time_asks_when() {
    let r = one("later").await;
    let entry = format!("**1** 「{BODY}」 {PAID_AT}{NOTHING}");
    for (to, talk) in [(Some(r.told(BODY)), ""), (None, TALK)] {
        let shown = r.answer(to, "あとで").await;
        assert_eq!(shown.text, format!("{WHEN}{entry}{talk}"));
        let three = ["1 1時間後", "1 今日の夕方 17:00", "1 明日の朝 9:00"];
        assert_eq!(labels(&shown), three);
    }
    let shown = r.having("1 今日の夕方 17:00");
    let said = pressed_later("12月26日（土）17:00");
    assert_eq!(r.press(&shown, "1 今日の夕方 17:00").await, said);
    r.come_to("2026-12-26T17:00").await;
    assert_eq!(r.taken(DUE), 2);
    // The evening is over.
    let shown = r.answer(None, "またあとで").await;
    assert_eq!(labels(&shown), ["1 1時間後", "1 明日の朝 9:00"]);
}

// ---- 3. no reply

#[tokio::test(start_paused = true)]
async fn with_one_open_it_is_that_one() {
    let r = one("one").await;
    let shown = r.answer(None, "済んだ").await;
    assert_eq!(shown.text, done(BODY));
    assert_eq!(labels(&shown), [BACK]);
    assert_eq!(r.states(), ["done"]);
    // A done one is not open.
    r.talks(None, "済んだ").await;

    // One that is put off is open, and one that was not told yet is not.
    let r = one("one-later").await;
    r.remembered("19:00に、電話のこと言って").await;
    assert_eq!(
        r.answer(None, "18時").await.text,
        later(BODY, "12月26日（土）18:00")
    );
    assert_eq!(r.answer(None, "済んだ").await.text, done(BODY));
    assert_eq!(r.states(), ["done", "waiting"]);
}

#[tokio::test(start_paused = true)]
async fn with_several_open_it_asks_which_and_a_press_changes_only_that_one() {
    let r = two("which").await;
    let shown = r.answer(None, "済んだ").await;
    assert_eq!(shown.text, which_of_two());
    assert_eq!(labels(&shown), ["1 済んだ", "2 済んだ"]);
    assert_eq!(r.states(), ["told", "told"]);
    assert_eq!(r.press(&shown, "2 済んだ").await, IS_DONE);
    assert_eq!(r.states(), ["done", "told"]);

    let r = two("which-time").await;
    let shown = r.answer(None, "18時").await;
    assert_eq!(shown.text, which_of_two());
    let (first, second) = ("1 12月26日（土）18:00", "2 12月26日（土）18:00");
    assert_eq!(labels(&shown), [first, second]);
    let said = pressed_later("12月26日（土）18:00");
    assert_eq!(r.press(&shown, first).await, said);
    assert_eq!(r.states(), ["told", "later"]);
    let shown = r.answer(None, "あとで").await;
    assert_eq!(shown.buttons.len(), 6, "{shown:#?}");
    let again = "12月26日（土）18:00 に、もう一度お知らせします";
    assert!(shown.text.contains(again), "{}", shown.text);
}

#[tokio::test(start_paused = true)]
async fn two_of_the_same_words_are_told_apart_and_five_at_most_are_shown() {
    let r = rig("same");
    for hour in 11..=16 {
        r.remembered(&format!("{hour}:00に、振り込みのこと言って"))
            .await;
    }
    for hour in 11..=16 {
        r.come_to(&format!("2026-12-26T{hour}:00")).await;
    }
    let shown = r.answer(None, "済んだ").await;
    assert!(shown.text.starts_with(WHICH), "{}", shown.text);
    let times: Vec<&str> = shown.text.lines().skip(1).take(5).collect();
    for (n, line) in times.iter().enumerate() {
        let at = format!("**{}** 「{BODY}」 12月26日（土）{}:00 ", n + 1, 16 - n);
        assert!(line.starts_with(&at), "{line}");
    }
    assert!(shown.text.ends_with(&format!("{MORE}{NOTHING}{TALK}")));
    assert_eq!(shown.buttons.len(), 5);
}

#[tokio::test(start_paused = true)]
async fn with_none_open_it_is_ordinary_talk() {
    let r = rig("none");
    r.remembered(REQUEST).await;
    for text in ["済んだ", "あとで", "18時", "明日"] {
        r.talks(None, text).await;
        r.talks(Some(7), text).await;
    }
    // What was a request is still answered as one.
    r.say("明日の朝に言って").await;
    assert_eq!(r.states()[0], "waiting");
}

// ---- 4. where it is not certain

#[tokio::test(start_paused = true)]
async fn after_talk_since_it_was_told_it_asks() {
    let r = one("talk").await;
    r.talks(None, "来週はいつ会えそう？").await;
    let was = r.reminders();
    let shown = r.answer(None, "明日の朝").await;
    let asked = format!("{THIS}**1** 「{BODY}」 {PAID_AT}{NOTHING}{TALK}");
    assert_eq!(shown.text, asked);
    assert_eq!(r.reminders(), was);
    // A reply is for it all the same.
    assert_eq!(
        r.answer(Some(r.told(BODY)), "済んだ").await.text,
        done(BODY)
    );
}

#[tokio::test(start_paused = true)]
async fn talk_before_the_dm_was_delivered_is_none_since() {
    let r = one("talk-before").await;
    r.talks(None, "来週はいつ会えそう？").await;
    // It was made at 15:00, and Discord took it after the talk.
    r.sql(
        "UPDATE notice SET sent_at = '2026-12-26T06:30:00Z'
         WHERE id IN (SELECT notice_id FROM reminder_notice WHERE what = 'due')",
    );
    r.wall.set("2026-12-26T15:40");
    assert_eq!(r.answer(None, "済んだ").await.text, done(BODY));
}

/// The person read both; of the first one the record does not know it yet.
#[tokio::test(start_paused = true)]
async fn one_whose_delivery_is_not_written_down_is_asked_about() {
    for put_off in [false, true] {
        let r = rig(&format!("unmarked-{put_off}"));
        r.remembered(REQUEST).await;
        r.remembered(OTHER).await;
        r.no_marks();
        r.come_to("2026-12-26T15:00").await;
        assert_eq!(r.taken(BODY), 2, "{:#?}", r.all());
        let sent = "SELECT n.state FROM notice n JOIN reminder_notice k ON k.notice_id = n.id
                    WHERE k.what IN ('due', 'past') ORDER BY n.id";
        assert_ne!(r.column(sent), ["sent"]);
        if put_off {
            let told = r.with(DUE).remove(0);
            r.press(&told, "あとで：明日の朝 9:00").await;
        }
        // Alone it is asked about too. That the record cannot be written may be told beside it.
        let was = r.reminders();
        let new = r.say("済んだ").await;
        let asked = new.iter().filter(|s| s.text.starts_with(THIS));
        assert_eq!(asked.count(), 1, "{new:#?}");
        assert_eq!(r.reminders(), was);

        // The second one is known to have come.
        r.sql("DROP TRIGGER no_marks");
        let second = "INSERT INTO notice (id, state, body, created_at, sent_at) VALUES
                (900, 'sent', 'x', '2026-12-26T06:02:00Z', '2026-12-26T06:02:00Z');
            INSERT INTO notice_message (notice_id, channel, message_id) VALUES (900, 1001, ";
        let id = next_id();
        r.sql(&format!(
            "{second}{id});
             INSERT INTO reminder_notice (notice_id, account, reminder_id, what, due_at)
                 SELECT 900, 1, id, 'due', due_at FROM reminder WHERE body = '{PHONE}';
             UPDATE reminder SET state = 'told' WHERE body = '{PHONE}';"
        ));
        let was = r.reminders();
        let shown = r.answer(None, "済んだ").await;
        assert!(shown.text.starts_with(WHICH), "{}", shown.text);
        assert!(shown.text.contains(BODY) && shown.text.contains(PHONE));
        assert_eq!(r.reminders(), was);
    }
}

/// `済んだ` was for the first one, which was marked done before the message is handled.
#[tokio::test(start_paused = true)]
async fn a_message_that_a_newer_press_overtook_is_not_taken_for_the_other_one() {
    let r = two("overtaken").await;
    let message = next_id();
    let told = r.with(DUE).remove(0);
    assert_eq!(r.press(&told, "済んだ").await, IS_DONE);
    let shown = r.answer_as(message, None, "済んだ").await;
    assert!(shown.text.starts_with(THIS), "{}", shown.text);
    assert_eq!(r.states(), ["done", "told"]);
    // One written after that press is for the one left.
    assert_eq!(r.answer(None, "済んだ").await.text, done(PHONE));
}

#[tokio::test(start_paused = true)]
async fn one_told_after_the_message_was_written_is_not_meant() {
    let r = rig("after");
    r.remembered(REQUEST).await;
    r.remembered(OTHER).await;
    let none = next_id();
    r.come_to("2026-12-26T15:00").await;
    let only = next_id();
    r.come_to("2026-12-26T16:00").await;
    let was = r.reminders();
    let new = r.say_as(none, None, "済んだ").await;
    assert_eq!(new[0].text, "an answer", "{new:#?}");
    assert_eq!(r.reminders(), was);
    // The answer above is talk since the first one was told.
    let shown = r.answer_as(only, None, "済んだ").await;
    assert!(shown.text.starts_with(THIS), "{}", shown.text);
    assert!(shown.text.contains(BODY), "{}", shown.text);
}

#[tokio::test(start_paused = true)]
async fn an_older_message_changes_nothing_after_a_newer_press() {
    let r = one("older").await;
    let message = next_id();
    let told = r.with(DUE).remove(0);
    r.press(&told, "あとで：明日の朝 9:00").await;
    let was = r.reminders();
    let shown = r.answer_as(message, Some(told.id), "済んだ").await;
    assert_eq!(r.reminders(), was);
    assert_eq!(shown.text, pressed_later("12月27日（日）9:00"));
    assert_eq!(labels(&shown), Vec::<&str>::new());
    let none = Vec::<String>::new();
    assert_eq!(r.column("SELECT name FROM reminder_answer"), none);
    // The same message once more is the same act.
    let id = next_id();
    r.answer_as(id, Some(told.id), "済んだ").await;
    let shown = r.answer_as(id, Some(told.id), "済んだ").await;
    assert_eq!(shown.text, WAS_DONE);
    assert_eq!(r.states(), ["done"]);
    r.come_to("2026-12-27T09:00").await;
    assert_eq!(r.taken(DUE), 1);
}

// ---- 5. the time it is told again

#[tokio::test(start_paused = true)]
async fn an_earlier_time_by_words_is_told_on_time() {
    let r = one("wake").await;
    r.answer(None, "明日の朝").await;
    settle(200).await;
    let set = r.answer(None, "1分後").await;
    assert_eq!(r.states(), ["later"]);
    settle(65).await;
    assert_eq!(r.taken(DUE), 2, "{:#?}", r.all());
    // It was told again since: what the words did is over.
    assert_eq!(r.press(&set, BACK).await, format!("{CHANGED}{SEE}"));

    // The same after an answer was taken back.
    let r = one("wake-back").await;
    r.answer(None, "15:05").await;
    let shown = r.answer(None, "明日の朝").await;
    r.wall.set("2026-12-26T15:04");
    let back = undone(BODY, "12月26日（土）15:05 にお知らせします。");
    assert_eq!(r.press(&shown, BACK).await, back);
    settle(65).await;
    assert_eq!(r.taken(DUE), 2, "{:#?}", r.all());
}

// ---- 6. taking it back

#[tokio::test(start_paused = true)]
async fn an_answer_taken_back_leaves_the_reminder_as_it_was() {
    let r = one("undo").await;
    r.start_morning_lists();
    let was = r.reminders();
    let told = "まだ済んでいません。";
    for text in ["済んだ", "明日の朝"] {
        let shown = r.answer(None, text).await;
        assert_ne!(r.reminders(), was, "{text}");
        assert_eq!(r.press(&shown, BACK).await, undone(BODY, told), "{text}");
        assert_eq!(r.reminders(), was, "{text}");
        assert_eq!(r.press(&shown, BACK).await, USED, "{text}");
        assert_eq!(r.reminders(), was, "{text}");
    }
    // It is not told twice, and is open.
    settle(130).await;
    assert_eq!(r.taken(DUE), 1);
    r.come_to("2026-12-27T09:00").await;
    assert_eq!((r.taken(DUE), r.taken(MORNING_LIST)), (1, 1));

    // One that was put off, and one that was done.
    let paid = r.told(BODY);
    r.answer(Some(paid), "18時").await;
    let was = r.reminders();
    let shown = r.answer(Some(paid), "済んだ").await;
    let again = "12月27日（日）18:00 にお知らせします。";
    assert_eq!(r.press(&shown, BACK).await, undone(BODY, again));
    assert_eq!(r.reminders(), was);
    r.answer(Some(paid), "済んだ").await;
    let was = r.reminders();
    let shown = r.answer(Some(paid), "19時").await;
    let closed = "済みのお知らせです。もうお知らせしません。";
    assert_eq!(r.press(&shown, BACK).await, undone(BODY, closed));
    assert_eq!(r.reminders(), was);
    r.come_to("2026-12-27T19:00").await;
    assert_eq!(r.taken(DUE), 1);
}

#[tokio::test(start_paused = true)]
async fn a_time_that_passed_meanwhile_is_told_at_once() {
    let r = one("undo-passed").await;
    r.answer(None, "18時").await;
    let shown = r.answer(None, "明日の朝").await;
    r.come_to("2026-12-26T18:20").await;
    assert_eq!(r.taken(DUE), 1);
    r.press(&shown, BACK).await;
    settle(5).await;
    assert_eq!(r.taken(DUE), 2, "{:#?}", r.all());
}

#[tokio::test(start_paused = true)]
async fn it_can_be_taken_back_for_24_hours() {
    for (n, (now, text)) in [
        ("2026-12-27T14:59:50", undone(BODY, "まだ済んでいません。")),
        ("2026-12-27T15:10:00", OVER.to_string()),
    ]
    .into_iter()
    .enumerate()
    {
        let r = one(&format!("day-{n}")).await;
        r.wall.set("2026-12-26T15:05");
        let shown = r.answer(None, "済んだ").await;
        r.wall.set(now);
        assert_eq!(r.press(&shown, BACK).await, text, "{now}");
    }
}

#[tokio::test(start_paused = true)]
async fn any_change_since_ends_it() {
    // Another press, and the answer before the last one.
    let r = one("since").await;
    let (told, first) = (r.with(DUE).remove(0), r.answer(None, "済んだ").await);
    r.press(&told, "あとで：明日の朝 9:00").await;
    let was = r.reminders();
    assert_eq!(r.press(&first, BACK).await, format!("{CHANGED}{SEE}"));
    let second = r.answer(None, "済んだ").await;
    assert_eq!(r.press(&first, BACK).await, USED);
    assert_eq!(r.states(), ["done"]);
    assert_eq!(
        r.press(&second, BACK).await,
        undone(BODY, "12月27日（日）9:00 にお知らせします。")
    );
    assert_eq!(r.reminders(), was);

    // A time set away and back again.
    let r = one("since-again").await;
    let told = r.with(DUE).remove(0);
    let shown = r.answer(None, "12月27日 9:00").await;
    let was = r.reminders();
    r.press(&told, "済んだ").await;
    // The list that it points to no longer has it.
    assert_eq!(r.press(&shown, BACK).await, CHANGED);
    r.press(&told, "あとで：明日の朝 9:00").await;
    assert_eq!(r.reminders(), was);
    assert_eq!(r.press(&shown, BACK).await, format!("{CHANGED}{SEE}"));
    assert_eq!(r.reminders(), was);

    // A deletion that was taken back.
    let r = one("since-deleted").await;
    let shown = r.answer(None, "明日の朝").await;
    let was = r.reminders();
    r.say("お知らせ").await;
    r.press(&r.having("1 消す"), "1 消す").await;
    assert_eq!(r.press(&shown, BACK).await, CHANGED);
    let before = r.all().len();
    let deleted = r.all().into_iter().rev();
    let deleted = deleted.filter(|s| s.reply).find(|s| !s.buttons.is_empty());
    r.press(&deleted.unwrap(), BACK).await;
    assert_eq!(r.since(before).len(), 1);
    assert_eq!(r.reminders(), was);
    assert_eq!(r.press(&shown, BACK).await, format!("{CHANGED}{SEE}"));
}

#[tokio::test(start_paused = true)]
async fn a_press_that_changes_nothing_does_not_end_it() {
    let r = one("no-change").await;
    let told = r.with(DUE).remove(0);
    let shown = r.answer(None, "済んだ").await;
    assert_eq!(r.press(&told, "済んだ").await, WAS_DONE);
    r.wall.set("2026-12-26T17:30");
    let over = r.press(&told, "あとで：今日の夕方 17:00").await;
    assert!(over.contains("もう過ぎています"), "{over}");
    let back = undone(BODY, "まだ済んでいません。");
    assert_eq!(r.press(&shown, BACK).await, back);
    assert_eq!(r.states(), ["told"]);
}

// ---- 7. the stop, a restart, a failure, and what is kept

#[tokio::test(start_paused = true)]
async fn it_works_while_stopped_and_after_a_restart() {
    let r = one("stopped").await;
    r.say("stop").await;
    let shown = r.answer(None, "済んだ").await;
    assert_eq!(shown.text, done(BODY));
    let back = undone(BODY, "まだ済んでいません。");
    assert_eq!(r.press(&shown, BACK).await, back);
    let shown = r.answer(None, "15:30").await;
    assert_eq!(shown.text, later(BODY, "12月26日（土）15:30"));
    r.come_to("2026-12-26T15:31").await;
    assert_eq!(r.taken(DUE), 1, "nothing goes while the gate is closed");

    let asked = r.answer(None, "あとで").await;
    let path = r.path.clone();
    drop(r);
    let r = rig_on(path, "2026-12-26T15:32");
    r.press(&asked, "1 明日の朝 9:00").await;
    assert_eq!(r.states(), ["later"]);
    assert_eq!(r.press(&shown, BACK).await, format!("{CHANGED}{SEE}"));
}

#[tokio::test(start_paused = true)]
async fn what_could_not_be_written_changes_nothing_and_says_so() {
    let r = one("unwritten").await;
    let was = r.reminders();
    r.sql(
        "CREATE TRIGGER no_answer BEFORE INSERT ON reminder_answer
         BEGIN SELECT raise(ABORT, 'no room'); END;",
    );
    for text in ["済んだ", "18時"] {
        assert_eq!(r.answer(None, text).await.text, UNWRITTEN, "{text}");
        assert_eq!(r.reminders(), was, "{text}");
    }
    r.sql("DROP TRIGGER no_answer");
    assert_eq!(r.answer(None, "済んだ").await.text, done(BODY));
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

#[tokio::test(start_paused = true)]
async fn no_word_is_logged_and_forget_takes_the_reminder_and_the_answer() {
    let r = one("forget").await;
    let paid = r.told(BODY);
    let shown = r.answer(None, "明日の朝").await;
    let asked = r.answer(Some(paid), "あとで").await;
    assert!(!holding(&r.path, BODY).is_empty());
    assert_eq!(r.column("SELECT was FROM reminder_answer"), ["told"]);
    for words in [BODY, "明日の朝", "あとで"] {
        let found = holding(&r.path, words);
        let quiet = |t: &String| !t.starts_with("event.") && !t.starts_with("reminder_answer.");
        assert!(found.iter().all(quiet), "{words}: {found:?}");
        let log = r.log.0.lock().unwrap();
        assert!(!log.iter().any(|l| l.contains(words)), "{log:?}");
    }

    let said = forget(&r.path, "2026-12-26T12:00:00Z");
    let line = "お知らせ 1件も削除しました。";
    assert!(said.lines().any(|l| l.starts_with(line)), "{said}");
    assert_eq!(holding(&r.path, BODY), Vec::<String>::new());
    let left = r.column("SELECT name FROM reminder_answer");
    assert_eq!(left, Vec::<String>::new());
    assert_eq!(r.press(&shown, BACK).await, USED);
    assert_eq!(r.press(&asked, "1 1時間後").await, UNKNOWN);
    assert_eq!(r.press(&shown, BACK).await, USED);
    assert_eq!(r.states(), Vec::<String>::new());
    // A reply to what told it finds nothing.
    r.talks(Some(paid), "済んだ").await;
}

#[tokio::test(start_paused = true)]
async fn a_second_delivery_of_the_same_answer_changes_nothing() {
    let r = one("twice").await;
    let (id, paid) = (next_id(), r.told(BODY));
    r.answer_as(id, Some(paid), "明日の朝").await;
    let was = r.reminders();
    let first = r.having(BACK);
    let shown = r.answer_as(id, Some(paid), "明日の朝").await;
    assert_eq!(shown.text, pressed_later("12月27日（日）9:00"));
    assert_eq!(r.reminders(), was);
    // The first answer can still be taken back.
    let back = undone(BODY, "まだ済んでいません。");
    assert_eq!(r.press(&first, BACK).await, back);
}
