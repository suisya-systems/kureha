//! kureha#324: a stop ends the look-ups under way outside, for good. It marks them in the transaction that
//! closes the gate, its reply waits for no desk, and where the record does not take the mark the desk is
//! asked from memory. The reply to the resume says what became of each; nothing is started again, and a page
//! from before the stop still comes.
//!
//! Driven through `Bot::handle`, `Bot::look_up_loop`, `Jobs::pass` and the record, with stand-ins for
//! Discord and the model. The desk is a shell script that prints what `tests/fixtures/desk/` holds. Every
//! text is made up; no case needs a port. A write that fails is a trigger in the database.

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
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

const WHO: &str = include_str!("fixtures/desk/who.json");
const ASKED: &str = include_str!("fixtures/desk/ask-waiting.json");
const WAITING: &str = include_str!("fixtures/desk/show-waiting.json");
const WORKING: &str = include_str!("fixtures/desk/show-working.json");
const DONE: &str = include_str!("fixtures/desk/show-done.json");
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
const FOR_GOOD: &str = "- それまでに使った費用と、外に渡した文は、取り戻せません。";

const UNSAVED: &str = "ただし、記録できていません。記録できる前に kureha が終わると、調べものが続き、ページが届くことがあります。";
const GATE_UNSAVED: &str = "ゲートを閉じたことを記録できませんでした。";
const STAYS_CLOSED: &str = "ゲートは閉じたままです";

/// What the reply to a stop that ends `n` look-ups says more.
fn ends(n: usize) -> String {
    format!(
        "外に頼んだ調べもの{n}件の中止を、調べもの係に頼みます。使った費用と、外に渡した文は、取り戻せません。"
    )
}

// What the reply to the resume says of one.

fn ended(id: i64) -> String {
    format!("調べもの #{id}：停止で中止しました。ページは送りません。")
}

fn not_begun(id: i64) -> String {
    format!("調べもの #{id}：停止で中止しました。調べものは始まっていません。")
}

fn asking(id: i64) -> String {
    format!(
        "調べもの #{id}：停止で中止を頼みました。調べもの係の答えがまだないので、答えがあるまでくり返します。"
    )
}

fn unwritten(id: i64) -> String {
    format!(
        "調べもの #{id}：停止で中止し、調べもの係は終わったと答えました。kureha の記録には、まだ書けていません。"
    )
}

/// The record takes no change of the gate to closed, no change of a job, and no question about one.
const GATE_FAILS: &str = "CREATE TRIGGER fails BEFORE UPDATE ON gate WHEN OLD.open = 1
     BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;";
const JOB_FAILS: &str = "CREATE TRIGGER fails BEFORE UPDATE ON job
     BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;";
const CLAIM_FAILS: &str =
    "CREATE TRIGGER fails BEFORE UPDATE ON job WHEN NEW.asked_no <> OLD.asked_no
     BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;";
const REPAIRED: &str = "DROP TRIGGER fails;";
/// A row that does not read as a whole.
const BROKEN: &str = "UPDATE job SET ended_at = 'no time';";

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

#[derive(Default)]
struct StandIn {
    /// Every message, as it is now; its id is its place from 1.
    messages: Mutex<Vec<Shown>>,
    /// No new layout is taken.
    plain_alone: AtomicBool,
}

impl StandIn {
    fn take(&self, channel: u64, msg: Shown) -> Result<Option<u64>, LaidError> {
        assert_eq!(channel, DM);
        if msg.laid && self.plain_alone.load(Ordering::SeqCst) {
            return Err(LaidError::Refused("400".to_string()));
        }
        let mut messages = self.messages.lock().unwrap();
        messages.push(msg);
        Ok(Some(messages.len() as u64))
    }

    fn change(&self, id: u64, msg: Shown) {
        self.messages.lock().unwrap()[id as usize - 1] = msg;
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.send_note(channel, msg).await.map(|_| ())
    }
    async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        self.take(channel, plain(msg)).map_err(|e| e.to_string())
    }
    async fn edit(&self, _: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        self.change(id, plain(msg));
        Ok(())
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(|_| ())
    }
    async fn send_laid_note(&self, channel: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        self.take(channel, shown(&msg.components))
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

/// A setting that is changed, and what it holds then.
type Changed = (&'static str, Option<&'static str>);

/// The ways look-ups are off while a job runs.
const OFF: [(&str, Changed); 3] = [
    ("limit", (desk::JOB_COST, Some("much"))),
    ("unread", (desk::COMMAND, Some("not a list"))),
    ("unset", (desk::COMMAND, None)),
];

/// The settings as a start reads them from the environment, with `changed` in place of its own.
fn read(command: &Path, changed: &[Changed]) -> Settings {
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

/// Writes the command of the desk: it reads its stdin whole, notes it and the verb, and prints the answer
/// it has for the verb; without one it fails. One that is held takes its answer first and prints it once
/// it is let go.
fn install(root: &Path) -> PathBuf {
    let dir = root.join("desk");
    std::fs::create_dir_all(&dir).unwrap();
    let text = format!(
        "#!/bin/sh\ncd '{}' || exit 9\necho \"$1\" >> runs\ncat >> \"stdin-$1\"\n\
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
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("job-stop-{name}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let command = install(&root);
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

/// Waits for what another task or process does, with the clock standing; the count is a hang watchdog.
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

fn is_card(msg: &Shown) -> bool {
    msg.text.contains("**調べもの #")
}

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

    async fn again(self) -> Rig {
        let settings = self.set(&[]);
        self.restart(settings).await
    }

    fn set(&self, changed: &[Changed]) -> Settings {
        read(&self.root.join("desk/desk"), changed)
    }

    /// Makes a card and gives the id of the button that hands its text over.
    async fn offered(&self) -> String {
        let text = format!("調べて：{ASK}");
        self.bot.handle(dm(&text)).await.unwrap();
        settle(2).await;
        let card = self.card();
        let take = card.buttons.iter().find(|b| b.0 == TAKE).unwrap();
        take.1.clone()
    }

    async fn hand_over(&self) {
        let take = self.offered().await;
        self.bot.handle(press(&take)).await.unwrap();
        settle(2).await;
    }

    /// A job under way in `state`; in `calling` its `ask` is held, and ends with what is given.
    async fn under_way(&self, state: &str) -> Option<JoinHandle<()>> {
        if state != "calling" {
            if state == "unknown" {
                self.fails("ask");
            }
            self.hand_over().await;
            assert_eq!(self.state(), state);
            return None;
        }
        let take = self.offered().await;
        self.hold("ask");
        let over = self.bot.handle(press(&take));
        self.wait_held().await;
        assert_eq!(self.state(), state);
        Some(over)
    }

    /// What is said to `word`, once that is over, with no moment more for anything else.
    async fn said_to(&self, word: &str) -> Vec<Shown> {
        let before = self.messages().len();
        self.bot.handle(dm(word)).await.unwrap();
        let new = self.messages().into_iter().skip(before);
        new.filter(|m| !is_card(m)).collect()
    }

    /// Stops, and gives the replies.
    async fn stop(&self) -> Vec<Shown> {
        let replies = self.said_to("停止").await;
        assert!(!self.bot.children().is_open());
        replies
    }

    /// Resumes, and gives the lines of the reply about look-ups.
    async fn resume(&self) -> Vec<String> {
        let replies = self.said_to("再開").await;
        assert!(self.bot.children().is_open());
        assert_eq!(replies.len(), 1, "{replies:#?}");
        about_jobs(&replies[0].text)
    }

    fn messages(&self) -> Vec<Shown> {
        self.discord.messages.lock().unwrap().clone()
    }

    fn card(&self) -> Shown {
        let mut all = self.messages().into_iter().filter(is_card);
        all.next_back().expect("no card")
    }

    /// The card says this, and has no button.
    fn says(&self, state: &str) {
        let now = self.card();
        assert!(now.text.starts_with(&format!("{state}\n")), "{}", now.text);
        assert!(now.text.contains(FOR_GOOD), "{}", now.text);
        assert_eq!(now.buttons, []);
    }

    /// What the DM holds of ends: everything beside the cards and the answers to a stop and a resume.
    fn told(&self) -> Vec<String> {
        let all = self.messages().into_iter();
        let own = |m: &Shown| m.text.contains("停止") || m.text.contains("再開しました");
        let all = all.filter(|m| !is_card(m) && !own(m));
        all.map(|m| m.text).collect()
    }

    /// Nothing of the job came or comes: one `ask` ever, no page, no message of an end.
    fn nothing_more(&self) {
        assert_eq!(self.runs("ask"), 1);
        assert_eq!(self.get("page"), None);
        assert_eq!(self.told(), Vec::<String>::new());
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

    /// Every command that ran, in order.
    fn ran(&self) -> Vec<String> {
        let runs = std::fs::read_to_string(self.root.join("desk/runs")).unwrap_or_default();
        runs.lines().map(String::from).collect()
    }

    fn runs(&self, verb: &str) -> usize {
        self.ran().iter().filter(|v| *v == verb).count()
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

    /// The value of `column` in the first job's row, as text.
    fn get(&self, column: &str) -> Option<String> {
        let sql = format!("SELECT CAST({column} AS TEXT) FROM job WHERE id = 1");
        self.db().query_row(&sql, [], |r| r.get(0)).unwrap()
    }

    fn state(&self) -> String {
        self.get("state").unwrap()
    }

    fn marked(&self) -> bool {
        self.get("cancel_asked_at").is_some()
    }

    /// As a crash leaves it in `state`: the question that was under way has the row.
    fn cut_off(&self, state: &str) {
        self.sql(&format!(
            "UPDATE job SET state = '{state}', asked_no = asked_no + 1, asked_at = called_at;"
        ));
    }
}

/// The lines of a reply that name a look-up, in either form.
fn about_jobs(reply: &str) -> Vec<String> {
    let all = reply.lines().filter(|l| l.contains("調べもの"));
    all.map(String::from).collect()
}

// ---- a job under way

/// A stop while a job is in `state`: what is written and said, and how the desk is asked until it has
/// answered.
async fn ends_under_way(state: &str) {
    let r = rig(&format!("under-way-{state}"));
    let over = r.under_way(state).await;
    let replies = r.stop().await;
    assert!(r.marked(), "{state}: written with the gate");
    assert_eq!(replies.len(), 1, "{replies:#?}");
    assert!(replies[0].laid);
    assert_eq!(about_jobs(&replies[0].text), [ends(1)]);
    assert_eq!(r.state(), state, "the desk was not heard yet");
    assert_eq!(r.runs("cancel"), 0);
    until("the card follows", || r.card().text.starts_with(CANCELLING)).await;
    if let Some(over) = over {
        r.release();
        over.await.unwrap();
    }

    // The next look asks, without the rest after the last question. It fails, then it has not ended.
    r.pass(1).await;
    assert_eq!(r.runs("cancel"), 1);
    r.says(CANCELLING);
    r.answers("cancel", WORKING);
    r.pass(31).await;
    assert_eq!(r.runs("cancel"), 2);
    r.says(CANCELLING);
    r.answers("cancel", CANCEL_WORKING);
    r.pass(31).await;
    assert_eq!((r.runs("cancel"), r.state()), (3, "cancelled".to_string()));
    r.says(CANCELLED);

    assert_eq!(r.resume().await, [ended(1)]);
    settle(WAKE).await;
    r.pass(31).await;
    assert_eq!(r.runs("cancel"), 3);
    r.nothing_more();

    // Said once: the next resume has nothing to say of it.
    let replies = r.stop().await;
    assert_eq!(about_jobs(&replies[0].text), Vec::<String>::new());
    assert_eq!(r.resume().await, Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn a_stop_while_the_text_goes_out_ends_the_job() {
    ends_under_way("calling").await;
}

#[tokio::test(start_paused = true)]
async fn a_stop_while_it_is_not_known_whether_the_text_arrived_ends_the_job() {
    ends_under_way("unknown").await;
}

#[tokio::test(start_paused = true)]
async fn a_stop_ends_a_job_that_was_taken() {
    ends_under_way("open").await;
}

#[tokio::test(start_paused = true)]
async fn the_resume_says_what_became_of_a_job_that_did_not_begin_or_is_still_asked_about() {
    // The desk never knew the key.
    let r = rig("not-begun");
    r.under_way("unknown").await;
    r.stop().await;
    r.answers("cancel", CANCEL_NONE);
    r.pass(1).await;
    assert_eq!(r.state(), "not_taken");
    assert_eq!(r.resume().await, [not_begun(1)]);
    r.nothing_more();

    // The desk has not answered; it is asked at the open gate too, and the page does not come.
    let r = rig("asking");
    r.under_way("open").await;
    r.stop().await;
    r.pass(1).await;
    assert_eq!(r.resume().await, [asking(1)]);
    r.answers("cancel", DONE);
    r.pass(31).await;
    assert_eq!((r.runs("cancel"), r.state()), (2, "cancelled".to_string()));
    settle(WAKE).await;
    r.nothing_more();
}

#[tokio::test(start_paused = true)]
async fn the_plain_replies_say_it_too() {
    let r = rig("plain");
    r.under_way("open").await;
    r.discord.plain_alone.store(true, Ordering::SeqCst);
    let replies = r.stop().await;
    assert!(!replies[0].laid);
    assert_eq!(about_jobs(&replies[0].text), [ends(1)]);
    assert_eq!(r.resume().await, [asking(1)]);
}

// ---- what a stop leaves as it is

#[tokio::test(start_paused = true)]
async fn a_page_from_before_the_stop_comes_after_the_resume() {
    let r = rig("untold");
    r.under_way("open").await;
    r.answers("show", DONE);
    r.passes(31).await.unwrap();
    let replies = r.stop().await;
    assert_eq!(about_jobs(&replies[0].text), Vec::<String>::new());
    assert_eq!((r.state(), r.marked()), ("done".to_string(), false));
    assert_eq!(r.get("told_at"), None);
    r.pass(31).await;
    settle(WAKE).await;
    assert_eq!(r.told(), Vec::<String>::new());
    assert_eq!(r.resume().await, Vec::<String>::new());
    settle(WAKE).await;
    assert_eq!(r.told().len(), 2, "the frame and the page");
    assert_eq!(r.told()[1], PAGE);
    assert_eq!((r.runs("ask"), r.runs("cancel")), (1, 0));
}

#[tokio::test(start_paused = true)]
async fn a_job_that_was_ended_before_is_not_counted_again_and_with_none_the_replies_are_the_same() {
    let with_none = rig("none");
    let (stop, resume) = (with_none.stop().await, with_none.said_to("再開").await);

    let r = rig("ended-before");
    r.under_way("open").await;
    let cancel = r.card().buttons[0].clone();
    assert_eq!(cancel.0, CANCEL);
    r.bot.handle(press(&cancel.1)).await.unwrap();
    let asked = r.get("cancel_asked_at");
    assert!(asked.is_some());
    *r.now.lock().unwrap() += SignedDuration::from_secs(5);
    assert_eq!(r.stop().await, stop);
    assert_eq!(r.get("cancel_asked_at"), asked);
    assert_eq!(r.said_to("再開").await, resume);
}

// ---- the desk

#[tokio::test(start_paused = true)]
async fn a_job_is_ended_with_the_settings_wrong_or_gone() {
    for (name, changed) in OFF {
        let r = rig(&format!("off-{name}"));
        r.under_way("open").await;
        let settings = r.set(&[changed]);
        let r = r.restart(settings).await;
        let replies = r.stop().await;
        assert_eq!(about_jobs(&replies[0].text), [ends(1)], "{name}");
        r.answers("cancel", CANCEL_WORKING);
        r.pass(1).await;
        assert_eq!(r.runs("cancel"), 1, "{name}");
        r.says(CANCELLED);
        assert_eq!(r.resume().await, [ended(1)], "{name}");
        r.nothing_more();
    }
}

#[tokio::test(start_paused = true)]
async fn at_a_closed_gate_the_desk_is_asked_and_handed_no_text() {
    let r = rig("closed");
    r.under_way("open").await;
    let second = r.offered().await;
    r.stop().await;
    let before = r.ran().len();
    for _ in 0..3 {
        r.pass(31).await;
    }
    r.bot.handle(press(&second)).await.unwrap();
    settle(WAKE).await;
    r.answers("cancel", CANCEL_WORKING);
    for _ in 0..3 {
        r.pass(31).await;
    }
    let ran = r.ran().split_off(before);
    assert!(ran.iter().any(|v| v == "cancel"), "{ran:?}");
    let asks = ["who", "show", "cancel", "forget"];
    assert!(ran.iter().all(|v| asks.contains(&v.as_str())), "{ran:?}");
    for verb in asks {
        let stdin = std::fs::read(r.root.join(format!("desk/stdin-{verb}")));
        assert!(stdin.unwrap_or_default().is_empty(), "{verb}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_desk_that_hangs_holds_back_no_reply() {
    let r = rig("hangs");
    r.under_way("open").await;
    r.hold("show");
    let look = r.passes(31);
    r.wait_held().await;
    let replies = r.stop().await;
    assert_eq!(about_jobs(&replies[0].text), [ends(1)]);
    assert_eq!(r.held().len(), 1, "it hangs still");
    r.release();
    look.await.unwrap();

    r.answers("cancel", CANCEL_WORKING);
    r.hold("cancel");
    let look = r.passes(1);
    r.wait_held().await;
    assert_eq!(r.stop().await.len(), 1);
    assert_eq!(r.resume().await, [asking(1)]);
    assert_eq!(r.held().len(), 1, "it hangs still");
    r.release();
    look.await.unwrap();
    assert_eq!(r.state(), "cancelled");
}

#[tokio::test(start_paused = true)]
async fn a_late_success_opens_nothing() {
    for verb in ["ask", "show"] {
        let r = rig(&format!("late-{verb}"));
        let look = if verb == "ask" {
            r.answers("ask", DONE);
            r.under_way("calling").await.unwrap()
        } else {
            r.under_way("open").await;
            r.hold("show");
            r.answers("show", DONE);
            let look = r.passes(31);
            r.wait_held().await;
            look
        };
        r.stop().await;
        r.release();
        look.await.unwrap();
        settle(WAKE).await;
        assert_eq!(r.state(), "cancelled", "{verb}");
        r.says(CANCELLED);
        assert_eq!(r.resume().await, [ended(1)], "{verb}");
        settle(WAKE).await;
        r.nothing_more();
    }
}

// ---- a record that does not take it

#[tokio::test(start_paused = true)]
async fn a_gate_that_cannot_be_written_closed_lets_no_text_out_after_a_resume_and_a_restart() {
    let r = rig("gate-fails");
    r.under_way("open").await;
    r.sql(GATE_FAILS);
    let replies = r.stop().await;
    assert_eq!(replies.len(), 2, "{replies:#?}");
    assert_eq!(about_jobs(&replies[0].text), [ends(1), UNSAVED.to_string()]);
    assert!(replies[1].text.contains(GATE_UNSAVED));
    assert!(!r.marked());
    r.answers("cancel", CANCEL_WORKING);
    r.pass(1).await;
    assert!(r.marked(), "the jobs alone can be written");
    assert_eq!(r.runs("cancel"), 1);
    r.pass(1).await;
    assert_eq!(r.state(), "cancelled");
    r.sql(REPAIRED);
    assert_eq!(r.resume().await, [ended(1)]);
    settle(WAKE).await;
    let r = r.again().await;
    r.answers("show", DONE);
    r.pass(31).await;
    settle(WAKE).await;
    r.nothing_more();
}

#[tokio::test(start_paused = true)]
async fn a_press_that_still_waits_hands_nothing_over_when_the_gate_cannot_be_written() {
    let r = rig("gate-fails-press");
    let take = r.offered().await;
    r.hold("who");
    let over = r.bot.handle(press(&take));
    r.wait_held().await;
    r.sql(GATE_FAILS);
    r.stop().await;
    r.release();
    over.await.unwrap();
    r.sql(REPAIRED);
    r.resume().await;
    settle(WAKE).await;
    let r = r.again().await;
    r.pass(31).await;
    assert_eq!((r.runs("ask"), r.state()), (0, "offered".to_string()));
}

#[tokio::test(start_paused = true)]
async fn a_mark_that_the_record_refuses_is_owed_and_the_desk_is_asked_all_the_same() {
    let r = rig("owed");
    r.under_way("open").await;
    r.sql(JOB_FAILS);
    let replies = r.stop().await;
    assert_eq!(replies.len(), 1, "the gate itself is written");
    assert_eq!(about_jobs(&replies[0].text), [ends(1), UNSAVED.to_string()]);
    r.pass(1).await;
    assert_eq!((r.runs("cancel"), r.marked()), (1, false));
    // It failed, so it is asked again, until the desk says that the job has ended.
    r.answers("cancel", CANCEL_WORKING);
    r.pass(20).await;
    assert_eq!(r.runs("cancel"), 1, "no sooner than any question");
    r.pass(11).await;
    assert_eq!(r.runs("cancel"), 2);
    r.pass(31).await;
    assert_eq!(r.runs("cancel"), 2);

    // The gate does not open over it.
    let replies = r.said_to("再開").await;
    assert!(replies[0].text.contains(STAYS_CLOSED), "{replies:#?}");
    assert!(!r.bot.children().is_open());

    r.sql(REPAIRED);
    r.pass(1).await;
    assert!(r.marked());
    assert_eq!((r.runs("cancel"), r.state()), (3, "cancelled".to_string()));
    r.says(CANCELLED);
    assert_eq!(r.resume().await, [ended(1)]);
    settle(WAKE).await;
    r.nothing_more();
}

#[tokio::test(start_paused = true)]
async fn the_resume_writes_a_mark_that_is_owed_before_the_gate_opens() {
    let r = rig("owed-resume");
    r.under_way("open").await;
    r.sql(JOB_FAILS);
    r.stop().await;
    r.sql(REPAIRED);
    assert!(!r.marked());
    assert_eq!(r.resume().await, [asking(1)]);
    assert!(r.marked());
    r.answers("show", DONE);
    r.answers("cancel", CANCEL_WORKING);
    r.pass(1).await;
    assert_eq!(r.state(), "cancelled");
    r.nothing_more();
}

/// A job whose mark is refused takes neither the closed gate nor the cancel of a waiting send with it.
#[tokio::test(start_paused = true)]
async fn a_refused_mark_costs_neither_the_closed_gate_nor_the_cancelled_sends() {
    let r = rig("owed-send");
    r.under_way("open").await;
    r.sql(
        "PRAGMA foreign_keys = OFF;
         INSERT INTO send (account, approval_id, kind, connector, operation, state, queued_at, send_after)
         VALUES (1, 1, 'reply', 'mail', 'reply', 'waiting', '2026-12-26T05:05:00Z',
             '2026-12-26T05:10:00Z');",
    );
    r.sql(JOB_FAILS);
    let replies = r.stop().await;
    assert_eq!(about_jobs(&replies[0].text), [ends(1), UNSAVED.to_string()]);
    let r = r.again().await;
    assert!(!r.bot.children().is_open(), "the closed gate was written");
    let send = "SELECT state FROM send";
    let send: String = r.db().query_row(send, [], |r| r.get(0)).unwrap();
    assert_eq!(send, "cancelled");
}

#[tokio::test(start_paused = true)]
async fn a_late_success_after_a_gate_that_was_not_written_opens_nothing() {
    let r = rig("late-gate-fails");
    r.under_way("open").await;
    r.hold("show");
    r.answers("show", DONE);
    let look = r.passes(31);
    r.wait_held().await;
    r.sql(GATE_FAILS);
    let replies = r.stop().await;
    assert!(replies[1].text.contains(GATE_UNSAVED), "{replies:#?}");
    assert!(!r.marked());
    // No pass between: the answer itself finds that a stop is owed.
    r.release();
    look.await.unwrap();
    assert_eq!(r.state(), "cancelled");
    r.sql(REPAIRED);
    assert_eq!(r.resume().await, [ended(1)]);
    settle(WAKE).await;
    r.nothing_more();
}

#[tokio::test(start_paused = true)]
async fn a_mark_refused_right_after_a_start_still_ends_the_job() {
    let r = rig("owed-start");
    r.under_way("open").await;
    r.sql(JOB_FAILS);
    let r = r.again().await;
    let replies = r.stop().await;
    assert_eq!(about_jobs(&replies[0].text), [ends(1), UNSAVED.to_string()]);
    r.pass(1).await;
    assert_eq!(r.runs("cancel"), 1);
}

#[tokio::test(start_paused = true)]
async fn a_job_whose_question_cannot_be_written_is_ended() {
    let r = rig("claim-fails");
    r.under_way("open").await;
    r.sql(CLAIM_FAILS);
    let replies = r.stop().await;
    assert!(r.marked());
    assert_eq!(about_jobs(&replies[0].text), [ends(1)]);
    r.pass(1).await;
    assert_eq!(r.runs("cancel"), 1);
    r.answers("cancel", CANCEL_WORKING);
    r.pass(31).await;
    r.pass(31).await;
    assert_eq!((r.runs("cancel"), r.state()), (2, "open".to_string()));
    assert_eq!(r.resume().await, [unwritten(1)]);
}

#[tokio::test(start_paused = true)]
async fn a_job_whose_row_does_not_read_is_ended() {
    let r = rig("broken");
    r.under_way("open").await;
    r.sql(BROKEN);
    let replies = r.stop().await;
    assert!(r.marked());
    assert_eq!(about_jobs(&replies[0].text), [ends(1)]);
    r.pass(1).await;
    assert_eq!(r.runs("cancel"), 1);
    // The next run goes on with it.
    let r = r.again().await;
    r.answers("cancel", CANCEL_WORKING);
    r.pass(31).await;
    assert_eq!(r.runs("cancel"), 2);
    r.pass(31).await;
    assert_eq!(r.runs("cancel"), 2);
    assert_eq!(r.resume().await, [unwritten(1)]);
}

#[tokio::test(start_paused = true)]
async fn a_job_whose_stored_command_does_not_read_is_ended_by_the_one_that_is_set() {
    let r = rig("broken-command");
    r.under_way("open").await;
    r.sql("UPDATE job SET command = 'no list';");
    let r = r.again().await;
    let replies = r.stop().await;
    assert_eq!(about_jobs(&replies[0].text), [ends(1)]);
    r.pass(1).await;
    assert_eq!(r.runs("cancel"), 1);
}

#[tokio::test(start_paused = true)]
async fn one_command_at_a_time_runs_about_a_job() {
    let r = rig("one");
    r.under_way("open").await;
    r.hold("show");
    let show = r.passes(31);
    r.wait_held().await;
    r.sql(JOB_FAILS);
    let replies = r.stop().await;
    assert_eq!(about_jobs(&replies[0].text), [ends(1), UNSAVED.to_string()]);
    r.passes(1).await.unwrap();
    assert_eq!(r.runs("cancel"), 0, "the `show` runs");
    r.release();
    show.await.unwrap();

    r.answers("cancel", CANCEL_WORKING);
    r.hold("cancel");
    let from_memory = r.passes(1);
    r.wait_held().await;
    r.sql(REPAIRED);
    r.passes(31).await.unwrap();
    assert!(r.marked());
    assert_eq!(r.runs("cancel"), 1, "the one from memory runs");
    r.release();
    from_memory.await.unwrap();
    r.passes(1).await.unwrap();
    assert_eq!((r.runs("cancel"), r.state()), (2, "cancelled".to_string()));
}

// ---- over a restart

#[tokio::test(start_paused = true)]
async fn what_a_crash_cut_off_is_over_before_the_cancel_goes() {
    // In `calling` the text may be on its way for 60 s, and any other question for 90 s.
    for (state, long) in [("open", 90), ("calling", 60)] {
        // By the record, and by what memory knows where the record fails at each step.
        for (name, fault) in [
            ("none", ""),
            ("mark", JOB_FAILS),
            ("claim", CLAIM_FAILS),
            ("row", BROKEN),
        ] {
            let r = rig(&format!("cut-off-{state}-{name}"));
            r.under_way("open").await;
            r.cut_off(state);
            r.sql(fault);
            let r = r.again().await;
            let replies = r.stop().await;
            let said = about_jobs(&replies[0].text);
            assert_eq!(said.first(), Some(&ends(1)), "{state}, {name}");
            r.passes(long - 1).await.unwrap();
            assert_eq!(r.runs("cancel"), 0, "{state}, {name}");
            r.passes(1).await.unwrap();
            assert_eq!(r.runs("cancel"), 1, "{state}, {name}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_stop_holds_over_a_restart() {
    let r = rig("restart");
    r.under_way("open").await;
    r.stop().await;
    // The card follows first: an edit that the end of a run cuts off is not made again at a closed gate.
    settle(2).await;
    let r = r.again().await;
    assert!(!r.bot.children().is_open());
    r.says(CANCELLING);
    r.answers("cancel", CANCEL_WORKING);
    r.pass(1).await;
    assert_eq!((r.runs("cancel"), r.state()), (1, "cancelled".to_string()));
    r.says(CANCELLED);
    assert_eq!(r.resume().await, [ended(1)]);
    settle(WAKE).await;
    r.nothing_more();
}

// ---- more than one

/// The gate of the first stop is never written, so the next run begins open and hands another text over.
#[tokio::test(start_paused = true)]
async fn the_resume_names_the_jobs_of_every_stop_since_the_last_one() {
    let r = rig("two-stops");
    r.under_way("open").await;
    r.sql(GATE_FAILS);
    r.stop().await;
    r.answers("cancel", CANCEL_WORKING);
    r.pass(1).await;
    r.pass(1).await;
    assert_eq!(r.state(), "cancelled");
    r.sql(REPAIRED);
    let r = r.again().await;
    assert!(r.bot.children().is_open());
    r.fails("cancel");
    r.hand_over().await;
    assert_eq!(r.runs("ask"), 2);
    let replies = r.stop().await;
    assert_eq!(about_jobs(&replies[0].text), [ends(1)]);
    assert_eq!(r.resume().await, [ended(1), asking(2)]);
}

#[tokio::test(start_paused = true)]
async fn many_stopped_jobs_are_counted_and_the_newest_named() {
    let r = rig("many");
    r.under_way("open").await;
    r.sql(
        "CREATE TEMP TABLE other AS SELECT * FROM job;
         UPDATE other SET id = 2, key = 'k2'; INSERT INTO job SELECT * FROM other;
         UPDATE other SET id = 3, key = 'k3'; INSERT INTO job SELECT * FROM other;
         UPDATE other SET id = 4, key = 'k4'; INSERT INTO job SELECT * FROM other;
         UPDATE other SET id = 5, key = 'k5'; INSERT INTO job SELECT * FROM other;",
    );
    let replies = r.stop().await;
    assert_eq!(about_jobs(&replies[0].text), [ends(5)]);
    let rest = "ほかに、停止で中止を頼んだ調べものが2件あります。".to_string();
    assert_eq!(r.resume().await, [asking(3), asking(4), asking(5), rest]);
}
