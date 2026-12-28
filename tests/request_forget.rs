//! kureha#374: a forget and the expiry empty the text of a request for new work. An erasure and a press
//! come in one order: erased first, nothing is handed over; pressed first, the forget says so.
//!
//! The forget is the built program, so another process than the bot. The bot is driven through
//! `Bot::handle`, `Bot::request_loop` and the record, with stand-ins for Discord and the receiver. No
//! network; every text is made up. A write that fails is a trigger in the database.

use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::bot::expire;
use kureha::bot::request::{NotStarted, Outcome, Receiver, Waiting, Words};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const ASK: &str = "朝の一覧を短くしてほしい";

/// The wall clock of the bot, 14:05 in the person's zone; every request here is made at it.
const NOW: &str = "2026-12-26T05:05:00Z";
/// Just after it.
const AFTER: &str = "2026-12-26T05:05:01Z";

const OPEN: &str = "🟡 まだ渡していません";
const HELD: &str = "🟢 机 が預かりました（14:05）";
const UNKNOWN: &str = "❓ 届いたか分かりません";
const UNKNOWN_MEANS: &str = "二重にしないため、kureha からは渡し直しません。";

// The sentences of the design, by their numbers there.
const S1: &str =
    "⚪ 文を消したので、やめました ・ 何も渡していません。頼むときは、もう一度書いてください。";
const S2: &str = "この文は、kureha の記録から消しました。";
const S3: &str =
    "この文は、kureha の記録から消しました。机 に届いた分は、kureha からは消せません。";
const S4: &str =
    "このボタンはもう使えません。頼みごと 1 のいまの状態は、いちばん新しいカードにあります。";
const S7: &str = "文を消した頼みごとのうち、次のものは、もう渡してあるか、届いたか分からないものです。届いた文は、kureha からは消すことも、取り消すこともできません：";
const S10: &str = "頼みごとの文は、次のところに残っていることがあります：これまでに取ったバックアップ、Discord にあるあなたのメッセージ、「届いたか分かりません」とお知らせした DM（文のはじめの部分）、kureha が書き換えられない頼みごとのカード（送ったときに Discord の返事が途切れたもの）。ほかのカードの文は、kureha が動いているときに消します。Discord が受け付けないあいだは、残ります。";
const S11: &str = "頼みごとの文は、消せませんでした。上に書いた分は削除してあります。もう一度このコマンドを実行してください。";

fn s9(ids: &str) -> String {
    format!(
        "頼みごと {ids} は、いま渡しているところなので、文を消していません。1分ほどおいて、もう一度このコマンドを実行してください。kureha が止まっているときは、動かしてから実行してください。"
    )
}

/// The whole card once its text is erased.
fn emptied_card(state: &str, instead: &str) -> String {
    format!("-# {state}\n## 頼みごと 1\n{instead}")
}

// ---- the stand-ins

type Act = Box<dyn FnOnce() + Send>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Shown {
    text: String,
    /// Label and id.
    buttons: Vec<(String, String)>,
}

fn shown(components: &Value) -> Shown {
    fn walk(parts: &Value, out: &mut Shown) {
        for p in parts.as_array().into_iter().flatten() {
            if let Some(text) = p["content"].as_str() {
                out.text.push_str(text);
            }
            if p["type"] == 2 {
                let word = |k: &str| p[k].as_str().unwrap().to_string();
                out.buttons.push((word("label"), word("custom_id")));
            }
            walk(&p["components"], out);
        }
    }
    let mut out = Shown {
        text: String::new(),
        buttons: Vec::new(),
    };
    walk(components, &mut out);
    out
}

fn plain(msg: Outgoing) -> Shown {
    let buttons = msg.buttons.into_iter();
    Shown {
        text: msg.text,
        buttons: buttons.map(|b| (b.label, b.custom_id)).collect(),
    }
}

#[derive(Default)]
struct StandIn {
    /// Every message, as it is now; its id is its place from 1.
    messages: Mutex<Vec<Shown>>,
    replies: Mutex<Vec<String>>,
    /// Done once, while the first message that holds these words is on its way.
    during: Mutex<Option<(&'static str, Act)>>,
    /// So many sends are taken while their answer is lost.
    lose_sends: AtomicUsize,
    /// The DM of an unknown end is refused as a layout.
    refuses_dm: AtomicBool,
}

impl StandIn {
    fn on_its_way(&self, msg: &Shown) {
        let mut during = self.during.lock().unwrap();
        let act = during.take_if(|(words, _)| msg.text.contains(*words));
        drop(during);
        if let Some((_, act)) = act {
            act();
        }
    }
    fn take(&self, msg: Shown) -> Result<Option<u64>, String> {
        self.on_its_way(&msg);
        let mut messages = self.messages.lock().unwrap();
        messages.push(msg);
        let less = |n: usize| n.checked_sub(1);
        let lost = self
            .lose_sends
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, less);
        match lost {
            Ok(_) => Err("no answer".to_string()),
            Err(_) => Ok(Some(messages.len() as u64)),
        }
    }
    fn change(&self, id: u64, msg: Shown) {
        self.on_its_way(&msg);
        self.messages.lock().unwrap()[id as usize - 1] = msg;
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.take(plain(msg)).map(|_| ())
    }
    async fn send_note(&self, _: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        self.take(plain(msg))
    }
    async fn edit(&self, _: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        self.change(id, plain(msg));
        Ok(())
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        let msg = shown(&msg.components);
        if self.refuses_dm.load(Ordering::SeqCst) && msg.text.contains(UNKNOWN_MEANS) {
            self.on_its_way(&msg);
            return Err(LaidError::Refused("400".to_string()));
        }
        self.take(msg).map(|_| ()).map_err(LaidError::Failed)
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        self.take(shown(&msg.components)).map_err(LaidError::Failed)
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.change(id, shown(&msg.components));
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
}

struct NoModel;

impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        panic!("no request reaches a model")
    }
}

struct Quiet;

impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Wall;

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        NOW.parse().unwrap()
    }
}

/// Who takes the requests here.
struct Desk {
    handed: Mutex<Vec<String>>,
    outcome: Mutex<Outcome>,
    /// Whether a hand-over hangs.
    hangs: Arc<(Mutex<bool>, Condvar)>,
}

struct Hands(Outcome, Arc<(Mutex<bool>, Condvar)>);

impl Waiting for Hands {
    fn finish(self: Box<Self>) -> Outcome {
        let Hands(outcome, gate) = *self;
        let (hangs, moved) = &*gate;
        let (hangs, watchdog) = (hangs.lock().unwrap(), Duration::from_secs(60));
        let (_h, late) = moved.wait_timeout_while(hangs, watchdog, |h| *h).unwrap();
        assert!(!late.timed_out(), "watchdog: never let through");
        outcome
    }
}

impl Receiver for Desk {
    fn words(&self) -> Words {
        Words {
            word: "Desk".to_string(),
            name: "机".to_string(),
            then: "机 の係が読みます。".to_string(),
            care: "名前や鍵が入っていないか見てください。".to_string(),
        }
    }
    fn start(
        &self,
        _: &str,
        text: &str,
        may: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted> {
        if !may() {
            return Err(NotStarted::Stopped);
        }
        self.handed.lock().unwrap().push(text.to_string());
        let outcome = *self.outcome.lock().unwrap();
        Ok(Box::new(Hands(outcome, self.hangs.clone())))
    }
}

// ---- the rig

struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    desk: Arc<Desk>,
    bot: Bot<StandIn, NoModel>,
    task: JoinHandle<()>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// An empty record in a folder of its own.
fn record(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("request-forget-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn rig(name: &str) -> Rig {
    let desk = Arc::new(Desk {
        handed: Mutex::default(),
        outcome: Mutex::new(Outcome::Held),
        hangs: Arc::default(),
    });
    rig_on(record(name), Arc::default(), desk)
}

/// A bot on the record at `path`, with its loop.
fn rig_on(path: PathBuf, discord: Arc<StandIn>, desk: Arc<Desk>) -> Rig {
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let log = Arc::new(Quiet);
    let bot = Bot::with_events(config, discord.clone(), NoModel, log, events);
    bot.set_clock(Arc::new(Wall));
    bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
    bot.set_receiver(Some(desk.clone() as Arc<dyn Receiver>));
    let looper = bot.clone();
    let task = tokio::spawn(async move { looper.request_loop().await });
    Rig {
        path,
        discord,
        desk,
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

fn press(custom_id: &str) -> Incoming {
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
        custom_id: custom_id.to_string(),
    }
}

/// Lets `secs` of the paused clock pass; the blocking pool gets a real moment at each.
async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2))).await;
    }
}

/// Waits for `done` while the clock stands still, as it does while a hand-over hangs.
async fn until(what: &str, done: impl Fn() -> bool) {
    let watchdog = std::time::Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(std::time::Instant::now() < watchdog, "watchdog: {what}");
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Longer than the loop sleeps.
const WAKE: u64 = 32;

impl Rig {
    /// Asks for [`ASK`] and returns the id of the button that hands it over.
    async fn offered(&self) -> String {
        self.bot.handle(dm(&format!("Desk：{ASK}"))).await.unwrap();
        settle(2).await;
        let card = self.card();
        assert!(card.text.contains(ASK), "{card:?}");
        card.buttons[0].1.clone()
    }

    async fn press(&self, custom_id: &str) {
        self.bot.handle(press(custom_id)).await.unwrap();
        settle(2).await;
    }

    /// Presses while the receiver hangs; returns once the text is with it.
    async fn press_and_hang(&self, custom_id: &str) -> JoinHandle<()> {
        *self.desk.hangs.0.lock().unwrap() = true;
        let task = self.bot.handle(press(custom_id));
        until("handed over", || !self.handed().is_empty()).await;
        task
    }

    async fn let_through(&self, task: JoinHandle<()>) {
        *self.desk.hangs.0.lock().unwrap() = false;
        self.desk.hangs.1.notify_all();
        task.await.unwrap();
        settle(WAKE).await;
    }

    /// Forgets while the first message that holds `words` is on its way.
    fn forget_during(&self, words: &'static str) {
        let path = self.path.clone();
        let act: Act = Box::new(move || {
            forget(&path, AFTER);
        });
        *self.discord.during.lock().unwrap() = Some((words, act));
    }

    /// The forget of [`Rig::forget_during`] has run.
    fn forgot(&self) -> bool {
        self.discord.during.lock().unwrap().is_none()
    }

    fn messages(&self) -> Vec<Shown> {
        self.discord.messages.lock().unwrap().clone()
    }

    fn card(&self) -> Shown {
        self.messages().into_iter().next().expect("no message")
    }

    fn replies(&self) -> Vec<String> {
        self.discord.replies.lock().unwrap().clone()
    }

    fn handed(&self) -> Vec<String> {
        self.desk.handed.lock().unwrap().clone()
    }
}

// ---- the record

fn sql(path: &Path, sql: &str) {
    store::open(path).unwrap().execute_batch(sql).unwrap();
}

/// A request in a state, by hand; its id is the next one.
fn request(path: &Path, state: &str, state_at: &str, made_at: &str, text: &str) {
    let (state, why) = state.split_once(' ').unwrap_or((state, ""));
    let conn = store::open(path).unwrap();
    conn.execute(
        "INSERT INTO request (account, receiver, key, text, taken_out, state, why, state_at, run,
                              made_at, name, channel, message_id, form, drawn, told_at)
         VALUES (1, '机', lower(hex(randomblob(16))), ?1, 0, ?2, ?3, ?4, '', ?5, 'n', 1001, NULL,
                 'laid', '', NULL)",
        params![text, state, why, state_at, made_at],
    )
    .unwrap();
}

/// State and why, when it came to it, and the text of each request.
fn rows(path: &Path) -> Vec<(String, String, String)> {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT rtrim(state || ' ' || why), state_at, text FROM request ORDER BY id")
        .unwrap();
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)));
    rows.unwrap().map(Result::unwrap).collect()
}

fn states(path: &Path) -> Vec<String> {
    rows(path).into_iter().map(|r| r.0).collect()
}

/// Every event of a request: `<kind> <ref> <detail>`.
fn events(path: &Path) -> Vec<String> {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT kind || ' ' || \"ref\" || ' ' || detail FROM event
             WHERE kind LIKE 'request%' ORDER BY id",
        )
        .unwrap();
    let rows = stmt.query_map([], |r| r.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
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

// ---- the command

/// `kureha forget --before <before>`, the built program on the record at `path`.
// It works on the record alone and ends by itself.
#[allow(clippy::disallowed_methods)]
fn command(path: &Path, before: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kureha"))
        .args(["forget", "--before", before])
        .env_clear()
        .env("HOME", path.parent().unwrap())
        .env("KUREHA_DB", path)
        .output()
        .unwrap()
}

/// What it says of the requests: each line after the last one of the conversation.
fn forget(path: &Path, before: &str) -> Vec<String> {
    let out = command(path, before);
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{said}");
    let mut lines = said.lines().map(str::to_string);
    assert!(lines.any(|l| l.starts_with("この記録ができる前に渡した分は")));
    lines.collect()
}

// ---- 1. the order of an erasure and a press

#[tokio::test(start_paused = true)]
async fn erased_first_nothing_is_handed_over() {
    let r = rig("erased-first");
    let take = r.offered().await;
    forget(&r.path, AFTER);
    assert_eq!(states(&r.path), ["dismissed erased"]);
    r.press(&take).await;
    assert_eq!(r.replies(), [S4]);
    assert_eq!(r.handed(), Vec::<String>::new());
    assert_eq!(states(&r.path), ["dismissed erased"]);
    assert_eq!(holding(&r.path, ASK), Vec::<String>::new());
    let expected = [
        "request request@1 offered",
        "request request@1 dismissed erased",
        "request_emptied request@1 forget",
    ];
    assert_eq!(events(&r.path), expected);
}

#[tokio::test(start_paused = true)]
async fn pressed_first_the_forget_says_so_and_a_second_one_reaches_it() {
    let r = rig("pressed-first");
    let take = r.offered().await;
    let task = r.press_and_hang(&take).await;
    assert_eq!(forget(&r.path, AFTER), [s9("1")]);
    let left = ("calling".to_string(), NOW.to_string(), ASK.to_string());
    assert_eq!(rows(&r.path), [left]);
    r.let_through(task).await;
    assert_eq!(r.handed(), [ASK]);

    let said = forget(&r.path, AFTER);
    let expected = [
        "頼みごと 1件の文も消しました。".to_string(),
        S7.to_string(),
        format!("- 頼みごと 1：机 が預かりました（{NOW}）"),
        S10.to_string(),
    ];
    assert_eq!(said, expected);
    let emptied = ("held".to_string(), NOW.to_string(), String::new());
    assert_eq!(rows(&r.path), [emptied]);
    assert_eq!(holding(&r.path, ASK), Vec::<String>::new());
    let expected = [
        "request request@1 offered",
        "request request@1 calling",
        "request request@1 held",
        "request_emptied request@1 forget",
    ];
    assert_eq!(events(&r.path), expected);
}

/// Two bots on one record: the second takes the hand-over of the first for one left on its way.
#[tokio::test(start_paused = true)]
async fn an_end_that_comes_after_the_erasure_brings_nothing_back() {
    let r = rig("two-runs");
    let take = r.offered().await;
    let task = r.press_and_hang(&take).await;
    let second = rig_on(r.path.clone(), Arc::default(), r.desk.clone());
    until("taken for left", || states(&r.path) == ["unknown"]).await;
    let said = forget(&r.path, AFTER);
    let line = format!("- 頼みごと 1：机 に届いたか分かりません（{NOW}）");
    assert!(said.contains(&line), "{said:#?}");
    r.let_through(task).await;
    assert_eq!(r.handed(), [ASK]);
    let there = ("unknown".to_string(), NOW.to_string(), String::new());
    assert_eq!(rows(&r.path), [there]);
    drop(second);
}

// ---- 2. each state, and the answer

const STATES: [&str; 9] = [
    "offered",
    "held",
    "refused",
    "unknown",
    "dismissed person",
    "dismissed stop",
    "dismissed not_started",
    "dismissed layout",
    "dismissed off",
];

#[test]
fn a_forget_empties_every_state_but_calling_and_nothing_newer() {
    let path = record("states");
    let state_at = "2026-12-25T00:00:00Z";
    for state in STATES {
        request(&path, state, state_at, "2026-12-24T00:00:00Z", ASK);
    }
    request(&path, "calling", state_at, "2026-12-24T00:00:00Z", ASK);
    // Made at the very time that is given: not before it.
    request(&path, "held", state_at, NOW, ASK);
    forget(&path, NOW);

    let now = rows(&path);
    assert_eq!(now[0].0, "dismissed erased");
    assert_ne!(now[0].1, state_at, "it came to a new state");
    assert_eq!(now[0].2, "");
    let row = |state: &str, text: &str| (state.to_string(), state_at.to_string(), text.to_string());
    let mut expected: Vec<_> = STATES[1..].iter().map(|s| row(s, "")).collect();
    expected.push(row("calling", ASK));
    expected.push(row("held", ASK));
    assert_eq!(now[1..], expected);
    let mut told = vec!["request request@1 dismissed erased".to_string()];
    told.extend((1..=9).map(|id| format!("request_emptied request@{id} forget")));
    assert_eq!(events(&path), told);

    // Once more: nothing is left to empty, and nothing is written.
    forget(&path, NOW);
    assert_eq!(rows(&path), now);
    assert_eq!(events(&path), told);
}

#[test]
fn the_answer_names_what_was_handed_over_what_is_left_and_where_the_text_can_be() {
    let path = record("answer");
    assert_eq!(forget(&path, AFTER), Vec::<String>::new());
    let made = "2026-12-25T00:00:00Z";
    request(&path, "calling", NOW, made, ASK);
    assert_eq!(forget(&path, AFTER), [s9("1")]);
    request(&path, "held", NOW, made, ASK);
    request(&path, "unknown", NOW, made, ASK);
    request(&path, "offered", NOW, made, ASK);
    request(&path, "refused", NOW, made, ASK);
    request(&path, "calling", NOW, made, ASK);
    request(&path, "held", NOW, made, "");
    request(&path, "unknown", NOW, made, "");
    request(&path, "refused", NOW, made, "");
    request(&path, "held", NOW, "2026-12-27T00:00:00Z", ASK);
    let expected = [
        "頼みごと 4件の文も消しました。このうち 1件は、まだ渡していなかったので、やめたことにしました。もう渡せません。".to_string(),
        S7.to_string(),
        format!("- 頼みごと 2：机 が預かりました（{NOW}）"),
        format!("- 頼みごと 3：机 に届いたか分かりません（{NOW}）"),
        "前に文を消した頼みごと 2件も、もう渡してあるか、届いたか分からないものです。届いた文は、kureha からは消すことも、取り消すこともできません。".to_string(),
        s9("1、6"),
        S10.to_string(),
    ];
    assert_eq!(forget(&path, AFTER), expected);
}

#[test]
fn a_forget_that_fails_says_what_it_did_and_what_not() {
    let path = record("fails");
    request(&path, "offered", NOW, NOW, ASK);
    request(&path, "held", NOW, NOW, ASK);
    sql(
        &path,
        "INSERT INTO utterance (at, who, body, stopped)
         VALUES ('2026-12-25T00:00:00Z', 'person', 'こんにちは', 0);
         CREATE TRIGGER fails BEFORE DELETE ON utterance
         BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;",
    );
    let before = rows(&path);
    let said = |out: &Output| String::from_utf8(out.stdout.clone()).unwrap();

    // The conversation cannot be deleted: nothing is done, and nothing is said to be.
    let out = command(&path, AFTER);
    assert!(!out.status.success());
    assert_eq!(said(&out), "");
    assert_eq!(rows(&path), before);
    assert_eq!(holding(&path, "こんにちは"), ["utterance.body"]);

    // The second request alone cannot be written: neither is emptied, the conversation is gone.
    sql(
        &path,
        "DROP TRIGGER fails;
         CREATE TRIGGER fails BEFORE UPDATE ON request WHEN NEW.id = 2
         BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;",
    );
    let out = command(&path, AFTER);
    assert!(!out.status.success(), "{}", said(&out));
    assert_eq!(said(&out).lines().last(), Some(S11));
    let why = String::from_utf8(out.stderr).unwrap();
    assert!(why.contains("the disk is full"), "{why}");
    assert_eq!(holding(&path, "こんにちは"), Vec::<String>::new());
    assert_eq!(rows(&path), before);
    assert_eq!(events(&path), Vec::<String>::new());
}

// ---- 3. what Discord shows

#[tokio::test(start_paused = true)]
async fn the_card_loses_its_text_and_says_so() {
    let r = rig("card-open");
    r.offered().await;
    forget(&r.path, AFTER);
    settle(WAKE).await;
    assert_eq!(r.card().text, emptied_card(S1, S2));
    assert_eq!(r.card().buttons, []);

    let r = rig("card-held");
    let take = r.offered().await;
    r.press(&take).await;
    settle(WAKE).await;
    forget(&r.path, AFTER);
    settle(WAKE).await;
    assert_eq!(r.card().text, emptied_card(HELD, S3));

    let r = rig("card-unknown");
    *r.desk.outcome.lock().unwrap() = Outcome::Unknown;
    let take = r.offered().await;
    r.press(&take).await;
    settle(WAKE).await;
    forget(&r.path, AFTER);
    settle(WAKE).await;
    assert_eq!(r.card().text, emptied_card(UNKNOWN, S3));
    assert_eq!(r.messages().len(), 2, "the card and one DM");
}

#[tokio::test(start_paused = true)]
async fn an_erasure_while_a_message_is_on_its_way_still_takes_the_text_off() {
    // The first send.
    let r = rig("during-send");
    r.forget_during(OPEN);
    r.offered().await;
    assert!(r.forgot());
    settle(WAKE).await;
    assert_eq!(r.card().text, emptied_card(S1, S2));
    assert_eq!(r.messages().len(), 1);

    // An edit.
    let r = rig("during-edit");
    let take = r.offered().await;
    r.forget_during(HELD);
    r.press(&take).await;
    settle(WAKE).await;
    assert!(r.forgot());
    settle(WAKE).await;
    assert_eq!(r.card().text, emptied_card(HELD, S3));
}

#[tokio::test(start_paused = true)]
async fn an_erased_text_is_not_in_a_dm_that_goes_after_it() {
    // Erased during the edit of the card, before the DM; and during the DM, whose layout is refused,
    // before its plain words.
    for (name, words, refuses) in [
        ("dm-after-edit", UNKNOWN, false),
        ("dm-refused", UNKNOWN_MEANS, true),
    ] {
        let r = rig(name);
        *r.desk.outcome.lock().unwrap() = Outcome::Unknown;
        r.discord.refuses_dm.store(refuses, Ordering::SeqCst);
        let take = r.offered().await;
        r.forget_during(words);
        r.press(&take).await;
        settle(WAKE).await;
        assert!(r.forgot());
        settle(WAKE).await;
        let all = r.messages();
        assert_eq!(all.len(), 2, "{name}: {all:#?}");
        assert!(all[1].text.contains(UNKNOWN_MEANS), "{name}: {all:#?}");
        assert!(!all[1].text.contains(ASK), "{name}: {all:#?}");
        assert_eq!(all[0].text, emptied_card(UNKNOWN, S3), "{name}");
    }
}

/// The one card there is, and kureha never learned its id.
#[tokio::test(start_paused = true)]
async fn a_card_that_kureha_does_not_know_keeps_the_text_and_the_answer_says_so() {
    let r = rig("lost-send");
    settle(1).await; // The loop's first look is over, so the message wakes it only once.
    r.discord.lose_sends.store(1, Ordering::SeqCst);
    r.offered().await;
    r.bot.handle(dm("停止")).await.unwrap();
    settle(2).await;
    let said = forget(&r.path, AFTER);
    assert_eq!(said.last().map(String::as_str), Some(S10));
    settle(WAKE).await;
    assert_eq!(holding(&r.path, ASK), Vec::<String>::new());
    let all = r.messages();
    let cards = all.iter().filter(|m| m.text.contains("## 頼みごと 1"));
    assert_eq!(cards.count(), 1, "{all:#?}");
    assert!(all[0].text.contains(ASK));
}

#[tokio::test(start_paused = true)]
async fn an_erasure_while_kureha_is_down_is_shown_after_the_start() {
    let r = rig("restart");
    let take = r.offered().await;
    let (path, discord, desk) = (r.path.clone(), r.discord.clone(), r.desk.clone());
    drop(r);
    settle(1).await;
    forget(&path, AFTER);
    let r = rig_on(path, discord, desk);
    settle(2).await;
    assert_eq!(r.card().text, emptied_card(S1, S2));
    assert_eq!(r.card().buttons, []);
    assert_eq!(r.messages().len(), 1);
    r.press(&take).await;
    assert_eq!(r.replies(), [S4]);
    assert_eq!(r.handed(), Vec::<String>::new());
}

// ---- 4. the expiry

#[test]
fn the_expiry_empties_what_has_been_in_its_state_for_the_days_set() {
    let watchdog = std::time::Instant::now() + Duration::from_secs(30);
    for days in [30, 2] {
        let path = record(&format!("expiry-{days}"));
        let age = SignedDuration::from_hours(24 * days);
        let moment = SignedDuration::from_mins(5);
        let now = Timestamp::now();
        let old = (now - age - moment).to_string();
        let young = (now - age + moment).to_string();
        // Made long ago in every case: the time of the state counts.
        let made = "2020-01-01T00:00:00Z";
        for state in STATES {
            request(&path, state, &young, made, ASK);
        }
        request(&path, "calling", &old, made, ASK);
        for state in STATES {
            request(&path, state, &old, made, ASK);
        }
        let before = rows(&path);
        expire::spawn(path.clone(), days);
        // One transaction does it all: once anything is written, the pass is over.
        while events(&path).is_empty() {
            let late = std::time::Instant::now() >= watchdog;
            assert!(!late, "watchdog: no text was emptied after {days} days");
            std::thread::sleep(Duration::from_millis(10));
        }
        let after = rows(&path);
        assert_eq!(after[..10], before[..10], "{days}: too young, or calling");
        assert_eq!(after[10].0, "dismissed erased");
        assert_eq!(after[10].2, "");
        for (then, now) in before[11..].iter().zip(&after[11..]) {
            assert_eq!((&now.0, &now.1), (&then.0, &then.1), "{days}");
            assert_eq!(now.2, "", "{days}: {}", now.0);
        }
        let mut told = vec!["request request@11 dismissed erased".to_string()];
        told.extend((11..=19).map(|id| format!("request_emptied request@{id} expiry")));
        assert_eq!(events(&path), told, "{days}");
    }
}
