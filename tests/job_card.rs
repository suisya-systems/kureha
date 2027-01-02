//! kureha#319: a DM that begins with `調べて：` becomes one card, and a press on it hands exactly the
//! text it shows to the outside program ("the desk"), once, or says why not.
//!
//! Driven through `Bot::handle`, `Bot::look_up_loop` and the record, with stand-ins for Discord and the
//! model. The desk is a shell script that prints what `tests/fixtures/desk/` holds. Every text is made
//! up; no case needs a port. A write that fails is a trigger in the database.

use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::bot::desk::{self, Caller, Limits, Settings};
use kureha::bot::job::Jobs;
use kureha::bot::no_model::Why;
use kureha::bot::pin;
use kureha::bot::request::{NotStarted, Receiver, Waiting, Words};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing, text,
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
use tokio::task::JoinHandle;

const WHO: &str = include_str!("fixtures/desk/who.json");
const WAITING: &str = include_str!("fixtures/desk/ask-waiting.json");
const REFUSED_DESK: &str = include_str!("fixtures/desk/ask-refused-desk.json");
const REFUSED_LIMIT: &str = include_str!("fixtures/desk/ask-refused-limit.json");
const REFUSED_BUSY: &str = include_str!("fixtures/desk/ask-refused-busy.json");
const REFUSED_KEY: &str = include_str!("fixtures/desk/ask-refused-key.json");
const NONE: &str = include_str!("fixtures/desk/show-none.json");
const DONE: &str = include_str!("fixtures/desk/show-done.json");
const CANCEL_NONE: &str = include_str!("fixtures/desk/cancel-none.json");
const CANCEL_WAITING: &str = include_str!("fixtures/desk/cancel-waiting.json");

/// The desk and the folder of the captures.
const D: &str = "0123456789abcdef0123456789abcdef";
const F: &str = "/home/example/.local/share/shirabe";
const OTHER_D: &str = "fedcba9876543210fedcba9876543210";
const OTHER_F: &str = "/home/example/elsewhere";

const PERSON: u64 = 1;
const DM: u64 = 1001;
const ASK: &str = "灯台の高さは来年から何で測るか";
const TAKE: &str = "この内容で渡す";
const NO: &str = "やめる";

const OPEN: &str = "🟡 まだ渡していません";
const CALLING: &str = "🟠 渡しています";
const TAKEN: &str = "🟢 渡しました";
const UNKNOWN: &str = "❓ 届いたか確かめています";
const NOT_TAKEN: &str = "↩️ 届いていませんでした。もう一度頼むときは、同じ文を送ってください。";
const MISSING: &str = "⚪ 中止しました ・ 届いていましたが、確かめられなかったので中止しました。文は外に渡っています。";
const DISMISSED: &str = "⚪ やめました ・ 何も渡していません。";

const OLD: &str = "このボタンはもう使えません。いちばん新しいカードのボタンを押してください。";
const ALREADY: &str = "この調べものは、もう押されています。いまの状態はカードにあります。";
const NO_MORE: &str = "この調べものは、もうやめてあります。何も渡していません。";
const UNREAD: &str =
    "記録を読めないため、この調べものの状態を確かめられません。このボタンの操作はしていません。";
const NOT_DISMISSED: &str =
    "記録に書けなかったため、やめられませんでした。もう一度押してください。";
const NO_WAY_BACK: &str = "渡していません。ただし、記録に書けなかったか、記録を読めないため、カードのボタンが戻らないことがあります。そのときは、カードが「届いていませんでした」に変わってから、同じ文をもう一度送ってください。";
const STOPPED: &str = "停止したので、カードを作っていません。頼むときは、もう一度送ってください。";
const CLOSED: &str = "停止中 ・ ゲートは閉じています";
const WHY_STOP: &str = "停止したためです。再開したあとで押せば渡せます。";
const WHY_RECORD: &str = "記録に書けませんでした。もう一度押してください。";
const TOO_LARGE: &str = "- 今月の合計が大きすぎて計算できないため、いまは渡せません。";

const REST: &str = "調べものは始まっていません。文は調べもの係のプログラムに届いたかもしれませんが、係は受け付けず、残していません。";

/// The whole card of a job with [`limits`], its first line `state`; `more` stands at its end.
fn card(id: i64, state: &str, text: &str, more: &[&str]) -> String {
    card_with(id, state, text, ("20", "1.00 USD", "24"), more)
}

fn card_with(
    id: i64,
    state: &str,
    text: &str,
    (minutes, cost, hours): (&str, &str, &str),
    more: &[&str],
) -> String {
    let mut all = format!(
        "{state}\n**調べもの #{id}**\n**渡す文（これがすべてです）**\n```\n{text}\n```\n\
         - 上限の目安：{minutes}分、{cost}（設定した値）。質問が来ても、いまは答えられず、{hours}時間で終わります。\n\
         - 渡した文は、外の調べもの係、そのモデル提供元、検索先に届き、取り戻せません。検索先のサイトに文の一部が伝わることもあります。\n\
         - メールの文や人の名前が入っていないか見てください。"
    );
    for line in more {
        all = format!("{all}\n{line}");
    }
    all
}

/// The line of a press at 14:05 that handed nothing over.
fn pressed(why: &str) -> String {
    format!("- 12/26 14:05 に押されましたが、渡していません：{why}")
}

fn full(sum: &str, month: &str) -> String {
    format!(
        "- 今月の残りに、この調べものの上限が入らないため、いまは渡せません。今月の合計は {sum}、設定した月の上限は {month} です（費用が決まっていない調べものは、少なくとも上限の額で数えます）。"
    )
}

/// `answer` with the value at `path` (a JSON pointer) changed.
fn with(answer: &str, path: &str, value: Value) -> String {
    let mut all: Value = serde_json::from_str(answer).unwrap();
    *all.pointer_mut(path).unwrap() = value;
    all.to_string()
}

// ---- the stand-ins

#[derive(Debug, Clone, PartialEq, Eq)]
struct Shown {
    laid: bool,
    text: String,
    /// Label, id and style.
    buttons: Vec<(String, String, u64)>,
}

impl Shown {
    fn labels(&self) -> Vec<&str> {
        self.buttons.iter().map(|b| b.0.as_str()).collect()
    }

    fn id(&self, label: &str) -> String {
        let found = self.buttons.iter().find(|b| b.0 == label);
        found.unwrap_or_else(|| panic!("{self:#?}")).1.clone()
    }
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

/// What becomes of the next send or edit of a card.
enum Fate {
    /// It is taken, and the answer is an error.
    Lost,
    /// It is not taken, and the answer is an error.
    Fails,
    /// The layout is refused.
    Refused,
    /// No answer comes; an edit arrives when [`StandIn::arrive`] is called.
    Silent,
}

#[derive(Default)]
struct StandIn {
    /// Every message, as it is now; its id is its place from 1.
    messages: Mutex<Vec<Shown>>,
    ever: Mutex<Vec<String>>,
    replies: Mutex<Vec<String>>,
    sends: Mutex<VecDeque<Fate>>,
    edits: Mutex<VecDeque<Fate>>,
    /// How many edits were asked for.
    edited: AtomicUsize,
    /// Edits on their way.
    late: Mutex<Vec<(u64, Shown)>>,
    /// Layouts with a code block are refused.
    refuses: AtomicBool,
    no_ack: AtomicBool,
}

fn is_card(msg: &Shown) -> bool {
    msg.text.contains("**調べもの #")
}

impl StandIn {
    fn measure(&self, msg: &Shown) {
        let units = msg.text.encode_utf16().count();
        assert!(units <= if msg.laid { 4000 } else { 2000 }, "{units} units");
        self.ever.lock().unwrap().push(msg.text.clone());
    }

    async fn take(&self, channel: u64, msg: Shown) -> Result<Option<u64>, LaidError> {
        assert_eq!(channel, DM);
        self.measure(&msg);
        let next = || self.sends.lock().unwrap().pop_front();
        let fate = is_card(&msg).then(next).flatten();
        if msg.laid && self.refuses.load(Ordering::SeqCst) && msg.text.contains("```") {
            return Err(LaidError::Refused("400".to_string()));
        }
        let error = || LaidError::Failed("no answer".to_string());
        match fate {
            Some(Fate::Refused) => return Err(LaidError::Refused("400".to_string())),
            Some(Fate::Fails) => return Err(error()),
            Some(Fate::Silent) => std::future::pending().await,
            Some(Fate::Lost) | None => {}
        }
        let mut messages = self.messages.lock().unwrap();
        messages.push(msg);
        match fate {
            Some(_) => Err(error()),
            None => Ok(Some(messages.len() as u64)),
        }
    }

    async fn change(&self, id: u64, msg: Shown) -> Result<(), LaidError> {
        self.measure(&msg);
        self.edited.fetch_add(1, Ordering::SeqCst);
        let fate = self.edits.lock().unwrap().pop_front();
        let error = || Err(LaidError::Failed("no answer".to_string()));
        match fate {
            None => {
                self.put(id, msg);
                Ok(())
            }
            Some(Fate::Lost) => {
                self.put(id, msg);
                error()
            }
            Some(Fate::Fails) => error(),
            Some(Fate::Refused) => Err(LaidError::Refused("400".to_string())),
            Some(Fate::Silent) => {
                self.late.lock().unwrap().push((id, msg));
                std::future::pending().await
            }
        }
    }

    fn put(&self, id: u64, msg: Shown) {
        let there = &mut self.messages.lock().unwrap()[id as usize - 1];
        assert_eq!(there.laid, msg.laid, "Discord never changes how it is made");
        *there = msg;
    }

    /// The edits on their way arrive.
    fn arrive(&self) {
        for (id, msg) in std::mem::take(&mut *self.late.lock().unwrap()) {
            self.put(id, msg);
        }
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
        let changed = self.change(id, plain(msg)).await;
        changed.map_err(|e| e.to_string())
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(|_| ())
    }
    async fn send_laid_note(&self, channel: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        self.take(channel, shown(&msg.components)).await
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.change(id, shown(&msg.components)).await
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

struct Wall(Arc<Mutex<Timestamp>>);

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

/// Another receiver, with a word of its own. It is never pressed here.
struct Bench;

impl Receiver for Bench {
    fn words(&self) -> Words {
        Words {
            word: "Bench".to_string(),
            name: "机".to_string(),
            then: "机 の係が読みます。".to_string(),
            care: "名前が入っていないか見てください。".to_string(),
        }
    }
    fn start(
        &self,
        _: &str,
        _: &str,
        _: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted> {
        Err(NotStarted::Stopped)
    }
}

// ---- the rig

fn limits() -> Limits {
    Limits {
        job_minutes: 20,
        job_cost_micros: 1_000_000,
        wait_hours: 24,
        month_cost_micros: 30_000_000,
        currency: "USD".to_string(),
        stop_work_minutes: 30,
        stop_hours: 26,
    }
}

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
        // A command still held would wait for ever.
        self.release();
    }
}

/// Writes the desk's command: it notes each verb, its arguments and its stdin, and prints the answer it
/// has for the verb; without one it fails. One that is held takes its answer first and prints it once
/// it is let go.
fn install(root: &Path) {
    let dir = root.join("desk");
    std::fs::create_dir_all(&dir).unwrap();
    let text = format!(
        "#!/bin/sh\ncd '{}' || exit 9\necho \"$1\" >> runs\n\
         printf '%s\\0' \"$@\" > \"args-$1\"\ncat > \"stdin-$1\"\n\
         cp \"$1\" now.$$ 2>/dev/null || exit 1\n\
         if mv \"hold-$1\" held.$$ 2>/dev/null; then\n\
         while [ -f held.$$ ]; do sleep 0.02; done\nfi\ncat now.$$\n",
        dir.display()
    );
    // Written under another name: no other test's child holds the command open for writing.
    let command = dir.join("desk");
    std::fs::write(dir.join("new"), text).unwrap();
    let mode = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(dir.join("new"), mode).unwrap();
    std::fs::rename(dir.join("new"), command).unwrap();
}

fn rig(name: &str) -> Rig {
    rig_with(name, |command| Settings::On {
        command: vec![command.to_string()],
        limits: limits(),
    })
}

fn rig_with(name: &str, settings: impl FnOnce(&str) -> Settings) -> Rig {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("job-card-{name}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    install(&root);
    for (verb, answer) in [
        ("who", WHO),
        ("ask", WAITING),
        ("show", DONE),
        ("cancel", CANCEL_WAITING),
    ] {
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
    start(root, now, Arc::default(), settings(&command))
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

/// Lets `secs` of the paused clock pass; the blocking pool gets a real moment at each. Not for while a
/// command is held: the clock stands as long as something runs on that pool.
async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2))).await;
    }
}

/// Waits for what another task or process does, with the clock standing; the count is a hang
/// watchdog.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..12_000 {
        if done() {
            return;
        }
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(5))).await;
    }
    panic!("never: {what}");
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

    fn command(&self) -> String {
        self.root.join("desk/desk").display().to_string()
    }

    fn on(&self, limits: Limits) -> Settings {
        let command = vec![self.command()];
        Settings::On { command, limits }
    }

    async fn say(&self, text: &str) {
        self.bot.handle(dm(text)).await.unwrap();
        settle(2).await;
    }

    /// Asks for [`ASK`] and gives the card.
    async fn offered(&self) -> Shown {
        self.say(&format!("調べて：{ASK}")).await;
        self.last_card()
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

    fn cards(&self) -> Vec<Shown> {
        self.messages().into_iter().filter(is_card).collect()
    }

    fn last_card(&self) -> Shown {
        self.cards().pop().expect("no card")
    }

    // ---- the desk ----

    fn answers(&self, verb: &str, answer: &str) {
        std::fs::write(self.root.join("desk").join(verb), answer).unwrap();
    }

    /// From here on the command fails at `verb`.
    fn fails(&self, verb: &str) {
        std::fs::remove_file(self.root.join("desk").join(verb)).unwrap();
    }

    fn hold(&self, verb: &str) {
        let name = format!("hold-{verb}");
        std::fs::write(self.root.join("desk").join(name), "").unwrap();
    }

    fn held(&self) -> Vec<PathBuf> {
        let all = std::fs::read_dir(self.root.join("desk")).unwrap();
        all.map(|e| e.unwrap().path())
            .filter(|p| p.file_stem().is_some_and(|s| s == "held"))
            .collect()
    }

    async fn wait_held(&self, n: usize) {
        until("a command is held", || self.held().len() == n).await;
    }

    fn release(&self) {
        for held in self.held() {
            let _ = std::fs::remove_file(held);
        }
    }

    fn runs(&self, verb: &str) -> usize {
        let runs = std::fs::read_to_string(self.root.join("desk/runs")).unwrap_or_default();
        runs.lines().filter(|l| *l == verb).count()
    }

    fn args(&self) -> String {
        let all = std::fs::read_to_string(self.root.join("desk/args-ask")).unwrap();
        all.trim_end_matches('\0').replace('\0', " ")
    }

    fn stdin(&self) -> String {
        std::fs::read_to_string(self.root.join("desk/stdin-ask")).unwrap()
    }

    // ---- the record ----

    fn db(&self) -> Connection {
        store::open(&self.root.join("kureha.db")).unwrap()
    }

    fn sql(&self, sql: &str) {
        self.db().execute_batch(sql).unwrap();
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

    fn column(&self, sql: &str) -> Vec<String> {
        let db = self.db();
        let mut stmt = db.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn states(&self) -> Vec<String> {
        self.column("SELECT state FROM job ORDER BY id")
    }

    /// The one card still waits, and nothing was handed over.
    fn nothing_went(&self) {
        assert_eq!(self.runs("ask"), 0);
        assert_eq!(self.states(), ["offered"]);
    }

    /// An ended job of this month that cost `micros`; its row alone, with no card.
    fn spent(&self, micros: i64, currency: &str) -> i64 {
        self.old("done", micros, currency)
    }

    fn old(&self, state: &str, micros: i64, currency: &str) -> i64 {
        let db = self.db();
        db.execute(
            "INSERT INTO job (account, key, request, state, made_at, minutes, cost_limit_micros,
                 currency, wait_hours, stop_work_minutes, stop_hours, desk, folder, command,
                 called_at, wait_from, taken, worked_seconds, cost_micros, cost_final, ended_at,
                 asked_no)
             VALUES (1, lower(hex(randomblob(16))), 'old', ?1, ?2, 7, 1000000, ?3, 5, 11, 13, ?4, ?5,
                 ?6, ?2, ?2, 1, 0, ?7, 1, ?2, 0)",
            params![
                state,
                "2026-12-10T00:00:00Z",
                currency,
                D,
                F,
                json!([self.command()]).to_string(),
                micros
            ],
        )
        .unwrap();
        db.last_insert_rowid()
    }

    fn no_longer(&self, id: i64) {
        self.sql(&format!("DELETE FROM job WHERE id = {id};"));
    }

    /// `seconds` later, one look of the thread that follows the jobs.
    async fn pass(&self, seconds: i64) {
        *self.now.lock().unwrap() += SignedDuration::from_secs(seconds);
        let jobs = self.jobs.clone();
        let look = move || {
            for thread in jobs.pass().unwrap() {
                thread.join().unwrap();
            }
        };
        tokio::task::spawn_blocking(look).await.unwrap();
    }
}

/// Where the record holds `words`: every column of every table.
fn holding(rig: &Rig, words: &str) -> Vec<String> {
    let conn = rig.db();
    let mut found = Vec::new();
    for table in rig.column("SELECT name FROM sqlite_master WHERE type = 'table'") {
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

// ---- the word

#[tokio::test(start_paused = true)]
async fn the_word_makes_one_card_and_one_press_hands_exactly_its_text_over() {
    let r = rig("press");
    let offered = r.offered().await;
    assert_eq!(offered.text, card(1, OPEN, ASK, &[]));
    let looks: Vec<(&str, u64)> = offered.buttons.iter().map(|b| (&*b.0, b.2)).collect();
    assert_eq!(looks, [(TAKE, 3), (NO, 2)], "green and grey");
    settle(90).await;
    assert_eq!(r.messages().len(), 1);
    assert_eq!(r.runs("ask"), 0, "nothing without a press");

    r.hold("ask");
    let task = r.bot.handle(press(&offered.id(TAKE)));
    r.wait_held(1).await;
    until("the card follows", || {
        r.last_card().text == card(1, CALLING, ASK, &[])
    })
    .await;
    assert_eq!(r.last_card().labels(), ["中止"]);
    r.release();
    task.await.unwrap();
    settle(2).await;
    assert_eq!(r.last_card().text, card(1, TAKEN, ASK, &[]));
    assert_eq!(r.press(&offered.id(TAKE)).await.as_deref(), Some(ALREADY));
    assert_eq!(r.press(&offered.id(NO)).await.as_deref(), Some(ALREADY));
    assert_eq!((r.runs("ask"), r.stdin()), (1, ASK.to_string()));
    assert_eq!(r.messages().len(), 1);
    assert_eq!(r.states(), ["open"]);

    // The text is in the row alone; no model saw it, and makiba is not named.
    assert_eq!(holding(&r, ASK), ["job.request"]);
    let key = r.column("SELECT key FROM job").pop().unwrap();
    let log = r.log.0.lock().unwrap().join("\n");
    let ever = r.discord.ever.lock().unwrap().join("\n");
    assert!(!log.contains(ASK) && !log.contains(&key), "{log}");
    assert!(!ever.contains(&key) && !ever.contains("makiba"), "{ever}");
    assert_eq!(*r.model.0.lock().unwrap(), Vec::<String>::new());
    assert_eq!(
        r.column("SELECT CAST(count(*) AS TEXT) FROM utterance"),
        ["0"]
    );
}

#[tokio::test(start_paused = true)]
async fn what_counts_as_the_word_and_what_stays_ordinary_talk() {
    let r = rig("word");
    r.bot.set_receiver(Some(Arc::new(Bench)));
    let texts = [
        ("調べて：塔の高さ", "塔の高さ"),
        ("調べて: 塔の高さ \n", "塔の高さ"),
        (
            "\n 調べて：\n一行目\n\n\n四行目  二つの空白",
            "一行目\n\n\n四行目  二つの空白",
        ),
        ("調べて\n塔の高さ\n幅も", "塔の高さ\n幅も"),
        ("調べて：停止", "停止"),
        (
            "調べて：# 見出し **太字** `code` ``two`` [a](https://example.com) <@1> @everyone",
            "# 見出し **太字** `code` ``two`` [a](https://example.com) <@1> @everyone",
        ),
        ("調べて：123456 は番号", "123456 は番号"),
        ("調べて：Bench：机の幅", "Bench：机の幅"),
        // It would be a reminder without the word.
        (
            "調べて：明日の9:00に、振り込みのこと言って",
            "明日の9:00に、振り込みのこと言って",
        ),
    ];
    for (n, (said, text)) in texts.iter().enumerate() {
        r.say(said).await;
        assert_eq!(
            r.last_card().text,
            card(n as i64 + 1, OPEN, text, &[]),
            "{said}"
        );
    }
    assert!(r.bot.children().is_open());
    assert_eq!(
        r.column("SELECT request FROM job ORDER BY id"),
        texts.map(|t| t.1)
    );
    for table in ["reminder", "request", "utterance"] {
        let rows = r.column(&format!("SELECT CAST(count(*) AS TEXT) FROM {table}"));
        assert_eq!(rows, ["0"], "{table}");
    }

    for said in [
        "調べてくれてありがとう",
        "塔を調べて",
        "至急 調べて：塔",
        "調べて 塔の高さ",
        "塔\n調べて：高さ",
    ] {
        r.say(said).await;
        assert_eq!(r.last().text, "an answer", "{said}");
    }
    assert_eq!(r.model.0.lock().unwrap().len(), 5);
    // Another receiver's word is its own, whatever follows it.
    r.say("Bench：調べて：塔").await;
    assert_eq!(
        r.column("SELECT CAST(count(*) AS TEXT) FROM request"),
        ["1"]
    );
    assert_eq!(r.states().len(), texts.len());
}

#[tokio::test(start_paused = true)]
async fn the_card_shows_the_four_values_of_its_settings() {
    let r = rig("values");
    r.offered().await;
    let changed = |change: fn(&mut Limits)| {
        let mut limits = limits();
        change(&mut limits);
        limits
    };
    let mut r = r;
    for (id, (limits, values)) in [
        (changed(|l| l.job_minutes = 21), ("21", "1.00 USD", "24")),
        (
            changed(|l| l.job_cost_micros = 1_250_000),
            ("20", "1.25 USD", "24"),
        ),
        (changed(|l| l.wait_hours = 25), ("20", "1.00 USD", "25")),
        (
            changed(|l| l.currency = "EUR".to_string()),
            ("20", "1.00 EUR", "24"),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let settings = r.on(limits);
        r = r.restart(settings).await;
        if values.1.ends_with("EUR") {
            r.answers("who", &with(WHO, "/most/currency", json!("EUR")));
        }
        let shown = r.offered().await;
        assert_eq!(shown.text, card_with(id as i64 + 2, OPEN, ASK, values, &[]));
    }
    // The card's own words hold no number.
    let table = text::table().iter();
    let replies = ["look_up_pin", "look_up_too_long"];
    let own: Vec<_> = table
        .filter(|e| e.name.starts_with("look_up_") && !replies.contains(&e.name))
        .collect();
    assert!(own.len() > 20);
    for e in own {
        assert!(!e.ja.chars().any(|c| c.is_ascii_digit()), "{}", e.ja);
    }
}

#[tokio::test(start_paused = true)]
async fn a_card_keeps_its_values_when_the_settings_change() {
    let r = rig("keeps");
    let text = "一行目 \"引用\" $HOME `x`\n二行目";
    r.say(&format!("調べて：{text}")).await;
    let take = r.last_card().id(TAKE);
    let other = Limits {
        job_minutes: 9,
        job_cost_micros: 2_000_000,
        wait_hours: 9,
        ..limits()
    };
    let settings = r.on(other);
    let r = r.restart(settings).await;
    assert_eq!(r.messages().len(), 1, "nothing is sent again");
    assert_eq!(r.press(&take).await, None);
    let key = r.column("SELECT key FROM job").pop().unwrap();
    let want = format!(
        "ask --desk {D} --folder {F} --key {key} \
         --minutes 20 --cost 1.00 --currency USD --wait-hours 24"
    );
    assert_eq!(r.args(), want);
    assert_eq!(r.stdin(), text);
    assert_eq!(r.last_card().text, card(1, TAKEN, text, &[]));
}

// ---- while look-ups are off

#[tokio::test(start_paused = true)]
async fn a_wrong_setting_is_named_and_the_card_works_after_the_repair() {
    type Changed = &'static [(&'static str, Option<&'static str>)];
    let wrong: [(Changed, &str); 8] = [
        (
            &[(desk::COMMAND, Some("made-up"))],
            "KUREHA_DESK が読めません",
        ),
        (
            &[(desk::JOB_MINUTES, None)],
            "KUREHA_DESK_JOB_MINUTES がありません",
        ),
        (
            &[(desk::JOB_MINUTES, Some("0"))],
            "KUREHA_DESK_JOB_MINUTES がゼロです",
        ),
        (
            &[(desk::JOB_COST, Some("-1"))],
            "KUREHA_DESK_JOB_COST が負の数です",
        ),
        (
            &[(desk::WAIT_HOURS, Some("made-up"))],
            "KUREHA_DESK_WAIT_HOURS が読めません",
        ),
        (
            &[(desk::MONTH_COST, Some("99999999999999999999"))],
            "KUREHA_DESK_MONTH_COST が大きすぎて計算できません",
        ),
        (
            &[(desk::STOP_WORK_MINUTES, Some("20"))],
            "KUREHA_DESK_STOP_WORK_MINUTES が KUREHA_DESK_JOB_MINUTES より長くありません（いまは 20 分と 20 分）",
        ),
        (
            &[(desk::CURRENCY, Some("usd")), (desk::STOP_HOURS, None)],
            "KUREHA_DESK_CURRENCY が読めません",
        ),
    ];
    let r = rig("wrong");
    let mut r = r;
    for (n, (changed, cause)) in wrong.into_iter().enumerate() {
        let id = n as i64 * 2 + 1;
        let first = r.offered().await;
        let second = r.offered().await;
        let settings = read(&r.command(), changed);
        r = r.restart(settings.clone()).await;
        let Settings::Off { causes, .. } = &settings else {
            panic!("{settings:?}");
        };
        let causes = desk::told(causes, true);
        assert!(causes.starts_with(cause), "{causes}");

        r.say("調べて：別の塔").await;
        let words = format!(
            "調べものは、いま使えません。{causes}。直して kureha を起動し直してから、もう一度送ってください。この文は、どこにも渡さず、記録もしていません。"
        );
        assert_eq!(r.last().text, words);
        assert_eq!(holding(&r, "別の塔"), Vec::<String>::new());
        assert_eq!(*r.model.0.lock().unwrap(), Vec::<String>::new());

        let words = format!(
            "まだ渡していません。調べものは、いま使えません。{causes}。直して kureha を起動し直せば、このカードのボタンで渡せます。"
        );
        let whos = r.runs("who");
        assert_eq!(r.press(&first.id(TAKE)).await, Some(words));
        assert_eq!(r.runs("who"), whos, "the desk is not asked");
        let cards = r.cards();
        assert_eq!(cards[n * 2], first, "the card stays as it is");
        assert_eq!(r.press(&second.id(NO)).await, None);
        assert_eq!(r.cards()[n * 2 + 1].text, card(id + 1, DISMISSED, ASK, &[]));

        let settings = read(&r.command(), &[]);
        r = r.restart(settings).await;
        assert_eq!(r.press(&first.id(TAKE)).await, None);
        assert_eq!(r.runs("ask"), n + 1);
        assert_eq!(r.press(&second.id(TAKE)).await.as_deref(), Some(NO_MORE));
        // The place is free for the next.
        r.pass(31).await;
        assert_eq!(r.states()[n * 2..], ["done", "dismissed"]);
    }
}

#[tokio::test(start_paused = true)]
async fn with_no_desk_set_the_word_is_talk_and_a_card_says_that_look_ups_are_off() {
    let r = rig("unset");
    let first = r.offered().await;
    let second = r.offered().await;
    let r = r.restart(Settings::Unset).await;
    r.say("調べて：別の塔").await;
    assert_eq!(r.last().text, "an answer");
    assert_eq!(r.model.0.lock().unwrap().len(), 1);
    assert_eq!(
        r.press(&first.id(TAKE)).await.as_deref(),
        Some(
            "まだ渡していません。調べものは切られています（KUREHA_DESK がありません）。設定して kureha を起動し直せば、このカードのボタンで渡せます。"
        )
    );
    assert_eq!(r.press(&second.id(NO)).await, None);
    assert_eq!(r.cards()[1].text, card(2, DISMISSED, ASK, &[]));
    let settings = r.on(limits());
    let r = r.restart(settings).await;
    assert_eq!(r.press(&second.id(TAKE)).await.as_deref(), Some(NO_MORE));
    assert_eq!(r.press(&first.id(TAKE)).await, None);
    assert_eq!((r.runs("ask"), r.states().len()), (1, 2));
}

#[tokio::test(start_paused = true)]
async fn a_run_with_no_model_makes_no_card_and_hands_nothing_over() {
    let r = rig("no-model");
    let offered = r.offered().await;
    r.bot.children().set_no_model(Why::NotThere);
    let found = "KUREHA_DESK_DIR に書いた場所に、フォルダがありません。そこに調べもの係のフォルダを作るか、KUREHA_DESK_DIR を正しいパスに直してください。直して kureha を起動し直";
    r.say("調べて：別の塔").await;
    let words = format!(
        "調べものは、いま使えません。{found}してから、もう一度送ってください。この文は、どこにも渡さず、記録もしていません。"
    );
    assert_eq!(r.last().text, words);
    let words = format!("まだ渡していません。{found}せば、このカードのボタンで渡せます。");
    assert_eq!(r.press(&offered.id(TAKE)).await, Some(words));
    assert_eq!((r.runs("who"), r.runs("ask")), (1, 0));
    assert_eq!(r.last_card(), offered);
    assert_eq!(r.press(&offered.id(NO)).await, None);
    assert_eq!(r.states(), ["dismissed"]);
}

// ---- the desk's ceilings, the month, another desk

#[tokio::test(start_paused = true)]
async fn a_limit_above_the_desks_ceiling_is_named_before_the_card_and_at_the_press() {
    let r = rig("ceilings");
    let offered = r.offered().await;
    for (path, value, before, at_the_press) in [
        (
            "/most/minutes",
            json!(15),
            "- 時間：KUREHA_DESK_JOB_MINUTES は 20分、係の上限は 15分",
            "時間の上限（20分）が、調べもの係の上限（15分）を超えています。",
        ),
        (
            "/most/cost",
            json!("0.50"),
            "- 費用：KUREHA_DESK_JOB_COST は 1.00 USD、係の上限は 0.50 USD",
            "費用の上限（1.00 USD）が、調べもの係の上限（0.50 USD）を超えています。",
        ),
        (
            "/most/wait_hours",
            json!(12),
            "- 答えを待つ時間：KUREHA_DESK_WAIT_HOURS は 24時間、係の上限は 12時間",
            "答えを待つ時間の上限（24時間）が、調べもの係の上限（12時間）を超えています。",
        ),
        (
            "/most/currency",
            json!("EUR"),
            "- 通貨：KUREHA_DESK_CURRENCY は USD、係の通貨は EUR",
            "通貨が、調べもの係の通貨（EUR）と違います。",
        ),
    ] {
        r.answers("who", &with(WHO, path, value));
        let above =
            "設定が調べもの係の上限を超えているため、カードを作っていません。何も渡していません。";
        r.say("調べて：別の塔").await;
        assert_eq!(r.last().text, format!("{above}\n{before}"));
        assert_eq!(r.press(&offered.id(TAKE)).await, None);
        let line = pressed(at_the_press);
        assert_eq!(r.last_card().text, card(1, OPEN, ASK, &[&line]));
        assert_eq!(r.last_card().labels(), [TAKE, NO]);
    }
    // More than one at once; with another currency nothing is said of the cost.
    let all = with(WHO, "/most/minutes", json!(15));
    let all = with(&all, "/most/cost", json!("0.50"));
    r.answers("who", &all);
    r.say("調べて：別の塔").await;
    let last = r.last().text;
    assert!(last.contains("- 時間：") && last.contains("- 費用："));
    r.answers("who", &with(&all, "/most/currency", json!("EUR")));
    r.say("調べて：別の塔").await;
    let last = r.last().text;
    assert!(last.contains("- 時間：") && last.contains("- 通貨：") && !last.contains("- 費用："));

    // Exactly at the ceilings it goes.
    let all = with(WHO, "/most/minutes", json!(20));
    let all = with(&all, "/most/cost", json!("1.00"));
    r.answers("who", &with(&all, "/most/wait_hours", json!(24)));
    assert_eq!((r.states().len(), r.runs("ask")), (1, 0));
    assert_eq!(r.press(&offered.id(TAKE)).await, None);
    assert_eq!(r.states(), ["open"]);
}

#[tokio::test(start_paused = true)]
async fn a_month_without_room_takes_the_button_away_until_there_is_room() {
    let r = rig("month");
    let offered = r.offered().await;
    // It cost more than its own limit, and counts with that.
    let old = r.spent(29_500_000, "USD");
    // The press comes before the card has changed.
    assert_eq!(r.press(&offered.id(TAKE)).await, None);
    assert_eq!((r.states()[0].as_str(), r.runs("ask")), ("offered", 0));
    let (month, line) = (
        full("29.50 USD", "30.00 USD"),
        pressed("今月の残りに、上限が入りません。"),
    );
    assert_eq!(r.last_card().text, card(1, OPEN, ASK, &[&month, &line]));
    assert_eq!(r.last_card().labels(), [NO]);
    r.no_longer(old);
    settle(WAKE).await;
    assert_eq!(r.last_card().labels(), [TAKE, NO]);
    assert_eq!(r.last_card().text, card(1, OPEN, ASK, &[&line]));

    // The month is lowered by a setting.
    let r_limits = Limits {
        month_cost_micros: 1_250_000,
        ..limits()
    };
    let small = r.spent(250_001, "USD");
    let settings = r.on(r_limits);
    let r = r.restart(settings).await;
    let month = full("0.250001 USD", "1.25 USD");
    assert_eq!(r.last_card().text, card(1, OPEN, ASK, &[&month, &line]));
    // Exactly the rest of the month is room enough.
    r.no_longer(small);
    r.spent(250_000, "USD");
    settle(WAKE).await;
    assert_eq!(r.press(&r.last_card().id(TAKE)).await, None);
    assert_eq!(r.states()[0], "open");
}

#[tokio::test(start_paused = true)]
async fn a_months_sum_too_large_to_reckon_with_shows_no_amount() {
    let r = rig("too-large");
    let offered = r.offered().await;
    let old = [i64::MAX, i64::MAX].map(|n| r.spent(n, "USD"));
    assert_eq!(r.press(&offered.id(TAKE)).await, None);
    let line = pressed("今月の合計が大きすぎて計算できません。");
    assert_eq!(r.last_card().text, card(1, OPEN, ASK, &[TOO_LARGE, &line]));
    assert_eq!(r.last_card().labels(), [NO]);
    for id in old {
        r.no_longer(id);
    }
    settle(WAKE).await;
    assert_eq!(r.press(&r.last_card().id(TAKE)).await, None);
    assert_eq!(r.states(), ["open"]);
}

#[tokio::test(start_paused = true)]
async fn a_card_in_another_currency_is_measured_against_no_amount() {
    let r = rig("currency");
    r.offered().await;
    let settings = r.on(Limits {
        currency: "EUR".to_string(),
        job_cost_micros: 100_000,
        month_cost_micros: 500_000,
        ..limits()
    });
    let r = r.restart(settings).await;
    settle(WAKE).await;
    assert_eq!(r.last_card().text, card(1, OPEN, ASK, &[]));
    assert_eq!(r.last_card().labels(), [TAKE, NO]);
    assert_eq!(r.press(&r.last_card().id(TAKE)).await, None);
    let line = pressed(
        "設定した通貨が EUR に変わっています。頼むときは、同じ文をもう一度送ってください。",
    );
    assert_eq!(r.last_card().text, card(1, OPEN, ASK, &[&line]));
    assert_eq!(r.runs("ask"), 0);
}

#[tokio::test(start_paused = true)]
async fn another_desk_another_folder_and_a_busy_one_get_nothing() {
    let r = rig("others");
    let offered = r.offered().await;
    let take = offered.id(TAKE);
    let moved = with(WHO, "/folder", json!(OTHER_F));
    let other = with(WHO, "/desk", json!(OTHER_D));
    for (who, why) in [
        (
            other.as_str(),
            "調べもの係が、カードを作ったときと別のものです。頼むときは、同じ文をもう一度送ってください。",
        ),
        (
            &moved,
            "調べもの係が、カードを作ったときと別の場所にあります。頼むときは、同じ文をもう一度送ってください。",
        ),
        ("", "調べもの係が答えないか、答えを読めません。"),
    ] {
        r.answers("who", who);
        assert_eq!(r.press(&take).await, None);
        assert_eq!(r.last_card().text, card(1, OPEN, ASK, &[&pressed(why)]));
    }
    r.say("調べて：別の塔").await;
    assert_eq!(
        r.last().text,
        "調べもの係が答えないか、答えを読めないため、カードを作っていません。何も渡していません。"
    );
    r.answers("who", WHO);

    let open = r.old("open", 0, "USD");
    assert_eq!(r.press(&take).await, None);
    let line = pressed("ほかの調べものが動いています。終わってから押してください。");
    assert_eq!(r.last_card().text, card(1, OPEN, ASK, &[&line]));
    r.no_longer(open);

    r.sql("DELETE FROM desk_folder;");
    assert_eq!(r.press(&take).await, None);
    let line = pressed(
        "調べもの係のフォルダを、モデルから守っていません。KUREHA_DESK_DIR を直して、kureha を起動し直してください。",
    );
    assert_eq!(r.last_card().text, card(1, OPEN, ASK, &[&line]));
    assert_eq!((r.runs("ask"), r.states().len()), (0, 1));
}

#[tokio::test(start_paused = true)]
async fn a_refusal_after_the_start_never_says_that_the_text_stayed_here() {
    let r = rig("refused");
    let again = "もう一度頼むときは、同じ文を送ってください。";
    for (n, (answer, why)) in [
        // The desk moved, or its currency changed, between `who` and `ask`.
        (
            with(REFUSED_DESK, "/folder", json!(OTHER_F)),
            format!("調べもの係が、カードを作ったときと別のものか、別の場所に移っています。{REST} {again}"),
        ),
        (
            REFUSED_LIMIT.to_string(),
            format!("上限が調べもの係の上限を超えているか、通貨が係のものと違います。{REST} {again}"),
        ),
        (
            REFUSED_BUSY.to_string(),
            format!("調べもの係が、ほかの調べものをしています。{REST} もう一度頼むときは、終わってから同じ文を送ってください。"),
        ),
        (REFUSED_KEY.to_string(), format!("{REST} {again}")),
    ]
    .into_iter()
    .enumerate()
    {
        r.answers("ask", &answer);
        let offered = r.offered().await;
        assert_eq!(r.press(&offered.id(TAKE)).await, None);
        let state = format!("↩️ 受け付けられませんでした ・ {why}");
        assert_eq!(r.last_card().text, card(n as i64 + 1, &state, ASK, &[]));
        assert!(!r.last_card().text.contains("渡していません"));
        assert_eq!(r.last_card().buttons, []);
        assert_eq!(r.press(&offered.id(TAKE)).await.as_deref(), Some(ALREADY));
    }
    assert_eq!(r.runs("ask"), 4);
}

#[tokio::test(start_paused = true)]
async fn an_ask_without_a_clear_answer_is_never_asked_again() {
    let r = rig("unclear");
    r.fails("ask");
    let offered = r.offered().await;
    assert_eq!(r.press(&offered.id(TAKE)).await, None);
    assert_eq!(r.last_card().text, card(1, UNKNOWN, ASK, &[]));
    r.answers("show", NONE);
    r.answers("cancel", CANCEL_NONE);
    for _ in 0..4 {
        r.pass(31).await;
    }
    settle(WAKE).await;
    assert_eq!(r.last_card().text, card(1, NOT_TAKEN, ASK, &[]));

    // The desk said that it does not know the job, and had it after all.
    let offered = r.offered().await;
    assert_eq!(r.press(&offered.id(TAKE)).await, None);
    r.answers("cancel", CANCEL_WAITING);
    for _ in 0..4 {
        r.pass(31).await;
    }
    settle(WAKE).await;
    assert_eq!(r.last_card().text, card(2, MISSING, ASK, &[]));
    assert_eq!(r.runs("ask"), 2);
}

// ---- a stop, a resume, the end of the process

#[tokio::test(start_paused = true)]
async fn a_message_from_before_or_during_a_stop_makes_no_card() {
    let r = rig("stop-message");
    r.hold("who");
    let task = r.bot.handle(dm(&format!("調べて：{ASK}")));
    r.wait_held(1).await;
    r.bot.handle(dm("停止")).await.unwrap();
    r.bot.handle(dm("再開")).await.unwrap();
    r.release();
    task.await.unwrap();
    settle(WAKE).await;
    assert_eq!(r.last().text, STOPPED);

    r.say("停止").await;
    r.say(&format!("調べて：{ASK}")).await;
    let last = r.last().text;
    assert!(last.contains(CLOSED), "{last}");
    assert_eq!((r.states().len(), r.cards().len()), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn a_stop_leaves_the_card_and_lets_no_earlier_press_through() {
    let r = rig("stop-press");
    let offered = r.offered().await;
    let line = pressed(WHY_STOP);
    let with_line = card(1, OPEN, ASK, &[&line]);

    // A stop and a resume while the desk says who it is.
    r.hold("who");
    let task = r.bot.handle(press(&offered.id(TAKE)));
    r.wait_held(1).await;
    r.bot.handle(dm("停止")).await.unwrap();
    r.bot.handle(dm("再開")).await.unwrap();
    r.release();
    task.await.unwrap();
    settle(2).await;
    assert_eq!(r.cards()[0].text, with_line);

    // The stop is on its way as the press arrives.
    let stop = r.bot.handle(dm("停止"));
    let task = r.bot.handle(press(&offered.id(TAKE)));
    stop.await.unwrap();
    task.await.unwrap();
    settle(2).await;
    let whos = r.runs("who");
    assert_eq!(r.press(&offered.id(TAKE)).await, None);
    // At a closed gate the desk is not asked either.
    assert_eq!(r.runs("who"), whos);
    assert_eq!(r.cards()[0].text, with_line);
    r.nothing_went();

    // After the resume a new press counts.
    r.say("再開").await;
    assert_eq!(r.press(&offered.id(TAKE)).await, None);
    assert_eq!(r.runs("ask"), 1);
}

#[tokio::test(start_paused = true)]
async fn a_closed_gate_sends_no_card_and_still_dismisses_one() {
    let r = rig("closed");
    let first = r.offered().await;
    r.discord.sends.lock().unwrap().push_back(Fate::Fails);
    r.say("調べて：別の塔").await;
    assert_eq!(r.cards().len(), 1);
    r.say("停止").await;
    settle(90).await;
    assert_eq!(r.cards().len(), 1, "none is sent");
    assert_eq!(r.press(&first.id(NO)).await, None);
    assert_eq!(r.cards()[0].text, card(1, DISMISSED, ASK, &[]));
    assert_eq!(r.cards()[0].buttons, []);
    r.say("再開").await;
    settle(120).await;
    assert_eq!(r.last_card().text, card(2, OPEN, "別の塔", &[]));
    assert_eq!(r.states(), ["dismissed", "offered"]);
}

#[tokio::test(start_paused = true)]
async fn a_stop_after_the_start_is_too_late_and_waits_for_nothing() {
    let r = rig("stop-late");
    let offered = r.offered().await;
    r.hold("ask");
    let task = r.bot.handle(press(&offered.id(TAKE)));
    r.wait_held(1).await;
    r.bot.handle(dm("停止")).await.unwrap();
    assert!(!r.bot.children().is_open());
    assert_eq!(r.states(), ["calling"]);
    r.release();
    task.await.unwrap();
    settle(2).await;
    // The stop ends the job (kureha#324), and the text went out.
    let ends =
        "🟠 中止しています ・ 調べもの係に中止を頼んでいます。答えがあるまで、くり返します。";
    let for_good = "- それまでに使った費用と、外に渡した文は、取り戻せません。";
    assert_eq!(r.cards()[0].text, card(1, ends, ASK, &[for_good]));
    assert_eq!(r.runs("ask"), 1);
}

#[tokio::test(start_paused = true)]
async fn a_press_while_kureha_ends_hands_nothing_over_and_works_in_the_next_run() {
    let r = rig("shutdown");
    let offered = r.offered().await;
    r.bot.shutdown().await;
    assert_eq!(r.press(&offered.id(TAKE)).await, None);
    r.nothing_went();
    let settings = r.on(limits());
    let r = r.restart(settings).await;
    assert_eq!(r.runs("ask"), 0, "no text goes without a press of this run");
    assert_eq!(r.press(&offered.id(TAKE)).await, None);
    assert_eq!(r.runs("ask"), 1);
}

// ---- two presses, and a command that does not start

#[tokio::test(start_paused = true)]
async fn two_presses_at_once_are_one_hand_over() {
    let r = rig("twice");
    let offered = r.offered().await;
    r.hold("who");
    let first = r.bot.handle(press(&offered.id(TAKE)));
    r.wait_held(1).await;
    let of_first = r.held().pop().unwrap();
    r.hold("who");
    let second = r.bot.handle(press(&offered.id(TAKE)));
    r.wait_held(2).await;
    r.hold("ask");
    std::fs::remove_file(of_first).unwrap();
    until("the ask runs", || r.runs("ask") == 1).await;
    r.wait_held(2).await;
    // The first is on its way, and the second is let go.
    for held in r.held() {
        let of_ask = r.states() == ["calling"] && {
            let pid = held.extension().unwrap().to_owned();
            let now = r.root.join("desk/now").with_extension(pid);
            std::fs::read_to_string(now).unwrap() == WAITING
        };
        if !of_ask {
            std::fs::remove_file(held).unwrap();
        }
    }
    second.await.unwrap();
    assert_eq!(*r.discord.replies.lock().unwrap(), [ALREADY]);
    r.release();
    first.await.unwrap();
    settle(2).await;
    assert_eq!(*r.discord.replies.lock().unwrap(), [ALREADY]);
    assert_eq!(r.runs("ask"), 1);
    assert_eq!(r.last_card().text, card(1, TAKEN, ASK, &[]));
}

/// A press whose command is gone by the time the text is to go.
async fn press_with_no_command(r: &Rig, take: &str) {
    r.hold("who");
    let task = r.bot.handle(press(take));
    r.wait_held(1).await;
    std::fs::remove_file(r.command()).unwrap();
    r.release();
    task.await.unwrap();
    settle(2).await;
    install(&r.root);
}

#[tokio::test(start_paused = true)]
async fn a_command_that_does_not_start_gives_the_button_back() {
    let r = rig("not-started");
    let offered = r.offered().await;
    press_with_no_command(&r, &offered.id(TAKE)).await;
    let line = pressed("調べもの係を起動できませんでした。");
    assert_eq!(r.last_card().text, card(1, OPEN, ASK, &[&line]));
    assert_eq!(r.last_card().labels(), [TAKE, NO]);
    assert_eq!(r.press(&offered.id(TAKE)).await, None);
    assert_eq!((r.runs("ask"), r.states()), (1, vec!["open".to_string()]));
}

#[tokio::test(start_paused = true)]
async fn a_way_back_that_cannot_be_written_promises_no_button() {
    let r = rig("no-way-back");
    let offered = r.offered().await;
    r.fail("UPDATE", "job", "NEW.state = 'offered'");
    press_with_no_command(&r, &offered.id(TAKE)).await;
    assert_eq!(*r.discord.replies.lock().unwrap(), [NO_WAY_BACK]);
    assert_eq!(r.last_card().text, card(1, CALLING, ASK, &[]));
    assert_eq!(r.last_card().labels(), ["中止"]);
    r.mend();
    r.answers("show", NONE);
    r.answers("cancel", CANCEL_NONE);
    for _ in 0..5 {
        r.pass(31).await;
    }
    settle(WAKE).await;
    assert_eq!(r.last_card().text, card(1, NOT_TAKEN, ASK, &[]));
    assert_eq!(r.runs("ask"), 0);
}

// ---- Discord

#[tokio::test(start_paused = true)]
async fn a_card_whose_answer_was_lost_has_dead_buttons_and_comes_again() {
    let r = rig("lost-send");
    r.discord.sends.lock().unwrap().push_back(Fate::Lost);
    let lost = r.offered().await;
    assert_eq!(r.press(&lost.id(TAKE)).await.as_deref(), Some(OLD));
    settle(WAKE).await;
    let cards = r.cards();
    assert_eq!(cards.len(), 2);
    assert_eq!(cards[1].text, cards[0].text);
    assert_eq!(r.press(&lost.id(TAKE)).await.as_deref(), Some(OLD));
    assert_eq!(r.press(&lost.id(NO)).await.as_deref(), Some(OLD));
    assert_eq!(r.runs("ask"), 0);
    assert_eq!(r.press(&cards[1].id(TAKE)).await, None);
    assert_eq!(r.runs("ask"), 1);

    // A press that Discord did not acknowledge does nothing.
    let r = rig("no-ack");
    let offered = r.offered().await;
    r.discord.no_ack.store(true, Ordering::SeqCst);
    assert_eq!(r.press(&offered.id(TAKE)).await, None);
    assert_eq!((r.runs("ask"), r.last_card()), (0, offered));
}

#[tokio::test(start_paused = true)]
async fn an_edit_without_an_answer_gives_its_message_up_however_late_it_arrives() {
    let r = rig("late-edit");
    let offered = r.offered().await;
    // The edit that takes the button away.
    r.discord.edits.lock().unwrap().push_back(Fate::Silent);
    let old = r.spent(30_000_000, "USD");
    settle(WAKE + 70).await;
    let cards = r.cards();
    assert_eq!(cards.len(), 2);
    assert_eq!(cards[0], offered, "the edit has not arrived");
    assert_eq!(cards[1].labels(), [NO]);
    assert_ne!(cards[1].id(NO), offered.id(NO));

    // There is room again: the new card has its button.
    r.no_longer(old);
    settle(WAKE).await;
    assert_eq!(r.last_card().labels(), [TAKE, NO]);
    assert_eq!(r.press(&offered.id(TAKE)).await.as_deref(), Some(OLD));
    r.discord.arrive();
    assert_eq!(r.cards()[0].labels(), [NO]);
    assert_eq!(r.press(&r.cards()[0].id(NO)).await.as_deref(), Some(OLD));
    settle(WAKE).await;
    assert_eq!(r.last_card().labels(), [TAKE, NO]);
    assert_eq!((r.cards().len(), r.runs("ask")), (2, 0));
    assert_eq!(r.press(&r.last_card().id(TAKE)).await, None);
    assert_eq!(r.runs("ask"), 1);
}

#[tokio::test(start_paused = true)]
async fn an_edit_that_a_restart_cut_off_gives_its_message_up_too() {
    let r = rig("cut-edit");
    let offered = r.offered().await;
    r.discord.edits.lock().unwrap().push_back(Fate::Silent);
    let old = r.spent(30_000_000, "USD");
    settle(WAKE).await;
    assert_eq!(r.discord.late.lock().unwrap().len(), 1);
    r.no_longer(old);
    let settings = r.on(limits());
    let r = r.restart(settings).await;
    assert_eq!(r.cards().len(), 2);
    r.discord.arrive();
    assert_eq!(r.press(&offered.id(TAKE)).await.as_deref(), Some(OLD));
    assert_eq!(r.last_card().labels(), [TAKE, NO]);
    assert_eq!(r.press(&r.last_card().id(TAKE)).await, None);
    assert_eq!(r.runs("ask"), 1);
}

#[tokio::test(start_paused = true)]
async fn an_edit_that_could_not_be_written_down_is_made_again() {
    let r = rig("edit-unwritten");
    r.offered().await;
    r.fail("UPDATE", "job_card", "NEW.drawn IS NOT NULL");
    let old = r.spent(30_000_000, "USD");
    settle(WAKE).await;
    assert_eq!(r.last_card().labels(), [NO], "Discord took it");
    // Back to what was last written down: it has to be drawn all the same.
    r.no_longer(old);
    r.mend();
    settle(WAKE * 3).await;
    assert_eq!(r.last_card().labels(), [TAKE, NO]);
    assert_eq!(r.cards().len(), 1);
    let edits = r.discord.edited.load(Ordering::SeqCst);
    settle(90).await;
    assert_eq!(r.discord.edited.load(Ordering::SeqCst), edits, "and once");
    assert_eq!(r.press(&r.last_card().id(TAKE)).await, None);
    assert_eq!(r.runs("ask"), 1);
}

#[tokio::test(start_paused = true)]
async fn a_card_given_up_while_the_desk_is_asked_hands_nothing_over() {
    let r = rig("retired");
    let offered = r.offered().await;
    r.hold("who");
    let task = r.bot.handle(press(&offered.id(TAKE)));
    r.wait_held(1).await;
    // The card's look changes, its edit fails, and another message wakes the loop.
    r.spent(5_000_000, "USD");
    r.sql("UPDATE job_card SET note = 'x', note_at = '2026-12-26T05:05:00Z';");
    r.discord.edits.lock().unwrap().push_back(Fate::Fails);
    r.bot.handle(dm("調べて：別の塔")).await.unwrap();
    until("both cards are there", || r.cards().len() == 3).await;
    r.release();
    task.await.unwrap();
    settle(2).await;
    assert_eq!(*r.discord.replies.lock().unwrap(), [OLD]);
    assert_eq!(r.runs("ask"), 0);
    let cards = r.cards();
    let anew = cards[1..].iter().find(|c| c.text.contains(ASK)).unwrap();
    assert_eq!(r.press(&anew.id(TAKE)).await, None);
    assert_eq!((r.runs("ask"), r.stdin()), (1, ASK.to_string()));
}

#[tokio::test(start_paused = true)]
async fn a_card_that_waits_long_is_tried_at_once_when_it_is_to_show_something_else() {
    let r = rig("backoff");
    let fails = (0..5).map(|_| Fate::Fails);
    r.discord.sends.lock().unwrap().extend(fails);
    r.bot.handle(dm(&format!("調べて：{ASK}"))).await.unwrap();
    settle(470).await;
    assert!(r.discord.sends.lock().unwrap().is_empty());
    settle(200).await;
    assert_eq!(r.cards().len(), 0, "it waits for minutes by now");
    r.spent(30_000_000, "USD");
    settle(WAKE).await;
    assert_eq!(r.last_card().labels(), [NO]);
}

#[tokio::test(start_paused = true)]
async fn a_refused_layout_comes_plain_and_whole_with_buttons_that_work() {
    let r = rig("plain");
    r.discord.refuses.store(true, Ordering::SeqCst);
    let offered = r.offered().await;
    assert!(!offered.laid);
    assert_eq!(offered.text, card(1, OPEN, ASK, &[]));
    assert_eq!(offered.labels(), [TAKE, NO]);
    assert_eq!(r.press(&offered.id(TAKE)).await, None);
    assert_eq!(r.last_card().text, card(1, TAKEN, ASK, &[]));
    assert_eq!((r.cards().len(), r.stdin()), (1, ASK.to_string()));

    // An edit's layout is refused: the old message is given up.
    let r = rig("plain-edit");
    let offered = r.offered().await;
    r.discord.edits.lock().unwrap().push_back(Fate::Refused);
    let old = r.spent(30_000_000, "USD");
    settle(WAKE).await;
    assert_eq!(r.cards().len(), 2);
    assert!(!r.last_card().laid);
    r.no_longer(old);
    settle(WAKE).await;
    assert_eq!(r.press(&offered.id(TAKE)).await.as_deref(), Some(OLD));
    assert_eq!(r.press(&r.last_card().id(TAKE)).await, None);
    assert_eq!(r.runs("ask"), 1);
}

// ---- the text

#[tokio::test(start_paused = true)]
async fn a_text_that_cannot_be_shown_whole_gets_no_job() {
    let r = rig_with("limit", |command| Settings::On {
        command: vec![command.to_string()],
        limits: Limits {
            month_cost_micros: i64::MAX,
            ..limits()
        },
    });
    r.discord.refuses.store(true, Ordering::SeqCst);
    let (mut low, mut high, mut fits) = (1, 2000, 0);
    while low <= high {
        let n = (low + high) / 2;
        let before = r.states().len();
        r.say(&format!("調べて：{}", "あ".repeat(n))).await;
        if r.states().len() > before {
            (fits, low) = (n, n + 1);
        } else {
            let words = format!(
                "長すぎて全部を見せられないため、カードを作っていません（{n}文字）。切って渡すことはしません。短くするか、2つに分けて送ってください。"
            );
            assert_eq!(r.last().text.replace(',', ""), words);
            high = n - 1;
        }
    }
    assert!((1500..1600).contains(&fits), "{fits}");
    // Units count, not characters.
    let before = r.states().len();
    r.say(&format!("調べて：{}", "𠮷".repeat(fits / 2 + 1)))
        .await;
    assert_eq!(r.states().len(), before);
    r.say(&format!("調べて：{}", "𠮷".repeat(fits / 2))).await;
    assert_eq!(r.states().len(), before + 1);

    // At the limit it is whole in its longest state: the last number there is, the largest amounts
    // and the longest line of a press. That one is exactly as long as a plain message may be.
    r.sql("UPDATE sqlite_sequence SET seq = 9223372036854775806 WHERE name = 'job';");
    let whole = "あ".repeat(fits);
    r.say(&format!("調べて：{whole}")).await;
    let take = r.last_card().id(TAKE);
    r.sql("DELETE FROM desk_folder;");
    let cost = |micros: i64| {
        format!(
            "UPDATE job SET state = 'done', called_at = '2026-12-10T00:00:00Z', cost_final = 1,
                 ended_at = called_at, cost_micros = {micros} WHERE id = 1;"
        )
    };
    r.sql(&cost(i64::MAX));
    assert_eq!(r.press(&take).await, None);
    let last = r.last_card();
    assert!(!last.laid && last.text.contains(&whole));
    assert!(last.text.contains("#9223372036854775807"));
    assert_eq!(last.text.matches("9223372036854.775807 USD").count(), 2);
    assert_eq!(last.text.encode_utf16().count(), 2000);
    r.sql(&cost(0));
    r.sql(&format!(
        "INSERT INTO desk_folder (account, path, at) VALUES (1, '{F}', '2026-01-01T00:00:00Z');"
    ));
    assert_eq!(r.press(&take).await, None);
    assert!(r.last_card().text.contains(&whole));
    assert_eq!(r.stdin(), whole);

    let r = rig("no-card");
    let fence = "「```」が入っていると、そのままの形で見せられないため、カードを作っていません。";
    let empty = "調べることが書かれていません。「調べて：」のあとに書いてください。添付ファイルは読めません。";
    let hidden = |n: usize| {
        format!(
            "見えない文字が {n} 個入っているため、カードを作っていません。見える文だけを渡すためです。その部分を打ち直して、もう一度送ってください。"
        )
    };
    for (text, why) in [
        ("調べて：a```b", fence.to_string()),
        ("調べて：", empty.to_string()),
        ("調べて", empty.to_string()),
        ("調べて:\n \n", empty.to_string()),
        ("調べて：塔\u{200b}の\u{202e}高さ", hidden(2)),
        ("調べて：\u{200b}", hidden(1)),
    ] {
        r.say(text).await;
        assert_eq!(r.last().text, why, "{text:?}");
    }
    assert_eq!((r.states().len(), r.runs("who")), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn digits_alone_may_be_the_pin_and_are_kept_nowhere() {
    let r = rig("pin");
    r.say("調べて：482913").await;
    assert_eq!(r.states(), ["offered"], "with no PIN they are a text");
    pin::set_with(&r.db(), &pin::Typed::new("482913"), 1, Timestamp::now()).unwrap();
    r.say("調べて：775204").await;
    assert_eq!(
        r.last().text,
        "6桁以上の数字だけの文は PIN かもしれないので、扱いません。記録もしていません。"
    );
    assert_eq!(r.states().len(), 1);
    assert_eq!(holding(&r, "775204"), Vec::<String>::new());
    let log = r.log.0.lock().unwrap().join("\n");
    assert!(!log.contains("775204"), "{log}");
}

// ---- writes that fail, and a row that is forgotten

#[tokio::test(start_paused = true)]
async fn a_card_that_cannot_be_written_down_is_no_card() {
    let r = rig("unwritten");
    let words = "記録に書けなかったため、カードを作れませんでした。何も渡していません。";
    for table in ["job", "job_card"] {
        r.fail("INSERT", table, "1");
        r.say(&format!("調べて：{ASK}")).await;
        assert_eq!(r.last().text, words, "{table}");
        assert_eq!(r.states().len(), 0, "{table}");
        r.mend();
    }
    // The new name: nothing is sent without it.
    r.fail("UPDATE", "job_card", "NEW.name IS NOT OLD.name");
    r.say(&format!("調べて：{ASK}")).await;
    assert_eq!((r.states().len(), r.cards().len()), (1, 0));
    r.mend();
    settle(WAKE * 2).await;
    assert_eq!(r.cards().len(), 1);

    // The message's id: the card comes again, and the first copy is dead.
    r.fail("UPDATE", "job_card", "NEW.message_id IS NOT OLD.message_id");
    r.say("調べて：別の塔").await;
    let first = r.last_card();
    r.mend();
    settle(WAKE).await;
    assert_eq!(r.cards().len(), 3);
    assert_eq!(r.press(&first.id(TAKE)).await.as_deref(), Some(OLD));
    assert_eq!(r.press(&r.last_card().id(TAKE)).await, None);
    assert_eq!((r.runs("ask"), r.stdin()), (1, "別の塔".to_string()));
}

#[tokio::test(start_paused = true)]
async fn a_press_that_cannot_be_written_or_read_hands_nothing_over() {
    let r = rig("press-unwritten");
    let offered = r.offered().await;
    let (take, no) = (offered.id(TAKE), offered.id(NO));
    r.fail("UPDATE", "job", "NEW.state = 'calling'");
    assert_eq!(r.press(&take).await, None);
    let line = pressed(WHY_RECORD);
    assert_eq!(r.last_card().text, card(1, OPEN, ASK, &[&line]));
    assert_eq!(r.last_card().labels(), [TAKE, NO]);
    r.mend();

    // The line cannot be written either: the same words come as a reply.
    r.fails("who");
    r.fail("UPDATE", "job_card", "NEW.note IS NOT OLD.note");
    let words = pressed("調べもの係が答えないか、答えを読めません。");
    assert_eq!(
        r.press(&take).await.as_deref(),
        words.strip_prefix("- "),
        "as a reply"
    );
    r.mend();
    r.answers("who", WHO);

    r.fail("UPDATE", "job", "NEW.state = 'dismissed'");
    assert_eq!(r.press(&no).await.as_deref(), Some(NOT_DISMISSED));
    r.mend();
    assert_eq!(r.states(), ["offered"]);

    r.sql("ALTER TABLE job_card RENAME TO away;");
    for button in [&take, &no] {
        assert_eq!(r.press(button).await.as_deref(), Some(UNREAD));
    }
    r.sql("ALTER TABLE away RENAME TO job_card;");
    r.nothing_went();
    assert_eq!(r.press(&no).await, None);
    assert_eq!(r.press(&no).await.as_deref(), Some(NO_MORE));
    assert_eq!(r.last_card().text, card(1, DISMISSED, ASK, &[]));
}

#[tokio::test(start_paused = true)]
async fn a_forgotten_row_is_neither_shown_nor_handed_over() {
    let r = rig("forgotten");
    let offered = r.offered().await;
    r.discord.sends.lock().unwrap().push_back(Fate::Fails);
    r.say("調べて：別の塔").await;
    r.sql("UPDATE job SET forgotten_at = '2026-12-26T05:05:00Z';");
    r.spent(30_000_000, "USD");
    settle(120).await;
    // No send, no edit.
    assert_eq!(r.cards(), std::slice::from_ref(&offered));
    for label in [TAKE, NO] {
        let said = r.press(&offered.id(label)).await;
        assert_eq!(said.as_deref(), Some(OLD));
    }
    assert_eq!(r.runs("ask"), 0);
    assert_eq!(r.states()[..2], ["offered", "offered"]);

    // The mark comes from another process while the desk is asked.
    let r = rig("forgotten-meanwhile");
    let offered = r.offered().await;
    r.hold("who");
    let task = r.bot.handle(press(&offered.id(TAKE)));
    r.wait_held(1).await;
    r.sql("UPDATE job SET forgotten_at = '2026-12-26T05:05:00Z';");
    r.release();
    task.await.unwrap();
    assert_eq!(*r.discord.replies.lock().unwrap(), [OLD]);
    r.nothing_went();
}

// ---- the source

#[test]
fn the_start_runs_the_look_ups_and_one_file_alone_writes_their_cards() {
    fn walk(dir: &Path, naming: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, naming);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let writes = ["INSERT INTO", "UPDATE", "DELETE FROM"];
                if writes
                    .iter()
                    .any(|w| text.contains(&format!("{w} job_card")))
                {
                    naming.push(path);
                }
            }
        }
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut naming = Vec::new();
    walk(&src, &mut naming);
    assert_eq!(naming, [src.join("gate/job_card.rs")]);
    let main = include_str!("../src/main.rs");
    assert!(main.contains(".set_look_ups("));
    assert!(main.contains(".look_up_loop()"));
}
