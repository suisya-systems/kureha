//! kureha#330: a press of an answer button or of a send button made while kureha is stopped does
//! nothing, also when a resume comes before kureha has finished reading the press; and an answer
//! press is held by every close of the gate since it arrived. Discord and makiba are stand-ins; no
//! test binds a port. All mail here is made up.

use jiff::Timestamp;
use kureha::Error;
use kureha::bot::answer::{Call, ExplainCall, Makiba, Outcome, Running};
use kureha::bot::pin::{self, Typed};
use kureha::bot::text;
use kureha::bot::{Bot, Children, Clock, Config, Discord, Form, Incoming, InteractionRef, Laid};
use kureha::bot::{LaidError, Log, Model, ModelError, Outgoing, Source};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const PIN: &str = "482913";
const CAPTURE: &str = include_str!("fixtures/screen_model_answers.json");

// ---- the stand-ins

/// Lets threads through while it is not held.
#[derive(Default)]
struct Hold {
    held: Mutex<bool>,
    moved: Condvar,
    /// How many threads have come to it.
    came: AtomicU64,
}

impl Hold {
    fn set(&self, held: bool) {
        *self.held.lock().unwrap() = held;
        self.moved.notify_all();
    }
    fn pass(&self) {
        let held = self.held.lock().unwrap();
        self.came.fetch_add(1, Ordering::SeqCst);
        let watchdog = Duration::from_secs(60);
        let (_held, late) = self
            .moved
            .wait_timeout_while(held, watchdog, |h| *h)
            .unwrap();
        assert!(!late.timed_out(), "watchdog: never let through");
    }
}

#[derive(Default)]
struct StandIn {
    /// The components of each laid-out message; its id is its place from 1.
    laid: Mutex<Vec<Value>>,
    replies: Mutex<Vec<String>>,
    forms: Mutex<Vec<Form>>,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let mut laid = self.laid.lock().unwrap();
        laid.push(msg.components);
        Ok(Some(laid.len() as u64))
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.laid.lock().unwrap()[id as usize - 1] = msg.components;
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

struct NoModel;
impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Err(ModelError::Failed("not used".into()))
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

#[derive(Default)]
struct StandInMakiba {
    entries: Mutex<Vec<Value>>,
    answers: Mutex<Vec<Call>>,
    explains: Mutex<Vec<ExplainCall>>,
    /// Where a press waits in its read of the screen.
    reading: Hold,
}

struct Ends;
impl Running for Ends {
    fn finish(self: Box<Self>) -> Outcome {
        Outcome {
            exit: Some(0),
            said: String::new(),
        }
    }
}

impl Source for StandInMakiba {
    fn read(&self) -> Result<String, Error> {
        let entries = self.entries.lock().unwrap().clone();
        let model = json!({"answers": {"entries": entries}, "merges": [], "hand_merges": []});
        Ok(json!({"interface": 3, "model": model}).to_string())
    }
}

impl Makiba for StandInMakiba {
    fn screen(&self) -> Result<String, Error> {
        self.reading.pass();
        self.read()
    }
    fn start(&self, call: &Call) -> std::io::Result<Box<dyn Running>> {
        self.answers.lock().unwrap().push(call.clone());
        Ok(Box::new(Ends))
    }
    fn start_explain(&self, call: &ExplainCall) -> std::io::Result<Box<dyn Running>> {
        self.explains.lock().unwrap().push(call.clone());
        Ok(Box::new(Ends))
    }
}

/// A clock that, the first time the pressing thread reads it, resumes as the resume word does:
/// the stored gate first, then the live one. So the resume comes after the press has arrived.
struct ResumesAtFirstRead {
    pressing: ThreadId,
    fired: AtomicBool,
    children: Arc<Children>,
    path: PathBuf,
}

impl Clock for ResumesAtFirstRead {
    fn now(&self) -> Timestamp {
        if std::thread::current().id() == self.pressing && !self.fired.swap(true, Ordering::SeqCst)
        {
            let conn = store::open(&self.path).unwrap();
            conn.execute("UPDATE gate SET open = 1 WHERE id = 1", [])
                .unwrap();
            self.children.set_open(true);
        }
        Timestamp::now()
    }
}

// ---- the entries

/// The captured entry, which makiba takes a request for more explanation of.
fn asked() -> Value {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let mut e = capture["model"]["answers"]["entries"][0].clone();
    e["id"] = json!(7);
    e["version"] = json!("v1");
    e["plain"]["question"] = json!("この設計で進めますか？");
    e["plain"]["if_yes"] = json!("作業者が作り始めます。");
    e["plain"]["if_no"] = json!("作業は止まります。");
    e
}

/// One that is answered with the PIN: its own words are those of `plain`.
fn asks_pin() -> Value {
    let mut e = asked();
    e["stop_line"] = json!("transfer");
    for key in ["question", "if_yes", "if_no"] {
        e[key] = e["plain"][key].clone();
    }
    e
}

// ---- the bot

struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    makiba: Arc<StandInMakiba>,
    bot: Bot<StandIn, NoModel>,
    conn: Connection,
    interaction: AtomicU64,
}

impl Rig {
    fn new(name: &str) -> Rig {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("press-arrival-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kureha.db");
        let conn = store::open(&path).unwrap();
        let discord: Arc<StandIn> = Arc::default();
        let makiba: Arc<StandInMakiba> = Arc::default();
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(60),
            stop_limit: Duration::from_secs(5),
        };
        let events = Arc::new(EventLog::open(&path).unwrap());
        let bot = Bot::with_events(config, discord.clone(), NoModel, Arc::new(Quiet), events);
        bot.set_time_zone(jiff::tz::TimeZone::UTC);
        bot.set_protected_person_key(Some("/keys/person.key".into()));
        bot.set_answer_buttons(Some(makiba.clone()));
        Rig {
            path,
            discord,
            makiba,
            bot,
            conn,
            interaction: AtomicU64::new(900),
        }
    }

    /// The DM of `entry`, with a PIN set.
    async fn showing(name: &str, entry: Value) -> Rig {
        let mut rig = Rig::new(name);
        let set = pin::set_with(&rig.conn, &Typed::new(PIN), 1, Timestamp::now());
        assert!(set.unwrap());
        *rig.makiba.entries.lock().unwrap() = vec![entry];
        let source = rig.makiba.clone();
        let read = rig.bot.announce_pending(&source, &mut rig.conn).await;
        read.unwrap();
        rig.until("the DM is sent", |r| {
            r.count("SELECT count(*) FROM notice WHERE state = 'queued'") == 0
        })
        .await;
        rig
    }

    async fn until(&self, what: &str, done: impl Fn(&Rig) -> bool) {
        for _ in 0..6000 {
            if done(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("watchdog: never: {what}");
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn acts(&self) -> i64 {
        self.count("SELECT count(*) FROM event WHERE kind = 'person_act'")
    }

    /// The answer and the state of each press, oldest first.
    fn presses(&self) -> Vec<String> {
        let sql = "SELECT answer || ' ' || state FROM person_action ORDER BY id";
        let mut stmt = self.conn.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn calls(&self) -> usize {
        self.makiba.answers.lock().unwrap().len() + self.makiba.explains.lock().unwrap().len()
    }

    /// The one button of the DM whose custom id begins with `prefix` and holds `part`.
    fn button(&self, prefix: &str, part: &str) -> String {
        let parts = self.discord.laid.lock().unwrap()[0].clone();
        let mut found = ids(&parts);
        found.retain(|id| id.starts_with(prefix) && id.contains(part));
        assert_eq!(found.len(), 1, "{prefix}: {parts}");
        found.remove(0)
    }

    fn interaction(&self) -> InteractionRef {
        InteractionRef {
            id: self.interaction.fetch_add(1, Ordering::SeqCst),
            token: "interaction-token".into(),
        }
    }

    fn press(&self, id: &str) -> tokio::task::JoinHandle<()> {
        self.bot.handle(Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: self.interaction(),
            custom_id: id.into(),
        })
    }

    async fn say(&self, words: &str) {
        let said = Incoming::Message {
            author: PERSON,
            guild: None,
            channel: DM,
            text: words.into(),
        };
        self.bot.handle(said).await.unwrap();
    }

    /// Stops kureha, then presses `id`; the resume comes at the first read of the clock.
    async fn press_stopped_and_resumed(&self, id: &str) {
        self.say("停止").await;
        assert!(!self.bot.children().is_open());
        // The stop word's own act is recorded in a task of its own.
        self.until("the stop word is recorded", |r| r.acts() == 1)
            .await;
        let clock = Arc::new(ResumesAtFirstRead {
            pressing: std::thread::current().id(),
            fired: AtomicBool::new(false),
            children: self.bot.children().clone(),
            path: self.path.clone(),
        });
        self.bot.set_clock(clock.clone());
        let pressed = self.press(id);
        assert!(clock.fired.load(Ordering::SeqCst), "the clock was not read");
        pressed.await.unwrap();
        self.until("the press is recorded as the person's act", |r| {
            r.acts() == 2
        })
        .await;
    }

    /// Closes the gate and opens it again with no stop counted: what a stop and a resume between
    /// two reads of a press leave.
    fn close_and_open(&self) {
        self.bot.children().set_open(false);
        self.bot.children().set_open(true);
    }

    fn told(&self, name: &str) -> bool {
        let entry = text::table().iter().find(|e| e.name == name);
        let ja = entry.unwrap_or_else(|| panic!("no text {name}")).ja;
        let parts = ja.split('{').map(|p| p.split('}').next_back().unwrap());
        let longest = parts.max_by_key(|p| p.chars().count()).unwrap();
        let replies = self.discord.replies.lock().unwrap();
        replies.iter().any(|r| r.contains(longest))
    }
}

/// The custom id of every button in `parts`.
fn ids(parts: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for p in parts.as_array().into_iter().flatten() {
        out.extend(p["custom_id"].as_str().map(str::to_string));
        out.extend(ids(&p["components"]));
    }
    out
}

/// Mail, its open matter, a draft written from it and the person's live approval of the draft.
/// Returns the approval's id.
fn approved(c: &Connection) -> i64 {
    let detail = json!({ "thread": "t1", "from": "ann@example.com", "subject": "予定" });
    let recipients = json!(["ann@example.com"]).to_string();
    let body = "金曜で結構です。";
    let when = "2026-12-20T09:40:00Z";
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', '<m1@example.com>', 'v1', ?1, ?2, '2026-12-20T09:00:00Z')",
        params![
            "Content-Type: text/plain; charset=utf-8\n\n金曜はどうですか。\n",
            detail.to_string()
        ],
    )
    .unwrap();
    let mail = c.last_insert_rowid();
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', '予定', ?1, 'open', 'ai', '2026-12-20T09:00:00Z')",
        [mail],
    )
    .unwrap();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, ?3, 'v1', '2026-12-20T09:30:00Z')",
        params![c.last_insert_rowid(), body, recipients],
    )
    .unwrap();
    let draft = c.last_insert_rowid();
    c.execute(
        "INSERT INTO draft_source (account, draft_id, source_observation_id) VALUES (1, ?1, ?2)",
        params![draft, mail],
    )
    .unwrap();
    c.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
         VALUES (1, ?1, ?2, ?3, 'v1', 'discord_button', ?4)",
        params![draft, body, recipients, when],
    )
    .unwrap();
    let approval = c.last_insert_rowid();
    c.execute(
        "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, source_version, at)
         VALUES (1, ?1, 'bound', ?2, ?3, 'v1', ?4)",
        params![draft, body, recipients, when],
    )
    .unwrap();
    store::append(
        c,
        when.parse().unwrap(),
        "approval_bound",
        &approval.to_string(),
        &json!({ "shown": c.last_insert_rowid() }).to_string(),
    )
    .unwrap();
    assert!(kureha::bot::approval::live(c, approval).unwrap());
    approval
}

fn sends(path: &Path) -> i64 {
    let conn = store::open(path).unwrap();
    conn.query_row("SELECT count(*) FROM send", [], |r| r.get(0))
        .unwrap()
}

// ---- a press made while stopped, and a resume before it is read

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_yes_press_made_while_stopped_answers_nothing() {
    let rig = Rig::showing("yes", asked()).await;
    let yes = rig.button("kureha:answer:", ":yes:");
    rig.press_stopped_and_resumed(&yes).await;
    assert_eq!(rig.calls(), 0);
    assert_eq!(rig.presses(), Vec::<String>::new());
    assert!(rig.told("answer_gate_closed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_explain_press_made_while_stopped_asks_nothing() {
    let rig = Rig::showing("explain", asked()).await;
    let explain = rig.button("kureha:explain:", "");
    rig.press_stopped_and_resumed(&explain).await;
    assert_eq!(rig.calls(), 0);
    assert_eq!(rig.presses(), Vec::<String>::new());
    assert!(rig.told("explain_gate_closed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pin_press_made_while_stopped_opens_no_form() {
    let rig = Rig::showing("pin", asks_pin()).await;
    let yes = rig.button("kureha:answer-pin:", ":yes:");
    rig.press_stopped_and_resumed(&yes).await;
    assert!(rig.discord.forms.lock().unwrap().is_empty());
    assert!(rig.told("answer_gate_closed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_press_made_while_stopped_numbers_nothing() {
    let rig = Rig::new("send");
    let approval = approved(&rig.conn);
    rig.press_stopped_and_resumed(&format!("kureha:send:{approval}"))
        .await;
    assert_eq!(sends(&rig.path), 0);
    assert!(rig.told("send_stopped_press"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_anyway_press_made_while_stopped_numbers_nothing() {
    let rig = Rig::new("anyway");
    let approval = approved(&rig.conn);
    rig.press_stopped_and_resumed(&format!("kureha:send-anyway:{approval}:999"))
        .await;
    assert_eq!(sends(&rig.path), 0);
    assert!(rig.told("send_stopped_press"));
}

// ---- an answer press, and a close of the gate after it

/// Presses `id`, closes and opens the gate while the press reads the screen.
async fn closed_while_reading(rig: &Rig, id: &str) {
    rig.makiba.reading.set(true);
    let pressed = rig.press(id);
    rig.until("the screen is being read", |r| {
        r.makiba.reading.came.load(Ordering::SeqCst) == 1
    })
    .await;
    rig.close_and_open();
    rig.makiba.reading.set(false);
    pressed.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_yes_press_is_not_sent_after_the_gate_was_closed() {
    let rig = Rig::showing("closed-yes", asked()).await;
    let yes = rig.button("kureha:answer:", ":yes:");
    closed_while_reading(&rig, &yes).await;
    assert_eq!(rig.calls(), 0);
    assert_eq!(rig.presses(), ["yes not_sent"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_explain_press_is_not_sent_after_the_gate_was_closed() {
    let rig = Rig::showing("closed-explain", asked()).await;
    let explain = rig.button("kureha:explain:", "");
    closed_while_reading(&rig, &explain).await;
    assert_eq!(rig.calls(), 0);
    assert_eq!(rig.presses(), ["explain not_sent"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pin_form_from_before_a_close_of_the_gate_is_old() {
    let rig = Rig::showing("closed-form", asks_pin()).await;
    rig.press(&rig.button("kureha:answer-pin:", ":yes:"))
        .await
        .unwrap();
    let form = rig.discord.forms.lock().unwrap()[0].clone();
    rig.close_and_open();
    let submitted = rig.bot.handle(Incoming::Form {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: rig.interaction(),
        custom_id: form.custom_id,
        typed: Typed::new(PIN),
    });
    submitted.await.unwrap();
    assert_eq!(rig.calls(), 0);
    assert_eq!(rig.presses(), Vec::<String>::new());
    assert!(rig.told("answer_form_old"));
}
