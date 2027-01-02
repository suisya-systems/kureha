//! kureha#321: the person is told, once and once when it is over, that the outside program cannot be
//! read or that its service does not run, and in one DM why look-ups are off.
//!
//! Driven through `Bot::handle`, `Bot::look_up_loop`, `gate::run`, `Jobs::pass` and the record, with
//! stand-ins for Discord and the model. The desk is a shell script that prints what a test puts beside
//! it, made from `tests/fixtures/desk/`. Every text is made up; no case needs a port.

use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::bot::desk::{self, Caller, Settings};
use kureha::bot::job::Jobs;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing, gate,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use serde_json::{Value, json};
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
const DONE: &str = include_str!("fixtures/desk/show-done.json");
const ENDED: &str = include_str!("fixtures/desk/show-cancelled.json");
const CANCELLING: &str = include_str!("fixtures/desk/cancel-working.json");
const OTHER_DESK: &str = include_str!("fixtures/desk/show-refused-desk.json");

/// The desk and the folder of the captures, and another desk.
const D: &str = "0123456789abcdef0123456789abcdef";
const D2: &str = "fedcba9876543210fedcba9876543210";
const F: &str = "/home/example/.local/share/shirabe";

const PERSON: u64 = 1;
const DM: u64 = 1001;
const TAKE: &str = "この内容で渡す";
const CANCEL: &str = "中止";

const BACK: &str = "調べもの係の様子をまた読めるようになりました。";
const UP: &str = "調べもの係のサービスがまた動いています。";
const ON: &str = "調べものが、また使えるようになりました。";
const NOTHING: [&str; 0] = [];

fn unread(minutes: u64) -> String {
    format!(
        "調べもの係の様子を {minutes} 分のあいだ読めていません。頼んだものは残っていて、読めるまで聞き直します。"
    )
}

fn down(minutes: u64) -> String {
    format!(
        "調べもの係のサービスが動いていないようです（{minutes} 分以内に動いた記録がありません）。進行中の調べものと、その費用の確定は、動くまで進みません。"
    )
}

fn off(causes: &str) -> String {
    format!("調べものは、いま使えません（ほかの機能はそのまま動きます）：{causes}")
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

#[derive(Debug, Clone)]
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

fn is_card(msg: &Shown) -> bool {
    msg.text.contains("**調べもの #")
}

/// Whether the text is one of the DMs this file is about.
fn is_ours(text: &str) -> bool {
    !text.contains("調べもの #")
        && (text.starts_with("調べもの係の")
            || text.starts_with("調べものは、いま使えません（ほかの機能")
            || text.starts_with("調べものが、また"))
}

#[derive(Default)]
struct StandIn {
    messages: Mutex<Vec<Shown>>,
    /// How many of this file's DMs to come are not taken.
    refuses: AtomicUsize,
    /// How many of this file's DMs were tried.
    tried: AtomicUsize,
    /// The next of them waits until [`StandIn::go`], and is then not taken.
    holds: AtomicBool,
    go: Notify,
}

impl StandIn {
    async fn take(&self, msg: Shown) -> Result<Option<u64>, String> {
        if is_ours(&msg.text) {
            self.tried.fetch_add(1, Ordering::SeqCst);
            if self.holds.swap(false, Ordering::SeqCst) {
                self.go.notified().await;
                return Err("no answer".to_string());
            }
            let one = |n: usize| n.checked_sub(1);
            if self
                .refuses
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, one)
                .is_ok()
            {
                return Err("no answer".to_string());
            }
        }
        let mut messages = self.messages.lock().unwrap();
        messages.push(msg);
        Ok(Some(messages.len() as u64))
    }

    fn change(&self, id: u64, msg: Shown) {
        self.messages.lock().unwrap()[id as usize - 1] = msg;
    }

    fn ours(&self) -> Vec<String> {
        let all = self.messages.lock().unwrap();
        all.iter()
            .filter(|m| is_ours(&m.text))
            .map(|m| m.text.clone())
            .collect()
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.take(plain(msg)).await.map(|_| ())
    }
    async fn send_note(&self, _: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        self.take(plain(msg)).await
    }
    async fn edit(&self, _: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        self.change(id, plain(msg));
        Ok(())
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        let sent = self.take(shown(&msg.components)).await;
        sent.map(|_| ()).map_err(LaidError::Failed)
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let sent = self.take(shown(&msg.components)).await;
        sent.map_err(LaidError::Failed)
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

#[derive(Clone, Default)]
struct Quiet;

impl Model for Quiet {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok("an answer".to_string())
    }
}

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

type Changed<'a> = &'a [(&'a str, Option<&'a str>)];

/// The settings as a start reads them from the environment, with `changed` in place of its own.
fn read(root: &Path, changed: Changed) -> Settings {
    let command = json!([root.join("desk/desk").display().to_string()]).to_string();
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

/// A folder with a desk of its own and a record.
fn world(name: &str) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("job-health-{name}"));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("desk");
    std::fs::create_dir_all(&dir).unwrap();
    // `$3` is the desk it is asked for, `$5` the job's key on every command but `ask`.
    let text = format!(
        "#!/bin/sh\ncd '{}' || exit 9\ncat > /dev/null\n\
         if [ -f \"hold.$5\" ]; then\n  while [ -f \"hold.$5\" ]; do sleep 0.05; done\n  echo nonsense\n  exit 0\nfi\n\
         if [ -f \"$1.$3\" ]; then cat \"$1.$3\"; else cat \"$1\"; fi\n",
        dir.display()
    );
    // Written under another name: no other test's child holds the command open for writing.
    std::fs::write(dir.join("new"), text).unwrap();
    let mode = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(dir.join("new"), mode).unwrap();
    std::fs::rename(dir.join("new"), dir.join("desk")).unwrap();
    for (verb, answer) in [("who", WHO), ("ask", ASKED), ("show", WAITING)] {
        std::fs::write(dir.join(verb), answer).unwrap();
    }
    let conn = store::open(&root.join("kureha.db")).unwrap();
    conn.execute(
        "INSERT INTO desk_folder (account, path, at) VALUES (1, ?1, '2026-01-01T00:00:00Z')",
        [F],
    )
    .unwrap();
    root
}

struct Rig {
    root: PathBuf,
    now: Arc<Mutex<Timestamp>>,
    discord: Arc<StandIn>,
    jobs: Arc<Jobs>,
    bot: Bot<StandIn, Quiet>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.tasks.iter().for_each(JoinHandle::abort);
    }
}

/// A run of the bot with its loops, told to warn after `limit` seconds. The thread that follows the
/// jobs is the test's own [`Rig::pass`].
async fn start(
    root: PathBuf,
    now: Arc<Mutex<Timestamp>>,
    discord: Arc<StandIn>,
    settings: Settings,
    limit: u64,
) -> Rig {
    let path = root.join("kureha.db");
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let zone = TimeZone::fixed(tz::offset(9));
    // The deadline of a call: only a hang reaches it.
    let caller = Caller::within(Arc::new(Quiet), Duration::from_secs(120));
    let jobs = Jobs::new(&path, settings, zone.clone(), caller, Arc::new(Quiet)).unwrap();
    let clock = now.clone();
    let jobs = Arc::new(jobs.with_clock(move || *clock.lock().unwrap()));
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), Quiet, Arc::new(Quiet), events);
    bot.set_clock(Arc::new(Wall(now.clone())));
    bot.set_time_zone(zone);
    bot.set_unreadable_limit(Duration::from_secs(limit));
    bot.set_look_ups(jobs.clone());
    let looper = bot.clone();
    let tasks = vec![
        tokio::spawn(async move { looper.look_up_loop().await }),
        tokio::spawn(gate::run(bot.clone())),
    ];
    settle(3).await;
    Rig {
        root,
        now,
        discord,
        jobs,
        bot,
        tasks,
    }
}

fn clock() -> Arc<Mutex<Timestamp>> {
    Arc::new(Mutex::new("2026-12-26T05:05:00Z".parse().unwrap()))
}

async fn rig_with(name: &str, changed: Changed<'_>, limit: u64) -> Rig {
    let root = world(name);
    let settings = read(&root, changed);
    start(root, clock(), Arc::default(), settings, limit).await
}

async fn rig(name: &str, limit: u64) -> Rig {
    rig_with(name, &[], limit).await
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

impl Rig {
    /// Ends this run and begins another on the same record, the same DM and the same desk.
    async fn restart(self, changed: Changed<'_>) -> Rig {
        let (root, now) = (self.root.clone(), self.now.clone());
        let discord = self.discord.clone();
        let settings = read(&root, changed);
        drop(self);
        settle(1).await;
        start(root, now, discord, settings, 120).await
    }

    async fn say(&self, text: &str) {
        self.bot.handle(dm(text)).await.unwrap();
        settle(3).await;
    }

    async fn press_card(&self, label: &str) {
        let found = {
            let all = self.discord.messages.lock().unwrap();
            let card = all.iter().rev().find(|m| is_card(m)).expect("no card");
            let button = card.buttons.iter().find(|b| b.0 == label);
            button.expect("no button").1.clone()
        };
        self.bot.handle(press(&found)).await.unwrap();
        settle(3).await;
    }

    /// Asks for `text` and hands it over.
    async fn hand_over(&self, text: &str) {
        self.say(&format!("調べて：{text}")).await;
        self.press_card(TAKE).await;
    }

    fn answers(&self, file: &str, answer: &str) {
        std::fs::write(self.root.join("desk").join(file), answer).unwrap();
    }

    fn advance(&self, secs: i64) {
        *self.now.lock().unwrap() += SignedDuration::from_secs(secs);
    }

    /// 31 seconds later the jobs that are due are asked about, and the loops look.
    async fn pass(&self) {
        self.advance(31);
        let jobs = self.jobs.clone();
        let look = move || {
            for thread in jobs.pass().unwrap() {
                thread.join().unwrap();
            }
        };
        tokio::task::spawn_blocking(look).await.unwrap();
        settle(3).await;
    }

    async fn passes(&self, n: usize) {
        for _ in 0..n {
            self.pass().await;
        }
    }

    /// `show` answers `answer`, `n` times over.
    async fn shows(&self, answer: &str, n: usize) {
        self.answers("show", answer);
        self.passes(n).await;
    }

    /// `answer` with the service last alive `age` seconds before the next question.
    fn seen(&self, answer: &str, age: i64) -> String {
        let at = self.now.lock().unwrap().as_second() + 31 - age;
        with(answer, "/job/runner_seen_at", json!(at))
    }

    /// `show` answers with a service last alive `age` seconds before.
    async fn alive(&self, answer: &str, age: i64) {
        self.answers("show", &self.seen(answer, age));
        self.pass().await;
    }

    fn told(&self) -> Vec<String> {
        self.discord.ours()
    }

    fn db(&self) -> Connection {
        store::open(&self.root.join("kureha.db")).unwrap()
    }

    fn sql(&self, sql: &str) {
        self.db().execute_batch(sql).unwrap();
    }

    /// The details of the `desk_told` events.
    fn records(&self) -> Vec<String> {
        let all = store::events(&self.db(), None).unwrap();
        all.into_iter()
            .filter(|e| e.kind == "desk_told")
            .map(|e| e.detail)
            .collect()
    }
}

// ---- the desk cannot be read

#[tokio::test(start_paused = true)]
async fn a_desk_that_cannot_be_read_is_told_once_and_once_when_it_is_back() {
    // The questions are 31 s apart: so many failed ones do not yet span the limit.
    for (limit, short) in [(120, 4), (300, 10)] {
        let rig = rig(&format!("unread-{limit}"), limit).await;
        rig.hand_over("灯台の高さ").await;
        rig.shows("nonsense", short).await;
        assert_eq!(rig.told(), NOTHING, "{limit}");
        rig.passes(1).await;
        assert_eq!(rig.told(), [unread(limit / 60)]);
        rig.passes(3).await;
        assert_eq!(rig.told().len(), 1);
        rig.shows(WAITING, 3).await;
        assert_eq!(rig.told(), [unread(limit / 60), BACK.to_string()]);
    }
}

#[tokio::test(start_paused = true)]
async fn an_answer_of_another_desk_is_a_failed_read() {
    let rig = rig("other-desk", 120).await;
    rig.hand_over("灯台の高さ").await;
    rig.shows(OTHER_DESK, 5).await;
    assert_eq!(rig.told(), [unread(2)]);
}

#[tokio::test(start_paused = true)]
async fn short_failures_and_two_jobs_far_apart_give_no_warning() {
    let rig = rig("short", 120).await;
    rig.hand_over("灯台の高さ").await;
    rig.shows("nonsense", 3).await;
    rig.shows(WAITING, 1).await;
    rig.shows("nonsense", 3).await;
    rig.shows(DONE, 2).await;
    rig.advance(7200);
    rig.passes(1).await;
    rig.shows(WAITING, 1).await;
    rig.hand_over("橋の長さ").await;
    rig.shows("nonsense", 1).await;
    assert_eq!(rig.told(), NOTHING);
    rig.passes(4).await;
    assert_eq!(rig.told(), [unread(2)]);
}

#[tokio::test(start_paused = true)]
async fn one_failed_question_about_an_ended_job_asked_hourly_is_no_warning() {
    let rig = rig("hourly", 120).await;
    rig.hand_over("灯台の高さ").await;
    rig.shows(&not_final(DONE), 1).await;
    rig.advance(3700);
    rig.shows(&not_final(DONE), 1).await;
    rig.advance(3700);
    rig.shows("nonsense", 1).await;
    assert_eq!(rig.told(), NOTHING);
    rig.advance(3700);
    rig.passes(1).await;
    assert_eq!(rig.told(), [unread(2)]);
}

#[tokio::test(start_paused = true)]
async fn a_good_answer_of_one_desk_says_nothing_of_another() {
    let rig = rig("two-desks", 120).await;
    rig.hand_over("灯台の高さ").await;
    rig.shows(&not_final(DONE), 1).await;
    for (file, answer) in [("who", WHO), ("ask", ASKED)] {
        rig.answers(file, &answer.replace(D, D2));
    }
    rig.hand_over("橋の長さ").await;
    rig.answers(&format!("show.{D2}"), &WAITING.replace(D, D2));
    rig.shows("nonsense", 8).await;
    assert_eq!(rig.told(), [unread(2)]);
}

#[tokio::test(start_paused = true)]
async fn an_older_answer_that_comes_after_a_newer_one_changes_nothing() {
    let rig = rig("order", 0).await;
    rig.hand_over("灯台の高さ").await;
    rig.shows(&not_final(DONE), 1).await;
    rig.hand_over("橋の長さ").await;
    let key: String = rig
        .db()
        .query_row("SELECT key FROM job WHERE id = 2", [], |r| r.get(0))
        .unwrap();
    let hold = rig.root.join(format!("desk/hold.{key}"));
    std::fs::write(&hold, "").unwrap();
    rig.answers("show", &not_final(DONE));
    rig.advance(31);
    let jobs = rig.jobs.clone();
    // The job under way is asked about first, and its answer is held back.
    let held = tokio::task::spawn_blocking(move || {
        let mut threads = jobs.pass().unwrap();
        assert_eq!(threads.len(), 2);
        threads.pop().unwrap().join().unwrap();
        threads.pop().unwrap()
    })
    .await
    .unwrap();
    std::fs::remove_file(&hold).unwrap();
    tokio::task::spawn_blocking(move || held.join().unwrap())
        .await
        .unwrap();
    settle(3).await;
    assert_eq!(rig.told(), NOTHING);
    rig.shows("nonsense", 1).await;
    assert_eq!(rig.told(), [unread(0)]);
}

#[tokio::test(start_paused = true)]
async fn a_failed_cancel_from_memory_counts() {
    let rig = rig("memory", 0).await;
    rig.hand_over("灯台の高さ").await;
    rig.press_card(CANCEL).await;
    rig.sql(
        "CREATE TRIGGER fails BEFORE UPDATE ON job WHEN NEW.asked_no <> OLD.asked_no
         BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;",
    );
    rig.answers("cancel", "nonsense");
    rig.passes(5).await;
    assert_eq!(rig.told(), [unread(0)]);
}

// ---- its service does not run

#[tokio::test(start_paused = true)]
async fn a_service_that_does_not_run_is_told_once_and_once_when_it_is_back() {
    // The age that is still fresh at the limit, and one that is not.
    for (limit, fresh, stale) in [(120, 100, 200), (300, 200, 400)] {
        let rig = rig(&format!("service-{limit}"), limit).await;
        rig.hand_over("灯台の高さ").await;
        rig.alive(WAITING, fresh).await;
        rig.alive(WAITING, fresh).await;
        rig.alive(WAITING, stale).await;
        assert_eq!(rig.told(), NOTHING, "{limit}");
        rig.alive(WAITING, stale).await;
        assert_eq!(rig.told(), [down(limit / 60)]);
        rig.alive(WAITING, stale).await;
        assert_eq!(rig.told().len(), 1);
        rig.alive(WAITING, fresh).await;
        rig.alive(WAITING, fresh).await;
        assert_eq!(rig.told(), [down(limit / 60), UP.to_string()]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_service_that_never_ran_is_told_too() {
    let rig = rig("never-ran", 120).await;
    rig.hand_over("灯台の高さ").await;
    let never = with(WAITING, "/job/runner_seen_at", Value::Null);
    rig.shows(&never, 2).await;
    assert_eq!(rig.told(), [down(2)]);
}

#[tokio::test(start_paused = true)]
async fn a_finished_job_that_waits_for_its_cost_warns_of_the_service() {
    let rig = rig("cost-waits", 120).await;
    rig.hand_over("灯台の高さ").await;
    rig.alive(&not_final(DONE), 500).await;
    rig.alive(&not_final(DONE), 500).await;
    assert_eq!(rig.told(), [down(2)]);
}

#[tokio::test(start_paused = true)]
async fn two_answers_at_once_or_of_two_jobs_do_not_confirm_each_other() {
    let rig = rig("at-once", 120).await;
    rig.hand_over("灯台の高さ").await;
    rig.alive(DONE, 500).await;
    rig.passes(1).await;
    rig.hand_over("橋の長さ").await;
    rig.alive(&not_final(DONE), 500).await;
    assert_eq!(rig.told(), NOTHING, "one answer of each of two jobs");
    rig.answers("show", WAITING);
    rig.hand_over("塔の古さ").await;
    rig.alive(WAITING, 0).await;
    // Both rows are asked about in one pass.
    rig.alive(&not_final(DONE), 500).await;
    assert_eq!(rig.told(), NOTHING, "two answers at once");
    rig.alive(&not_final(DONE), 500).await;
    assert_eq!(rig.told(), [down(2)]);
}

#[tokio::test(start_paused = true)]
async fn a_warning_is_not_sent_once_nothing_is_left_to_ask() {
    let rig = rig("void", 120).await;
    rig.hand_over("灯台の高さ").await;
    rig.say("停止").await;
    for _ in 0..2 {
        rig.answers("cancel", &rig.seen(CANCELLING, 500));
        rig.passes(1).await;
    }
    rig.answers("cancel", &rig.seen(ENDED, 500));
    rig.passes(2).await;
    rig.say("再開").await;
    settle(60).await;
    assert_eq!(rig.told(), NOTHING);
    rig.hand_over("橋の長さ").await;
    rig.alive(WAITING, 500).await;
    rig.alive(WAITING, 500).await;
    assert_eq!(rig.told(), [down(2)]);
}

// ---- what is on its way

#[tokio::test(start_paused = true)]
async fn a_queued_dm_whose_state_turned_is_dropped() {
    let rig = rig("turned", 120).await;
    rig.hand_over("灯台の高さ").await;
    rig.discord.refuses.store(1, Ordering::SeqCst);
    rig.shows("nonsense", 5).await;
    rig.shows(WAITING, 1).await;
    settle(120).await;
    assert_eq!(rig.told(), NOTHING, "the warning");
    rig.shows("nonsense", 5).await;
    assert_eq!(rig.told(), [unread(2)]);
    rig.discord.refuses.store(1, Ordering::SeqCst);
    rig.shows(WAITING, 1).await;
    rig.shows("nonsense", 1).await;
    settle(120).await;
    assert_eq!(rig.told(), [unread(2)], "the recovery");
    rig.shows(WAITING, 1).await;
    assert_eq!(rig.told(), [unread(2), BACK.to_string()]);
}

#[tokio::test(start_paused = true)]
async fn a_dm_that_is_not_taken_waits_for_its_retry() {
    let rig = rig("retry", 120).await;
    rig.hand_over("灯台の高さ").await;
    rig.discord.refuses.store(1, Ordering::SeqCst);
    rig.shows("nonsense", 5).await;
    settle(15).await;
    assert_eq!(rig.discord.tried.load(Ordering::SeqCst), 1);
    settle(30).await;
    assert_eq!(rig.discord.tried.load(Ordering::SeqCst), 2);
    assert_eq!(rig.told(), [unread(2)]);
}

// ---- look-ups off

#[tokio::test(start_paused = true)]
async fn each_wrong_limit_is_named_without_its_value() {
    let limits = [
        desk::JOB_MINUTES,
        desk::JOB_COST,
        desk::WAIT_HOURS,
        desk::MONTH_COST,
        desk::CURRENCY,
        desk::STOP_WORK_MINUTES,
        desk::STOP_HOURS,
    ];
    for (at, name) in limits.into_iter().enumerate() {
        let wrong = [
            (None, "がありません", "unset"),
            (Some("sk-unreadable"), "が読めません", "unreadable"),
        ];
        for (value, words, kind) in wrong {
            let rig = rig_with(&format!("limit-{at}-{kind}"), &[(name, value)], 120).await;
            let told = rig.told();
            assert_eq!(told.len(), 1, "{name} {kind}: {told:?}");
            assert!(told[0].starts_with(&off(&format!("{name} {words}"))));
            let records = rig.records();
            assert_eq!(records.len(), 1);
            assert!(records[0].starts_with(&format!("causes={name}:{kind} notice=")));
            assert!(!format!("{told:?}{records:?}").contains("sk-unreadable"));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn every_cause_stands_in_one_dm() {
    let changed = [
        (desk::JOB_COST, None),
        (desk::CURRENCY, Some("sk-unreadable")),
        (desk::STOP_WORK_MINUTES, Some("20")),
    ];
    let three = rig_with("three", &changed, 120).await;
    assert_eq!(
        three.told(),
        [off(
            "KUREHA_DESK_JOB_COST がありません（金額を、小数点以下 6 桁までの正の数で書きます）、\
             KUREHA_DESK_CURRENCY が読めません（通貨を、アルファベットの大文字 3 字で書きます）、\
             KUREHA_DESK_STOP_WORK_MINUTES が KUREHA_DESK_JOB_MINUTES より長くありません\
             （いまは 20 分と 20 分）"
        )]
    );
    let pair = rig_with("pair", &[(desk::STOP_HOURS, Some("24"))], 120).await;
    let told = pair.told();
    assert_eq!(told.len(), 1);
    assert!(told[0].contains("KUREHA_DESK_STOP_HOURS が"), "{told:?}");
    let command = rig_with("command", &[(desk::COMMAND, Some("sk-unreadable"))], 120).await;
    let told = command.told();
    assert_eq!(told.len(), 1);
    assert!(told[0].starts_with(&off("KUREHA_DESK が読めません")));
    assert!(!format!("{told:?}{:?}", command.records()).contains("sk-unreadable"));
}

#[tokio::test(start_paused = true)]
async fn the_causes_are_told_anew_only_when_they_change() {
    let zero: Changed = &[(desk::JOB_COST, Some("0"))];
    let rig = rig_with("anew", zero, 120).await;
    assert_eq!(rig.told().len(), 1);
    let rig = rig.restart(zero).await;
    assert_eq!(rig.told().len(), 1, "a second start");
    let rig = rig.restart(&[(desk::JOB_COST, None)]).await;
    assert_eq!(rig.told().len(), 2, "another fault");
    let rig = rig.restart(&[]).await;
    assert_eq!(rig.told().len(), 3);
    assert_eq!(rig.told()[2], ON);
    let rig = rig.restart(&[]).await;
    assert_eq!(rig.told().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn with_the_desk_unset_nothing_is_said_and_what_was_told_is_cleared() {
    let unset: Changed = &[(desk::COMMAND, None)];
    let zero: Changed = &[(desk::JOB_COST, Some("0"))];
    let never = rig_with("never-set", unset, 120).await;
    assert_eq!(never.told(), NOTHING);
    assert_eq!(never.records(), NOTHING);
    let rig = rig_with("cleared", zero, 120).await;
    rig.say("停止").await;
    // Stopped from its start to its end.
    let rig = rig.restart(unset).await;
    let last = rig.records().pop();
    assert_eq!(last.as_deref(), Some("causes=cleared"));
    let rig = rig.restart(zero).await;
    assert_eq!(rig.told().len(), 1);
    rig.say("再開").await;
    assert_eq!(rig.told().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_dm_that_a_stop_dropped_comes_after_the_resume() {
    for in_flight in [false, true] {
        let root = world(&format!("dropped-{in_flight}"));
        let settings = read(&root, &[(desk::JOB_COST, Some("0"))]);
        let discord: Arc<StandIn> = Arc::default();
        discord.holds.store(in_flight, Ordering::SeqCst);
        discord.refuses.store(1, Ordering::SeqCst);
        let rig = start(root, clock(), discord, settings, 120).await;
        rig.say("停止").await;
        if in_flight {
            rig.discord.go.notify_one();
        }
        rig.discord.refuses.store(0, Ordering::SeqCst);
        settle(60).await;
        assert_eq!(rig.told(), NOTHING);
        rig.say("再開").await;
        settle(60).await;
        assert_eq!(rig.told().len(), 1, "in flight: {in_flight}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_dm_still_queued_at_a_start_is_not_sent_after_a_change() {
    let zero: Changed = &[(desk::JOB_COST, Some("0"))];
    let after: [(&str, Changed, usize); 3] = [
        ("repair", &[], 0),
        ("another", &[(desk::CURRENCY, None)], 1),
        ("unset", &[(desk::COMMAND, None)], 0),
    ];
    for (name, changed, told) in after {
        let root = world(&format!("queued-{name}"));
        let settings = read(&root, zero);
        let discord: Arc<StandIn> = Arc::default();
        discord.refuses.store(usize::MAX, Ordering::SeqCst);
        let rig = start(root, clock(), discord, settings, 120).await;
        assert_eq!(rig.records().len(), 1, "{name}");
        let discord = rig.discord.clone();
        let rig = rig.restart(changed).await;
        discord.refuses.store(0, Ordering::SeqCst);
        settle(120).await;
        let all = rig.told();
        assert_eq!(all.len(), told, "{name}: {all:?}");
        assert!(all.iter().all(|t| !t.contains("KUREHA_DESK_JOB_COST")));
    }
}
