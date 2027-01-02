//! kureha#322: `中止` on the card of a look-up ends its job outside, or holds back a page that came and was
//! not told. The press is written at once; after it nothing of that job goes out any more, and the card
//! says what it came to.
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
use rusqlite::Connection;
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
const ERROR: &str = include_str!("fixtures/desk/show-failed-error.json");
const NONE: &str = include_str!("fixtures/desk/show-none.json");
/// The answers to `cancel` for a key the desk never knew, and for a job that worked.
const CANCEL_NONE: &str = include_str!("fixtures/desk/cancel-none.json");
const CANCEL_WORKING: &str = include_str!("fixtures/desk/cancel-working.json");

/// The folder of the captures, and the page of the one that is done.
const F: &str = "/home/example/.local/share/shirabe";
const PAGE: &str = "A tower with a light.\n\nSources:\n- https://example.com/lighthouse";

const PERSON: u64 = 1;
const DM: u64 = 1001;
const ASK: &str = "灯台の高さは来年から何で測るか";
const TAKE: &str = "この内容で渡す";
const CANCEL: &str = "中止";

const CANCELLING: &str =
    "🟠 中止しています ・ 調べもの係に中止を頼んでいます。答えがあるまで、くり返します。";
const CANCELLED: &str = "⚪ 中止しました ・ ページは送りません。";
const WITHHELD: &str = "⚪ 中止しました ・ 返ってきたページは、もう送りません。送り始めていた分は、届いているか、このあと届くことがあります。";
const NEVER_ACCEPTED: &str = "⚪ 中止しました ・ 調べものは始まっていません。文は調べもの係のプログラムに届いたかもしれませんが、係は受け付けず、残していません。";
const DISMISSED: &str = "⚪ やめました ・ 何も渡していません。";
const TOLD: &str = "🟢 ページが返ってきました ・ 別のメッセージで送りました。";

const FOR_GOOD: &str = "- それまでに使った費用と、外に渡した文は、取り戻せません。";
const COST_25: &str = "- 費用：0.25 USD（調べもの係の計算）";
const COST_OPEN: &str =
    "- 費用：まだ分かりません（いまのところ 0.25 USD）。分かったら、ここに書きます。";

const ALREADY: &str = "この調べものの中止は、もう受け付けています。いまの状態はカードにあります。";
const OVER: &str =
    "この調べものは、もう終わっています。中止するものはありません。いまの状態はカードにあります。";
const UNWRITTEN: &str = "記録に書けなかったため、中止できませんでした。もう一度押してください。";
const WAS_DISMISSED: &str = "この調べものは、もうやめてあります。何も渡していません。";
const OLD: &str = "このボタンはもう使えません。いちばん新しいカードのボタンを押してください。";

/// The whole card, its first line `state`; `more` stands at its end.
fn card(state: &str, more: &[&str]) -> String {
    let all = format!(
        "{state}\n**調べもの #1**\n**渡す文（これがすべてです）**\n```\n{ASK}\n```\n\
         - 上限の目安：20分、1.00 USD（設定した値）。質問が来ても、いまは答えられず、24時間で終わります。\n\
         - 渡した文は、外の調べもの係、そのモデル提供元、検索先に届き、取り戻せません。検索先のサイトに文の一部が伝わることもあります。\n\
         - メールの文や人の名前が入っていないか見てください。"
    );
    [&[all.as_str()], more].concat().join("\n")
}

/// `answer` with the value at `path` (a JSON pointer) changed.
fn with(answer: &str, path: &str, value: Value) -> String {
    let mut all: Value = serde_json::from_str(answer).unwrap();
    *all.pointer_mut(path).unwrap() = value;
    all.to_string()
}

fn not_final(answer: &str) -> String {
    with(answer, "/job/cost_final", json!(false))
}

// ---- the stand-ins

#[derive(Debug, Clone, PartialEq, Eq)]
struct Shown {
    laid: bool,
    text: String,
    /// Label, id and look.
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
                let look = p["style"].as_u64().unwrap();
                out.buttons.push((word("label"), word("custom_id"), look));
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

/// What Discord does with the acknowledgement of a press.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ack {
    Taken,
    Fails,
    /// No answer comes.
    Silent,
}

struct StandIn {
    /// Every message, as it is now; its id is its place from 1.
    messages: Mutex<Vec<Shown>>,
    /// The replies to a press.
    replies: Mutex<Vec<String>>,
    fates: Mutex<VecDeque<Fate>>,
    held: AtomicBool,
    go: Notify,
    ack: Mutex<Ack>,
    /// No new card and no edit is taken.
    no_cards: AtomicBool,
}

impl Default for StandIn {
    fn default() -> StandIn {
        StandIn {
            messages: Mutex::default(),
            replies: Mutex::default(),
            fates: Mutex::default(),
            held: AtomicBool::default(),
            go: Notify::default(),
            ack: Mutex::new(Ack::Taken),
            no_cards: AtomicBool::default(),
        }
    }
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

    fn acks(&self, ack: Ack) {
        *self.ack.lock().unwrap() = ack;
    }

    /// As a card of a kureha of before looks: with no button.
    fn strip(&self) {
        for msg in self.messages.lock().unwrap().iter_mut() {
            msg.buttons.clear();
        }
    }

    async fn take(&self, channel: u64, msg: Shown) -> Result<Option<u64>, LaidError> {
        assert_eq!(channel, DM);
        if is_card(&msg) && self.no_cards.load(Ordering::SeqCst) {
            return Err(LaidError::Failed("no answer".to_string()));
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

    fn change(&self, id: u64, msg: Shown) -> Result<(), LaidError> {
        if self.no_cards.load(Ordering::SeqCst) {
            return Err(LaidError::Failed("no answer".to_string()));
        }
        let there = &mut self.messages.lock().unwrap()[id as usize - 1];
        assert_eq!(there.laid, msg.laid, "Discord never changes how it is made");
        *there = msg;
        Ok(())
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
        self.change(id, plain(msg)).map_err(|e| e.to_string())
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(|_| ())
    }
    async fn send_laid_note(&self, channel: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        self.take(channel, shown(&msg.components)).await
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.change(id, shown(&msg.components))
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
        let ack = *self.ack.lock().unwrap();
        match ack {
            Ack::Taken => Ok(()),
            Ack::Fails => Err("unknown interaction".to_string()),
            Ack::Silent => std::future::pending().await,
        }
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
}

struct Silent;

impl Model for Silent {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok("an answer".to_string())
    }
}

struct Quiet;

impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Wall(Arc<Mutex<Timestamp>>);

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

// ---- the rig

/// The settings as a start reads them from the environment, with `changed` in place of its own.
fn read(command: &Path, changed: &[(&str, Option<&str>)]) -> Settings {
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
    jobs: Arc<Jobs>,
    bot: Bot<StandIn, Silent>,
    task: JoinHandle<()>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.task.abort();
        // A command still held would wait for ever.
        self.release();
    }
}

/// Writes the command of the desk `name`: it reads its stdin whole, notes it and the verb, and prints
/// the answer it has for the verb; without one it fails. One that is held takes its answer first and
/// prints it once it is let go.
fn install(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let text = format!(
        "#!/bin/sh\ncd '{}' || exit 9\necho \"$1\" >> runs\ncat > \"stdin-$1\"\n\
         cp \"$1\" now.$$ 2>/dev/null || exit 1\n\
         if mv \"hold-$1\" held.$$ 2>/dev/null; then\n\
         while [ -f held.$$ ]; do sleep 0.02; done\nfi\ncat now.$$\n",
        dir.display()
    );
    // Written under another name: no other test's child holds the command open for writing.
    std::fs::write(dir.join("new"), text).unwrap();
    let mode = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(dir.join("new"), mode).unwrap();
    std::fs::rename(dir.join("new"), dir.join("desk")).unwrap();
    dir.join("desk")
}

fn rig(name: &str) -> Rig {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("job-cancel-{name}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let command = install(&root, "desk");
    for (verb, answer) in [("who", WHO), ("ask", ASKED), ("show", WAITING)] {
        std::fs::write(root.join("desk").join(verb), answer).unwrap();
    }
    let conn = store::open(&root.join("kureha.db")).unwrap();
    conn.execute(
        "INSERT INTO desk_folder (account, path, at) VALUES (1, ?1, '2026-01-01T00:00:00Z')",
        [F],
    )
    .unwrap();
    let now = "2026-12-26T05:05:00Z".parse().unwrap();
    let now = Arc::new(Mutex::new(now));
    start(root, now, Arc::default(), read(&command, &[]))
}

/// A run of the bot, with its loop. The thread that follows the jobs is the test's own [`Rig::pass`].
fn start(
    root: PathBuf,
    now: Arc<Mutex<Timestamp>>,
    discord: Arc<StandIn>,
    settings: Settings,
) -> Rig {
    let path = root.join("kureha.db");
    let log = Arc::new(Quiet);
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
    let bot = Bot::with_events(config, discord.clone(), Silent, log, events);
    bot.set_clock(Arc::new(Wall(now.clone())));
    bot.set_time_zone(zone);
    bot.set_look_ups(jobs.clone());
    let looper = bot.clone();
    let task = tokio::spawn(async move { looper.look_up_loop().await });
    Rig {
        root,
        now,
        discord,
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

    fn set(&self, changed: &[(&str, Option<&str>)]) -> Settings {
        read(&self.root.join("desk/desk"), changed)
    }

    async fn say(&self, text: &str) {
        self.bot.handle(dm(text)).await.unwrap();
        settle(2).await;
    }

    /// Makes the card and gives the id of the button that hands its text over.
    async fn offered(&self) -> String {
        self.say(&format!("調べて：{ASK}")).await;
        let card = self.card();
        let take = card.buttons.iter().find(|b| b.0 == TAKE).unwrap();
        take.1.clone()
    }

    async fn hand_over(&self) {
        let take = self.offered().await;
        self.bot.handle(press(&take)).await.unwrap();
        settle(2).await;
    }

    /// The id of `中止`, which is the one button of the card there is now.
    fn cancel_button(&self) -> String {
        let buttons = self.card().buttons;
        let looks: Vec<(&str, u64)> = buttons.iter().map(|b| (&*b.0, b.2)).collect();
        assert_eq!(looks, [(CANCEL, 4)], "one red button");
        buttons[0].1.clone()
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

    /// Presses `中止` on the card there is now. The card says what came of it.
    async fn cancel(&self) {
        let id = self.cancel_button();
        assert_eq!(self.press(&id).await, None);
    }

    fn messages(&self) -> Vec<Shown> {
        self.discord.messages.lock().unwrap().clone()
    }

    fn cards(&self) -> Vec<Shown> {
        self.messages().into_iter().filter(is_card).collect()
    }

    fn card(&self) -> Shown {
        self.cards().pop().expect("no card")
    }

    /// The card says this, and has no button.
    fn says(&self, state: &str, more: &[&str]) {
        let now = self.card();
        assert_eq!(now.text, card(state, more));
        assert_eq!(now.buttons, []);
    }

    /// What the DM holds of ends: everything beside the cards and the answers to a stop and a resume.
    fn told(&self) -> Vec<String> {
        let all = self.messages().into_iter();
        let own = |m: &Shown| m.text.contains("停止") || m.text.contains("再開しました");
        let all = all.filter(|m| !is_card(m) && !own(m));
        all.map(|m| m.text).collect()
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

    async fn wait_held(&self) {
        until("a command is held", || self.held().len() == 1).await;
    }

    fn release(&self) {
        for held in self.held() {
            let _ = std::fs::remove_file(held);
        }
    }

    fn runs_of(&self, desk: &str, verb: &str) -> usize {
        let runs = std::fs::read_to_string(self.root.join(desk).join("runs")).unwrap_or_default();
        runs.lines().filter(|l| *l == verb).count()
    }

    fn runs(&self, verb: &str) -> usize {
        self.runs_of("desk", verb)
    }

    /// `seconds` later, one look of the thread that follows the jobs.
    fn passes(&self, seconds: i64) -> JoinHandle<()> {
        *self.now.lock().unwrap() += SignedDuration::from_secs(seconds);
        let jobs = self.jobs.clone();
        tokio::task::spawn_blocking(move || {
            for thread in jobs.pass().unwrap() {
                thread.join().unwrap();
            }
        })
    }

    /// The same, and then the loop looks.
    async fn pass(&self, seconds: i64) {
        self.passes(seconds).await.unwrap();
        settle(WAKE).await;
    }

    // ---- the record ----

    fn db(&self) -> Connection {
        store::open(&self.root.join("kureha.db")).unwrap()
    }

    fn sql(&self, sql: &str) {
        self.db().execute_batch(sql).unwrap();
    }

    /// The value of `column` in the job's row, as text.
    fn get(&self, column: &str) -> Option<String> {
        let sql = format!("SELECT CAST({column} AS TEXT) FROM job WHERE id = 1");
        self.db().query_row(&sql, [], |r| r.get(0)).unwrap()
    }

    fn state(&self) -> String {
        self.get("state").unwrap()
    }

    fn by_person(&self) -> bool {
        self.get("cancel_asked_at").is_some() && self.get("cancel_why").as_deref() == Some("person")
    }

    fn withheld(&self) -> bool {
        self.get("withheld_at").is_some() && self.get("page").is_none()
    }

    fn drawn(&self) -> String {
        let sql = "SELECT drawn FROM job_card WHERE job_id = 1";
        self.db().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// Everything the job's row holds.
    fn row(&self) -> String {
        let db = self.db();
        let mut stmt = db.prepare("SELECT * FROM job").unwrap();
        let n = stmt.column_count();
        let row = stmt.query_row([], |r| {
            let each = (0..n).map(|i| r.get::<_, rusqlite::types::Value>(i));
            each.collect::<Result<Vec<_>, _>>()
        });
        format!("{:?}", row.unwrap())
    }

    /// The job has ended with a page while nobody looked. `drawn` is what its card showed last, and the
    /// message there is has no button.
    fn ended_unseen(&self, drawn: &str) {
        self.discord.strip();
        self.sql(&format!(
            "BEGIN;
             UPDATE job SET state = 'done', page = '{PAGE}', cost_micros = 250000, cost_final = 1,
                 ended_at = called_at;
             UPDATE job_card SET drawn = {drawn};
             COMMIT;"
        ));
    }
}

// ---- a job under way

/// A press in `calling`, `unknown` or `open`, and how the desk is asked until it has answered.
async fn ends_under_way(state: &str) {
    let r = rig(&format!("under-way-{state}"));
    let take = r.offered().await;
    let mut over = None;
    match state {
        "calling" => {
            r.hold("ask");
            over = Some(r.bot.handle(press(&take)));
            r.wait_held().await;
            until("the card follows", || {
                r.card().text.contains("渡しています")
            })
            .await;
        }
        "unknown" => {
            r.fails("ask");
            r.bot.handle(press(&take)).await.unwrap();
            settle(2).await;
        }
        _ => {
            r.bot.handle(press(&take)).await.unwrap();
            settle(2).await;
        }
    }
    assert_eq!(r.state(), state);
    let id = r.cancel_button();
    r.bot.handle(press(&id)).await.unwrap();
    assert!(r.by_person(), "{state}: written");
    let asked = r.get("cancel_asked_at");
    let asking = card(CANCELLING, &[FOR_GOOD]);
    until("the card follows", || r.card().text == asking).await;
    r.says(CANCELLING, &[FOR_GOOD]);
    assert_eq!(r.state(), state, "the desk was not heard yet");
    assert_eq!(r.runs("cancel"), 0);
    if let Some(over) = over {
        r.release();
        over.await.unwrap();
    }

    // The next look asks, without the rest after the last question. It fails, then it has not ended.
    r.pass(1).await;
    assert_eq!(r.runs("cancel"), 1);
    r.says(CANCELLING, &[FOR_GOOD]);
    r.answers("cancel", WORKING);
    r.pass(31).await;
    assert_eq!(r.runs("cancel"), 2);
    r.says(CANCELLING, &[FOR_GOOD]);
    r.answers("cancel", CANCEL_WORKING);
    r.pass(31).await;
    assert_eq!((r.runs("cancel"), r.state()), (3, "cancelled".to_string()));
    r.says(CANCELLED, &[COST_OPEN, FOR_GOOD]);

    // What it cost in the end still comes.
    let last = with(CANCEL_WORKING, "/job/cost_final", json!(true));
    r.answers("show", &last);
    r.pass(31).await;
    r.says(CANCELLED, &[COST_25, FOR_GOOD]);
    r.pass(31).await;
    assert_eq!((r.runs("ask"), r.runs("cancel")), (1, 3));
    assert_eq!(r.get("cancel_asked_at"), asked, "written once");
    assert_eq!(r.told(), Vec::<String>::new());
    assert_eq!(r.messages().len(), 1);
    assert_eq!(*r.discord.replies.lock().unwrap(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn a_press_while_the_text_goes_out_ends_the_job() {
    ends_under_way("calling").await;
}

#[tokio::test(start_paused = true)]
async fn a_press_while_it_is_not_known_whether_the_text_arrived_ends_the_job() {
    ends_under_way("unknown").await;
}

#[tokio::test(start_paused = true)]
async fn a_press_on_a_job_that_was_taken_ends_it() {
    ends_under_way("open").await;
}

#[tokio::test(start_paused = true)]
async fn a_job_the_desk_never_accepted_is_not_said_to_have_no_text_there() {
    for by_kureha_first in [false, true] {
        let r = rig(&format!("never-accepted-{by_kureha_first}"));
        let take = r.offered().await;
        r.fails("ask");
        r.answers("show", NONE);
        r.answers("cancel", CANCEL_NONE);
        r.bot.handle(press(&take)).await.unwrap();
        settle(2).await;
        let read = std::fs::read_to_string(r.root.join("desk/stdin-ask")).unwrap();
        assert_eq!(read, ASK, "the program had the whole text");
        r.cancel_button();
        let mut marked = None;
        if by_kureha_first {
            r.pass(31).await;
            r.pass(31).await;
            assert_eq!(r.get("cancel_why").as_deref(), Some("missing"));
            marked = r.get("cancel_asked_at");
            assert_eq!(r.runs("cancel"), 0);
        }
        r.cancel().await;
        assert!(r.by_person());
        if by_kureha_first {
            assert_eq!(r.get("cancel_asked_at"), marked, "the first mark stays");
        }
        r.pass(1).await;
        assert_eq!((r.runs("cancel"), r.state()), (1, "not_taken".to_string()));
        r.says(NEVER_ACCEPTED, &[]);
        assert!(!r.card().text.contains("届いていませんでした"));
        assert_eq!(r.told(), Vec::<String>::new());
    }
}

#[tokio::test(start_paused = true)]
async fn a_late_success_opens_nothing() {
    let r = rig("late");
    r.hand_over().await;
    let id = r.cancel_button();
    r.hold("show");
    r.answers("show", DONE);
    let look = r.passes(31);
    r.wait_held().await;
    r.bot.handle(press(&id)).await.unwrap();
    assert!(r.by_person());
    r.release();
    look.await.unwrap();
    settle(WAKE).await;
    // The answer says that it has ended, so there is nothing to ask for any more.
    assert_eq!((r.runs("cancel"), r.state()), (0, "cancelled".to_string()));
    assert_eq!(r.get("page"), None);
    r.says(CANCELLED, &[COST_25, FOR_GOOD]);
    assert_eq!(r.told(), Vec::<String>::new());

    // The desk was done before it heard of the cancel.
    let r = rig("late-cancel");
    r.hand_over().await;
    r.cancel().await;
    r.answers("cancel", DONE);
    r.pass(1).await;
    assert_eq!((r.runs("cancel"), r.state()), (1, "cancelled".to_string()));
    assert_eq!(r.get("page"), None);
    r.says(CANCELLED, &[COST_25, FOR_GOOD]);
    assert_eq!(r.told(), Vec::<String>::new());
}

// ---- a page that came

#[tokio::test(start_paused = true)]
async fn a_page_that_was_not_told_is_held_back_for_good() {
    let r = rig("done");
    r.hand_over().await;
    r.cancel_button();
    // Closed with no stop, which would end the job; so in the tests below.
    r.bot.children().set_open(false);
    r.answers("show", &not_final(DONE));
    r.pass(31).await;
    assert_eq!(r.get("page").as_deref(), Some(PAGE));
    r.cancel().await;
    assert!(r.withheld());
    assert_eq!(r.state(), "done");
    r.says(WITHHELD, &[COST_OPEN, FOR_GOOD]);

    r.say("再開").await;
    settle(WAKE * 3).await;
    assert_eq!(r.told(), Vec::<String>::new());
    let settings = r.set(&[]);
    let r = r.restart(settings).await;
    settle(WAKE * 3).await;
    r.pass(31).await;
    assert_eq!(r.told(), Vec::<String>::new());

    r.answers("show", DONE);
    r.pass(31).await;
    r.says(WITHHELD, &[COST_25, FOR_GOOD]);
    assert!(r.withheld(), "no later answer brings the page back");
    assert_eq!((r.told().len(), r.runs("cancel")), (0, 0));
}

/// A page of two messages, whose telling meets `fates`. The press comes while a message waits for its
/// answer, or for its retry; `told` messages are in the DM in the end.
async fn pressed_in_the_telling(name: &str, fates: Vec<Fate>, told: usize) {
    let r = rig(name);
    r.hand_over().await;
    r.cancel_button();
    let waits = fates.iter().any(|f| matches!(f, Fate::Held(_)));
    r.discord.fates(fates);
    r.answers("show", &with(DONE, "/job/page", json!("あ".repeat(2500))));
    r.passes(31).await.unwrap();
    if waits {
        r.is_held().await;
    } else {
        // It wakes, and meets the one that is not taken.
        for _ in 0..WAKE {
            if r.discord.fates.lock().unwrap().is_empty() {
                break;
            }
            settle(1).await;
        }
    }
    let id = r.cancel_button();
    r.bot.handle(press(&id)).await.unwrap();
    assert!(r.withheld(), "{name}: written while Discord is waited for");
    if waits {
        r.discord.let_go();
    }
    settle(WAKE * 4).await;
    let all = r.told();
    assert_eq!(all.len(), told, "{name}: {all:#?}");
    r.says(WITHHELD, &[COST_25, FOR_GOOD]);
    assert_eq!(r.get("told_at"), None);
}

#[tokio::test(start_paused = true)]
async fn a_press_while_discord_takes_the_frame_lets_no_page_follow() {
    let fates = vec![Fate::Held(Box::new(Fate::Taken))];
    pressed_in_the_telling("frame", fates, 1).await;
}

#[tokio::test(start_paused = true)]
async fn a_press_between_two_parts_lets_the_second_not_follow() {
    let fates = vec![Fate::Taken, Fate::Held(Box::new(Fate::Taken))];
    pressed_in_the_telling("parts", fates, 2).await;
}

#[tokio::test(start_paused = true)]
async fn a_press_before_a_retry_lets_nothing_more_go() {
    let fates = vec![Fate::Taken, Fate::Fails];
    pressed_in_the_telling("retry", fates, 1).await;
}

#[tokio::test(start_paused = true)]
async fn a_press_while_the_layout_is_refused_lets_no_plain_words_go() {
    let fates = vec![Fate::Held(Box::new(Fate::Refused))];
    pressed_in_the_telling("refused", fates, 0).await;
}

/// The last message is taken after the press: the job does not count as told.
#[tokio::test(start_paused = true)]
async fn a_press_while_discord_takes_the_last_part_still_counts() {
    let last = Fate::Held(Box::new(Fate::Taken));
    let fates = vec![Fate::Taken, Fate::Taken, last];
    pressed_in_the_telling("last", fates, 3).await;
}

// ---- over a restart

#[tokio::test(start_paused = true)]
async fn a_press_holds_over_a_restart() {
    for state in ["calling", "unknown", "open"] {
        let r = rig(&format!("restart-{state}"));
        r.hand_over().await;
        r.cancel_button();
        // As the end of a run leaves it: in `calling` the question of the `ask` was cut off.
        r.sql(&format!("UPDATE job SET state = '{state}';"));
        if state == "calling" {
            r.sql("UPDATE job SET asked_no = asked_no + 1, asked_at = called_at;");
        }
        settle(WAKE).await;
        r.cancel().await;
        let settings = r.set(&[]);
        let r = r.restart(settings).await;
        r.says(CANCELLING, &[FOR_GOOD]);
        r.answers("cancel", CANCEL_WORKING);
        r.pass(1).await;
        if state == "calling" {
            assert_eq!(r.runs("cancel"), 0, "its text may still be on the way");
            r.pass(60).await;
        }
        assert_eq!(r.runs("cancel"), 1, "{state}");
        assert_eq!(r.state(), "cancelled", "{state}");
        r.says(CANCELLED, &[COST_OPEN, FOR_GOOD]);
    }
}

/// A question that the end of the earlier run cut off keeps its row for 90 s.
#[tokio::test(start_paused = true)]
async fn after_a_crash_the_cancel_follows_once_the_question_left_open_is_over() {
    let r = rig("left-open");
    r.hand_over().await;
    r.cancel_button();
    r.sql("UPDATE job SET asked_no = asked_no + 1, asked_at = called_at;");
    let settings = r.set(&[]);
    let r = r.restart(settings).await;
    r.cancel().await;
    r.answers("cancel", CANCEL_WORKING);
    r.pass(1).await;
    r.pass(88).await;
    assert_eq!(r.runs("cancel"), 0);
    r.says(CANCELLING, &[FOR_GOOD]);
    r.pass(1).await;
    assert_eq!((r.runs("cancel"), r.state()), (1, "cancelled".to_string()));
}

// ---- with the settings wrong or gone

/// A setting that is changed, and what it holds then.
type Changed = (&'static str, Option<&'static str>);

/// The ways look-ups are off while a job runs.
const OFF: [(&str, Changed); 3] = [
    ("limit", (desk::JOB_COST, Some("much"))),
    ("unread", (desk::COMMAND, Some("not a list"))),
    ("unset", (desk::COMMAND, None)),
];

#[tokio::test(start_paused = true)]
async fn a_job_is_ended_with_the_settings_wrong_or_gone() {
    for (name, changed) in OFF {
        let r = rig(&format!("off-{name}"));
        r.hand_over().await;
        let settings = r.set(&[changed]);
        let r = r.restart(settings).await;
        r.cancel().await;
        r.answers("cancel", CANCEL_WORKING);
        r.pass(1).await;
        assert_eq!(r.runs("cancel"), 1, "{name}");
        r.says(CANCELLED, &[COST_OPEN, FOR_GOOD]);
    }
}

/// With a wrong limit the command that is set now still reads: it goes first, and the row's when it fails.
#[tokio::test(start_paused = true)]
async fn with_a_wrong_limit_the_command_set_now_goes_before_the_one_of_the_row() {
    for works in [true, false] {
        let r = rig(&format!("moved-{works}"));
        r.hand_over().await;
        let command = install(&r.root, "other");
        if works {
            std::fs::write(r.root.join("other/cancel"), CANCEL_WORKING).unwrap();
        }
        r.answers("cancel", CANCEL_WORKING);
        let settings = read(&command, &[(desk::JOB_COST, Some("much"))]);
        let r = r.restart(settings).await;
        r.cancel().await;
        r.pass(1).await;
        assert_eq!(r.runs_of("other", "cancel"), 1);
        assert_eq!(r.runs("cancel"), if works { 0 } else { 1 });
        assert_eq!(r.state(), "cancelled");
    }
}

#[tokio::test(start_paused = true)]
async fn a_page_is_held_back_with_the_settings_wrong_or_gone() {
    for (name, changed) in OFF {
        let r = rig(&format!("off-done-{name}"));
        r.hand_over().await;
        let settings = r.set(&[changed]);
        let r = r.restart(settings).await;
        r.cancel_button();
        r.bot.children().set_open(false);
        r.answers("show", DONE);
        r.pass(31).await;
        assert_eq!(r.state(), "done", "{name}");
        r.cancel().await;
        assert!(r.withheld(), "{name}");
        r.say("再開").await;
        settle(WAKE * 2).await;
        assert_eq!(r.told(), Vec::<String>::new(), "{name}");
        r.says(WITHHELD, &[COST_25, FOR_GOOD]);
    }
}

// ---- the press itself

#[tokio::test(start_paused = true)]
async fn the_press_waits_for_no_acknowledgement_and_for_no_gate() {
    for (name, ack) in [("silent", Ack::Silent), ("fails", Ack::Fails)] {
        let r = rig(&format!("ack-{name}"));
        r.hand_over().await;
        let id = r.cancel_button();
        r.bot.children().set_open(false);
        r.discord.acks(ack);
        let at = tokio::time::Instant::now();
        let task = r.bot.handle(press(&id));
        until("it is written", || r.by_person()).await;
        assert!(at.elapsed() < Duration::from_secs(1), "{name}: at once");
        settle(5).await;
        task.await.unwrap();
        r.says(CANCELLING, &[FOR_GOOD]);
        assert_eq!(r.told(), Vec::<String>::new());
        r.answers("cancel", CANCEL_WORKING);
        r.pass(1).await;
        assert_eq!(r.state(), "cancelled", "{name}: at a closed gate too");
    }
}

#[tokio::test(start_paused = true)]
async fn a_press_that_cannot_be_written_says_so_whatever_discord_heard() {
    let r = rig("unwritten");
    r.hand_over().await;
    let id = r.cancel_button();
    r.bot.children().set_open(false);
    r.sql(
        "CREATE TRIGGER fails BEFORE UPDATE ON job WHEN NEW.cancel_why = 'person'
         BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;",
    );
    let before = r.row();
    assert_eq!(r.press(&id).await.as_deref(), Some(UNWRITTEN));
    assert_eq!(r.told(), Vec::<String>::new());
    // A reply to a press that Discord did not hear of is lost, so it is a message of its own.
    r.discord.acks(Ack::Fails);
    assert_eq!(r.press(&id).await, None);
    assert_eq!(r.told(), [UNWRITTEN]);
    assert_eq!(r.row(), before);
    r.discord.acks(Ack::Taken);
    r.sql("DROP TRIGGER fails;");
    r.cancel().await;
    assert!(r.by_person());
}

#[tokio::test(start_paused = true)]
async fn a_press_that_finds_nothing_to_end_says_so_and_writes_nothing() {
    // A second press, while the desk is asked and once it has answered.
    let r = rig("again");
    r.hand_over().await;
    let id = r.cancel_button();
    r.cancel().await;
    let before = r.row();
    assert_eq!(r.press(&id).await.as_deref(), Some(ALREADY));
    assert_eq!(r.row(), before);
    r.answers("cancel", CANCEL_WORKING);
    r.pass(1).await;
    let before = r.row();
    assert_eq!(r.press(&id).await.as_deref(), Some(ALREADY));
    assert_eq!(r.row(), before);

    // After a page was held back.
    let r = rig("again-withheld");
    r.hand_over().await;
    r.bot.children().set_open(false);
    r.answers("show", DONE);
    r.pass(31).await;
    let id = r.cancel_button();
    r.cancel().await;
    let before = r.row();
    assert_eq!(r.press(&id).await.as_deref(), Some(ALREADY));
    assert_eq!(r.row(), before);

    // After the page was told, and after an end with none.
    for (name, answer) in [("told", DONE), ("failed", ERROR)] {
        let r = rig(&format!("over-{name}"));
        r.hand_over().await;
        let id = r.cancel_button();
        r.answers("show", answer);
        r.pass(31).await;
        assert!(r.get("told_at").is_some(), "{name}");
        assert_eq!(r.card().buttons, [], "{name}");
        let before = r.row();
        assert_eq!(r.press(&id).await.as_deref(), Some(OVER), "{name}");
        assert_eq!(r.row(), before, "{name}");
    }
}

/// The command did not start, and the card still shows the button of the moment before.
#[tokio::test(start_paused = true)]
async fn a_press_on_a_row_that_went_back_dismisses_it() {
    let r = rig("went-back");
    r.hand_over().await;
    let id = r.cancel_button();
    r.sql("UPDATE job SET state = 'offered', called_at = NULL, wait_from = NULL, taken = 0;");
    assert_eq!(r.press(&id).await, None);
    assert_eq!(r.state(), "dismissed");
    r.says(DISMISSED, &[]);
    assert_eq!(r.press(&id).await.as_deref(), Some(WAS_DISMISSED));
    assert_eq!((r.runs("ask"), r.runs("cancel")), (1, 0));
}

// ---- the button comes before the page

#[tokio::test(start_paused = true)]
async fn a_card_from_before_of_a_job_under_way_gets_the_button() {
    let r = rig("before-open");
    r.hand_over().await;
    r.discord.strip();
    r.sql("UPDATE job_card SET drawn = '2:open::false:';");
    settle(WAKE).await;
    r.cancel().await;
    assert!(r.by_person());
    assert_eq!(r.cards().len(), 1);
}

/// The job is done and not told, and its card has no button: what the card showed last is of a kureha of
/// before, or of the moment before the press.
#[tokio::test(start_paused = true)]
async fn a_card_without_the_button_gets_it_before_the_page_goes_out() {
    for name in ["before", "offered"] {
        let r = rig(&format!("first-{name}"));
        let take = r.offered().await;
        let drawn = match name {
            "before" => "2:open::false:working".to_string(),
            _ => r.drawn(),
        };
        r.bot.handle(press(&take)).await.unwrap();
        settle(2).await;
        r.discord.fates([Fate::Held(Box::new(Fate::Taken))]);
        r.ended_unseen(&format!("'{drawn}'"));
        r.is_held().await;
        assert_eq!(r.told(), Vec::<String>::new());
        let id = r.cancel_button();
        r.bot.handle(press(&id)).await.unwrap();
        assert!(r.withheld(), "{name}");
        r.discord.let_go();
        settle(WAKE * 2).await;
        assert_eq!(r.told().len(), 1, "{name}: the frame alone");
        r.says(WITHHELD, &[COST_25, FOR_GOOD]);
        assert_eq!(r.cards().len(), 1);
    }
}

/// What the message shows is not known after a crash in an edit, which may still arrive: the card goes
/// anew, and then the page.
#[tokio::test(start_paused = true)]
async fn after_a_crash_in_an_edit_a_new_card_comes_before_the_page() {
    let r = rig("first-crash");
    r.hand_over().await;
    let old = r.cancel_button();
    let settings = r.set(&[]);
    r.task.abort();
    settle(1).await;
    r.ended_unseen("NULL");
    r.discord.fates([Fate::Held(Box::new(Fate::Taken))]);
    let r = r.restart(settings).await;
    r.is_held().await;
    assert_eq!(r.cards().len(), 2);
    let new = r.cancel_button();
    assert_ne!(old, new);
    // The late edit changes the old message alone.
    let late = r.card().text;
    r.discord.messages.lock().unwrap()[0].text = late;
    assert_eq!(r.press(&old).await.as_deref(), Some(OLD));
    r.bot.handle(press(&new)).await.unwrap();
    assert!(r.withheld());
    r.discord.let_go();
    settle(WAKE * 2).await;
    assert_eq!(r.told().len(), 1, "the frame alone");
    r.says(WITHHELD, &[COST_25, FOR_GOOD]);
}

#[tokio::test(start_paused = true)]
async fn a_card_that_discord_does_not_take_holds_no_page_back() {
    let r = rig("first-no-card");
    r.hand_over().await;
    r.cancel_button();
    r.discord.no_cards.store(true, Ordering::SeqCst);
    r.ended_unseen("'2:open::false:working'");
    settle(WAKE).await;
    assert_eq!(r.told().len(), 2, "the frame and the page");
    assert_eq!(r.told()[1], PAGE);
    r.discord.no_cards.store(false, Ordering::SeqCst);
    settle(WAKE * 8).await;
    assert_eq!(r.told().len(), 2, "it comes once");
    r.says(TOLD, &[COST_25]);
}
