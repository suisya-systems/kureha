//! kureha#320: the card of a look-up says where its job stands outside, and the page that comes back, or
//! that there is none, is told in the DM once, with what it cost.
//!
//! Driven through `Bot::handle`, `Bot::look_up_loop`, `Jobs::pass` and the record, with stand-ins for
//! Discord and the model. The desk is a shell script that prints what `tests/fixtures/desk/` holds, or
//! that with one value set. Every text is made up; no case needs a port. A write that fails is a trigger
//! in the database.

use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::bot::desk::{self, Caller, Settings};
use kureha::bot::job::Jobs;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

const WHO: &str = include_str!("fixtures/desk/who.json");
const ASKED: &str = include_str!("fixtures/desk/ask-waiting.json");
const WAITING: &str = include_str!("fixtures/desk/show-waiting.json");
const WORKING: &str = include_str!("fixtures/desk/show-working.json");
const DONE: &str = include_str!("fixtures/desk/show-done.json");
const COST: &str = include_str!("fixtures/desk/show-failed-cost.json");
const ERROR: &str = include_str!("fixtures/desk/show-failed-error.json");
const INTERRUPTED: &str = include_str!("fixtures/desk/show-failed-interrupted.json");
const TIME: &str = include_str!("fixtures/desk/show-failed-time.json");
const CANCELLED: &str = include_str!("fixtures/desk/show-cancelled.json");
const FORGOTTEN: &str = include_str!("fixtures/desk/show-forgotten.json");
const NONE: &str = include_str!("fixtures/desk/show-none.json");

/// The desk and the folder of the captures, and the page of the one that is done.
const D: &str = "0123456789abcdef0123456789abcdef";
const F: &str = "/home/example/.local/share/shirabe";
const PAGE: &str = "A tower with a light.\n\nSources:\n- https://example.com/lighthouse";

const PERSON: u64 = 1;
const DM: u64 = 1001;
const ASK: &str = "灯台の高さは来年から何で測るか";
const TAKE: &str = "この内容で渡す";

const OPEN: &str = "🟡 まだ渡していません";
const TAKEN: &str = "🟢 渡しました";
const QUESTION: &str = "❓ 質問が来ています ・ いまの kureha からは答えられません。答えがないまま24時間たつと、調べもの係が終わらせます。";
const TOLD: &str = "🟢 ページが返ってきました ・ 別のメッセージで送りました。";
const UNTOLD: &str =
    "🟢 ページが返ってきました ・ まだ送り終えていません。停止中なら、再開のあとに送ります。";

const COST_25: &str = "- 費用：0.25 USD（調べもの係の計算）";
const COST_OPEN: &str =
    "- 費用：まだ分かりません（いまのところ 0.25 USD）。分かったら、ここに書きます。";
const COST_OPEN_TOLD: &str =
    "- 費用：まだ分かりません（いまのところ 0.25 USD）。分かったら、調べもののカードに書きます。";
const USED_25: &str = "- 今月の調べもの：0.25 / 30.00 USD";
const NOT_FINAL: &str = "（費用が決まっていない調べものは、少なくとも上限の額で数えます）";
const NO_AMOUNT: &str = "月の上限は表示できません（月の上限か通貨の設定が、ないか、読めないか、この調べものの通貨と違います）。";
const PASSED: &str = "- 今月の上限を超えているため、いまは新しい調べものを渡しません。来月になるか、KUREHA_DESK_MONTH_COST を上げて kureha を起動し直すと、また渡せます。";
const CUT: &str = "- 長いため、途中までです。";
const EMPTY: &str = "- ページの中身は空でした。";
const AGAIN: &str = "もう一度頼むときは、「調べて：」をつけて送ってください。";

/// The whole card, its first line `state`; `more` stands at its end.
fn card(id: i64, state: &str, more: &[&str]) -> String {
    let all = format!(
        "{state}\n**調べもの #{id}**\n**渡す文（これがすべてです）**\n```\n{ASK}\n```\n\
         - 上限の目安：20分、1.00 USD（設定した値）。質問が来ても、いまは答えられず、24時間で終わります。\n\
         - 渡した文は、外の調べもの係、そのモデル提供元、検索先に届き、取り戻せません。検索先のサイトに文の一部が伝わることもあります。\n\
         - メールの文や人の名前が入っていないか見てください。"
    );
    [&[all.as_str()], more].concat().join("\n")
}

/// The whole frame above a page.
fn came(id: i64, more: &[&str]) -> String {
    let all = format!(
        "🟢 調べもの #{id} のページが返ってきました\n\
         - 外の調べもの係が書いたものです。使う前に確かめてください。"
    );
    [&[all.as_str()], more].concat().join("\n")
}

/// The whole message of an end without a page.
fn ended(id: i64, why: &str, again: &str, more: &[&str]) -> String {
    let all = format!(
        "⚪ 調べもの #{id} は、ページがないまま終わりました\n- {why}\n\
         - kureha がもう一度渡すことはありません。{again}"
    );
    [&[all.as_str()], more].concat().join("\n")
}

/// `answer` with the value at `path` (a JSON pointer) changed.
fn with(answer: &str, path: &str, value: Value) -> String {
    let mut all: Value = serde_json::from_str(answer).unwrap();
    *all.pointer_mut(path).unwrap() = value;
    all.to_string()
}

fn page(text: &str) -> String {
    with(DONE, "/job/page", json!(text))
}

fn not_final(answer: &str) -> String {
    with(answer, "/job/cost_final", json!(false))
}

// ---- the stand-ins

#[derive(Debug, Clone, PartialEq, Eq)]
struct Shown {
    laid: bool,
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
        buttons: buttons.map(|b| (b.label, b.custom_id)).collect(),
    }
}

/// What becomes of the next message that is no card.
enum Fate {
    Taken,
    /// It is not taken, and the answer is an error.
    Fails,
    /// The layout is refused.
    Refused,
    /// The answer waits until [`StandIn::let_go`], and is then this.
    Held(Box<Fate>),
}

#[derive(Default)]
struct StandIn {
    /// Every message, as it is now; its id is its place from 1.
    messages: Mutex<Vec<Shown>>,
    fates: Mutex<VecDeque<Fate>>,
    held: AtomicBool,
    go: Notify,
    /// How many edits were asked for.
    edited: AtomicUsize,
    /// Every layout with a code block is refused.
    refuses: AtomicBool,
}

fn is_card(msg: &Shown) -> bool {
    msg.text.contains("**調べもの #")
}

impl StandIn {
    fn fates(&self, all: impl IntoIterator<Item = Fate>) {
        self.fates.lock().unwrap().extend(all);
    }

    fn let_go(&self) {
        self.held.store(false, Ordering::SeqCst);
        self.go.notify_one();
    }

    async fn take(&self, channel: u64, msg: Shown) -> Result<Option<u64>, LaidError> {
        assert_eq!(channel, DM);
        self.measure(&msg);
        assert!(!msg.text.trim().is_empty(), "Discord takes no blank one");
        if msg.laid && self.refuses.load(Ordering::SeqCst) && msg.text.contains("```") {
            return Err(LaidError::Refused("400".to_string()));
        }
        let next = || self.fates.lock().unwrap().pop_front();
        let mut fate = (!is_card(&msg)).then(next).flatten();
        if let Some(Fate::Held(then)) = fate {
            self.held.store(true, Ordering::SeqCst);
            self.go.notified().await;
            fate = Some(*then);
        }
        match fate {
            Some(Fate::Refused) => return Err(LaidError::Refused("400".to_string())),
            Some(Fate::Fails) => return Err(LaidError::Failed("no answer".to_string())),
            _ => {}
        }
        let mut messages = self.messages.lock().unwrap();
        messages.push(msg);
        Ok(Some(messages.len() as u64))
    }

    fn measure(&self, msg: &Shown) {
        let units = msg.text.encode_utf16().count();
        assert!(units <= if msg.laid { 4000 } else { 2000 }, "{units} units");
    }

    fn change(&self, id: u64, msg: Shown) {
        self.measure(&msg);
        self.edited.fetch_add(1, Ordering::SeqCst);
        let there = &mut self.messages.lock().unwrap()[id as usize - 1];
        assert_eq!(there.laid, msg.laid, "Discord never changes how it is made");
        *there = msg;
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.send_note(channel, msg).await.map(|_| ())
    }
    async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        let taken = self.take(channel, plain(msg)).await;
        taken.map_err(|e| e.to_string())
    }
    async fn edit(&self, _: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        self.change(id, plain(msg));
        Ok(())
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(|_| ())
    }
    async fn send_laid_note(&self, channel: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        self.take(channel, shown(&msg.components)).await
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.change(id, shown(&msg.components));
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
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

struct Wall(Arc<Mutex<Timestamp>>);

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

// ---- the rig

/// The settings as a start reads them from the environment, with `changed` in place of its own.
fn read(command: &str, changed: &[(&str, Option<&str>)]) -> Settings {
    let command = json!([command]).to_string();
    let own = [
        (desk::COMMAND, command.as_str()),
        (desk::JOB_MINUTES, "20"),
        (desk::JOB_COST, "1.00"),
        (desk::WAIT_HOURS, "24"),
        (desk::MONTH_COST, "30.00"),
        (desk::CURRENCY, "USD"),
        (desk::STOP_WORK_MINUTES, "30"),
        (desk::STOP_HOURS, "26"),
    ];
    let get = |name: &str| -> Option<OsString> {
        let changed = changed.iter().find(|c| c.0 == name).map(|c| c.1);
        let own = own.iter().find(|o| o.0 == name).map(|o| o.1);
        changed.unwrap_or(own).map(OsString::from)
    };
    desk::read(&get, "2026-12-26T05:05:00Z".parse().unwrap())
}

struct Rig {
    root: PathBuf,
    now: Arc<Mutex<Timestamp>>,
    discord: Arc<StandIn>,
    model: Talks,
    log: Arc<Lines>,
    jobs: Arc<Jobs>,
    bot: Bot<StandIn, Talks>,
    task: JoinHandle<()>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Writes the desk's command: it notes each verb and prints the answer it has for it.
fn install(root: &Path) {
    let dir = root.join("desk");
    std::fs::create_dir_all(&dir).unwrap();
    let text = format!(
        "#!/bin/sh\ncd '{}' || exit 9\necho \"$1\" >> runs\ncat > /dev/null\ncat \"$1\"\n",
        dir.display()
    );
    // Written under another name: no other test's child holds the command open for writing.
    std::fs::write(dir.join("new"), text).unwrap();
    let mode = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(dir.join("new"), mode).unwrap();
    std::fs::rename(dir.join("new"), dir.join("desk")).unwrap();
}

fn rig(name: &str) -> Rig {
    rig_with(name, &[])
}

fn rig_with(name: &str, changed: &[(&str, Option<&str>)]) -> Rig {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("job-page-{name}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    install(&root);
    for (verb, answer) in [("who", WHO), ("ask", ASKED), ("show", WAITING)] {
        std::fs::write(root.join("desk").join(verb), answer).unwrap();
    }
    let conn = store::open(&root.join("kureha.db")).unwrap();
    conn.execute(
        "INSERT INTO desk_folder (account, path, at) VALUES (1, ?1, '2026-01-01T00:00:00Z')",
        [F],
    )
    .unwrap();
    let command = root.join("desk/desk").display().to_string();
    let now = "2026-12-26T05:05:00Z".parse().unwrap();
    let now = Arc::new(Mutex::new(now));
    start(root, now, Arc::default(), read(&command, changed))
}

/// A run of the bot, with its loop. The thread that follows the jobs is the test's own [`Rig::pass`].
fn start(
    root: PathBuf,
    now: Arc<Mutex<Timestamp>>,
    discord: Arc<StandIn>,
    settings: Settings,
) -> Rig {
    let path = root.join("kureha.db");
    let (model, log) = (Talks::default(), Arc::new(Lines::default()));
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let zone = TimeZone::fixed(tz::offset(9));
    // The deadline of a call: only a hang reaches it.
    let caller = Caller::within(log.clone(), Duration::from_secs(120));
    let jobs = Jobs::new(&path, settings, zone.clone(), caller, log.clone()).unwrap();
    let clock = now.clone();
    let jobs = Arc::new(jobs.with_clock(move || *clock.lock().unwrap()));
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), model.clone(), log.clone(), events);
    bot.set_clock(Arc::new(Wall(now.clone())));
    bot.set_time_zone(zone);
    bot.set_look_ups(jobs.clone());
    let looper = bot.clone();
    let task = tokio::spawn(async move { looper.look_up_loop().await });
    Rig {
        root,
        now,
        discord,
        model,
        log,
        jobs,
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
    /// Ends this run and begins another on the same record, the same DM and the same desk.
    async fn restart(self, settings: Settings) -> Rig {
        let (root, now) = (self.root.clone(), self.now.clone());
        let discord = self.discord.clone();
        drop(self);
        settle(1).await;
        let rig = start(root, now, discord, settings);
        settle(2).await;
        rig
    }

    fn set(&self, changed: &[(&str, Option<&str>)]) -> Settings {
        read(&self.root.join("desk/desk").display().to_string(), changed)
    }

    async fn say(&self, text: &str) {
        self.bot.handle(dm(text)).await.unwrap();
        settle(2).await;
    }

    /// Asks for `text` and hands it over.
    async fn hand_over(&self, text: &str) {
        self.say(&format!("調べて：{text}")).await;
        let last = self.cards().pop().expect("no card");
        let take = last.buttons.iter().find(|b| b.0 == TAKE).unwrap();
        self.bot.handle(press(&take.1)).await.unwrap();
        settle(2).await;
    }

    fn messages(&self) -> Vec<Shown> {
        self.discord.messages.lock().unwrap().clone()
    }

    fn cards(&self) -> Vec<Shown> {
        self.messages().into_iter().filter(is_card).collect()
    }

    fn card(&self) -> String {
        self.cards().pop().expect("no card").text
    }

    /// What the DM holds beside the cards and the answers to a stop and a resume.
    fn told(&self) -> Vec<String> {
        let all = self.messages().into_iter();
        let own = |m: &Shown| m.text.contains("停止") && m.laid && !m.text.contains("調べもの #");
        let all = all.filter(|m| !is_card(m) && !own(m) && !m.text.contains("再開しました"));
        all.map(|m| m.text).collect()
    }

    /// From here on the desk prints `answer` for `show`; 31 seconds later the job is asked about, and
    /// the loop looks.
    async fn shows(&self, answer: &str) {
        self.pass(answer).await;
        settle(WAKE).await;
    }

    async fn pass(&self, answer: &str) {
        std::fs::write(self.root.join("desk/show"), answer).unwrap();
        *self.now.lock().unwrap() += SignedDuration::from_secs(31);
        let jobs = self.jobs.clone();
        let look = move || {
            for thread in jobs.pass().unwrap() {
                thread.join().unwrap();
            }
        };
        tokio::task::spawn_blocking(look).await.unwrap();
    }

    /// Lets the clock go on until the loop has handed a message in whose answer waits.
    async fn is_held(&self) {
        for _ in 0..WAKE {
            if self.discord.held.load(Ordering::SeqCst) {
                return;
            }
            settle(1).await;
        }
        panic!("never: a message is held");
    }

    fn asked(&self) -> usize {
        let runs = std::fs::read_to_string(self.root.join("desk/runs")).unwrap_or_default();
        runs.lines().filter(|l| *l == "ask").count()
    }

    fn db(&self) -> Connection {
        store::open(&self.root.join("kureha.db")).unwrap()
    }

    fn sql(&self, sql: &str) {
        self.db().execute_batch(sql).unwrap();
    }

    /// Another job of this month, with no card, that cost `micros`.
    fn spent(&self, micros: i64, currency: &str) {
        let at = "2026-12-10T00:00:00Z";
        self.db()
            .execute(
                "INSERT INTO job (account, key, request, state, made_at, minutes, cost_limit_micros,
                     currency, wait_hours, stop_work_minutes, stop_hours, desk, folder, command,
                     called_at, wait_from, taken, worked_seconds, cost_micros, cost_final, ended_at,
                     asked_no)
                 VALUES (1, lower(hex(randomblob(16))), 'old', 'done', ?1, 7, 1000000, ?2, 5, 11, 13,
                     ?3, ?4, '[\"/nowhere\"]', ?1, ?1, 1, 0, ?5, 1, ?1, 0)",
                params![at, currency, D, F, micros],
            )
            .unwrap();
    }
}

/// Where the record holds `words`: every column of every table.
fn holding(rig: &Rig, words: &str) -> Vec<String> {
    let conn = rig.db();
    let mut found = Vec::new();
    let mut tables = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap();
    let tables = tables.query_map([], |r| r.get::<_, String>(0)).unwrap();
    for table in tables.map(Result::unwrap) {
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

// ---- the card

#[tokio::test(start_paused = true)]
async fn the_card_follows_the_job_by_edits_alone_until_its_cost_is_final() {
    let r = rig("card");
    r.hand_over(ASK).await;
    assert_eq!(r.card(), card(1, TAKEN, &[]));
    let mut asks = with(WORKING, "/job/state", json!("question"));
    let question = r#","question":{"id":"q1","text":"Which tower?"}}}"#;
    asks = format!("{}{question}", asks.strip_suffix("}}").unwrap());
    for (answer, state) in [
        (WAITING, "🟢 渡しました ・ 順番待ちです。"),
        (WORKING, "🟢 渡しました ・ 調べています。"),
        (&asks, QUESTION),
        (WORKING, "🟢 渡しました ・ 調べています。"),
    ] {
        r.shows(answer).await;
        assert_eq!(r.card(), card(1, state, &[]));
    }
    assert_eq!(r.messages().len(), 1, "progress sends nothing");

    r.shows(&not_final(DONE)).await;
    assert_eq!(r.card(), card(1, TOLD, &[COST_OPEN]));
    let used = format!("- 今月の調べもの：1.00 / 30.00 USD{NOT_FINAL}");
    let frame = came(1, &[COST_OPEN_TOLD, &used]);
    assert_eq!(r.told(), [frame.as_str(), PAGE]);
    let frame = &r.messages()[1];
    assert!(frame.laid && frame.buttons.is_empty() && !r.messages()[2].laid);

    // The real cost comes later, and is an edit.
    r.shows(DONE).await;
    assert_eq!(r.card(), card(1, TOLD, &[COST_25]));
    assert_eq!(r.messages().len(), 3);
    // Nothing on it changes any more.
    let edits = r.discord.edited.load(Ordering::SeqCst);
    r.shows(DONE).await;
    assert_eq!(r.discord.edited.load(Ordering::SeqCst), edits);
    assert_eq!((r.messages().len(), r.asked()), (3, 1));
}

#[tokio::test(start_paused = true)]
async fn a_real_cost_of_nothing_is_said_too() {
    let r = rig("zero");
    r.hand_over(ASK).await;
    r.shows(&not_final(DONE)).await;
    r.shows(&with(DONE, "/job/cost", json!("0.00"))).await;
    let cost = "- 費用：0.00 USD（調べもの係の計算）";
    assert_eq!(r.card(), card(1, TOLD, &[cost]));
}

#[tokio::test(start_paused = true)]
async fn a_real_cost_that_passes_the_month_after_the_page_was_told_is_on_the_card() {
    let r = rig("late-passed");
    r.hand_over(ASK).await;
    r.spent(28_900_000, "USD");
    r.shows(&not_final(DONE)).await;
    let used = format!("- 今月の調べもの：29.90 / 30.00 USD{NOT_FINAL}");
    let frame = came(1, &[COST_OPEN_TOLD, &used]);
    assert_eq!(r.told(), [frame.as_str(), PAGE]);
    r.shows(&with(DONE, "/job/cost", json!("1.50"))).await;
    let cost = "- 費用：1.50 USD（調べもの係の計算）";
    let passed = "- この費用が決まったとき、今月の調べものは 30.40 / 30.00 USD で、月の上限を超えていました。";
    assert_eq!(r.card(), card(1, TOLD, &[cost, passed]));
    assert_eq!(r.messages().len(), 3, "and nothing is sent");
}

// ---- the page

#[tokio::test(start_paused = true)]
async fn the_page_comes_below_one_frame_that_says_what_the_month_came_to() {
    for (name, month, spent, used, passed) in [
        ("month", "30.00", 5_850_000, "6.10 / 30.00", false),
        ("reached", "7.50", 7_250_000, "7.50 / 7.50", false),
        ("passed", "7.50", 7_250_001, "7.500001 / 7.50", true),
    ] {
        let r = rig_with(name, &[(desk::MONTH_COST, Some(month))]);
        r.hand_over(ASK).await;
        r.spent(spent, "USD");
        // What was spent in another currency does not count.
        r.spent(9_000_000, "EUR");
        r.shows(DONE).await;
        let used = format!("- 今月の調べもの：{used} USD");
        let mut lines = vec![COST_25, &used];
        lines.extend(passed.then_some(PASSED));
        assert_eq!(r.told(), [came(1, &lines), PAGE.to_string()], "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn with_look_ups_off_the_job_is_followed_and_told_without_the_months_amount() {
    let no_wait: &[(&str, Option<&str>)] = &[(desk::WAIT_HOURS, None)];
    for (name, changed) in [
        ("limit", no_wait),
        ("unreadable", &[(desk::COMMAND, Some("desk who"))]),
        ("unset", &[(desk::COMMAND, None)]),
        ("currency", &[(desk::CURRENCY, Some("EUR"))]),
    ] {
        let r = rig(&format!("off-{name}"));
        r.hand_over(ASK).await;
        r.spent(5_000_000, "USD");
        let settings = r.set(changed);
        let r = r.restart(settings).await;
        r.shows(WORKING).await;
        assert_eq!(r.card(), card(1, "🟢 渡しました ・ 調べています。", &[]));
        r.shows(&not_final(DONE)).await;
        let used = format!("- 今月の調べもの：6.00 USD{NOT_FINAL}。{NO_AMOUNT}");
        let frame = came(1, &[COST_OPEN_TOLD, &used]);
        assert_eq!(r.told(), [frame.as_str(), PAGE], "{name}");
        r.shows(DONE).await;
        assert_eq!(r.card(), card(1, TOLD, &[COST_25]), "{name}");
        assert_eq!(r.told().len(), 2, "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_row_that_does_not_read_holds_no_page_back() {
    let r = rig("damaged");
    r.hand_over(ASK).await;
    r.spent(5_000_000, "USD");
    r.sql("UPDATE job SET ended_at = 'no time' WHERE id = 2;");
    r.shows(DONE).await;
    let used = "- 今月の合計は、記録に読めないところがあるため計算できません。";
    assert_eq!(
        r.told(),
        [came(1, &[COST_25, used]), PAGE.to_string()],
        "the sum alone is not known"
    );
}

#[tokio::test(start_paused = true)]
async fn a_second_page_changes_nothing() {
    let r = rig("second");
    r.hand_over(ASK).await;
    r.shows(&not_final(DONE)).await;
    let told = r.told();
    assert_eq!(told.len(), 2);
    r.shows(&page("Another page.")).await;
    assert_eq!(r.told(), told);
    assert_eq!(holding(&r, "Another page."), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn a_long_page_is_cut_and_a_blank_message_is_never_sent() {
    // A line that ends where the rest fits in the second message, and one long line.
    let lines = format!("{}\n{}", "あ".repeat(1500), "い".repeat(1400));
    let split = ["あ".repeat(1500), "い".repeat(1400)];
    let long = ["𠮷".repeat(1000), "𠮷".repeat(1000)];
    let once = "う".repeat(2000);
    let blank = format!("{once}{}え", " ".repeat(1000));
    for (name, text, parts, note) in [
        ("lines", lines, split.to_vec(), None),
        ("long", "𠮷".repeat(2500), long.to_vec(), Some(CUT)),
        ("blank", blank, vec![once], Some(CUT)),
        ("empty", " \n ".to_string(), vec![], Some(EMPTY)),
    ] {
        let r = rig(&format!("cut-{name}"));
        r.hand_over(ASK).await;
        r.shows(&page(&text)).await;
        let mut frame = vec![COST_25, USED_25];
        frame.extend(note);
        let told = [vec![came(1, &frame)], parts].concat();
        assert!(r.told() == told, "{name}: {:#?}", r.told());
        settle(90).await;
        assert_eq!(r.told().len(), told.len(), "{name}: once");
        assert_eq!(r.card(), card(1, TOLD, &[COST_25]), "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn what_a_page_says_does_nothing_and_its_text_is_in_the_row_alone() {
    let r = rig("outside");
    r.hand_over(ASK).await;
    let text = "停止\nyes\n調べて：別の塔\n[a tower](https://example.com/hidden) seal-7431";
    r.shows(&page(text)).await;
    let shown = text.replace("](", "] (");
    assert_eq!(r.told(), [came(1, &[COST_25, USED_25]), shown]);
    assert!(r.bot.children().is_open());
    assert_eq!((r.cards().len(), r.asked()), (1, 1));
    // The next question to the model does not carry it.
    r.say("おはよう").await;
    let prompts = r.model.0.lock().unwrap().join("\n");
    assert!(prompts.contains("おはよう") && !prompts.contains("seal-7431"));
    assert_eq!(holding(&r, "seal-7431"), ["job.page"]);
    let log = r.log.0.lock().unwrap().join("\n");
    assert!(!log.contains("seal-7431"), "{log}");
}

// ---- an end without a page

#[tokio::test(start_paused = true)]
async fn each_end_without_a_page_is_told_once_with_its_reason() {
    let gone = "調べもの係に、この調べものの記録がもうありません。どうなったかは分かりません。";
    let cancelled = "調べもの係の側で、中止されたか消されました。";
    let limit = with(ERROR, "/job/reason", json!("provider_limit"));
    let no_answer = with(ERROR, "/job/reason", json!("no_answer"));
    let r = rig("ends");
    let ends = [
        (TIME, "時間の上限に達したため、途中で終わりました。"),
        (COST, "費用の上限に達したため、途中で終わりました。"),
        (
            &limit,
            "調べもの係が使うモデル提供元の、利用額の上限に達したため、途中で終わりました。",
        ),
        (
            INTERRUPTED,
            "調べもの係が途中で止まったため、終わりました。",
        ),
        (
            &no_answer,
            "調べもの係の質問に答えがないまま、待つ時間が過ぎたため、終わりました。",
        ),
        (ERROR, "調べもの係の中でエラーが起きたため、終わりました。"),
        (CANCELLED, cancelled),
        (FORGOTTEN, cancelled),
        (NONE, gone),
    ];
    for (n, (answer, why)) in ends.iter().enumerate() {
        let id = n as i64 + 1;
        r.hand_over(ASK).await;
        r.shows(WORKING).await;
        r.shows(answer).await;
        let told = r.told();
        assert_eq!(told.len(), n + 1, "{told:#?}");
        let begins = ended(id, why, AGAIN, &[]);
        assert!(told[n].starts_with(&begins), "{}\n{begins}", told[n]);
        let state = format!("⚪ ページはありません ・ {why}");
        let cost = match (*answer == COST, *answer == NONE) {
            (true, _) => "- 費用：1.01 USD（調べもの係の計算）",
            (_, true) => COST_OPEN,
            _ => COST_25,
        };
        assert_eq!(r.card(), card(id, &state, &[cost]));
        assert_eq!(r.asked(), n + 1, "nothing is handed over again");
    }
    // The first one whole.
    let first = ended(1, ends[0].1, AGAIN, &[COST_25, USED_25]);
    assert_eq!(r.told()[0], first);

    // Once: not again after a stop with a resume, nor after a restart.
    let told = r.told().len();
    r.say("停止").await;
    r.say("再開").await;
    settle(WAKE).await;
    let settings = r.set(&[]);
    let r = r.restart(settings).await;
    settle(WAKE).await;
    assert_eq!((r.told().len(), r.asked()), (told, ends.len()));
}

#[tokio::test(start_paused = true)]
async fn an_end_says_how_to_ask_again_with_the_settings_of_now() {
    let off = "いまは調べものを使えません。設定を直して kureha を起動し直してから、「調べて：」をつけて送ってください。";
    let unset = "いまは調べものが切られています。KUREHA_DESK を設定して kureha を起動し直してから、「調べて：」をつけて送ってください。それまでに送った文は、調べものではなく、いつもの会話として読みます。";
    for (name, changed, again) in [
        ("off", (desk::WAIT_HOURS, Some("0")), off),
        ("unset", (desk::COMMAND, None), unset),
    ] {
        let r = rig(&format!("again-{name}"));
        r.hand_over(ASK).await;
        let settings = r.set(&[changed]);
        let r = r.restart(settings).await;
        r.shows(ERROR).await;
        let why = "調べもの係の中でエラーが起きたため、終わりました。";
        let used = format!("- 今月の調べもの：0.25 USD。{NO_AMOUNT}");
        assert_eq!(r.told(), [ended(1, why, again, &[COST_25, &used])]);
    }
}

// ---- a message that fails, a restart, a stop

#[tokio::test(start_paused = true)]
async fn a_part_that_fails_is_tried_again_and_a_restart_tells_the_whole_again() {
    let frame = came(1, &[COST_25, USED_25]);
    let r = rig("again");
    r.hand_over(ASK).await;
    r.discord.fates([Fate::Refused, Fate::Taken, Fate::Fails]);
    r.shows(DONE).await;
    // The frame's layout was refused, and it came plain at once.
    assert_eq!(r.told(), [frame.as_str()]);
    assert!(!r.messages()[1].laid);
    assert_eq!(r.card(), card(1, UNTOLD, &[COST_25]));
    settle(WAKE * 2).await;
    assert_eq!(r.told(), [frame.as_str(), PAGE], "the part alone");
    assert_eq!(r.card(), card(1, TOLD, &[COST_25]));

    let r = rig("again-restart");
    r.hand_over(ASK).await;
    r.discord.fates([Fate::Taken, Fate::Fails]);
    r.shows(DONE).await;
    assert_eq!(r.told(), [frame.as_str()]);
    let settings = r.set(&[]);
    let r = r.restart(settings).await;
    settle(WAKE).await;
    assert_eq!(r.told(), [frame.as_str(), frame.as_str(), PAGE]);
    let settings = r.set(&[]);
    let r = r.restart(settings).await;
    settle(WAKE).await;
    assert_eq!(r.told().len(), 3, "and once told, never again");
}

#[tokio::test(start_paused = true)]
async fn no_page_stands_below_the_frame_of_another_job() {
    let r = rig("two");
    r.hand_over(ASK).await;
    // Closed with no stop, which would end the job.
    r.bot.children().set_open(false);
    r.shows(DONE).await;
    assert_eq!(r.card(), card(1, UNTOLD, &[COST_25]));
    // A second job that ended too, as if it had been handed over before the stop.
    r.sql(
        "CREATE TEMP TABLE other AS SELECT * FROM job;
         UPDATE other SET id = 2, key = 'k2', page = 'The second page.';
         INSERT INTO job SELECT * FROM other;
         CREATE TEMP TABLE its AS SELECT * FROM job_card;
         UPDATE its SET job_id = 2, name = 'n2', message_id = NULL, drawn = NULL;
         INSERT INTO job_card SELECT * FROM its;",
    );
    r.discord.fates([
        // The answer to the resume.
        Fate::Taken,
        Fate::Taken,
        Fate::Fails,
    ]);
    r.say("再開").await;
    settle(WAKE * 3).await;
    let used = "- 今月の調べもの：0.50 / 30.00 USD";
    let (first, second) = (came(1, &[COST_25, used]), came(2, &[COST_25, used]));
    let second_page = "The second page.";
    assert_eq!(
        r.told(),
        [
            first.as_str(),
            second.as_str(),
            second_page,
            first.as_str(),
            PAGE
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_page_from_before_a_stop_comes_after_the_resume_and_not_before() {
    let r = rig("stop");
    r.hand_over(ASK).await;
    // It is in the record before the loop looks, and the stop comes first.
    r.pass(DONE).await;
    r.bot.handle(dm("停止")).await.unwrap();
    let untold = "SELECT told_at IS NULL FROM job WHERE id = 1";
    let untold: bool = r.db().query_row(untold, [], |r| r.get(0)).unwrap();
    assert!(untold);
    settle(120).await;
    assert_eq!(r.told(), Vec::<String>::new());
    assert_eq!(r.card(), card(1, UNTOLD, &[COST_25]));
    r.say("再開").await;
    settle(WAKE).await;
    assert_eq!(r.told(), [came(1, &[COST_25, USED_25]), PAGE.to_string()]);
    assert_eq!(r.card(), card(1, TOLD, &[COST_25]));
}

#[tokio::test(start_paused = true)]
async fn a_stop_between_two_messages_ends_the_telling_and_the_whole_comes_after_the_resume() {
    let frame = came(1, &[COST_25, USED_25]);
    for (name, resumed_at_once) in [("closed", false), ("open-again", true)] {
        let r = rig(&format!("between-{name}"));
        r.hand_over(ASK).await;
        r.discord.fates([Fate::Held(Box::new(Fate::Taken))]);
        r.pass(DONE).await;
        r.is_held().await;
        r.bot.handle(dm("停止")).await.unwrap();
        if resumed_at_once {
            r.bot.handle(dm("再開")).await.unwrap();
        }
        r.discord.let_go();
        settle(2).await;
        assert_eq!(r.told(), [frame.as_str()], "{name}: the page is held");
        if !resumed_at_once {
            settle(120).await;
            assert_eq!(r.told().len(), 1, "{name}: also later");
            r.say("再開").await;
        }
        settle(WAKE).await;
        assert_eq!(r.told(), [frame.as_str(), frame.as_str(), PAGE], "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_stop_while_discord_refuses_the_frame_lets_no_plain_words_out() {
    let r = rig("refused-stop");
    r.hand_over(ASK).await;
    r.discord.fates([Fate::Held(Box::new(Fate::Refused))]);
    r.pass(DONE).await;
    r.is_held().await;
    r.bot.handle(dm("停止")).await.unwrap();
    r.discord.let_go();
    settle(90).await;
    assert_eq!(r.told(), Vec::<String>::new());
    r.say("再開").await;
    settle(WAKE).await;
    assert_eq!(r.told(), [came(1, &[COST_25, USED_25]), PAGE.to_string()]);
}

// ---- cards from before

#[tokio::test(start_paused = true)]
async fn cards_drawn_before_this_are_drawn_once_more() {
    let r = rig("before");
    r.hand_over(ASK).await;
    // As kureha#319 left a job that is done: its card says that it was handed over, for good.
    r.sql(&format!(
        "UPDATE job SET state = 'done', page = '{PAGE}', cost_micros = 250000, cost_final = 1,
             ended_at = called_at;
         UPDATE job_card SET drawn = 'end:done::false';"
    ));
    settle(WAKE).await;
    assert_eq!(r.told(), [came(1, &[COST_25, USED_25]), PAGE.to_string()]);
    assert_eq!(r.card(), card(1, TOLD, &[COST_25]));

    // And one that waits for a press.
    r.say(&format!("調べて：{ASK}")).await;
    assert_eq!(r.card(), card(2, OPEN, &[]));
    settle(WAKE).await;
    let edits = r.discord.edited.load(Ordering::SeqCst);
    r.sql("UPDATE job_card SET drawn = 'offered::false' WHERE job_id = 2;");
    settle(WAKE * 3).await;
    assert_eq!(r.discord.edited.load(Ordering::SeqCst), edits + 1);
    assert_eq!(r.card(), card(2, OPEN, &[]));
}

#[tokio::test(start_paused = true)]
async fn the_longest_text_that_had_a_card_keeps_it_whole_to_the_end() {
    let most = "9223372036854.775807";
    let r = rig_with("longest", &[(desk::MONTH_COST, Some(most))]);
    r.discord.refuses.store(true, Ordering::SeqCst);
    r.sql(
        "INSERT INTO sqlite_sequence (name, seq)
             SELECT 'job', 0 WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'job');
         UPDATE sqlite_sequence SET seq = 9223372036854775806 WHERE name = 'job';",
    );
    let text = "あ".repeat(1545);
    r.hand_over(&text).await;
    let limit = with(ERROR, "/job/reason", json!("provider_limit"));
    r.shows(&not_final(&limit)).await;
    // In the plain form a message has 2,000 units; the stand-in holds each edit to it here.
    let last = r.cards().pop().unwrap();
    assert!(!last.laid && last.text.contains(&text));
    assert!(last.text.contains("#9223372036854775807"));
    assert!(last.text.ends_with(COST_OPEN), "{}", last.text);
    assert!(last.text.encode_utf16().count() <= 2000);
}
