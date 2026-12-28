//! kureha#411: `KUREHA_MAKIBA=off` turns makiba off, before and after kureha has read it, and `on`
//! turns it on again. While it is off nothing is told, returned, called gone or answered of its
//! entries, whatever a command by hand does. After it, every entry that still waits is told as new
//! once, whichever loop runs first.
//!
//! The loops run on tokio's paused time with a wall clock that moves with it, in a zone of UTC+9.
//! Discord and the model are stand-ins, makiba is one too or a script that prints a made-up screen.
//! No test opens a port; a time cap only catches a hang.

use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::Error;
use kureha::bot::answer::{Call, ExplainCall, Makiba, Outcome, Running};
use kureha::bot::pin::{self, Typed};
use kureha::bot::readiness::{self, Targets};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Form, Incoming, InteractionRef, Laid, LaidError, Log,
    Model, ModelError, Outgoing, Source, awaited, page, text,
};
use kureha::store::{self, DayCap, Event, EventLog, MailLines, Morning, NoticeBody, kind};
use kureha::{doctor, makiba, screen};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::net::{IpAddr, Ipv4Addr};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const CAPTURE: &str = include_str!("fixtures/screen_model_answers.json");
const EXPLAINED: &str = include_str!("fixtures/screen_model_explained.json");
const SUBJECT: &str = "About the party";
/// The kinds of the two events, as the record keeps them.
const OFF: &str = "makiba_off";
const BACK: &str = "makiba_back";
const AWAY: &str = "⚪ いまは makiba とつながっていないため、後回しにしませんでした。まだ残っている判断待ちは、つながったときにもう一度お知らせします。";
/// What a DM of new entries says.
const NEW: &str = "makiba に新しい判断待ちが";
const PIN: &str = "246810";

// ---- the stand-ins

/// Discord: every message with each form it had (words and buttons, as JSON), its id being its
/// place from 1; the replies to presses; and the forms it opened.
#[derive(Default)]
struct StandIn {
    messages: Mutex<Vec<Vec<String>>>,
    replies: Mutex<Vec<String>>,
    forms: Mutex<Vec<Form>>,
}

impl StandIn {
    fn put(&self, content: String) -> u64 {
        let mut messages = self.messages.lock().unwrap();
        messages.push(vec![content]);
        messages.len() as u64
    }
    fn change(&self, id: u64, content: String) {
        self.messages.lock().unwrap()[id as usize - 1].push(content);
    }
    fn all(&self) -> Vec<Vec<String>> {
        self.messages.lock().unwrap().clone()
    }
    fn sent(&self) -> usize {
        self.messages.lock().unwrap().len()
    }
    /// The messages after the first `from` whose first form holds `words`.
    fn holding(&self, from: usize, words: &str) -> Vec<String> {
        let all = self.all().into_iter().skip(from);
        let first = all.map(|m| m[0].clone());
        first.filter(|m| m.contains(words)).collect()
    }
    /// Message `id` as it is now.
    fn now(&self, id: usize) -> String {
        self.all()[id - 1].last().unwrap().clone()
    }
    fn last_reply(&self) -> String {
        self.replies.lock().unwrap().last().cloned().unwrap()
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.put(msg.text);
        Ok(())
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        self.put(msg.components.to_string());
        Ok(())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        Ok(Some(self.put(msg.components.to_string())))
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn edit(&self, _: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        self.change(id, msg.text);
        Ok(())
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.change(id, msg.components.to_string());
        Ok(())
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
    async fn ask_pin(&self, _: &InteractionRef, form: Form) -> Result<(), String> {
        self.forms.lock().unwrap().push(form);
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
}

/// Keeps every prompt; its answer reads as nothing but talk.
#[derive(Clone, Default)]
struct Asked(Arc<Mutex<Vec<String>>>);

impl Model for Asked {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.0.lock().unwrap().push(prompt);
        Ok("an answer".to_string())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Wall(Timestamp, tokio::time::Instant);
impl Clock for Wall {
    fn now(&self) -> Timestamp {
        let elapsed = SignedDuration::try_from(self.1.elapsed()).unwrap();
        self.0.checked_add(elapsed).unwrap()
    }
}

/// makiba: its screen, whose reads are counted (`None` cannot be read), and the answers and requests
/// it was asked to record.
#[derive(Default)]
struct Screen {
    text: Mutex<Option<String>>,
    reads: AtomicUsize,
    calls: AtomicUsize,
}

impl Screen {
    fn of(entries: &[Value]) -> Arc<Screen> {
        let screen = Screen::default();
        screen.show(Some(entries));
        Arc::new(screen)
    }
    fn show(&self, entries: Option<&[Value]>) {
        *self.text.lock().unwrap() = entries.map(screen_of);
    }
    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    fn call(&self) -> std::io::Result<Box<dyn Running>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Taken))
    }
}

impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let text = self.text.lock().unwrap().clone();
        text.ok_or_else(|| Error::Command("no such program".to_string()))
    }
}

struct Taken;
impl Running for Taken {
    fn finish(self: Box<Self>) -> Outcome {
        Outcome {
            exit: Some(0),
            said: String::new(),
        }
    }
}

impl Makiba for Screen {
    fn screen(&self) -> Result<String, Error> {
        self.read()
    }
    fn start(&self, _: &Call) -> std::io::Result<Box<dyn Running>> {
        self.call()
    }
    fn start_explain(&self, _: &ExplainCall) -> std::io::Result<Box<dyn Running>> {
        self.call()
    }
}

// ---- the entries

fn screen_of(entries: &[Value]) -> String {
    let model = json!({"answers": {"entries": entries}, "merges": [], "hand_merges": []});
    json!({"interface": 3, "model": model}).to_string()
}

/// The words that only entry `id` has, wherever a DM names it.
fn mark(id: i64) -> String {
    format!("entry-number-{id}-")
}

/// The captured entry with another id and words.
fn entry(id: i64) -> Value {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let mut e = capture["model"]["answers"]["entries"][0].clone();
    e["id"] = json!(id);
    e["version"] = json!("v1");
    for key in ["task_id", "heading", "question", "original"] {
        e[key] = json!(mark(id));
    }
    e["plain"]["question"] = json!(mark(id));
    e["row"]["title"] = json!(mark(id));
    e
}

/// One that is answered with the PIN: its own words are those of `plain`.
fn with_pin(id: i64) -> Value {
    let mut e = entry(id);
    e["stop_line"] = json!("transfer");
    for key in ["question", "if_yes", "if_no"] {
        e[key] = e["plain"][key].clone();
    }
    e
}

/// `e` with an explanation that makiba holds since `at`, asked for a second before.
fn explained(mut e: Value, at: Timestamp, text: &str) -> Value {
    let fixture: Value = serde_json::from_str(EXPLAINED).unwrap();
    let say = |t: Timestamp| json!(t.strftime("%Y-%m-%dT%H:%M:%S.%3fZ").to_string());
    e["explain"] = fixture["model"]["answers"]["entries"][0]["explain"].clone();
    e["explain"]["asked"]["at"] = say(at - SignedDuration::from_secs(1));
    e["explain"]["explained"]["at"] = say(at);
    e["explain"]["explained"]["text"] = json!(text);
    e
}

// ---- the rig

fn zone() -> TimeZone {
    TimeZone::fixed(tz::offset(9))
}

fn at(local: &str) -> Timestamp {
    zone().to_timestamp(local.parse().unwrap()).unwrap()
}

/// A fresh folder of the test.
fn fresh(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("off-and-on-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn file(path: &Path, content: &str, mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A mail folder with one sent mail that nobody answered for days.
fn mail_folder(root: &Path) -> PathBuf {
    let dir = root.join("mail");
    std::fs::create_dir_all(dir.join("new")).unwrap();
    let text = format!(
        "From: me@example.com\r\nTo: bob@example.com\r\nSubject: {SUBJECT}\r\n\
         Date: Tue, 29 Dec 2026 09:00:00 +0000\r\nMessage-ID: <p1@example.com>\r\n\r\nComing?\r\n"
    );
    file(&dir.join("cur/p1:2,S"), &text, 0o600);
    dir
}

/// What the start of the bot decides with `setting` and the program on the `PATH` or not.
fn start(path: &Path, setting: Option<&str>, on_path: bool) -> Result<bool, Error> {
    let bin = path.parent().unwrap().join("start-bin");
    file(&bin.join("makiba"), "#!/bin/sh\n", 0o755);
    let dir = bin.join(if on_path { "." } else { "nothing-here" });
    let events = EventLog::open(path).unwrap();
    makiba::at_start(&events, setting.map(OsStr::new), dir.as_os_str(), false).map(|(is, _)| is)
}

/// One run of `kureha bot`: its bot, what its model was asked, and what it reads.
struct Run {
    path: PathBuf,
    bot: Bot<StandIn, Asked>,
    asked: Asked,
    discord: Arc<StandIn>,
    screen: Arc<Screen>,
    interaction: AtomicU64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Loop {
    Announce,
    Morning,
    Notice,
    Promise,
    Pin,
}

const ALL: [Loop; 5] = [
    Loop::Announce,
    Loop::Morning,
    Loop::Notice,
    Loop::Promise,
    Loop::Pin,
];

/// The numbers of the presses of this process: none is ever used twice in a record.
static PRESSES: AtomicU64 = AtomicU64::new(1);

impl Run {
    /// Starts the bot on the record at `path`, at `now`, as `kureha bot` with `KUREHA_MAKIBA` set to
    /// `setting` does.
    fn new(path: &Path, setting: &str, now: &str, world: &(Arc<StandIn>, Arc<Screen>)) -> Run {
        let connected = start(path, Some(setting), false).unwrap();
        let (discord, screen) = world.clone();
        let asked = Asked::default();
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        };
        let events = Arc::new(EventLog::open(path).unwrap());
        let log = Arc::new(Quiet);
        let bot = Bot::with_events(config, discord.clone(), asked.clone(), log, events);
        bot.set_makiba_connected(connected);
        bot.set_clock(Arc::new(Wall(at(now), tokio::time::Instant::now())));
        bot.set_time_zone(zone());
        bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
        if connected {
            bot.set_protected_person_key(Some("/keys/person.key".into()));
            bot.set_answer_buttons(Some(screen.clone()));
        }
        let interaction = AtomicU64::new(PRESSES.fetch_add(1000, Ordering::SeqCst));
        Run {
            path: path.to_path_buf(),
            bot,
            asked,
            discord,
            screen,
            interaction,
        }
    }

    fn with_mail(self, folder: PathBuf) -> Run {
        self.bot.set_awaited(awaited::Settings {
            mail_dir: Some(folder),
            self_addrs: vec!["me@example.com".to_string()],
            days: 3,
        });
        self
    }

    /// Starts these loops, as `kureha bot` does.
    fn spawn(&self, loops: &[Loop]) {
        for which in loops.iter().copied() {
            let (bot, source) = (self.bot.clone(), self.screen.clone());
            let path = self.path.clone();
            tokio::spawn(async move {
                match which {
                    Loop::Announce => {
                        let conn = store::open(&path).unwrap();
                        bot.announce_loop(source, conn, Duration::from_secs(60))
                            .await
                    }
                    Loop::Morning => bot.morning_loop(source).await,
                    Loop::Notice => bot.notice_loop(source, path).await,
                    Loop::Promise => bot.promise_loop().await,
                    Loop::Pin => bot.pin_loop().await,
                }
            });
        }
    }

    /// Reads the screen with `entries` on it once, and waits until its DMs are sent.
    async fn read(&self, entries: &[Value]) {
        self.screen.show(Some(entries));
        let mut conn = store::open(&self.path).unwrap();
        let read = self.bot.announce_pending(&self.screen, &mut conn).await;
        read.unwrap();
        let queued = "SELECT count(*) FROM notice WHERE state = 'queued'";
        until("sent", || count(&self.path, queued) == 0).await;
    }

    fn interaction(&self) -> InteractionRef {
        InteractionRef {
            id: self.interaction.fetch_add(1, Ordering::SeqCst),
            token: "interaction-token".into(),
        }
    }

    /// Presses a button; the reply it gave.
    async fn press(&self, custom_id: &str) -> String {
        let before = self.discord.replies.lock().unwrap().len();
        let pressed = Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: self.interaction(),
            custom_id: custom_id.into(),
        };
        self.bot.handle(pressed).await.unwrap();
        let replies = self.discord.replies.lock().unwrap();
        replies.get(before).cloned().unwrap_or_default()
    }

    /// Sends a form back with the right PIN; the reply it gave.
    async fn type_pin(&self, custom_id: &str) -> String {
        let form = Incoming::Form {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: self.interaction(),
            custom_id: custom_id.into(),
            typed: Typed::new(PIN),
        };
        self.bot.handle(form).await.unwrap();
        self.discord.last_reply()
    }
}

fn world(entries: &[Value]) -> (Arc<StandIn>, Arc<Screen>) {
    (Arc::default(), Screen::of(entries))
}

fn block_on<F: Future>(f: F) -> F::Output {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let out = rt.block_on(f);
    rt.shutdown_background();
    out
}

/// Lets `seconds` of the paused clock pass in steps; after each the blocking pool gets a moment.
async fn pass(seconds: u64) {
    for _ in 0..seconds / 10 {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(1))).await;
    }
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..10_000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(1))).await;
    }
    panic!("watchdog: never {what}");
}

fn count(path: &Path, sql: &str) -> i64 {
    let conn = store::open(path).unwrap();
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// The rows of `sql`, each as one text.
fn rows(path: &Path, sql: &str) -> Vec<String> {
    let conn = store::open(path).unwrap();
    let mut stmt = conn.prepare(sql).unwrap();
    let rows = stmt.query_map([], |r| r.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

fn events_of(path: &Path, kind: &str) -> usize {
    let conn = store::open(path).unwrap();
    let events = store::events(&conn, None).unwrap();
    events.iter().filter(|e| e.kind == kind).count()
}

/// The state of each put-off of entry `id`, oldest first.
fn put_offs(path: &Path, id: i64) -> Vec<String> {
    let sql = format!(
        "SELECT p.state FROM promise p JOIN observation o ON o.id = p.observation_id
         WHERE o.source_id = {id} ORDER BY p.id"
    );
    rows(path, &sql)
}

/// The newest notice that names entry `id`.
fn notice_of(path: &Path, id: i64) -> i64 {
    let sql = format!(
        "SELECT max(ne.notice_id) FROM notice_entry ne JOIN observation o ON o.id = ne.observation_id
         WHERE o.source_id = {id}"
    );
    count(path, &sql)
}

/// Puts the entries of the newest notice that names `id` off to `review_at`.
fn put_off(path: &Path, id: i64, now: &str, review_at: &str) {
    let events = EventLog::open(path).unwrap();
    let press = PRESSES.fetch_add(1000, Ordering::SeqCst);
    let notice = notice_of(path, id);
    let made = events.put_off(notice, press, at(review_at), "person", at(now));
    let made = made.unwrap();
    assert!(matches!(made, store::PutOff::Made { .. }), "{made:?}");
}

/// The text of the bot's table with this name.
fn text_of(name: &str) -> &'static str {
    let entry = text::table().iter().find(|e| e.name == name);
    entry.unwrap_or_else(|| panic!("no text {name}")).ja
}

/// The custom ids in `message` that begin with `prefix`.
fn ids(message: &str, prefix: &str) -> Vec<String> {
    let from = message.match_indices(prefix).map(|(at, _)| &message[at..]);
    from.map(|m| m[..m.find('"').unwrap()].to_string())
        .collect()
}

const ANSWERS: [&str; 3] = ["kureha:answer:", "kureha:answer-pin:", "kureha:explain:"];

/// Whether `message` has a button that answers an entry or asks for an explanation.
fn answers(message: &str) -> bool {
    ANSWERS.iter().any(|p| message.contains(p))
}

// ---- kureha by hand

/// The built `kureha` with these variables and nothing else.
fn command(args: &[&str], home: &Path, vars: &[(&str, &str)]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kureha"));
    command
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env("KUREHA_DB", home.join("kureha.db"))
        .envs(vars.iter().copied());
    command
}

fn kureha(args: &[&str], home: &Path, vars: &[(&str, &str)]) -> String {
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = command(args, home, vars).output().unwrap();
    let words = [out.stdout, out.stderr].concat();
    String::from_utf8_lossy(&words).into_owned()
}

/// A folder of its own with a `makiba` that prints the screen of `entries` after the shell line
/// `first`, as a `PATH`.
fn makiba_on_path(home: &Path, name: &str, first: &str, entries: &[Value]) -> String {
    let dir = home.join(name);
    let text = screen_of(entries);
    let script = format!("#!/bin/sh\n{first}\ncat <<'END'\n{text}\nEND\n");
    file(&dir.join("makiba"), &script, 0o755);
    format!("{}:/usr/bin:/bin", dir.display())
}

// ---- off

#[test]
fn off_before_any_read_keeps_it_away_and_its_entry_is_told_once_it_is_on() {
    let home = fresh("before-use");
    let path = home.join("kureha.db");
    assert!(!start(&path, Some("off"), true).unwrap());
    assert_eq!(events_of(&path, OFF), 1);
    let world = world(&[entry(1)]);
    block_on(async {
        let run = Run::new(&path, "off", "2027-01-04T08:00", &world);
        run.spawn(&ALL);
        pass(300).await;
        let bin = makiba_on_path(&home, "bin", "", &[entry(1)]);
        let said = kureha(&[], &home, &[("PATH", &bin)]);
        assert!(said.contains("recorded 0 new observation(s)"), "{said}");
        pass(4200).await;
    });
    assert_eq!((world.0.sent(), world.1.reads()), (0, 0));
    assert_eq!(count(&path, "SELECT count(*) FROM observation"), 0);

    block_on(async {
        let run = Run::new(&path, "on", "2027-01-04T10:00", &world);
        run.spawn(&[Loop::Announce, Loop::Promise]);
        pass(300).await;
    });
    assert_eq!(world.0.sent(), 1, "{:?}", world.0.all());
    let new = world.0.holding(0, NEW);
    assert!(new[0].contains(&mark(1)), "{new:?}");
    assert_eq!(events_of(&path, BACK), 1);
}

/// Queues a notice of `body` that names no entry, with its own event.
fn queue_plain(conn: &Connection, at: Timestamp, reference: &str, detail: &str, body: &str) -> i64 {
    conn.execute(
        "INSERT INTO notice (state, body, created_at) VALUES ('queued', ?1, ?2)",
        params![body, at.to_string()],
    )
    .unwrap();
    let id = conn.last_insert_rowid();
    store::append(conn, at, kind::NOTICE_QUEUED, reference, detail).unwrap();
    id
}

#[test]
fn a_start_with_off_drops_the_queued_dms_about_entries_and_no_other() {
    let home = fresh("drops");
    let path = home.join("kureha.db");
    let now = at("2027-01-04T09:02");
    let later = |seconds: i64| now + SignedDuration::from_secs(seconds);
    let cap = DayCap {
        from: at("2027-01-04T00:00"),
        to: at("2027-01-05T00:00"),
        limit: 9,
    };
    let mut conn = store::open(&path).unwrap();
    let events = EventLog::open(&path).unwrap();
    // New entries.
    let told = |id: i64| format!("dm of new {}", mark(id));
    let entries = screen::parse(&screen_of(&[entry(1), entry(2)])).unwrap();
    let (_, new) = store::record_and_queue(
        &mut conn,
        &entries,
        now,
        true,
        |n| format!("{n} new observation(s), to channel 1"),
        |_| told(1),
    )
    .unwrap();
    let new = new.unwrap().id.unwrap();
    // A returned entry.
    let made = events.put_off(new, 1, later(1), "person", now).unwrap();
    assert!(matches!(made, store::PutOff::Made { n: 2, .. }));
    let returned = events.return_due(later(2), Some(cap), |o, _| NoticeBody {
        text: format!("dm of returned {}", mark(o.source_id)),
        ..NoticeBody::default()
    });
    assert_eq!(returned.unwrap(), 2);
    // An explanation, which has an entry and a reference of its own.
    let explanation = queue_plain(
        &conn,
        later(3),
        &store::explained_ref(now, "answer:1"),
        "",
        &format!("dm of explained {}", mark(1)),
    );
    let of = "INSERT INTO notice_entry (notice_id, observation_id)
              SELECT ?1, observation_id FROM present WHERE source_id = 1";
    conn.execute(of, [explanation]).unwrap();
    let of = "INSERT INTO explained_notice (account, action_id, notice_id) VALUES (1, 77, ?1)";
    conn.execute(of, [explanation]).unwrap();
    // The line that entries are gone, and new entries queued before `notice_entry` was there.
    let plain = [
        (4, "entries gone"),
        (5, "1 new observation(s), to channel 1"),
    ]
    .map(|(s, d)| {
        let body = format!("dm of {d}, {}", mark(1));
        queue_plain(&conn, later(s), &store::notice_ref(later(s)), d, &body)
    });
    // Today's morning list, with an entry and the mail; one whose entry left before it was queued,
    // so that it names none; and one of mail alone.
    let list = |slot: &str, at: Timestamp, sources: &[i64], awaited: usize, body: &str| {
        let mail = MailLines {
            awaited,
            ..MailLines::default()
        };
        let layout = Some("{\"kept\": \"words\"}").filter(|_| !sources.is_empty());
        let made =
            events.queue_morning_with_awaited(slot, at, cap, sources, mail, None, body, layout);
        match made.unwrap() {
            Morning::Queued { id, .. } => id,
            other => panic!("{other:?}"),
        }
    };
    let both = format!("dm of list {} and {SUBJECT}", mark(1));
    let today = list("2027-01-04 09:00", later(6), &[1], 1, &both);
    let unnamed = format!("dm of list {}", mark(99));
    let unnamed = list("2027-01-04 08:00", later(7), &[99], 0, &unnamed);
    let of_mail = "a morning list of mail alone";
    let kept_list = list("2027-01-03 09:00", at("2027-01-03T09:00"), &[], 1, of_mail);
    // One of another kind.
    let other = queue_plain(&conn, later(8), "draft-refused@1", "", "another matter");
    let names = "SELECT count(*) FROM notice_entry WHERE notice_id = ";
    for id in [plain[0], plain[1], unnamed, kept_list, other] {
        assert_eq!(count(&path, &format!("{names}{id}")), 0, "notice {id}");
    }
    assert_eq!(store::non_urgent_count(&conn, cap).unwrap(), 4);

    assert!(!start(&path, Some("off"), true).unwrap());
    let queued = "SELECT body FROM notice WHERE state = 'queued' ORDER BY id";
    assert_eq!(rows(&path, queued), [of_mail, "another matter"]);
    let references = rows(
        &path,
        "SELECT \"ref\" FROM event WHERE kind = 'notice_dropped' ORDER BY id",
    );
    assert_eq!(references.len(), 8, "{references:?}");
    for reference in [
        store::notice_ref(now),
        store::explained_ref(now, "answer:1"),
        store::notice_ref(later(4)),
        format!("morning-list@2027-01-04 09:00#{today}"),
        format!("morning-list@2027-01-04 08:00#{unnamed}"),
    ] {
        assert!(references.contains(&reference), "{references:?}");
    }
    // The lists keep no words where a forget would not find them, and free their times. The two
    // returned entries still count for the day.
    let words = format!(
        "SELECT count(*) FROM notice WHERE id IN ({today}, {unnamed}) AND body = ''
         AND layout IS NULL"
    );
    assert_eq!(count(&path, &words), 2);
    let slots = "SELECT slot FROM list_slot ORDER BY slot";
    assert_eq!(rows(&path, slots), ["2027-01-03 09:00"]);
    assert_eq!(store::non_urgent_count(&conn, cap).unwrap(), 2);
    // A second start finds nothing more to drop.
    assert!(!start(&path, Some("off"), true).unwrap());
    assert_eq!(events_of(&path, kind::NOTICE_DROPPED), 8);

    let world = world(&[entry(1), entry(2)]);
    let folder = mail_folder(&home);
    block_on(async {
        let run = Run::new(&path, "off", "2027-01-04T09:05", &world).with_mail(folder);
        run.spawn(&ALL);
        pass(4200).await;
    });
    let sent = world.0.all();
    assert_eq!(sent.len(), 3, "{sent:?}");
    for words in [of_mail, "another matter", SUBJECT] {
        assert_eq!(world.0.holding(0, words).len(), 1, "{words}: {sent:?}");
    }
    assert!(world.0.holding(0, "entry-number-").is_empty(), "{sent:?}");
    assert!(world.0.holding(0, "makiba").is_empty(), "{sent:?}");
    assert_eq!(world.1.reads(), 0);
    assert_eq!(rows(&path, slots), ["2027-01-03 09:00", "2027-01-04 09:00"]);
}

/// What the record holds of makiba's entries.
fn known(path: &Path) -> Vec<String> {
    [
        "SELECT 'present ' || source_id || ' ' || observation_id FROM present ORDER BY source_id",
        "SELECT 'promise ' || id || ' ' || state || ' ' || review_at FROM promise ORDER BY id",
        "SELECT 'observation ' || id || ' ' || version FROM observation ORDER BY id",
        "SELECT 'gone ' || \"ref\" FROM event WHERE kind = 'gone' ORDER BY id",
    ]
    .iter()
    .flat_map(|sql| rows(path, sql))
    .collect()
}

#[test]
fn while_it_is_off_nothing_moves_whatever_is_read_by_hand() {
    let home = fresh("meanwhile");
    let path = home.join("kureha.db");
    let world = world(&[]);
    block_on(async {
        let run = Run::new(&path, "on", "2027-01-04T10:00", &world);
        run.read(&[entry(1)]).await;
        run.read(&[entry(1), entry(2)]).await;
        put_off(&path, 1, "2027-01-04T10:00", "2027-01-04T10:30");
    });
    let before = (known(&path), world.0.sent(), world.1.reads());
    let notice = notice_of(&path, 2);
    block_on(async {
        let run = Run::new(&path, "off", "2027-01-04T10:05", &world);
        run.spawn(&ALL);
        pass(600).await;
        // The screen has changed: both are gone, and another waits.
        let bin = makiba_on_path(&home, "bin", "", &[entry(3)]);
        for args in [[].as_slice(), ["order"].as_slice()] {
            let said = kureha(args, &home, &[("PATH", &bin)]);
            assert!(said.contains("recorded 0 new observation(s)"), "{said}");
            assert_eq!(said.contains(&mark(3)), !args.is_empty(), "{said}");
        }
        assert_eq!(known(&path), before.0);
        let events = EventLog::open(&path).unwrap();
        assert_eq!(events.next_review().unwrap(), None);
        pass(3600).await;
        for when in ["1h", "9am"] {
            let press = format!("kureha:later:{when}:{notice}");
            assert_eq!(run.press(&press).await, AWAY);
        }
    });
    assert_eq!((known(&path), world.0.sent(), world.1.reads()), before);
    for message in world.0.all() {
        let now = message.last().unwrap();
        assert!(now.contains("kureha:later:"), "called gone: {now}");
        assert!(!answers(now), "{now}");
    }
    assert_eq!((events_of(&path, OFF), events_of(&path, BACK)), (1, 0));
}

#[test]
fn a_read_by_hand_that_ends_after_the_return_puts_no_older_screen_over_it() {
    let home = fresh("overlap");
    let path = home.join("kureha.db");
    assert!(!start(&path, Some("off"), true).unwrap());
    let (began, go) = (home.join("began"), home.join("go"));
    let wait = format!(
        ": > '{}'\nwhile [ ! -e '{}' ]; do sleep 0.05; done",
        began.display(),
        go.display()
    );
    let bin = makiba_on_path(&home, "bin", &wait, &[entry(1)]);
    let mut command = command(&[], &home, &[("PATH", &bin)]);
    let by_hand = command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let by_hand = by_hand.spawn().unwrap();
    let end = std::time::Instant::now() + Duration::from_secs(30);
    while !began.exists() {
        assert!(std::time::Instant::now() < end, "watchdog: never read");
        std::thread::sleep(Duration::from_millis(5));
    }
    let world = world(&[]);
    block_on(async {
        let run = Run::new(&path, "on", "2027-01-04T10:00", &world);
        run.read(&[entry(2)]).await;
    });
    let after = known(&path);
    std::fs::write(&go, "").unwrap();
    // As in `kureha`; the read of the screen has a deadline of its own.
    #[allow(clippy::disallowed_methods)]
    let out = by_hand.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(said.contains("recorded 0 new observation(s)"), "{out:?}");
    assert_eq!(known(&path), after);
    assert_eq!(events_of(&path, BACK), 1);
}

// ---- on again

#[test]
fn on_again_every_waiting_entry_is_told_as_new_once_whichever_loop_runs_first() {
    for first in ALL {
        let path = fresh(&format!("again-{first:?}")).join("kureha.db");
        let world = world(&[]);
        let old = block_on(async {
            let run = Run::new(&path, "on", "2027-01-04T08:00", &world);
            // 1 and 4 share a DM; 4 and 6 are answered while it is off.
            run.read(&[entry(1), entry(4)]).await;
            for (id, review_at) in [
                (2, "2027-01-04T08:30"),
                (3, "2027-01-04T10:02:30"),
                (6, "2027-01-04T08:30"),
            ] {
                let mut screen = vec![entry(1), entry(4)];
                screen.extend([2, 3, 6].into_iter().filter(|i| *i <= id).map(entry));
                run.read(&screen).await;
                put_off(&path, id, "2027-01-04T08:00", review_at);
            }
            world.0.sent()
        });
        assert_eq!(old, 4, "{first:?}: {:?}", world.0.all());
        assert!(!start(&path, Some("off"), true).unwrap());
        // With this list time dealt with, no list names the entries a second time. The morning
        // loop that runs first finds it open.
        if first != Loop::Morning {
            let conn = store::open(&path).unwrap();
            let slot = "INSERT INTO list_slot (slot) VALUES ('2027-01-04 09:00')";
            conn.execute(slot, []).unwrap();
        }
        let before = world.0.all();
        let waiting = [entry(1), entry(2), entry(3)];
        world.1.show(Some(&waiting));
        let asked = block_on(async {
            let run = Run::new(&path, "on", "2027-01-04T10:00", &world);
            run.spawn(&[first]);
            pass(130).await;
            if first != Loop::Announce {
                assert_eq!(world.0.sent(), old, "{first:?} told of old entries");
                // Only the loop that follows the answer buttons edits: it takes them off, since they
                // cannot be used before the first read.
                match first {
                    Loop::Pin => assert!(!answers(&world.0.now(1)), "{}", world.0.now(1)),
                    _ => assert_eq!(world.0.all(), before, "{first:?} edited an old DM"),
                }
                assert!(run.asked.0.lock().unwrap().is_empty(), "{first:?}");
                assert_eq!(put_offs(&path, 2), ["waiting"], "{first:?}");
            }
            let others: Vec<Loop> = ALL.into_iter().filter(|l| *l != first).collect();
            run.spawn(&others);
            // The one put off to 10:02:30 comes then, not at the loop's next look a minute on.
            pass(40).await;
            let head = text_of("laid_returned_head");
            let returned = world.0.holding(old, head.split('{').next().unwrap());
            assert_eq!(returned.len(), 1, "{first:?}: {:?}", world.0.all());
            assert!(returned[0].contains(&mark(3)), "{returned:?}");
            pass(4200).await;
            run.asked.0.lock().unwrap().len()
        });
        let all = world.0.all();
        let new = world.0.holding(old, NEW);
        assert_eq!(new.len(), 1, "{first:?}: {all:?}");
        for (id, times) in [(1, 1), (2, 1), (3, 2), (4, 0), (6, 0)] {
            let told = world.0.holding(old, &mark(id)).len();
            assert_eq!(told, times, "{first:?}: entry {id} in {all:?}");
            let is_new = new[0].contains(&mark(id));
            assert_eq!(is_new, times > 0, "{first:?}: entry {id} in {new:?}");
        }
        assert_eq!(all.len(), old + 2, "{first:?}: {all:?}");
        assert!(asked > 0, "{first:?}: the partner was asked after it");
        assert_eq!(put_offs(&path, 2), ["returned"], "{first:?}");
        assert_eq!(put_offs(&path, 3), ["returned"], "{first:?}");
        assert_eq!(put_offs(&path, 6), ["gone"], "{first:?}");
        assert_eq!((events_of(&path, OFF), events_of(&path, BACK)), (1, 1));
        // The DM with a waiting entry keeps its put-off buttons, the one whose entry is gone does
        // not.
        assert!(world.0.now(1).contains("kureha:later:"), "{first:?}");
        assert!(!world.0.now(4).contains("kureha:later:"), "{first:?}");
        // The time off is no slow telling: the events say no earlier time of asking.
        let recorded = rows(
            &path,
            "SELECT detail FROM event WHERE kind = 'observation_recorded' ORDER BY id DESC LIMIT 3",
        );
        assert!(
            recorded.iter().all(|d| !d.contains("asked_at=")),
            "{recorded:?}"
        );
    }
}

#[test]
fn an_explanation_that_came_meanwhile_brings_its_entry_as_new_in_its_own_dm() {
    let path = fresh("explained").join("kureha.db");
    let world = world(&[]);
    block_on(async {
        let run = Run::new(&path, "on", "2027-01-04T10:00", &world);
        run.read(&[entry(1), entry(2)]).await;
        let ask = ids(&world.0.now(1), "kureha:explain:").remove(0);
        run.press(&ask).await;
        assert_eq!(world.1.calls(), 1);
    });
    assert!(!start(&path, Some("off"), true).unwrap());
    block_on(async {
        let run = Run::new(&path, "on", "2027-01-04T12:00", &world);
        let asked_of = entry_of_the_request(&path);
        let words = "the longer explanation";
        let screen = [1, 2].map(|id| match id == asked_of {
            true => explained(entry(id), at("2027-01-04T11:00"), words),
            false => entry(id),
        });
        run.read(&screen).await;
        let own = world.0.holding(1, words);
        assert_eq!(own.len(), 1, "{:?}", world.0.all());
        assert!(own[0].contains(&mark(asked_of)), "{own:?}");
        let new = world.0.holding(1, NEW);
        assert_eq!(new.len(), 1, "{:?}", world.0.all());
        assert!(new[0].contains(&format!("{NEW}1件")), "{new:?}");
        assert!(new[0].contains(&mark(3 - asked_of)), "{new:?}");
        run.read(&screen).await;
        assert_eq!(world.0.sent(), 3, "{:?}", world.0.all());
    });
    assert_eq!(events_of(&path, BACK), 1);
}

fn entry_of_the_request(path: &Path) -> i64 {
    count(
        path,
        "SELECT entry_id FROM person_action WHERE answer = 'explain'",
    )
}

/// The words of the page, opened with a link of its own.
fn page_of(path: &Path) -> String {
    let tokens = page::Tokens::new();
    let request = format!("GET /?t={} HTTP/1.1\r\n\r\n", tokens.issue());
    let local = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let now = at("2027-01-05T10:00");
    let (response, _) = page::respond_session(path, &tokens, local, &request, now, &zone());
    assert_eq!(response.status, 200);
    response.body
}

#[test]
fn on_again_but_not_read_yet_nothing_is_told_or_answered_from_the_old_record() {
    let path = fresh("not-read-yet").join("kureha.db");
    let conn = store::open(&path).unwrap();
    assert!(pin::set_with(&conn, &Typed::new(PIN), 1, Timestamp::now()).unwrap());
    let world = world(&[]);
    let entries = [entry(1), with_pin(2)];
    let discord = world.0.clone();
    let (yes, with_pin, explain, form) = block_on(async {
        let run = Run::new(&path, "on", "2027-01-04T10:00", &world);
        run.read(&entries).await;
        put_off(&path, 1, "2027-01-04T10:00", "2027-01-04T11:00");
        let dm = discord.now(1);
        let one = |prefix: &str| ids(&dm, prefix).remove(0);
        let with_pin = one("kureha:answer-pin:yes:");
        run.press(&with_pin).await;
        let form = discord.forms.lock().unwrap()[0].custom_id.clone();
        (
            one("kureha:answer:yes:"),
            with_pin,
            one("kureha:explain:"),
            form,
        )
    });
    assert!(page_of(&path).contains(&mark(1)));
    block_on(async {
        let run = Run::new(&path, "off", "2027-01-04T10:10", &world);
        run.spawn(&ALL);
        pass(120).await;
    });
    assert!(!answers(&discord.now(1)), "{}", discord.now(1));
    let forms = discord.all()[0].len();

    world.1.show(None);
    block_on(async {
        let run = Run::new(&path, "on", "2027-01-05T08:50", &world);
        run.spawn(&ALL);
        // Over a list time, and long past the put-off.
        pass(1800).await;
        assert!(
            discord.holding(1, "entry-number-").is_empty(),
            "{:?}",
            discord.all()
        );
        assert!(!answers(&discord.now(1)), "{}", discord.now(1));
        assert_eq!(discord.all()[0].len(), forms, "the old DM was drawn again");
        assert!(!page_of(&path).contains("entry-number-"));
        for (button, words) in [
            (&yes, "answer_off"),
            (&with_pin, "answer_off"),
            (&explain, "explain_off"),
        ] {
            assert_eq!(run.press(button).await, text_of(words), "{button}");
        }
        assert_eq!(discord.forms.lock().unwrap().len(), 1);
        assert_eq!(run.type_pin(&form).await, text_of("answer_form_old"));
        assert_eq!(run.press(&format!("kureha:later:1h:{}", 1)).await, AWAY);
        assert_eq!(world.1.calls(), 0);
        let presses = "SELECT count(*) FROM person_action";
        assert_eq!((count(&path, presses), events_of(&path, BACK)), (0, 0));
        // By hand it is read, and that is not the read of the bot.
        let home = path.parent().unwrap();
        let bin = makiba_on_path(home, "bin", "", &entries);
        kureha(&[], home, &[("PATH", &bin)]);
        assert_eq!(events_of(&path, BACK), 0);

        // The first good read tells them, and the buttons come back.
        let sent = discord.sent();
        world.1.show(Some(&entries));
        pass(180).await;
        let new = discord.holding(sent, NEW);
        assert_eq!(new.len(), 1, "{:?}", discord.all());
        assert!(new[0].contains(&mark(1)) && new[0].contains(&mark(2)));
        assert!(answers(&new[0]), "{new:?}");
        assert!(answers(&discord.now(1)), "{}", discord.now(1));
    });
    assert_eq!(events_of(&path, BACK), 1);
    assert!(page_of(&path).contains(&mark(1)));
}

// ---- the record

#[test]
fn each_time_off_is_one_event_and_a_start_that_cannot_write_it_fails() {
    let path = fresh("events").join("kureha.db");
    let world = world(&[]);
    for round in 1..=2 {
        for _ in 0..2 {
            assert!(!start(&path, Some("off"), true).unwrap());
            assert_eq!(events_of(&path, OFF), round);
        }
        block_on(async {
            let run = Run::new(&path, "on", "2027-01-04T10:00", &world);
            for _ in 0..2 {
                run.read(&[entry(1)]).await;
            }
        });
        assert_eq!(events_of(&path, BACK), round);
        assert_eq!(world.0.sent(), round);
    }
    // A start that is not connected for another reason turns nothing off.
    let other = fresh("events-other").join("kureha.db");
    assert!(!start(&other, None, false).unwrap());
    assert_eq!(events_of(&other, OFF), 0);

    let conn = store::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON event
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .unwrap();
    assert!(start(&path, Some("off"), true).is_err());
    conn.execute_batch("DROP TRIGGER refuse").unwrap();
    assert_eq!(events_of(&path, OFF), 2);
}

#[test]
fn a_time_off_loses_no_entry_for_kureha_ready_that_was_not_lost_before() {
    let t = |minute: i64| Timestamp::from_second(1_800_000_000 + minute * 60).unwrap();
    let event = |minute: i64, kind: &str, reference: &str| Event {
        id: 0,
        at: t(minute),
        kind: kind.to_string(),
        reference: reference.to_string(),
        detail: String::new(),
    };
    let targets = Targets::default();
    // Lost and waiting after an hour.
    let judged = |events: &[Event]| {
        let n = readiness::count(events, t(60));
        (n.lost_by(&targets), n.waiting_by(&targets))
    };
    let (seen, gone) = (kind::OBSERVATION_RECORDED, kind::GONE);
    let one = "answers:1";
    // Its DM was dropped a minute after it was asked.
    let mut events = vec![event(0, seen, one), event(1, OFF, "bot")];
    assert_eq!(judged(&events), (0, 1), "while it is off");
    let answered = [events.clone(), vec![event(30, gone, one)]].concat();
    assert_eq!(judged(&answered), (0, 0));
    let answered = [answered, vec![event(30, BACK, "bot")]].concat();
    assert_eq!(judged(&answered), (0, 0), "answered while it was off");
    // Told as new at the return.
    let dm = store::notice_ref(t(30));
    events.extend([
        event(30, seen, one),
        event(30, BACK, "bot"),
        event(30, kind::NOTICE_QUEUED, &dm),
        event(30, kind::NOTICE_SENT, &dm),
    ]);
    assert_eq!(judged(&events), (0, 0));
    // One that was already too late stays lost, answered or not, and so does one that goes untold
    // once makiba is back.
    let late = [event(0, seen, one), event(10, OFF, "bot")];
    assert_eq!(judged(&late), (1, 0));
    let answered = [late.to_vec(), vec![event(30, gone, one)]].concat();
    assert_eq!(judged(&answered), (1, 0));
    let after = [
        event(1, OFF, "bot"),
        event(30, BACK, "bot"),
        event(31, seen, one),
        event(32, gone, one),
    ];
    assert_eq!(judged(&after), (1, 0));
}

// ---- kureha doctor

/// The line of the check `what`.
fn line(out: &str, what: &str) -> String {
    out.lines()
        .find(|l| l.split_whitespace().nth(1) == Some(&format!("{what}:")))
        .unwrap_or_else(|| panic!("no {what} line: {out}"))
        .to_string()
}

#[test]
fn doctor_says_that_it_is_off_and_does_not_fail_for_it() {
    const NOTHING: &str = "/usr/bin:/bin";
    let home = fresh("doctor");
    let there = makiba_on_path(&home, "bin", "", &[]);
    kureha(&[], &home, &[("PATH", &there)]);
    let off = "ok   makiba: つないでいません（KUREHA_MAKIBA=off で外しています）。つなぐには、makiba を PATH に置き、KUREHA_MAKIBA=on と書いてください";
    for path in [NOTHING, &there] {
        let vars = [("PATH", path), ("KUREHA_MAKIBA", "off")];
        assert_eq!(line(&kureha(&["doctor"], &home, &vars), "makiba"), off);
    }
    // The service has it off, and this shell does not say so. makiba is uninstalled.
    let env = home.join(".config/kureha/env");
    let shell = [("PATH", NOTHING)];
    file(&env, "KUREHA_MAKIBA=off\n", 0o600);
    let said = line(&kureha(&["doctor"], &home, &shell), "makiba");
    assert!(said.starts_with("WARN "), "{said}");
    let words = "このシェルでの話で、サービスのことではありません（判定は service の行）：";
    assert!(said.contains(words), "{said}");
    // Where the service is connected, or the shell says so itself, it is a failure.
    let on = [("PATH", NOTHING), ("KUREHA_MAKIBA", "on")];
    let said = line(&kureha(&["doctor"], &home, &on), "makiba");
    assert!(said.starts_with("FAIL "), "{said}");
    file(&env, "KUREHA_MAKIBA=on\n", 0o600);
    let said = line(&kureha(&["doctor"], &home, &shell), "makiba");
    assert!(said.starts_with("FAIL "), "{said}");

    // Off is told without the service's record.
    let record = home.join("broken.db");
    std::fs::write(&record, "no database at all. ".repeat(30)).unwrap();
    let text = format!("KUREHA_MAKIBA=off\nKUREHA_DB={}\n", record.display());
    file(&env, &text, 0o600);
    let service = doctor::service(Some(home.clone().into()), &env).line();
    let words = "つないでいるもの：なし。つないでいないもの：makiba（KUREHA_MAKIBA）";
    assert!(service.contains(words), "{service}");
}
