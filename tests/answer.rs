//! kureha#9: the person answers a makiba entry with the yes or no button of its DM. The answer goes
//! to makiba once, for the version the DM showed, or not at all; and the DM never says more than is
//! known. Discord and makiba are stand-ins; no test binds a port.

use kureha::Error;
use kureha::bot::answer::{Call, Makiba, MakibaCommand, Outcome, Running, State, state_of};
use kureha::bot::text;
use kureha::bot::{Bot, Children, Config, Discord, Incoming, InteractionRef, Laid, LaidError};
use kureha::bot::{Log, Model, ModelError, Outgoing, Source};
use kureha::screen;
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const PERSON: u64 = 1;
const DM: u64 = 1001;
const CAPTURE: &str = include_str!("fixtures/screen_model_answers.json");

// ---- the stand-ins

/// Lets threads through while it is open.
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
    fn came(&self) -> u64 {
        self.came.load(Ordering::SeqCst)
    }
}

/// Discord: each message with every form it had, and what it was asked to do.
#[derive(Default)]
struct StandIn {
    /// The components of each laid-out message, oldest first; its id is its place from 1.
    laid: Mutex<Vec<Vec<Value>>>,
    plain: Mutex<Vec<Outgoing>>,
    replies: Mutex<Vec<String>>,
    refuse_acks: AtomicBool,
    fail_edits: AtomicBool,
    refuse_layouts: AtomicBool,
}

impl StandIn {
    fn now(&self, id: usize) -> Value {
        self.laid.lock().unwrap()[id - 1].last().unwrap().clone()
    }
    fn forms(&self, id: usize) -> Vec<Value> {
        self.laid.lock().unwrap()[id - 1].clone()
    }
    fn sent(&self) -> usize {
        self.laid.lock().unwrap().len()
    }
    fn replies(&self) -> Vec<String> {
        self.replies.lock().unwrap().clone()
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.plain.lock().unwrap().push(msg);
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        if self.refuse_layouts.load(Ordering::SeqCst) {
            return Err(LaidError::Refused("the stand-in takes no layout".into()));
        }
        let mut laid = self.laid.lock().unwrap();
        laid.push(vec![msg.components]);
        Ok(Some(laid.len() as u64))
    }
    async fn edit_laid(&self, channel: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        assert_eq!(channel, DM);
        if self.fail_edits.load(Ordering::SeqCst) {
            return Err(LaidError::Failed("the stand-in takes no edit now".into()));
        }
        self.laid.lock().unwrap()[id as usize - 1].push(msg.components);
        Ok(())
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        panic!("a press on an answer button shows no new message while it waits");
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
        if self.refuse_acks.load(Ordering::SeqCst) {
            return Err("the stand-in takes no acknowledgement".into());
        }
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

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);
impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

/// makiba: the screen a test gives it, and each answer it was asked to record.
#[derive(Default)]
struct StandInMakiba {
    model: Mutex<Value>,
    unreadable: AtomicBool,
    does_not_start: AtomicBool,
    calls: Mutex<Vec<Call>>,
    /// How the next answers end; `None` is an exit of 0.
    end: Mutex<Option<Outcome>>,
    reading: Arc<Hold>,
    answering: Arc<Hold>,
}

struct Ends(Outcome, Arc<Hold>);
impl Running for Ends {
    fn finish(self: Box<Self>) -> Outcome {
        self.1.pass();
        self.0
    }
}

impl StandInMakiba {
    fn text(&self) -> Result<String, Error> {
        if self.unreadable.load(Ordering::SeqCst) {
            return Err(Error::Command("the stand-in does not read".into()));
        }
        let model = self.model.lock().unwrap().clone();
        Ok(json!({"interface": 3, "model": model}).to_string())
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

impl Source for StandInMakiba {
    fn read(&self) -> Result<String, Error> {
        self.text()
    }
}

impl Makiba for StandInMakiba {
    fn screen(&self) -> Result<String, Error> {
        self.reading.pass();
        self.text()
    }
    fn start(&self, call: &Call) -> std::io::Result<Box<dyn Running>> {
        if self.does_not_start.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("the stand-in does not start"));
        }
        self.calls.lock().unwrap().push(call.clone());
        let end = self.end.lock().unwrap().clone().unwrap_or(ended(0, ""));
        Ok(Box::new(Ends(end, self.answering.clone())))
    }
}

fn ended(exit: i32, said: &str) -> Outcome {
    Outcome {
        exit: Some(exit),
        said: said.into(),
    }
}

// ---- the entries

/// The captured entry with another id, version and question.
fn entry(id: i64, version: &str, question: &str) -> Value {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let mut e = capture["model"]["answers"]["entries"][0].clone();
    e["id"] = json!(id);
    e["version"] = json!(version);
    e["plain"]["question"] = json!(question);
    e["plain"]["if_yes"] = json!("作業者が作り始めます。");
    e["plain"]["if_no"] = json!("作業は止まります。");
    e
}

fn asked(id: i64, version: &str) -> Value {
    entry(id, version, "この設計で進めますか？")
}

/// One that lets something through: no button may answer it.
fn grants(id: i64) -> Value {
    let mut e = entry(id, "v1", "このファイルを外へ出しますか？");
    e["stop_line"] = json!("transfer");
    e
}

fn answers(entries: &[Value]) -> Value {
    json!({"answers": {"entries": entries}, "merges": [], "hand_merges": []})
}

// ---- the bot

struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    makiba: Arc<StandInMakiba>,
    log: Arc<Lines>,
    bot: Bot<StandIn, NoModel>,
    conn: Connection,
}

fn key() -> PathBuf {
    "/keys/person.key".into()
}

fn remove_db(path: &Path) {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

/// A run of the bot with neither a key nor the switch.
fn bare(path: &Path, discord: Arc<StandIn>, makiba: Arc<StandInMakiba>) -> Rig {
    let conn = store::open(path).unwrap();
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(60),
        stop_limit: Duration::from_secs(5),
    };
    let log = Arc::new(Lines::default());
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), NoModel, log.clone(), events);
    bot.set_time_zone(jiff::tz::TimeZone::UTC);
    Rig {
        path: path.to_path_buf(),
        discord,
        makiba,
        log,
        bot,
        conn,
    }
}

impl Rig {
    fn off(name: &str) -> Rig {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("answer-{name}.db"));
        remove_db(&path);
        bare(&path, Arc::default(), Arc::default())
    }

    fn on(name: &str) -> Rig {
        Rig::off(name).turned_on()
    }

    fn turned_on(self) -> Rig {
        self.bot.set_protected_person_key(Some(key()));
        self.bot.set_answer_buttons(Some(self.makiba.clone()));
        self
    }

    /// Another run on the same record, Discord and makiba.
    fn restart(self) -> Rig {
        bare(&self.path, self.discord, self.makiba).turned_on()
    }

    fn show(&self, entries: &[Value]) {
        *self.makiba.model.lock().unwrap() = answers(entries);
    }

    /// One read of the screen; waits until its notice, if any, is sent.
    async fn read(&mut self) -> usize {
        let source = self.makiba.clone();
        let new = self
            .bot
            .announce_pending(&source, &mut self.conn)
            .await
            .unwrap();
        self.until("no notice is queued", |r| {
            r.count("SELECT count(*) FROM notice WHERE state = 'queued'") == 0
        })
        .await;
        new
    }

    /// The DM of entry 7 in version `v1`.
    async fn asked(name: &str) -> Rig {
        let mut rig = Rig::on(name);
        rig.show(&[asked(7, "v1")]);
        assert_eq!(rig.read().await, 1);
        assert_eq!(rig.discord.sent(), 1);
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

    /// The state of each press, oldest first.
    fn states(&self) -> Vec<String> {
        let mut stmt = self
            .conn
            .prepare("SELECT state FROM person_action ORDER BY id")
            .unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn press(&self, interaction: u64, id: &str) -> tokio::task::JoinHandle<()> {
        self.bot.handle(Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id: interaction,
                token: "interaction-token".into(),
            },
            custom_id: id.into(),
        })
    }

    async fn say(&self, text: &str) {
        let said = Incoming::Message {
            author: PERSON,
            guild: None,
            channel: DM,
            text: text.into(),
        };
        self.bot.handle(said).await.unwrap();
    }

    /// The custom id of the yes button of the first DM.
    fn yes(&self) -> String {
        let ids = buttons(&self.discord.now(1));
        ids.into_iter()
            .find(|id| id.starts_with("kureha:answer:yes:"))
            .expect("a yes button")
    }
}

/// The custom id of every answer button in `parts`.
fn buttons(parts: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for p in parts.as_array().into_iter().flatten() {
        if let Some(id) = p["custom_id"].as_str()
            && id.starts_with("kureha:answer:")
        {
            out.push(id.to_string());
        }
        out.extend(buttons(&p["components"]));
    }
    out
}

/// Every text in `parts`, folded ones left out.
fn words(parts: &Value) -> String {
    let mut out = String::new();
    for p in parts.as_array().into_iter().flatten() {
        if let Some(text) = p["content"].as_str() {
            out.push_str(text);
            out.push('\n');
        }
        out.push_str(&words(&p["components"]));
    }
    out
}

/// The longest run of the table's text `name` that has no hole in it.
fn text_of(name: &str) -> &'static str {
    let entry = text::table().iter().find(|e| e.name == name);
    let ja = entry.unwrap_or_else(|| panic!("no text {name}")).ja;
    let parts = ja.split('{').map(|p| p.split('}').next_back().unwrap());
    let longest = parts.max_by_key(|p| p.chars().count()).unwrap();
    assert!(longest.chars().count() > 4, "{name} is too short to tell");
    longest
}

fn says(parts: &Value, name: &str) -> bool {
    words(parts).contains(text_of(name))
}

// ---- the version

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn press_on_a_changed_entry_calls_makiba_never_and_removes_the_buttons() {
    let rig = Rig::asked("changed").await;
    let yes = rig.yes();
    rig.show(&[entry(7, "v2", "別の設計で進めますか？")]);

    rig.press(900, &yes).await.unwrap();

    assert_eq!(rig.makiba.calls(), vec![], "makiba was called");
    assert_eq!(rig.states(), ["refused_changed"]);
    let card = rig.discord.now(1);
    assert_eq!(buttons(&card), Vec::<String>::new());
    assert!(says(&card, "answer_refused_changed"), "{}", words(&card));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn press_on_an_unchanged_entry_calls_makiba_once_with_the_version_shown() {
    let mut rig = Rig::asked("unchanged").await;
    let first = rig.discord.now(1);
    assert_eq!(buttons(&first).len(), 2, "{first}");
    assert!(says(&first, "answer_footer"), "{}", words(&first));

    rig.press(900, &rig.yes()).await.unwrap();

    let want = Call {
        entry_id: 7,
        yes: true,
        version: "v1".into(),
        action: 1,
        person_key: key(),
    };
    assert_eq!(rig.makiba.calls(), vec![want]);
    assert_eq!(rig.states(), ["taken"]);
    let card = rig.discord.now(1);
    assert_eq!(buttons(&card), Vec::<String>::new());
    let said = words(&card);
    for part in [
        "回答済み：はい",
        "この設計で進めますか？",
        "作業者が作り始めます。",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert!(!said.contains("makiba answer"), "{said}");
    assert_eq!(rig.discord.replies(), Vec::<String>::new());

    // makiba no longer has it: the DM still says what the person answered.
    rig.show(&[]);
    rig.read().await;
    let card = rig.discord.now(1);
    assert!(words(&card).contains("回答済み：はい"), "{}", words(&card));
    assert!(!says(&card, "laid_gone_title"), "{}", words(&card));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_no_button_answers_no() {
    let rig = Rig::asked("no").await;
    let no = rig.yes().replace(":yes:", ":no:");
    rig.press(900, &no).await.unwrap();
    assert!(!rig.makiba.calls()[0].yes);
    let said = words(&rig.discord.now(1));
    assert!(said.contains("回答済み：いいえ") && said.contains("作業は止まります。"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_entry_that_is_gone_or_may_no_longer_be_answered_by_a_button_is_not_called_about() {
    for (name, now) in [("gone", vec![]), ("unfit", vec![grants(7)])] {
        let rig = Rig::asked(name).await;
        rig.show(&now);
        rig.press(900, &rig.yes()).await.unwrap();
        assert_eq!(rig.makiba.calls(), vec![], "{name}");
        assert_eq!(rig.states(), ["refused_gone"], "{name}");
        let card = rig.discord.now(1);
        assert!(says(&card, "answer_refused_gone"), "{name}");
        assert_eq!(buttons(&card), Vec::<String>::new(), "{name}");
    }
}

// ---- the result

#[test]
fn each_exit_of_makiba_has_its_state() {
    let not_open = "makiba: stale: ANSWER_VERSION_NOT_OPEN: pending entry 7 changed";
    let cases = [
        (Some(0), "", State::Taken),
        (Some(7), not_open, State::RefusedChanged),
        (Some(7), "makiba: stale: something else", State::RefusedGone),
        (Some(3), "makiba: not_found", State::RefusedGone),
        (Some(5), "makiba: conflict", State::RefusedGone),
        (Some(4), "makiba: denied", State::RefusedDenied),
        (Some(2), "makiba: usage: --shown", State::RefusedTooOld),
        (Some(6), "", State::Unknown),
        (Some(70), "", State::Unknown),
        (Some(1), not_open, State::Unknown),
        (None, "", State::Unknown),
    ];
    for (exit, said, state) in cases {
        let outcome = Outcome {
            exit,
            said: said.into(),
        };
        assert_eq!(state_of(&outcome), state, "{exit:?} {said}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_result_other_than_taken_says_so_and_is_never_sent_again() {
    let cases = [
        (
            7,
            "ANSWER_VERSION_NOT_OPEN: x",
            "refused_changed",
            "answer_refused_changed",
        ),
        (5, "", "refused_gone", "answer_refused_gone"),
        (4, "", "refused_denied", "answer_refused_denied"),
        (2, "", "refused_too_old", "answer_refused_too_old"),
        (70, "", "unknown", "answer_unknown_title"),
    ];
    for (exit, said, state, name) in cases {
        let mut rig = Rig::asked(&format!("result-{state}")).await;
        let yes = rig.yes();
        *rig.makiba.end.lock().unwrap() = Some(ended(exit, said));
        rig.press(900, &yes).await.unwrap();

        assert_eq!(rig.states(), [state]);
        let card = rig.discord.now(1);
        assert!(says(&card, name), "{state}: {}", words(&card));
        assert!(!words(&card).contains("回答済み"), "{state}");
        assert!(words(&card).contains("`makiba answer`"), "{state}");
        assert_eq!(buttons(&card), Vec::<String>::new(), "{state}");

        // Neither the next read, a press on the old button, nor a restart calls again.
        rig.read().await;
        rig.press(901, &yes).await.unwrap();
        let mut rig = rig.restart();
        rig.read().await;
        assert_eq!(rig.makiba.calls().len(), 1, "{state}");
        assert_eq!(rig.states(), [state]);
        assert!(says(&rig.discord.now(1), name), "{state}");
        assert_eq!(rig.discord.replies(), [text_of("answer_card_closed")]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn when_makiba_was_not_called_the_buttons_come_back_and_work() {
    for name in ["unreadable", "not-started"] {
        let rig = Rig::asked(name).await;
        let failing = match name {
            "unreadable" => &rig.makiba.unreadable,
            _ => &rig.makiba.does_not_start,
        };
        failing.store(true, Ordering::SeqCst);
        let yes = rig.yes();
        rig.press(900, &yes).await.unwrap();
        assert_eq!(rig.states(), ["not_sent"], "{name}");
        let card = rig.discord.now(1);
        assert!(words(&card).contains("送っていません"), "{}", words(&card));
        assert_eq!(rig.yes(), yes, "{name}");

        failing.store(false, Ordering::SeqCst);
        rig.press(901, &yes).await.unwrap();
        assert_eq!(rig.states(), ["not_sent", "taken"], "{name}");
        assert_eq!(rig.makiba.calls().len(), 1, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn while_makiba_answers_the_card_says_so_and_a_second_press_is_refused() {
    let rig = Rig::asked("twice").await;
    let yes = rig.yes();
    rig.makiba.answering.set(true);
    let pressed = rig.press(900, &yes);
    rig.until("the card says it is being sent", |r| {
        says(&r.discord.now(1), "answer_sending")
    })
    .await;
    assert_eq!(buttons(&rig.discord.now(1)), Vec::<String>::new());
    rig.until("the answer is being waited for", |r| {
        r.makiba.answering.came() == 1
    })
    .await;
    assert_eq!(rig.states(), ["calling"]);

    // Discord delivers the same press again; and the person presses the other button.
    rig.press(900, &yes).await.unwrap();
    rig.press(901, &yes.replace(":yes:", ":no:")).await.unwrap();
    assert_eq!(rig.discord.replies(), [text_of("answer_card_closed")]);

    rig.makiba.answering.set(false);
    pressed.await.unwrap();
    assert_eq!(rig.states(), ["taken"]);
    assert_eq!(rig.makiba.calls().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_press_discord_could_not_hand_over_does_nothing() {
    let rig = Rig::asked("ack").await;
    let yes = rig.yes();
    rig.discord.refuse_acks.store(true, Ordering::SeqCst);
    rig.press(900, &yes).await.unwrap();
    assert_eq!(rig.states(), Vec::<String>::new());
    assert_eq!(rig.makiba.calls(), vec![]);
    assert_eq!(rig.yes(), yes);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_discord_did_not_take_is_made_at_the_next_read() {
    let mut rig = Rig::asked("edit").await;
    rig.discord.fail_edits.store(true, Ordering::SeqCst);
    rig.press(900, &rig.yes()).await.unwrap();
    assert_eq!(rig.states(), ["taken"]);
    assert_eq!(rig.discord.forms(1).len(), 1);

    rig.read().await;
    assert_eq!(rig.discord.forms(1).len(), 1);
    rig.discord.fail_edits.store(false, Ordering::SeqCst);
    rig.read().await;
    assert!(says(&rig.discord.now(1), "answer_taken_title"));
    // Once: a later read has nothing to edit.
    rig.read().await;
    assert_eq!(rig.discord.forms(1).len(), 2);
}

// ---- stop and restart

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_calls_about_no_press_an_earlier_run_left() {
    for (left, becomes) in [("pressed", "not_sent"), ("calling", "unknown")] {
        let rig = Rig::asked(&format!("restart-{left}")).await;
        rig.press(900, &rig.yes()).await.unwrap();
        assert_eq!(rig.makiba.calls().len(), 1);
        // As a kill at that point leaves the row.
        rig.conn
            .execute("UPDATE person_action SET state = ?1", [left])
            .unwrap();

        let mut rig = rig.restart();
        assert_eq!(rig.states(), [becomes], "{left}");
        rig.read().await;
        assert_eq!(rig.makiba.calls().len(), 1, "{left}");
        let card = rig.discord.now(1);
        let back = left == "pressed";
        assert_eq!(buttons(&card).len(), if back { 2 } else { 0 }, "{left}");
        assert_eq!(says(&card, "answer_unknown_title"), !back, "{left}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_press_never_outlives_a_stop_even_one_that_could_not_write_the_gate() {
    for written in [true, false] {
        let rig = Rig::asked(&format!("stop-{written}")).await;
        rig.makiba.reading.set(true);
        let pressed = rig.press(900, &rig.yes());
        rig.until("the screen is being read", |r| r.makiba.reading.came() == 1)
            .await;
        assert_eq!(rig.states(), ["pressed"]);

        if !written {
            rig.conn
                .execute_batch(
                    "CREATE TRIGGER no_close BEFORE UPDATE ON gate WHEN NEW.open = 0
                     BEGIN SELECT RAISE(ABORT, 'the test refuses it'); END;",
                )
                .unwrap();
        }
        rig.say("stop").await;
        let state = if written { "not_sent" } else { "pressed" };
        assert_eq!(rig.states(), [state], "written: {written}");
        rig.say("resume").await;
        assert!(rig.bot.children().is_open());

        rig.makiba.reading.set(false);
        pressed.await.unwrap();
        assert_eq!(rig.makiba.calls(), vec![], "written: {written}");
        assert_eq!(rig.states(), ["not_sent"]);
        assert_eq!(buttons(&rig.discord.now(1)).len(), 2);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_leaves_a_running_answer_to_end_and_refuses_the_next_press() {
    let mut rig = Rig::on("stop-running");
    rig.show(&[asked(7, "v1"), asked(8, "v1")]);
    rig.read().await;
    let ids = buttons(&rig.discord.now(1));
    assert_eq!(ids.len(), 4);
    rig.makiba.answering.set(true);
    let pressed = rig.press(900, &ids[0]);
    rig.until("the answer is being waited for", |r| {
        r.makiba.answering.came() == 1
    })
    .await;
    rig.say("stop").await;
    rig.press(901, &ids[2]).await.unwrap();
    assert_eq!(rig.discord.replies(), [text_of("answer_gate_closed")]);

    rig.makiba.answering.set(false);
    pressed.await.unwrap();
    assert_eq!(rig.states(), ["taken"]);
    let card = rig.discord.now(1);
    assert!(says(&card, "answer_taken_title"), "{}", words(&card));
    assert_eq!(buttons(&card), ids[2..], "the other entry waits on");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_button_finds_no_card_in_a_replaced_database() {
    let rig = Rig::asked("replaced").await;
    let old = rig.yes();
    let Rig {
        path, bot, conn, ..
    } = rig;
    drop((bot, conn));
    let other = path.with_file_name("answer-replaced-2.db");
    remove_db(&other);

    // The new record has a card for another question under the same ids.
    let mut rig = bare(&other, Arc::default(), Arc::default()).turned_on();
    rig.show(&[entry(7, "v1", "まったく別の質問ですか？")]);
    rig.read().await;
    assert_ne!(rig.yes(), old);
    rig.press(900, &old).await.unwrap();
    assert_eq!(rig.makiba.calls(), vec![]);
    assert_eq!(rig.states(), Vec::<String>::new());
    assert_eq!(rig.discord.replies(), [text_of("answer_no_card")]);
}

// ---- which entries have buttons, and what the DM says

#[test]
fn only_a_question_that_a_button_may_answer_has_an_offer() {
    let by_button = |model: Value, id: i64| {
        let text = json!({"interface": 3, "model": model}).to_string();
        screen::offers(&text).unwrap()[&id].by_button
    };
    // The capture as makiba gave it.
    let captured = screen::offers(CAPTURE).unwrap();
    assert!(captured[&1877].by_button);
    assert_eq!(captured[&1877].version.as_deref(), Some("0e1d6688ce35254d"));

    let with = |field: &str, value: Value| {
        let mut e = asked(7, "v1");
        e[field] = value;
        by_button(answers(&[e]), 7)
    };
    for stop in ["ended", "budget", "decision", "starved_project"] {
        assert!(with("stop_line", json!(stop)), "{stop}");
    }
    for stop in [json!("transfer"), json!("a new one"), json!(0), json!({})] {
        assert!(!with("stop_line", stop.clone()), "{stop}");
    }
    assert!(!with("shell", json!("makiba pass 7")));
    assert!(!with("version", Value::Null));
    for line in ["yes", "no", "explain"] {
        for value in [Value::Null, json!(""), json!(1)] {
            let mut e = asked(7, "v1");
            e["lines"][line] = value;
            assert!(!by_button(answers(&[e]), 7), "{line}");
        }
    }
    for field in ["lines", "shell", "stop_line", "version"] {
        let mut e = asked(7, "v1");
        e.as_object_mut().unwrap().remove(field);
        assert!(!by_button(answers(&[e]), 7), "no {field}");
    }
    // An id that another list has too, also when that entry states no version and is not read.
    for list in ["merges", "hand_merges"] {
        let mut model = answers(&[asked(7, "v1"), asked(8, "v1")]);
        model[list] = json!([{"id": 7}]);
        assert!(!by_button(model.clone(), 7), "{list}");
        assert!(by_button(model, 8), "{list}");
    }
    assert!(!by_button(answers(&[asked(7, "v1"), asked(7, "v2")]), 7));
}

/// The DM of `entries`, by a bot that `set` sets up.
async fn dm(name: &str, entries: &[Value], on: bool) -> (Rig, Value) {
    let mut rig = if on { Rig::on(name) } else { Rig::off(name) };
    rig.show(entries);
    rig.read().await;
    let dm = rig.discord.now(1);
    (rig, dm)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dm_without_buttons_says_that_the_command_answers() {
    let long = "長".repeat(500);
    let cut_question = entry(7, "v1", &long);
    let mut cut_yes = asked(7, "v1");
    cut_yes["plain"]["if_yes"] = json!(long);
    let mut cut_no = asked(7, "v1");
    cut_no["plain"]["if_no"] = json!(long);
    let two = asked(7, "v1");
    let mut merge = json!({"id": 7, "version": "m1", "project": "a"});
    merge["card"] = json!({"ask_words": "マージしますか？"});
    for (name, entry, on) in [
        ("cut-question", cut_question, true),
        ("cut-yes", cut_yes, true),
        ("cut-no", cut_no, true),
        ("grants", grants(7), true),
        ("switch-off", asked(7, "v1"), false),
    ] {
        let (_, dm) = dm(name, &[entry], on).await;
        assert_eq!(buttons(&dm), Vec::<String>::new(), "{name}");
        assert!(says(&dm, "pending_footer"), "{name}: {}", words(&dm));
        assert!(!says(&dm, "answer_footer"), "{name}");
    }

    // An id of two lists has no frame, and no buttons.
    let mut rig = Rig::on("no-frame");
    let mut model = answers(&[two]);
    model["merges"] = json!([merge]);
    *rig.makiba.model.lock().unwrap() = model;
    rig.read().await;
    let dm = rig.discord.now(1);
    assert_eq!(buttons(&dm), Vec::<String>::new());
    assert!(says(&dm, "pending_footer"), "{}", words(&dm));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_protected_key_the_switch_gives_no_buttons_and_the_log_says_so() {
    let mut rig = Rig::off("no-key");
    rig.bot.set_answer_buttons(Some(rig.makiba.clone()));
    let log = rig.log.0.lock().unwrap().join("\n");
    assert!(log.contains("person key was not protected"), "{log}");
    rig.show(&[asked(7, "v1")]);
    rig.read().await;
    let dm = rig.discord.now(1);
    assert_eq!(buttons(&dm), Vec::<String>::new());
    assert!(says(&dm, "pending_footer"), "{}", words(&dm));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dm_that_mixes_both_says_which_is_which() {
    let (rig, first) = dm("mixed", &[asked(7, "v1"), grants(8)], true).await;
    assert!(says(&first, "answer_footer_mixed"), "{}", words(&first));
    let only_the_command = format!("-# {}", text_of("pending_footer"));
    assert!(!words(&first).lines().any(|l| l == only_the_command));
    let frames: Vec<&Value> = first
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["type"] == 17)
        .collect();
    assert_eq!(frames.len(), 2);
    for frame in frames {
        let has = !buttons(&frame["components"]).is_empty();
        assert_eq!(has, words(&frame["components"]).contains("#7 "));
        assert_ne!(has, says(&frame["components"], "answer_no_buttons"));
    }

    // Once the one with buttons is answered, only the command is left.
    rig.press(900, &rig.yes()).await.unwrap();
    let after = rig.discord.now(1);
    assert_eq!(buttons(&after), Vec::<String>::new());
    assert!(says(&after, "answer_footer_others"), "{}", words(&after));
    assert!(!says(&after, "answer_footer_mixed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_plain_stand_in_has_no_buttons_and_names_the_command() {
    let mut rig = Rig::on("stand-in");
    rig.discord.refuse_layouts.store(true, Ordering::SeqCst);
    rig.show(&[asked(7, "v1")]);
    rig.read().await;
    assert_eq!(rig.discord.sent(), 0);
    let plain = rig.discord.plain.lock().unwrap().clone();
    assert_eq!(plain.len(), 1);
    assert!(plain[0].text.contains(text_of("pending_footer")));
    let of_an_answer = |id: &str| id.starts_with("kureha:answer:");
    assert!(!plain[0].buttons.iter().any(|b| of_an_answer(&b.custom_id)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_button_pressed_after_the_switch_was_turned_off_does_nothing() {
    let rig = Rig::asked("turned-off").await;
    let yes = rig.yes();
    rig.bot.set_answer_buttons(None);
    rig.press(900, &yes).await.unwrap();
    assert_eq!(rig.makiba.calls(), vec![]);
    assert_eq!(rig.states(), Vec::<String>::new());
    assert_eq!(rig.discord.replies(), [text_of("answer_off")]);
}

// ---- the command, and who may build it

/// The stand-in is run through the shell: no new program file is started.
fn command(name: &str, script: &str, deadline: Duration) -> (PathBuf, MakibaCommand) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("answer-command-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("makiba.sh");
    std::fs::write(&file, script).unwrap();
    let program = vec!["/bin/sh".into(), file.into(), dir.clone().into()];
    (dir, MakibaCommand::with(program, deadline))
}

fn call() -> Call {
    Call {
        entry_id: 7,
        yes: false,
        version: "v1".into(),
        action: 12,
        person_key: key(),
    }
}

#[test]
fn the_command_answers_as_the_person_for_the_version_shown() {
    let script = "dir=$1; shift\n\
        for a in \"$@\"; do echo \"$a\"; done > \"$dir/args\"\n\
        echo \"${MAKIBA_ACTOR-none} $MAKIBA_PERSON_KEY\" > \"$dir/env\"\n\
        echo 'makiba: conflict: answered already' >&2\nexit 5\n";
    let (dir, makiba) = command("args", script, Duration::from_secs(60));
    let outcome = makiba.start(&call()).unwrap().finish();
    assert_eq!(outcome, ended(5, "makiba: conflict: answered already"));
    let args = std::fs::read_to_string(dir.join("args")).unwrap();
    assert_eq!(
        args.lines().collect::<Vec<_>>(),
        [
            "answer",
            "7",
            "no",
            "--shown",
            "v1",
            "--control",
            "kureha DM button, action 12"
        ]
    );
    let env = std::fs::read_to_string(dir.join("env")).unwrap();
    assert_eq!(env.trim(), "none /keys/person.key");
}

#[test]
fn a_command_that_hangs_is_killed_and_its_result_is_unknown() {
    // A leader that waits, and a descendant that holds its output.
    let script = "sleep 600 &\necho $! > \"$1/pid\"\nwait\n";
    let mut descendant = None;
    // A slow start may not get as far as naming the descendant: then a longer one is tried.
    for deadline in [500, 2000, 8000] {
        let (dir, makiba) = command("hangs", script, Duration::from_millis(deadline));
        let began = Instant::now();
        let outcome = makiba.start(&call()).unwrap().finish();
        assert_eq!(outcome.exit, None);
        assert_eq!(state_of(&outcome), State::Unknown);
        assert!(began.elapsed() < Duration::from_secs(60));
        let named = std::fs::read_to_string(dir.join("pid")).unwrap_or_default();
        descendant = named.trim().parse::<i32>().ok();
        if descendant.is_some() {
            break;
        }
    }
    let descendant = descendant.expect("the stand-in named its descendant");
    // SAFETY: signal 0 is sent to nobody; it only asks whether the process is there.
    let there = || unsafe { libc::kill(descendant, 0) } == 0;
    let began = Instant::now();
    while there() {
        assert!(began.elapsed() < Duration::from_secs(30), "it still runs");
        std::thread::sleep(Duration::from_millis(10));
    }

    let none = MakibaCommand::with(vec!["/nowhere/makiba".into()], Duration::from_secs(60));
    assert!(none.start(&call()).is_err());
}

/// The file that writes the presses down, makes a `Call` or an `ExplainCall` and starts it.
const PRESS: &str = "src/bot/answer.rs";
/// The file that builds the answer command.
const COMMAND: &str = "src/makiba/answer.rs";

/// What only one file may hold, with that file and whether the search finds it there: the source
/// breaks the line in the last one.
const MARKS: [(&str, &str, bool); 6] = [
    ("INTO person_action", PRESS, true),
    ("UPDATE person_action", PRESS, true),
    ("FROM person_action WHERE", PRESS, true),
    ("\"--shown\"", COMMAND, true),
    ("\"--control\"", COMMAND, true),
    ("\"answer\").arg", COMMAND, false),
];

/// `text` with each run of white space as one space, however a statement is broken over lines.
fn on_one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How often `what` stands in `text` with no letter, digit or `_` right before or after it.
fn times_named(text: &str, what: &str) -> usize {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(what)
        .filter(|(at, _)| !text[..*at].ends_with(part))
        .filter(|(at, _)| !text[at + what.len()..].starts_with(part))
        .count()
}

/// What the file `path` with this `text` holds of a press or of the answer command that is not its
/// own to hold.
fn not_its_own(path: &str, text: &str) -> Vec<String> {
    let text = on_one_line(text);
    let mut faults: Vec<String> = MARKS
        .iter()
        .filter(|(mark, owner, _)| path != *owner && text.contains(mark))
        .map(|(mark, ..)| format!("{path}: holds {mark}"))
        .collect();
    let owns = [PRESS, COMMAND].contains(&path);
    // Making an answer: only the press does, and the other owner only says what one is.
    for word in ["Call", "ExplainCall", "start_explain"] {
        if !owns && times_named(&text, word) > 0 {
            faults.push(format!("{path}: names {word}"));
        }
    }
    if path == COMMAND {
        for made in ["Call {", "ExplainCall {"] {
            let defined = text.matches(&format!("pub struct {made}")).count();
            if defined != 1 || times_named(&text, made) != 1 {
                faults.push(format!("{path}: makes a {made}"));
            }
        }
    }
    // Starting one: a file that can hold a makiba.
    let holds_one = ["MakibaCommand", "dyn Makiba", "dyn answer::Makiba"]
        .iter()
        .any(|word| times_named(&text, word) > 0)
        || text.replace(' ', "").contains(".answers.lock()");
    if holds_one && !owns {
        // `mod.rs` starts a call of the money cap.
        let may = match path {
            "src/main.rs" => Some(0),
            "src/bot/mod.rs" => Some(text.matches("call.start(self.events").count()),
            _ => None,
        };
        if may != Some(text.matches(".start(").count()) {
            faults.push(format!("{path}: can start an answer"));
        }
    }
    faults
}

#[test]
fn no_other_file_writes_a_press_or_builds_the_answer_command() {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    walk(&root.join("src"), &mut files);
    let files: BTreeMap<String, String> = files
        .iter()
        .map(|path| {
            let name = path.strip_prefix(root).unwrap().to_str().unwrap();
            (name.to_string(), std::fs::read_to_string(path).unwrap())
        })
        .collect();
    // The search finds what it looks for where it is.
    for (mark, owner, _) in MARKS.iter().filter(|(.., found)| *found) {
        let there = files.get(*owner).is_some_and(|text| {
            let text = on_one_line(text);
            text.contains(mark)
        });
        assert!(there, "{mark} is not in {owner}");
    }
    assert!(files.len() > 20, "{}", files.len());
    let faults: Vec<String> = files
        .iter()
        .flat_map(|(path, text)| not_its_own(path, text))
        .collect();
    assert!(faults.is_empty(), "\n{}", faults.join("\n"));
}

/// Made-up sources: each way to make or start an answer elsewhere is refused, and what only looks
/// like one is not.
#[test]
fn an_answer_made_or_started_elsewhere_is_seen() {
    let other = "src/bot/new.rs";
    let has = "struct Has(MakibaCommand);\n";
    for (path, text) in [
        (other, "let call = Call { entry_id: 1 };".to_string()),
        (other, "asks(Some(Call {\n    entry_id: 1,\n}));".into()),
        (other, "let call = ExplainCall { entry_id: 1 };".into()),
        (other, format!("{has}makiba.start(&call)")),
        (
            other,
            "inner.answers.lock().unwrap().start(&call)".to_string(),
        ),
        (
            other,
            "inner\n    .answers\n    .lock()\n    .unwrap()".to_string(),
        ),
        (other, "makiba.start_explain(&call)".into()),
        (other, "fn f(makiba: &dyn Makiba) {}".into()),
        (
            "src/main.rs",
            "MakibaCommand::new().start(&call)".to_string(),
        ),
        (
            "src/bot/mod.rs",
            "a: dyn answer::Makiba; call.start(self.events); makiba.start(&c)".into(),
        ),
        (
            COMMAND,
            "pub struct Call { a: i64 } pub struct ExplainCall { a: i64 } Call { a: 1 }".into(),
        ),
        (COMMAND, "\"UPDATE person_action SET\"".into()),
        (PRESS, "command.arg(\"--shown\")".into()),
    ] {
        assert!(!not_its_own(path, &text).is_empty(), "{path}: {text}");
    }
    for (path, text) in [
        (other, "let call = MailCall { id: 1 };"),
        (other, "receiver.start(&row.key, &row.text, &mut may)"),
        ("src/main.rs", "Arc::new(bot::answer::MakibaCommand::new())"),
        (
            "src/bot/mod.rs",
            "a: dyn answer::Makiba; call.start(self.events.as_deref())",
        ),
        (
            COMMAND,
            "pub struct Call { a: i64 } pub struct ExplainCall { a: i64 }",
        ),
        (PRESS, "makiba.start(&Call { entry_id: 1 })"),
    ] {
        assert_eq!(not_its_own(path, text), Vec::<String>::new(), "{text}");
    }
}
