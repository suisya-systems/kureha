//! kureha#353, slice 1: the person asks for new work in the DM. A card shows the exact text, only the
//! person's press hands it over, once, and nothing goes after a stop.
//!
//! Driven through `Bot::handle`, `Bot::request_loop` and the record, with stand-ins for Discord, the
//! model and the receiver, which has another name and word than makiba. No network; every text is
//! made up. A write that fails is a trigger in the database.

use jiff::Timestamp;
use jiff::tz::{self, TimeZone};
use kureha::bot::no_model::Why;
use kureha::bot::pin;
use kureha::bot::request::{NotStarted, Outcome, Receiver, Waiting, Words};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const ASK: &str = "朝の一覧を短くしてほしい";
const TAKE: &str = "この内容で頼む";
const NO: &str = "やめる";

const OPEN: &str = "🟡 まだ渡していません";
const CALLING: &str = "🟠 渡しています";
const HELD: &str = "🟢 机 が預かりました（14:05）";
const DISMISSED: &str = "⚪ やめました ・ 何も渡していません。";
const STOPPED: &str =
    "⚪ 停止したので、やめました ・ 何も渡していません。頼むときは、もう一度書いてください。";
const OFF: &str = "⚪ 受け渡しが切られたので、やめました ・ 何も渡していません。";
const NOT_STARTED: &str = "↩️ 渡せませんでした ・ 机 を動かせませんでした。文はどこにも渡っていません。頼むときは、もう一度書いてください。";
const REFUSED: &str = "↩️ 机 が受け取りませんでした ・ 文は渡っていません。";
const UNKNOWN: &str = "❓ 届いたか分かりません";
const UNKNOWN_MEANS: &str = "机 の返事が途中で切れました。届いているかもしれません。二重にしないため、kureha からは渡し直しません。机 の画面で確かめてください。";

const NOT_NOW: &str = "いまは渡せません。何も渡していません。";
const ALREADY: &str = "この頼みごとは、もう押されています。";
const UNWRITTEN: &str = "記録に書けなかったため、カードを作れませんでした。";
const FENCE: &str = "「```」が入っていると、そのままの形で見せられません。";
const EMPTY: &str = "頼みたいことが書かれていません。添付ファイルは読めません。";
const CLOSED: &str = "停止中 ・ ゲートは閉じています";

fn old(id: i64) -> String {
    format!(
        "このボタンはもう使えません。頼みごと {id} のいまの状態は、いちばん新しいカードにあります。"
    )
}

/// The whole card, its first line `state`.
fn card(id: i64, state: &str, text: &str) -> String {
    format!(
        "-# {state}\n## 頼みごと {id}\n**机 に渡す文（これがすべてです）**\n```\n{text}\n```\n\
         - 渡すと取り消せません。机 の係が読みます。\n- 名前や鍵が入っていないか見てください。\n\
         - これは頼みごとです。承認にも、机 の質問への答えにもなりません。"
    )
}

// ---- the stand-ins

#[derive(Debug, Clone, PartialEq, Eq)]
struct Shown {
    laid: bool,
    text: String,
    /// Label, id and style.
    buttons: Vec<(String, String, u64)>,
}

fn shown(components: &Value) -> Shown {
    fn walk(parts: &Value, out: &mut Shown) {
        for p in parts.as_array().into_iter().flatten() {
            if let Some(text) = p["content"].as_str() {
                out.text.push_str(text);
            }
            if p["type"] == 2 {
                let word = |k: &str| p[k].as_str().unwrap().to_string();
                let style = p["style"].as_u64().unwrap();
                out.buttons.push((word("label"), word("custom_id"), style));
            }
            walk(&p["components"], out);
        }
    }
    let mut out = Shown {
        laid: true,
        text: String::new(),
        buttons: Vec::new(),
    };
    walk(components, &mut out);
    out
}

fn plain(msg: Outgoing) -> Shown {
    let buttons = msg.buttons.into_iter();
    Shown {
        laid: false,
        text: msg.text,
        buttons: buttons.map(|b| (b.label, b.custom_id, 0)).collect(),
    }
}

#[derive(Default)]
struct StandIn {
    /// Every message, as it is now; its id is its place from 1.
    messages: Mutex<Vec<Shown>>,
    /// Everything ever shown.
    all: Mutex<Vec<String>>,
    replies: Mutex<Vec<String>>,
    /// Layouts with a code block are refused.
    refuses: AtomicBool,
    /// So many sends, and edits, are taken while their answer is lost.
    lose_sends: AtomicUsize,
    lose_edits: AtomicUsize,
    /// A press is not acknowledged.
    no_ack: AtomicBool,
}

fn one_less(n: &AtomicUsize) -> bool {
    n.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
}

impl StandIn {
    fn take(&self, channel: u64, msg: Shown) -> Result<Option<u64>, String> {
        assert_eq!(channel, DM);
        self.all.lock().unwrap().push(msg.text.clone());
        let mut messages = self.messages.lock().unwrap();
        messages.push(msg);
        if one_less(&self.lose_sends) {
            return Err("no answer".to_string());
        }
        Ok(Some(messages.len() as u64))
    }
    fn change(&self, id: u64, msg: Shown) -> Result<(), String> {
        self.all.lock().unwrap().push(msg.text.clone());
        let mut messages = self.messages.lock().unwrap();
        let there = &mut messages[id as usize - 1];
        assert_eq!(there.laid, msg.laid, "Discord never changes how it is made");
        *there = msg;
        if one_less(&self.lose_edits) {
            return Err("no answer".to_string());
        }
        Ok(())
    }
    fn refused(&self, msg: &Shown) -> Result<(), LaidError> {
        let units = msg.text.encode_utf16().count();
        assert!(units <= 4000, "{units} units");
        if self.refuses.load(Ordering::SeqCst) && msg.text.contains("```") {
            return Err(LaidError::Refused("400".to_string()));
        }
        Ok(())
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.take(channel, plain(msg)).map(|_| ())
    }
    async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        self.take(channel, plain(msg))
    }
    async fn edit(&self, _: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        self.change(id, plain(msg))
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(|_| ())
    }
    async fn send_laid_note(&self, channel: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let msg = shown(&msg.components);
        self.refused(&msg)?;
        self.take(channel, msg).map_err(LaidError::Failed)
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        let msg = shown(&msg.components);
        self.refused(&msg)?;
        self.change(id, msg).map_err(LaidError::Failed)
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
        match self.no_ack.load(Ordering::SeqCst) {
            true => Err("already acknowledged".to_string()),
            false => Ok(()),
        }
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
}

/// Keeps every prompt.
#[derive(Clone, Default)]
struct Talks(Arc<Mutex<Vec<String>>>);

impl Model for Talks {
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

type Act = Box<dyn FnOnce() + Send>;

/// 14:05 in the person's zone. It does something at its next read, once: what comes while an event
/// is being taken in.
#[derive(Default)]
struct Wall(Mutex<Option<Act>>);

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        let act = self.0.lock().unwrap().take();
        if let Some(act) = act {
            act();
        }
        "2026-12-26T05:05:00Z".parse().unwrap()
    }
}

/// Who takes the requests here.
struct Desk {
    name: &'static str,
    /// Key and text of each hand-over that started.
    handed: Mutex<Vec<(String, String)>>,
    outcome: Mutex<Outcome>,
    /// The command does not start.
    broken: AtomicBool,
    /// Done after the press was written down, before `may` is asked.
    before: Mutex<Option<Act>>,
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
            name: self.name.to_string(),
            then: format!("{} の係が読みます。", self.name),
            care: "名前や鍵が入っていないか見てください。".to_string(),
        }
    }
    fn start(
        &self,
        key: &str,
        text: &str,
        may: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted> {
        if let Some(act) = self.before.lock().unwrap().take() {
            act();
        }
        if !may() {
            return Err(NotStarted::Stopped);
        }
        if self.broken.load(Ordering::SeqCst) {
            return Err(NotStarted::Failed("no such file".to_string()));
        }
        let mut handed = self.handed.lock().unwrap();
        handed.push((key.to_string(), text.to_string()));
        let outcome = *self.outcome.lock().unwrap();
        Ok(Box::new(Hands(outcome, self.hangs.clone())))
    }
}

fn desk(name: &'static str) -> Arc<Desk> {
    Arc::new(Desk {
        name,
        handed: Mutex::default(),
        outcome: Mutex::new(Outcome::Held),
        broken: AtomicBool::new(false),
        before: Mutex::default(),
        hangs: Arc::default(),
    })
}

// ---- the rig

struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    desk: Arc<Desk>,
    model: Talks,
    log: Arc<Lines>,
    wall: Arc<Wall>,
    bot: Bot<StandIn, Talks>,
    task: JoinHandle<()>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn rig(name: &str) -> Rig {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("request-card-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    rig_on(path, Arc::default(), Some(desk("机")))
}

/// A bot on the record at `path`, with its loop.
fn rig_on(path: PathBuf, discord: Arc<StandIn>, receiver: Option<Arc<Desk>>) -> Rig {
    let model = Talks::default();
    let (log, wall) = (Arc::new(Lines::default()), Arc::new(Wall::default()));
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), model.clone(), log.clone(), events);
    bot.set_clock(wall.clone());
    bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
    bot.set_receiver(receiver.clone().map(|r| r as Arc<dyn Receiver>));
    let looper = bot.clone();
    let task = tokio::spawn(async move { looper.request_loop().await });
    Rig {
        path,
        discord,
        desk: receiver.unwrap_or_else(|| desk("机")),
        model,
        log,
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

/// Longer than the loop sleeps.
const WAKE: u64 = 32;

impl Rig {
    async fn say(&self, text: &str) {
        self.bot.handle(dm(text)).await.unwrap();
        settle(2).await;
    }

    /// Asks for [`ASK`], holds that its card is there, and returns the id of `TAKE`.
    async fn offered(&self) -> String {
        self.say(&format!("Desk：{ASK}")).await;
        self.button(TAKE)
    }

    /// Presses and returns what is answered, if anything.
    async fn press(&self, custom_id: &str) -> Option<String> {
        let before = self.discord.replies.lock().unwrap().len();
        self.bot.handle(press(custom_id)).await.unwrap();
        settle(2).await;
        let replies = self.discord.replies.lock().unwrap();
        assert!(replies.len() <= before + 1);
        replies.get(before).cloned()
    }

    fn messages(&self) -> Vec<Shown> {
        self.discord.messages.lock().unwrap().clone()
    }

    fn last(&self) -> Shown {
        self.messages().pop().expect("no message")
    }

    /// The id of the button `label` on the newest message that has it.
    fn button(&self, label: &str) -> String {
        let messages = self.messages();
        let mut all = messages.iter().rev().flat_map(|m| &m.buttons);
        let found = all.find(|b| b.0 == label);
        found.unwrap_or_else(|| panic!("{messages:#?}")).1.clone()
    }

    /// The texts handed over.
    fn handed(&self) -> Vec<String> {
        let handed = self.desk.handed.lock().unwrap();
        handed.iter().map(|h| h.1.clone()).collect()
    }

    fn sql(&self, sql: &str) {
        let conn = store::open(&self.path).unwrap();
        conn.execute_batch(sql).unwrap();
    }

    /// Makes each `what` ("UPDATE", "INSERT") of `table` fail while `when` holds.
    fn fail(&self, what: &str, table: &str, when: &str) {
        self.sql(&format!(
            "CREATE TRIGGER fails BEFORE {what} ON {table} WHEN {when}
             BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;"
        ));
    }

    fn mend(&self) {
        self.sql("DROP TRIGGER fails;");
    }

    /// State and why of each row.
    fn states(&self) -> Vec<String> {
        let conn = Connection::open(&self.path).unwrap();
        let mut stmt = conn
            .prepare("SELECT rtrim(state || ' ' || why) FROM request ORDER BY id")
            .unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// The person's word, as something that comes from another thread.
    fn act(&self, words: &'static str) -> Act {
        let (bot, runtime) = (self.bot.clone(), tokio::runtime::Handle::current());
        Box::new(move || {
            let _on = runtime.enter();
            bot.handle(dm(words));
        })
    }

    /// A stop and a resume at once, as the counts see them; the clock cannot take an event in.
    fn closes_and_opens(&self) -> Act {
        let gate = self.bot.children().clone();
        Box::new(move || {
            gate.set_open(false);
            gate.set_open(true);
        })
    }

    /// Ends this run and begins another on the same record and the same DM.
    async fn restart(self, receiver: Option<Arc<Desk>>) -> Rig {
        let (path, discord) = (self.path.clone(), self.discord.clone());
        drop(self);
        settle(1).await;
        let rig = rig_on(path, discord, receiver);
        settle(2).await;
        rig
    }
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

// ---- the text

#[tokio::test(start_paused = true)]
async fn the_card_shows_the_text_and_one_press_hands_exactly_that_over() {
    let r = rig("press");
    let take = r.offered().await;
    let all = r.messages();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].text, card(1, OPEN, ASK));
    let looks: Vec<(&str, u64)> = all[0].buttons.iter().map(|b| (&*b.0, b.2)).collect();
    assert_eq!(looks, [(TAKE, 3), (NO, 2)], "green and grey");
    settle(90).await;
    assert_eq!(r.handed(), Vec::<String>::new(), "nothing without a press");

    assert_eq!(r.press(&take).await, None, "the card says it");
    assert_eq!(r.handed(), [ASK]);
    let all = r.messages();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].text, card(1, HELD, ASK));
    assert_eq!(all[0].buttons, []);
    assert_eq!(r.press(&take).await.as_deref(), Some(ALREADY));
    settle(90).await;
    assert_eq!(r.handed(), [ASK], "once");

    // The text is in the row alone, the key nowhere else, and makiba is not named.
    assert_eq!(holding(&r.path, ASK), ["request.text"]);
    let key = r.desk.handed.lock().unwrap()[0].0.clone();
    assert!(key.len() >= 32, "{key}");
    assert_eq!(holding(&r.path, &key), ["request.key"]);
    let log = r.log.0.lock().unwrap().join("\n");
    let ever = r.discord.all.lock().unwrap().join("\n");
    assert!(!log.contains(ASK) && !log.contains(&key), "{log}");
    assert!(!ever.contains(&key) && !ever.contains("makiba"), "{ever}");
    assert_eq!(*r.model.0.lock().unwrap(), Vec::<String>::new(), "no model");
}

#[tokio::test(start_paused = true)]
async fn what_is_shown_is_what_is_handed_over_whatever_it_holds() {
    let texts = [
        "一行目\n\n\n四行目  二つの空白",
        "# 見出し **太字** ~~x~~ `code` ``two`` [a](https://example.com) <@1> @everyone\n> 引用\n\\*",
        "絵文字 👨‍👩‍👧 ❤️ 1️⃣ 𠮷野家",
        "makiba：金曜の夕方に、振り込みのこと言って",
        "123456 は番号",
    ];
    for (n, text) in texts.into_iter().enumerate() {
        let r = rig(&format!("text-{n}"));
        let word = ["Desk：", "desk:", "DESK： ", "\ndEsK：\n", "Desk："][n];
        r.say(&format!("{word}{text}")).await;
        assert_eq!(r.last().text, card(1, OPEN, text), "{text}");
        assert_eq!(r.press(&r.button(TAKE)).await, None);
        assert_eq!(r.handed(), [text]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_text_that_cannot_be_shown_whole_gets_no_card() {
    // What the longest state leaves, found with the shortest text there is.
    let r = rig("limit");
    let mut fits = 0;
    let (mut low, mut high) = (1, 4000);
    let mut cards = 0;
    while low <= high {
        let n = (low + high) / 2;
        r.say(&format!("Desk：{}", "あ".repeat(n))).await;
        if r.states().len() > cards {
            cards += 1;
            (fits, low) = (n, n + 1);
        } else {
            assert!(r.last().text.starts_with("長すぎて全部を見せられません"));
            high = n - 1;
        }
    }
    assert!((3000..4000).contains(&fits), "{fits}");
    // The one over it, and the same in characters of two units.
    r.say(&format!("Desk：{}", "あ".repeat(fits + 1))).await;
    let n = fits + 1;
    let n = format!("{},{:03}", n / 1000, n % 1000);
    let long = format!(
        "長すぎて全部を見せられません（{n}文字）。切って渡すことはしません。2つに分けてもらえれば渡せます。"
    );
    assert_eq!(r.last().text, long);
    r.say(&format!("Desk：{}", "𠮷".repeat(fits / 2 + 1))).await;
    assert!(r.last().text.starts_with("長すぎて全部を見せられません"));
    r.say(&format!("Desk：{}", "𠮷".repeat(fits / 2))).await;
    assert_eq!(r.states().len(), cards + 1);
    // At the limit it stays whole in each later state; the stand-in counts the units.
    let whole = "𠮷".repeat(fits / 2);
    *r.desk.outcome.lock().unwrap() = Outcome::Unknown;
    assert_eq!(r.press(&r.button(TAKE)).await, None);
    assert!(r.handed().iter().eq([&whole]));
    assert!(r.messages().iter().any(|m| m.text.contains(&whole)));

    let r = rig("no-card");
    for (text, why) in [
        ("a```b", FENCE),
        // Three only once a hidden character is taken out.
        ("a`\u{200b}``b", FENCE),
        ("", EMPTY),
        (" \n\u{200b}\n", EMPTY),
    ] {
        r.say(&format!("Desk：{text}")).await;
        assert_eq!(r.last().text, why, "{text:?}");
    }
    assert_eq!(r.states(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn digits_alone_may_be_the_pin_and_are_kept_nowhere() {
    let r = rig("pin");
    // With no PIN they are a request like any other.
    r.say("Desk：482913").await;
    assert_eq!(r.states(), ["offered"]);
    let conn = store::open(&r.path).unwrap();
    pin::set_with(&conn, &pin::Typed::new("482913"), 1, Timestamp::now()).unwrap();
    r.say("Desk：775204").await;
    assert_eq!(
        r.last().text,
        "6桁以上の数字だけの文は PIN かもしれないので、扱いません。記録もしていません。"
    );
    assert_eq!(r.states().len(), 1);
    assert_eq!(holding(&r.path, "775204"), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn hidden_characters_are_taken_out_and_counted_also_after_a_restart() {
    let r = rig("hidden");
    // The first send's answer is lost, so the second run sends the card anew.
    r.discord.lose_sends.store(1, Ordering::SeqCst);
    r.say("Desk：朝の\u{200b}一覧\u{202e}を短く").await;
    let expected = card(1, OPEN, "朝の一覧を短く").replace(
        "\n```\n-",
        "\n```\n見えない文字を2つ取り除きました。上の文が、渡すもののすべてです。\n-",
    );
    assert_eq!(r.last().text, expected);
    let desk = r.desk.clone();
    let r = r.restart(Some(desk)).await;
    assert_eq!(r.messages().len(), 2);
    assert_eq!(r.last().text, expected);
    r.press(&r.button(TAKE)).await;
    assert_eq!(r.handed(), ["朝の一覧を短く"]);
    assert_eq!(r.last().text, expected.replace(OPEN, HELD));
}

#[tokio::test(start_paused = true)]
async fn characters_that_show_nothing_are_taken_out_of_a_request() {
    // kureha#426: each of these, between the two halves of a text.
    let unseen: String = ['\u{1107f}', '\u{16fe4}', '\u{1d159}']
        .into_iter()
        .chain('\u{13430}'..='\u{13440}')
        .collect();
    let r = rig("unseen");
    r.say(&format!("Desk：朝の{unseen}一覧を短く")).await;
    let expected = card(1, OPEN, "朝の一覧を短く").replace(
        "\n```\n-",
        "\n```\n見えない文字を20つ取り除きました。上の文が、渡すもののすべてです。\n-",
    );
    assert_eq!(r.last().text, expected);
    r.press(&r.button(TAKE)).await;
    assert_eq!(r.handed(), ["朝の一覧を短く"]);
}

#[tokio::test(start_paused = true)]
async fn only_the_word_makes_a_card_and_only_with_a_receiver() {
    let r = rig("word");
    for text in ["Desk に", "機 Desk：これ", "Deskx：これ", "x\nDesk：これ"] {
        r.say(text).await;
        assert_eq!(r.last().text, "an answer", "{text}");
    }
    assert_eq!(r.states(), Vec::<String>::new());
    // What follows the word is for the receiver, also when it reads as a reminder.
    r.say("Desk：明日の9:00に、振り込みのこと言って").await;
    assert_eq!(r.states(), ["offered"]);
    let conn = Connection::open(&r.path).unwrap();
    let reminders: i64 = conn
        .query_row("SELECT count(*) FROM reminder", [], |r| r.get(0))
        .unwrap();
    assert_eq!(reminders, 0);

    let path = r.path.with_file_name("off.db");
    let _ = std::fs::remove_file(&path);
    store::open(&path).unwrap();
    let off = rig_on(path, Arc::default(), None);
    off.say(&format!("Desk：{ASK}")).await;
    assert_eq!(off.last().text, "an answer");
    assert_eq!(off.model.0.lock().unwrap().len(), 1);
    assert_eq!(off.states(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn a_run_with_no_model_makes_the_card_all_the_same() {
    let r = rig("no-model");
    r.bot.children().set_no_model(Why::NotThere);
    let take = r.offered().await;
    assert_eq!(r.press(&take).await, None);
    assert_eq!(r.handed(), [ASK]);
}

// ---- the press

#[tokio::test(start_paused = true)]
async fn each_end_of_a_press_is_on_the_card_and_none_is_tried_again() {
    let r = rig("ends");
    r.offered().await;
    let (take, no) = (r.button(TAKE), r.button(NO));
    assert_eq!(r.press(&no).await, None);
    assert_eq!(r.last().text, card(1, DISMISSED, ASK));
    assert_eq!(r.press(&take).await.as_deref(), Some(ALREADY));
    assert_eq!(r.handed(), Vec::<String>::new());

    r.desk.broken.store(true, Ordering::SeqCst);
    let take = r.offered().await;
    assert_eq!(r.press(&take).await, None);
    assert_eq!(r.last().text, card(2, NOT_STARTED, ASK));
    r.desk.broken.store(false, Ordering::SeqCst);
    // One press, ever: the button does not come back.
    assert_eq!(r.press(&take).await.as_deref(), Some(ALREADY));
    assert_eq!(r.handed(), Vec::<String>::new());

    *r.desk.outcome.lock().unwrap() = Outcome::Refused;
    let take = r.offered().await;
    r.press(&take).await;
    assert_eq!(r.last().text, card(3, REFUSED, ASK));

    let text = "[a](https://example.com) ``x`` <@1>\n# 二行目";
    *r.desk.outcome.lock().unwrap() = Outcome::Unknown;
    r.say(&format!("Desk：{text}")).await;
    r.press(&r.button(TAKE)).await;
    settle(120).await;
    let all = r.messages();
    assert_eq!(all[3].text, card(4, UNKNOWN, text));
    let beginning = "\\[a\\]\\(https\\://example.com\\) \\`\\`x\\`\\` \\<@1\\> \\# 二行目";
    let told = format!("-# {UNKNOWN}\n## 頼みごと 4\n「{beginning}」\n{UNKNOWN_MEANS}");
    assert_eq!(all[4].text, told);
    assert_eq!(all.len(), 5, "told once");
    assert_eq!(r.handed(), [ASK, text], "nothing goes twice by itself");
    let states = r.states().join(", ");
    assert_eq!(
        states,
        "dismissed person, dismissed not_started, refused, unknown"
    );
}

#[tokio::test(start_paused = true)]
async fn the_beginning_of_a_long_text_is_one_line_within_its_limit() {
    let r = rig("beginning");
    *r.desk.outcome.lock().unwrap() = Outcome::Unknown;
    r.say(&format!("Desk：{}", "*あ\n".repeat(300))).await;
    r.press(&r.button(TAKE)).await;
    let told = r.last().text;
    let line = told.lines().nth(2).unwrap();
    let inner = line.strip_prefix('「').unwrap().strip_suffix('」').unwrap();
    assert!(inner.encode_utf16().count() <= 120, "{line}");
    assert!(inner.encode_utf16().count() > 110, "{line}");
    assert!(inner.ends_with('…') && !inner.ends_with("\\…"), "{line}");
}

#[tokio::test(start_paused = true)]
async fn a_press_delivered_again_or_not_acknowledged_does_nothing() {
    let r = rig("again");
    let take = r.offered().await;
    r.discord.no_ack.store(true, Ordering::SeqCst);
    assert_eq!(r.press(&take).await, None);
    assert_eq!(r.states(), ["offered"]);
    r.discord.no_ack.store(false, Ordering::SeqCst);

    // The very same event twice at once.
    let event = press(&take);
    let (one, two) = (r.bot.handle(event.clone()), r.bot.handle(event.clone()));
    one.await.unwrap();
    two.await.unwrap();
    settle(2).await;
    assert_eq!(r.handed(), [ASK]);
    let desk = r.desk.clone();
    let r = r.restart(Some(desk)).await;
    r.bot.handle(event).await.unwrap();
    settle(2).await;
    assert_eq!(r.handed(), [ASK]);
    assert_eq!(r.last().text, card(1, HELD, ASK));
}

// ---- the table: a stop

#[tokio::test(start_paused = true)]
async fn a_message_from_before_or_during_a_stop_makes_no_card() {
    // The stop is asked for before the message is taken in, and a resume follows.
    let r = rig("stop-message");
    let task = r.bot.handle(dm(&format!("Desk：{ASK}")));
    r.bot.handle(dm("停止")).await.unwrap();
    task.await.unwrap();
    r.say("再開").await;
    settle(WAKE).await;
    assert_eq!(r.states(), Vec::<String>::new());
    assert!(r.messages().iter().any(|m| m.text == STOPPED));

    // The gate closes and opens again while the row is being written.
    let before = r.messages().len();
    let task = r.bot.handle(dm(&format!("Desk：{ASK}")));
    *r.wall.0.lock().unwrap() = Some(r.closes_and_opens());
    task.await.unwrap();
    settle(2).await;
    assert_eq!(r.states(), Vec::<String>::new());
    assert_eq!(r.messages().len(), before + 1);
    assert_eq!(r.last().text, STOPPED);

    // At the closed gate, as any message.
    r.say("停止").await;
    r.say(&format!("Desk：{ASK}")).await;
    let last = r.last().text;
    assert!(last.contains(CLOSED), "{last}");
    assert_eq!(r.states(), Vec::<String>::new());

    // It arrived at the closed gate, which is open again when it is looked at.
    let gate = r.bot.children().clone();
    *r.wall.0.lock().unwrap() = Some(Box::new(move || {
        gate.set_open(true);
    }));
    r.say(&format!("Desk：{ASK}")).await;
    assert_eq!(r.last().text, STOPPED);
    assert_eq!(r.states(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn a_stop_ends_every_card_that_waits_and_a_resume_brings_none_back() {
    let r = rig("stop-cards");
    let take = r.offered().await;
    // One that Discord never confirmed waits too.
    r.discord.lose_sends.store(1, Ordering::SeqCst);
    r.say(&format!("Desk：{ASK}")).await;
    let unconfirmed = r.button(TAKE);
    r.say("停止").await;
    assert_eq!(r.states(), ["dismissed stop", "dismissed stop"]);
    let at_the_stop = r.messages().len();
    assert_eq!(r.press(&take).await.as_deref(), Some(NOT_NOW));
    settle(WAKE).await;
    let all = r.messages();
    // Edited at the closed gate.
    assert_eq!(all[0].text, card(1, STOPPED, ASK));
    assert_eq!(all[0].buttons, []);
    assert_eq!(all.len(), at_the_stop, "no new DM at the closed gate");

    r.say("再開").await;
    settle(WAKE).await;
    let last = r.last();
    assert_eq!(last.text, card(2, STOPPED, ASK));
    assert_eq!(last.buttons, []);
    assert_eq!(r.press(&take).await, Some(old(1)));
    assert_eq!(r.press(&unconfirmed).await, Some(old(2)));
    assert_eq!(r.handed(), Vec::<String>::new());
    // Writing again works.
    let take = r.offered().await;
    r.press(&take).await;
    assert_eq!(r.handed(), [ASK]);
}

#[tokio::test(start_paused = true)]
async fn a_press_that_a_stop_overtakes_hands_nothing_over() {
    // The stop arrives right after the press, before anything of the press was done.
    let r = rig("stop-press");
    let take = r.offered().await;
    let task = r.bot.handle(press(&take));
    r.bot.handle(dm("停止")).await.unwrap();
    task.await.unwrap();
    r.say("再開").await;
    settle(WAKE).await;
    assert_eq!(r.discord.replies.lock().unwrap().as_slice(), [NOT_NOW]);
    assert_eq!(r.messages()[0].text, card(1, STOPPED, ASK));

    // Under the lock, before the write: the gate closes and opens again.
    let take = r.offered().await;
    let task = r.bot.handle(press(&take));
    *r.wall.0.lock().unwrap() = Some(r.closes_and_opens());
    task.await.unwrap();
    settle(2).await;
    assert_eq!(r.discord.replies.lock().unwrap().len(), 2);
    assert_eq!(r.discord.replies.lock().unwrap()[1], NOT_NOW);
    r.say("停止").await;
    r.say("再開").await;
    assert_eq!(r.states(), ["dismissed stop", "dismissed stop"]);

    // Between the write and the start.
    let take = r.offered().await;
    *r.desk.before.lock().unwrap() = Some(r.act("停止"));
    assert_eq!(r.press(&take).await, None);
    r.say("再開").await;
    settle(WAKE).await;
    assert_eq!(r.states()[2], "dismissed stop");

    // At the closed gate, which is open again when the press is looked at.
    r.offered().await;
    let take = r.button(TAKE);
    r.bot.children().set_open(false);
    let gate = r.bot.children().clone();
    *r.wall.0.lock().unwrap() = Some(Box::new(move || {
        gate.set_open(true);
    }));
    assert_eq!(r.press(&take).await.as_deref(), Some(NOT_NOW));
    assert_eq!(r.handed(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn a_stop_after_the_start_is_too_late_and_waits_for_nothing() {
    let r = rig("stop-late");
    let take = r.offered().await;
    *r.desk.hangs.0.lock().unwrap() = true;
    let task = r.bot.handle(press(&take));
    while r.handed().is_empty() {
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(1));
    }
    // The hand-over hangs, and the stop is carried out all the same.
    r.bot.handle(dm("停止")).await.unwrap();
    assert!(!r.bot.children().is_open());
    assert_eq!(r.states(), ["calling"]);
    *r.desk.outcome.lock().unwrap() = Outcome::Held;
    *r.desk.hangs.0.lock().unwrap() = false;
    r.desk.hangs.1.notify_all();
    task.await.unwrap();
    settle(WAKE).await;
    assert_eq!(r.states(), ["held"]);
    let ever = r.discord.all.lock().unwrap().clone();
    assert!(ever.contains(&card(1, CALLING, ASK)), "{ever:#?}");
    // Edited at the closed gate.
    assert_eq!(r.messages()[0].text, card(1, HELD, ASK));
    assert_eq!(r.handed(), [ASK]);
}

#[tokio::test(start_paused = true)]
async fn an_end_that_does_not_come_in_time_is_not_known() {
    let r = rig("too-slow");
    let take = r.offered().await;
    *r.desk.hangs.0.lock().unwrap() = true;
    let task = r.bot.handle(press(&take));
    while r.handed().is_empty() {
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(1));
    }
    // Let the press come to its wait.
    for _ in 0..50 {
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(1));
    }
    tokio::time::advance(Duration::from_secs(61)).await;
    task.await.unwrap();
    // It would have said "held", too late.
    *r.desk.hangs.0.lock().unwrap() = false;
    r.desk.hangs.1.notify_all();
    settle(WAKE).await;
    assert_eq!(r.states(), ["unknown"]);
    assert_eq!(r.messages()[0].text, card(1, UNKNOWN, ASK));
    assert_eq!(r.handed(), [ASK]);
}

#[tokio::test(start_paused = true)]
async fn the_dm_of_an_unknown_end_waits_for_the_resume() {
    let r = rig("stop-unknown");
    let take = r.offered().await;
    *r.desk.outcome.lock().unwrap() = Outcome::Unknown;
    *r.desk.hangs.0.lock().unwrap() = true;
    let task = r.bot.handle(press(&take));
    while r.handed().is_empty() {
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(1));
    }
    r.bot.handle(dm("停止")).await.unwrap();
    *r.desk.hangs.0.lock().unwrap() = false;
    r.desk.hangs.1.notify_all();
    task.await.unwrap();
    settle(WAKE).await;
    let told = |r: &Rig| {
        let all = r.messages();
        let told = all.iter().filter(|m| m.text.contains(UNKNOWN_MEANS));
        told.count()
    };
    assert_eq!(r.messages()[0].text, card(1, UNKNOWN, ASK));
    assert_eq!(told(&r), 0);
    r.say("再開").await;
    settle(WAKE).await;
    assert_eq!(told(&r), 1);
}

#[tokio::test(start_paused = true)]
async fn a_press_while_kureha_ends_hands_nothing_over_and_works_in_the_next_run() {
    let r = rig("shutdown");
    let take = r.offered().await;
    r.bot.shutdown().await;
    assert_eq!(r.press(&take).await.as_deref(), Some(NOT_NOW));
    assert_eq!(r.states(), ["offered"]);
    let desk = r.desk.clone();
    let r = r.restart(Some(desk)).await;
    assert_eq!(r.press(&take).await, None);
    assert_eq!(r.handed(), [ASK]);
}

// ---- the table: failed writes

#[tokio::test(start_paused = true)]
async fn a_stop_that_cannot_be_written_still_ends_the_cards_at_the_resume() {
    let r = rig("stop-unwritten");
    let take = r.offered().await;
    r.fail("UPDATE", "gate", "NEW.open = 0");
    r.say("停止").await;
    assert_eq!(r.states(), ["offered"]);
    assert_eq!(r.press(&take).await.as_deref(), Some(NOT_NOW));
    r.mend();
    r.say("再開").await;
    settle(WAKE).await;
    assert_eq!(r.states(), ["dismissed stop"]);
    assert_eq!(r.messages()[0].text, card(1, STOPPED, ASK));
    assert_eq!(r.press(&take).await, Some(old(1)));

    // A resume that cannot end them opens nothing.
    r.offered().await;
    r.fail("UPDATE", "request", "NEW.state = 'dismissed'");
    r.say("停止").await;
    r.say("再開").await;
    assert!(!r.bot.children().is_open());
    assert_eq!(r.states()[1], "offered");
    assert_eq!(r.handed(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn what_cannot_be_written_down_hands_nothing_over() {
    let r = rig("unwritten");
    r.fail("INSERT", "request", "1");
    r.say(&format!("Desk：{ASK}")).await;
    assert_eq!(r.last().text, UNWRITTEN);
    r.mend();

    let take = r.offered().await;
    r.fail("UPDATE", "request", "NEW.state IN ('calling', 'dismissed')");
    assert_eq!(r.press(&take).await.as_deref(), Some(NOT_NOW));
    assert_eq!(r.press(&take).await.as_deref(), Some(ALREADY));
    r.mend();
    settle(90).await;
    assert_eq!(r.states(), ["dismissed not_started"]);
    assert_eq!(r.last().text, card(1, NOT_STARTED, ASK));
    assert_eq!(r.press(&take).await.as_deref(), Some(ALREADY));

    r.offered().await;
    let no = r.button(NO);
    r.fail("UPDATE", "request", "NEW.state = 'dismissed'");
    assert_eq!(r.press(&no).await.as_deref(), Some(NOT_NOW));
    r.mend();
    settle(90).await;
    assert_eq!(r.states()[1], "dismissed person");
    assert_eq!(r.handed(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn an_end_that_cannot_be_written_is_written_later_with_no_second_call() {
    let r = rig("end-unwritten");
    let take = r.offered().await;
    r.fail("UPDATE", "request", "NEW.state = 'held'");
    let task = r.bot.handle(press(&take));
    settle(5).await;
    assert_eq!(r.last().text, card(1, CALLING, ASK));
    assert_eq!(r.press(&take).await.as_deref(), Some(ALREADY));
    r.mend();
    settle(90).await;
    task.await.unwrap();
    assert_eq!(r.last().text, card(1, HELD, ASK));
    assert_eq!(r.handed(), [ASK]);

    // What a message shows could not be written: it is sent again, and only the newer one counts.
    r.fail("UPDATE", "request", "NEW.message_id IS NOT OLD.message_id");
    r.say(&format!("Desk：{ASK}")).await;
    let first = r.button(TAKE);
    r.mend();
    settle(WAKE).await;
    let second = r.button(TAKE);
    assert_ne!(first, second);
    assert_eq!(r.press(&first).await, Some(old(2)));
    assert_eq!(r.press(&second).await, None);
    assert_eq!(r.handed(), [ASK, ASK]);
}

// ---- the table: a restart

#[tokio::test(start_paused = true)]
async fn a_restart_leaves_each_state_as_it_is_and_says_what_it_cannot_know() {
    let r = rig("restart");
    let take = r.offered().await;
    let desk = r.desk.clone();
    let r = r.restart(Some(desk.clone())).await;
    assert_eq!(r.messages().len(), 1, "nothing is sent again");
    assert_eq!(r.press(&take).await, None);
    assert_eq!(r.handed(), [ASK]);
    let r = r.restart(Some(desk.clone())).await;
    assert_eq!(r.messages().len(), 1);
    assert_eq!(r.last().text, card(1, HELD, ASK));

    // Ended during the call: another run's `calling`. The write of that fails at first.
    r.offered().await;
    r.sql("UPDATE request SET state = 'calling', run = 'earlier', drawn = 'calling::text' WHERE id = 2;");
    r.fail("UPDATE", "request", "NEW.state = 'unknown'");
    let r = r.restart(Some(desk.clone())).await;
    assert_eq!(r.states(), ["held", "calling"]);
    r.mend();
    settle(WAKE).await;
    assert_eq!(r.states(), ["held", "unknown"]);
    let all = r.messages();
    assert_eq!(all.len(), 3);
    assert_eq!(all[1].text, card(2, UNKNOWN, ASK));
    assert!(all[2].text.contains(UNKNOWN_MEANS));
    let r = r.restart(Some(desk)).await;
    assert_eq!(r.messages().len(), 3, "told once");
    assert_eq!(r.handed(), [ASK]);
}

#[tokio::test(start_paused = true)]
async fn a_card_ends_when_its_receiver_is_off_or_another_one() {
    let r = rig("off");
    let first = r.offered().await;
    let desk_a = r.desk.clone();
    let r = r.restart(None).await;
    assert_eq!(r.states(), ["dismissed off"]);
    let short = r.last().text;
    let head = format!("-# {OFF}\n## 頼みごと 1\n");
    assert!(short.starts_with(&head), "{short}");
    assert!(short.contains(ASK) && r.last().buttons.is_empty());
    // On again: it stays ended.
    let r = r.restart(Some(desk_a.clone())).await;
    assert_eq!(r.press(&first).await, Some(old(1)));

    let second = r.offered().await;
    let other = desk("棚");
    let r = r.restart(Some(other.clone())).await;
    assert_eq!(r.states(), ["dismissed off", "dismissed off"]);
    assert_eq!(r.press(&second).await, Some(old(2)));
    assert_eq!(desk_a.handed.lock().unwrap().len(), 0);
    assert_eq!(other.handed.lock().unwrap().len(), 0);

    // Turned off within a run, before the loop looks: the press alone holds it.
    r.offered().await;
    let third = r.button(TAKE);
    r.bot.set_receiver(None);
    assert_eq!(r.press(&third).await, Some(old(3)));
    assert_eq!(other.handed.lock().unwrap().len(), 0);
    assert_eq!(r.states()[2], "dismissed off", "at once");
}

// ---- the table: Discord's answer lost, and a layout it refuses

#[tokio::test(start_paused = true)]
async fn a_card_whose_answer_was_lost_comes_again_and_only_the_newest_button_counts() {
    let r = rig("lost-send");
    settle(1).await; // The loop's first look is over, so the message wakes it only once.
    r.discord.lose_sends.store(1, Ordering::SeqCst);
    r.say(&format!("Desk：{ASK}")).await;
    let dead = r.button(TAKE);
    settle(WAKE).await;
    assert_eq!(r.messages().len(), 2);
    let good = r.button(TAKE);
    assert_eq!(r.press(&dead).await, Some(old(1)));
    assert_eq!(r.press(&good).await, None, "the dead one used nothing up");
    assert_eq!(r.handed(), [ASK]);

    // Pressed before the second send: it counts, and the second shows what became of it.
    r.discord.lose_sends.store(1, Ordering::SeqCst);
    r.say(&format!("Desk：{ASK}")).await;
    assert_eq!(r.press(&r.button(TAKE)).await, None);
    settle(WAKE).await;
    assert_eq!(r.handed(), [ASK, ASK]);
    assert_eq!(r.last().text, card(2, HELD, ASK));
    assert_eq!(r.last().buttons, []);
}

#[tokio::test(start_paused = true)]
async fn an_edit_or_the_unknown_dm_whose_answer_was_lost_goes_again() {
    let r = rig("lost-edit");
    let take = r.offered().await;
    r.discord.lose_edits.store(3, Ordering::SeqCst);
    r.press(&take).await;
    settle(300).await;
    assert_eq!(r.messages().len(), 1);
    assert_eq!(r.last().text, card(1, HELD, ASK));
    let conn = Connection::open(&r.path).unwrap();
    let drawn: String = conn
        .query_row("SELECT drawn FROM request", [], |r| r.get(0))
        .unwrap();
    assert!(drawn.starts_with("held:"), "{drawn}");

    *r.desk.outcome.lock().unwrap() = Outcome::Unknown;
    let take = r.offered().await;
    r.discord.lose_sends.store(1, Ordering::SeqCst);
    r.press(&take).await;
    settle(300).await;
    let all = r.messages();
    let told = all.iter().filter(|m| m.text.contains(UNKNOWN_MEANS));
    assert_eq!(told.count(), 2, "it may come twice, and no more");
}

#[tokio::test(start_paused = true)]
async fn a_layout_discord_refuses_is_a_short_sentence_and_never_a_cut_text() {
    let long = "長い文".repeat(800);
    let r = rig("refused");
    r.discord.refuses.store(true, Ordering::SeqCst);
    r.say(&format!("Desk：{long}")).await;
    settle(WAKE).await;
    let all = r.messages();
    assert_eq!(all.len(), 1);
    assert_eq!(
        all[0].text,
        "頼みごと 1：この形では全部を見せられないため、渡せません。何も渡していません。"
    );
    assert!(!all[0].laid && all[0].buttons.is_empty());
    assert_eq!(r.states(), ["dismissed layout"]);

    // An edit: the message was laid out, and stays so.
    r.discord.refuses.store(false, Ordering::SeqCst);
    r.say(&format!("Desk：{long}")).await;
    let take = r.button(TAKE);
    r.discord.refuses.store(true, Ordering::SeqCst);
    r.press(&take).await;
    settle(WAKE).await;
    assert_eq!(r.states(), ["dismissed layout", "held"]);
    assert_eq!(r.last().text, "頼みごと 2：机 が預かりました。");
    assert!(r.last().laid && r.last().buttons.is_empty());
    assert_eq!(r.handed(), [long]);

    // An edit of a card that still waits ends it first.
    r.discord.refuses.store(false, Ordering::SeqCst);
    r.offered().await;
    let take = r.button(TAKE);
    r.discord.refuses.store(true, Ordering::SeqCst);
    r.sql("UPDATE request SET drawn = '' WHERE id = 3;");
    settle(2 * WAKE).await;
    assert_eq!(r.states()[2], "dismissed layout");
    let last = r.last();
    assert!(last.text.starts_with("頼みごと 3：この形では"), "{last:?}");
    assert!(last.laid && last.buttons.is_empty());
    assert_eq!(r.press(&take).await, Some(old(3)));
    assert_eq!(r.handed().len(), 1);

    // A first send of each later state, made plain from the start.
    for (state, words) in [
        ("calling ", "机 に渡しています。"),
        (
            "refused ",
            "机 が受け取りませんでした。文は渡っていません。",
        ),
        ("dismissed stop", "やめました。何も渡していません。"),
        (
            "unknown ",
            "届いたか分かりません。机 の画面で確かめてください。",
        ),
    ] {
        let (state, why) = state.split_once(' ').unwrap();
        r.sql(&format!(
            "UPDATE request SET state = '{state}', why = '{why}', message_id = NULL, drawn = '',
                 form = 'laid', told_at = 'x', run = (SELECT run FROM request WHERE id = 2)
             WHERE id = 2;"
        ));
        settle(2 * WAKE).await;
        assert_eq!(r.last().text, format!("頼みごと 2：{words}"), "{state}");
    }
}
