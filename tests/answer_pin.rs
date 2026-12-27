//! kureha#277: a makiba entry that lets something through is answered from Discord with a PIN that
//! was set at the machine. A wrong PIN calls nothing and is counted on disk; five in a row turn
//! every answer button off until the person turns them on at the machine. Discord and makiba are
//! stand-ins; no test binds a port. What leaves for Discord is in `tests/answer_pin_discord.rs`.

use jiff::Timestamp;
use kureha::Error;
use kureha::bot::answer::{Call, Makiba, Outcome, Running};
use kureha::bot::pin::{self, Typed, Unlock};
use kureha::bot::text;
use kureha::bot::{Bot, Children, Config, Discord, Form, Incoming, InteractionRef, Laid};
use kureha::bot::{LaidError, Log, Model, ModelError, Outgoing, Source};
use kureha::screen;
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const PIN: &str = "482913";
const WRONG: &str = "111111";
const CAPTURE: &str = include_str!("fixtures/screen_model_answers.json");

// ---- the stand-ins

/// Discord: each laid-out message with every form it had, the replies, and the forms it opened.
#[derive(Default)]
struct StandIn {
    laid: Mutex<Vec<Vec<Value>>>,
    replies: Mutex<Vec<String>>,
    plain: Mutex<Vec<String>>,
    forms: Mutex<Vec<Form>>,
    /// `ack` and `reply`, in their order.
    order: Mutex<Vec<&'static str>>,
    refuse_acks: AtomicBool,
    fail_sends: AtomicBool,
    failed_sends: AtomicU64,
    /// The record, and what its count of wrong PINs was as each reply went out.
    db: Mutex<PathBuf>,
    counts: Mutex<Vec<i64>>,
}

impl StandIn {
    fn now(&self, id: usize) -> Value {
        self.laid.lock().unwrap()[id - 1].last().unwrap().clone()
    }
    fn forms_of(&self, id: usize) -> usize {
        self.laid.lock().unwrap()[id - 1].len()
    }
    fn sent(&self) -> usize {
        self.laid.lock().unwrap().len()
    }
    fn replies(&self) -> Vec<String> {
        self.replies.lock().unwrap().clone()
    }
    fn acks(&self) -> usize {
        let order = self.order.lock().unwrap();
        order.iter().filter(|o| **o == "ack").count()
    }
    fn reply(&self, msg: Outgoing) {
        let conn = Connection::open(&*self.db.lock().unwrap()).unwrap();
        let wrong = conn.query_row("SELECT max(wrong) FROM answer_pin", [], |r| r.get(0));
        self.counts.lock().unwrap().push(wrong.unwrap_or(-1));
        self.order.lock().unwrap().push("reply");
        self.replies.lock().unwrap().push(msg.text);
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.plain.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(|_| ())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        if self.fail_sends.load(Ordering::SeqCst) {
            self.failed_sends.fetch_add(1, Ordering::SeqCst);
            return Err(LaidError::Failed("the stand-in takes no message".into()));
        }
        let mut laid = self.laid.lock().unwrap();
        laid.push(vec![msg.components]);
        Ok(Some(laid.len() as u64))
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.laid.lock().unwrap()[id as usize - 1].push(msg.components);
        Ok(())
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.reply(msg);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        panic!("an answer shows no new message while it waits");
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
        if self.refuse_acks.load(Ordering::SeqCst) {
            return Err("the stand-in takes no acknowledgement".into());
        }
        self.order.lock().unwrap().push("ack");
        Ok(())
    }
    async fn ask_pin(&self, _: &InteractionRef, form: Form) -> Result<(), String> {
        self.forms.lock().unwrap().push(form);
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.reply(msg);
        Ok(())
    }
}

/// The model: what it was asked.
#[derive(Clone, Default)]
struct Asked(Arc<Mutex<Vec<String>>>);
impl Model for Asked {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.0.lock().unwrap().push(prompt);
        Ok("the model's answer".into())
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
    entries: Mutex<Vec<Value>>,
    unreadable: AtomicBool,
    calls: Mutex<Vec<Call>>,
    /// While it is true a press waits in its read of the screen.
    held: Mutex<bool>,
    moved: Condvar,
    reads: AtomicU64,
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

impl StandInMakiba {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
    fn hold(&self, held: bool) {
        *self.held.lock().unwrap() = held;
        self.moved.notify_all();
    }
}

impl Source for StandInMakiba {
    fn read(&self) -> Result<String, Error> {
        if self.unreadable.load(Ordering::SeqCst) {
            return Err(Error::Command("the stand-in does not read".into()));
        }
        Ok(screen_of(&self.entries.lock().unwrap()))
    }
}

impl Makiba for StandInMakiba {
    fn screen(&self) -> Result<String, Error> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let held = self.held.lock().unwrap();
        let watchdog = Duration::from_secs(60);
        let (_held, late) = self
            .moved
            .wait_timeout_while(held, watchdog, |h| *h)
            .unwrap();
        assert!(!late.timed_out(), "watchdog: never let through");
        self.read()
    }
    fn start(&self, call: &Call) -> std::io::Result<Box<dyn Running>> {
        self.calls.lock().unwrap().push(call.clone());
        Ok(Box::new(Taken))
    }
}

// ---- the entries

fn screen_of(entries: &[Value]) -> String {
    let model = json!({"answers": {"entries": entries}, "merges": [], "hand_merges": []});
    json!({"interface": 3, "model": model}).to_string()
}

/// Sets a text of the entry, and that of its `plain`, which the DM shows.
fn say(e: &mut Value, key: &str, text: &str) {
    e[key] = json!(text);
    e["plain"][key] = json!(text);
}

/// The captured entry as one of the stop `stop`, with a question, and what yes and no lead to.
fn entry(id: i64, stop: Value) -> Value {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let mut e = capture["model"]["answers"]["entries"][0].clone();
    e["id"] = json!(id);
    e["version"] = json!("v1");
    e["stop_line"] = stop;
    say(
        &mut e,
        "question",
        "notes.txt（812 バイト）を、作業 fix-12 のフォルダへコピーしますか？",
    );
    say(&mut e, "if_yes", "makibad がコピーします。");
    say(&mut e, "if_no", "何もコピーされません。");
    e
}

/// One that lets something through: it is answered with the PIN.
fn transfer(id: i64) -> Value {
    entry(id, json!("transfer"))
}

/// One that is answered by one press.
fn plain_question(id: i64) -> Value {
    entry(id, Value::Null)
}

// ---- the bot

struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    makiba: Arc<StandInMakiba>,
    log: Arc<Lines>,
    asked: Asked,
    bot: Bot<StandIn, Asked>,
    conn: Connection,
    interaction: AtomicU64,
    following: Option<JoinHandle<()>>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(f) = self.following.take() {
            f.abort();
        }
    }
}

fn typed(s: &str) -> Typed {
    Typed::new(s)
}

fn run(path: &Path, discord: Arc<StandIn>, makiba: Arc<StandInMakiba>, first: u64) -> Rig {
    let conn = store::open(path).unwrap();
    *discord.db.lock().unwrap() = path.to_path_buf();
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(60),
        stop_limit: Duration::from_secs(5),
    };
    let log = Arc::new(Lines::default());
    let asked = Asked::default();
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), asked.clone(), log.clone(), events);
    bot.set_time_zone(jiff::tz::TimeZone::UTC);
    bot.set_protected_person_key(Some("/keys/person.key".into()));
    bot.set_answer_buttons(Some(makiba.clone()));
    Rig {
        path: path.to_path_buf(),
        discord,
        makiba,
        log,
        asked,
        bot,
        conn,
        interaction: AtomicU64::new(first),
        following: None,
    }
}

impl Rig {
    /// A bot whose answer buttons are on, with no PIN set.
    fn without_pin(name: &str) -> Rig {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("answer-pin-{name}.db"));
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
        run(&path, Arc::default(), Arc::default(), 900)
    }

    fn new(name: &str) -> Rig {
        let rig = Rig::without_pin(name);
        rig.set_pin(1000);
        rig
    }

    /// The DM of entry 8, which needs the PIN.
    async fn asked(name: &str) -> Rig {
        let mut rig = Rig::new(name);
        rig.show(&[transfer(8)]);
        rig.read().await;
        assert_eq!(pin_buttons(&rig.discord.now(1)).len(), 2);
        rig
    }

    fn set_pin(&self, rounds: u32) {
        let set = pin::set_with(&self.conn, &typed(PIN), rounds, Timestamp::now());
        assert!(set.unwrap());
    }

    /// Another run on the same record, Discord and makiba.
    fn restart(mut self) -> Rig {
        if let Some(f) = self.following.take() {
            f.abort();
        }
        let next = self.interaction.load(Ordering::SeqCst);
        run(&self.path, self.discord.clone(), self.makiba.clone(), next)
    }

    fn show(&self, entries: &[Value]) {
        *self.makiba.entries.lock().unwrap() = entries.to_vec();
    }

    /// One read of the screen; its notice may still be on its way.
    async fn announce(&mut self) {
        let source = self.makiba.clone();
        let read = self.bot.announce_pending(&source, &mut self.conn).await;
        read.unwrap();
    }

    async fn read(&mut self) {
        self.announce().await;
        self.until("no notice is queued", |r| r.queued() == 0).await;
    }

    fn queued(&self) -> i64 {
        self.count("SELECT count(*) FROM notice WHERE state = 'queued'")
    }

    /// Starts the loop that follows the lock; its first look is made at once.
    fn follow(&mut self) {
        if let Some(f) = self.following.take() {
            f.abort();
        }
        let bot = self.bot.clone();
        self.following = Some(tokio::spawn(async move { bot.pin_loop().await }));
    }

    async fn until(&self, what: &str, done: impl Fn(&Rig) -> bool) {
        for _ in 0..12000 {
            if done(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (log, asked) = (self.log.0.lock().unwrap(), self.asked.0.lock().unwrap());
        panic!("watchdog: never: {what}; log {log:?}, asked {asked:?}");
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// Whether a prompt held `text`.
    fn was_asked(&self, text: &str) -> bool {
        let asked = self.asked.0.lock().unwrap();
        asked.iter().any(|p| p.contains(text))
    }

    fn wrong(&self) -> i64 {
        self.count("SELECT wrong FROM answer_pin")
    }

    fn is_locked(&self) -> bool {
        pin::locked(&self.conn).unwrap()
    }

    fn states(&self) -> Vec<String> {
        let sql = "SELECT state FROM person_action ORDER BY id";
        let mut stmt = self.conn.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn interaction(&self) -> InteractionRef {
        InteractionRef {
            id: self.interaction.fetch_add(1, Ordering::SeqCst),
            token: "interaction-token".into(),
        }
    }

    fn press(&self, id: &str) -> JoinHandle<()> {
        self.bot.handle(Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: self.interaction(),
            custom_id: id.into(),
        })
    }

    /// Presses the button `id`, which opens a form.
    async fn open(&self, id: &str) -> Form {
        let before = self.discord.forms.lock().unwrap().len();
        self.press(id).await.unwrap();
        let forms = self.discord.forms.lock().unwrap();
        assert_eq!(forms.len(), before + 1, "{:?}", self.discord.replies());
        forms.last().unwrap().clone()
    }

    fn submit(&self, form: &Form, with: &str) -> JoinHandle<()> {
        self.bot.handle(Incoming::Form {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: self.interaction(),
            custom_id: form.custom_id.clone(),
            typed: typed(with),
        })
    }

    /// Presses the yes button of the first DM's PIN card and sends `with`.
    async fn answer_with(&self, with: &str) {
        let form = self.open(&self.pin_yes()).await;
        self.submit(&form, with).await.unwrap();
    }

    fn pin_yes(&self) -> String {
        let ids = pin_buttons(&self.discord.now(1));
        let yes = |id: &String| id.contains(":yes:");
        ids.into_iter().find(yes).expect("a yes button for the PIN")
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

    /// The messages that say the buttons were turned off.
    fn warnings(&self) -> usize {
        (1..=self.discord.sent())
            .filter(|id| says(&self.discord.now(*id), "answer_locked"))
            .count()
    }
}

fn ids_with(parts: &Value, prefix: &str) -> Vec<String> {
    let mut out = Vec::new();
    for p in parts.as_array().into_iter().flatten() {
        let id = p["custom_id"].as_str().filter(|id| id.starts_with(prefix));
        out.extend(id.map(str::to_string));
        out.extend(ids_with(&p["components"], prefix));
    }
    out
}

fn pin_buttons(parts: &Value) -> Vec<String> {
    ids_with(parts, "kureha:answer-pin:")
}

fn press_buttons(parts: &Value) -> Vec<String> {
    ids_with(parts, "kureha:answer:")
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
    parts.max_by_key(|p| p.chars().count()).unwrap()
}

fn says(parts: &Value, name: &str) -> bool {
    words(parts).contains(text_of(name))
}

/// So many rounds that one PIN is compared for some seconds.
fn slow_rounds(rig: &Rig) -> u32 {
    let began = Instant::now();
    rig.set_pin(100_000);
    let each = began.elapsed().as_secs_f64() / 100_000.0;
    ((3.0 / each) as u32).clamp(100_000, 200_000_000)
}

// ---- wrong PINs

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn five_wrong_pins_turn_the_buttons_off_and_call_makiba_never() {
    // What makiba does not state in the person's language is answered at the machine alone.
    let mut rig = Rig::new("five-unstated");
    for (id, stop) in [(1, "transfer"), (3, "read_path")] {
        let mut null = entry(id, json!(stop));
        null["plain"] = Value::Null;
        let mut unasked = entry(id + 1, json!(stop));
        unasked["plain"]["question"] = Value::Null;
        for (n, e) in [null, unasked].into_iter().enumerate() {
            rig.show(&[e]);
            rig.read().await;
            let dm = rig.discord.now(id as usize + n);
            assert_eq!(pin_buttons(&dm), Vec::<String>::new(), "{stop}");
            assert!(says(&dm, "pending_footer"), "{}", words(&dm));
        }
    }

    let mut rig = Rig::new("five");
    rig.show(&[plain_question(7), transfer(8)]);
    rig.read().await;
    let dm = rig.discord.now(1);
    let one_press = press_buttons(&dm);
    assert_eq!((one_press.len(), pin_buttons(&dm).len()), (2, 2), "{dm}");
    assert!(says(&dm, "answer_pin_needed") && says(&dm, "answer_footer_both"));

    for left in [4, 3, 2] {
        rig.answer_with(WRONG).await;
        let reply = rig.discord.replies().pop().unwrap();
        assert!(reply.contains(&format!("あと{left}回")), "{reply}");
    }
    let mut rig = rig.restart();
    rig.follow();
    let sixth = rig.open(&rig.pin_yes()).await;
    rig.answer_with(WRONG).await;
    assert!(rig.discord.replies().pop().unwrap().contains("あと1回"));
    assert!(!rig.is_locked());
    rig.answer_with(WRONG).await;
    let locked = text_of("answer_pin_locked");
    assert_eq!(rig.discord.replies().pop().unwrap(), locked);
    assert!(rig.is_locked());

    // Every button goes, the person gets one DM, and the right PIN no longer helps.
    rig.until("the DM has no answer buttons", |r| {
        let dm = r.discord.now(1);
        press_buttons(&dm).is_empty() && pin_buttons(&dm).is_empty()
    })
    .await;
    assert!(says(&rig.discord.now(1), "pending_footer"));
    rig.until("the person is told", |r| {
        r.warnings() == 1 && r.queued() == 0
    })
    .await;
    assert_eq!(rig.discord.now(2)[0]["type"], 17, "in its frame");
    let before = rig.discord.replies().len();
    rig.submit(&sixth, PIN).await.unwrap();
    rig.press(&one_press[0]).await.unwrap();
    assert_eq!(rig.discord.replies()[before..], [locked, locked]);
    assert_eq!(rig.makiba.calls(), vec![], "makiba was called");
    assert!(rig.states().is_empty(), "a press was written down");

    // The lock outlives a restart, and is told once.
    let mut rig = rig.restart();
    rig.bot.resend_queued(&mut rig.conn).await.unwrap();
    rig.follow();
    rig.press(&one_press[0]).await.unwrap();
    assert_eq!(rig.discord.replies().pop().unwrap(), locked);
    assert_eq!(rig.discord.sent(), 2);

    // Turned on at the machine, both work again.
    assert_eq!(
        pin::unlock(&rig.conn, Timestamp::now()).unwrap(),
        Unlock::Done
    );
    rig.follow();
    rig.until("the buttons are back", |r| {
        let dm = r.discord.now(1);
        press_buttons(&dm).len() == 2 && pin_buttons(&dm).len() == 2
    })
    .await;
    rig.answer_with(PIN).await;
    assert_eq!(rig.states(), ["taken"]);
    assert_eq!(rig.makiba.calls().len(), 1);
    assert_eq!(rig.discord.sent(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_right_pin_calls_makiba_once_for_the_version_shown_and_never_for_another() {
    let rig = Rig::asked("right").await;
    let form = rig.open(&rig.pin_yes()).await;
    assert!(form.title.contains("#8") && form.title.contains("はい"));
    rig.submit(&form, PIN).await.unwrap();
    let want = Call {
        entry_id: 8,
        yes: true,
        version: "v1".into(),
        action: 1,
        person_key: "/keys/person.key".into(),
    };
    assert_eq!(rig.makiba.calls(), vec![want]);
    assert_eq!(rig.states(), ["taken"]);
    let dm = rig.discord.now(1);
    assert!(says(&dm, "answer_taken_title"), "{}", words(&dm));
    assert_eq!(pin_buttons(&dm), Vec::<String>::new());
    assert_eq!(rig.discord.replies(), Vec::<String>::new());

    let rig = Rig::asked("changed").await;
    let mut changed = transfer(8);
    changed["version"] = json!("v2");
    rig.show(&[changed]);
    rig.answer_with(PIN).await;
    assert_eq!(rig.makiba.calls(), vec![]);
    assert_eq!(rig.states(), ["refused_changed"]);

    // The no asks for the PIN too, and answers no.
    let rig = Rig::asked("no").await;
    let form = rig.open(&rig.pin_yes().replace(":yes:", ":no:")).await;
    rig.submit(&form, PIN).await.unwrap();
    assert!(!rig.makiba.calls()[0].yes);
}

// ---- the count

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_try_is_on_disk_before_its_reply_and_two_at_once_are_two() {
    let rig = Rig::asked("count").await;
    rig.answer_with(WRONG).await;
    assert_eq!(*rig.discord.counts.lock().unwrap(), [1]);

    // One is acknowledged while the other is still compared.
    let rounds = slow_rounds(&rig);
    rig.set_pin(rounds);
    rig.discord.order.lock().unwrap().clear();
    let (a, b) = (
        rig.open(&rig.pin_yes()).await,
        rig.open(&rig.pin_yes()).await,
    );
    let (a, b) = (rig.submit(&a, WRONG), rig.submit(&b, WRONG));
    a.await.unwrap();
    b.await.unwrap();
    let order = rig.discord.order.lock().unwrap().clone();
    assert_eq!(order, ["ack", "ack", "reply", "reply"]);
    assert_eq!(rig.wrong(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_right_pin_gives_all_tries_back_and_one_form_is_tried_once() {
    let mut rig = Rig::new("again");
    rig.show(&[transfer(8), entry(9, json!("read_path"))]);
    rig.read().await;
    let ids = pin_buttons(&rig.discord.now(1));
    let (a, b) = (rig.open(&ids[0]).await, rig.open(&ids[2]).await);
    // However often, and in whatever order, Discord delivers them.
    for form in [&a, &b, &a] {
        rig.submit(form, WRONG).await.unwrap();
    }
    assert_eq!(rig.wrong(), 2);
    let old = text_of("answer_form_old");
    assert_eq!(rig.discord.replies().pop().unwrap(), old);
    let left = rig.open(&ids[0]).await;
    let rig = rig.restart();
    for form in [&a, &left] {
        rig.submit(form, PIN).await.unwrap();
        assert_eq!(rig.discord.replies().pop().unwrap(), old);
    }
    assert_eq!((rig.wrong(), rig.states()), (2, vec![]));

    rig.answer_with(PIN).await;
    assert_eq!(rig.wrong(), 0);
    assert_eq!(rig.states(), ["taken"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_press_alone_or_a_form_discord_could_not_hand_over_is_no_try() {
    let rig = Rig::asked("no-try").await;
    let form = rig.open(&rig.pin_yes()).await;
    assert_eq!((rig.wrong(), rig.states()), (0, vec![]));
    rig.discord.refuse_acks.store(true, Ordering::SeqCst);
    rig.submit(&form, WRONG).await.unwrap();
    rig.submit(&form, PIN).await.unwrap();
    assert_eq!((rig.wrong(), rig.states()), (0, vec![]));
    assert_eq!(rig.discord.replies(), Vec::<String>::new());
    assert_eq!(rig.makiba.calls(), vec![]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fifth_try_that_is_right_locks_nothing_whoever_looks_meanwhile() {
    let mut rig = Rig::new("fifth-right");
    rig.show(&[plain_question(7), transfer(8)]);
    rig.read().await;
    let rounds = slow_rounds(&rig);
    rig.set_pin(rounds);
    rig.conn
        .execute("UPDATE answer_pin SET wrong = 4", [])
        .unwrap();
    let form = rig.open(&rig.pin_yes()).await;
    let trying = rig.submit(&form, PIN);
    rig.until("the fifth try is counted", |r| r.wrong() == 5)
        .await;
    rig.follow();
    let one_press = press_buttons(&rig.discord.now(1));
    rig.press(&one_press[0]).await.unwrap();
    trying.await.unwrap();
    rig.follow();
    rig.until("both are taken", |r| r.states() == ["taken", "taken"])
        .await;
    assert_eq!(rig.wrong(), 0);
    assert!(!rig.is_locked());
    assert_eq!(rig.count("SELECT count(*) FROM notice"), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fifth_try_a_killed_run_left_is_the_lock() {
    let rig = Rig::asked("killed").await;
    rig.conn
        .execute("UPDATE answer_pin SET wrong = 5", [])
        .unwrap();
    assert!(!rig.is_locked());
    let rig = rig.restart();
    assert!(rig.is_locked());
    assert_eq!(rig.queued(), 1);
}

// ---- stops

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_ends_a_form_before_and_after_it_comes_back() {
    // Before, also when a resume followed: the PIN is not looked at.
    let rig = Rig::asked("stop-before").await;
    let form = rig.open(&rig.pin_yes()).await;
    let other = rig.open(&rig.pin_yes()).await;
    rig.say("stop").await;
    rig.submit(&form, WRONG).await.unwrap();
    let closed = text_of("answer_gate_closed");
    assert_eq!(rig.discord.replies().pop().unwrap(), closed);
    rig.say("resume").await;
    rig.submit(&other, WRONG).await.unwrap();
    let old = text_of("answer_form_old");
    assert_eq!(rig.discord.replies().pop().unwrap(), old);
    assert_eq!(rig.wrong(), 0);

    // After: the right PIN was typed, and makiba is not called.
    let form = rig.open(&rig.pin_yes()).await;
    rig.makiba.hold(true);
    let sent = rig.submit(&form, PIN);
    rig.until("the screen is being read", |r| {
        r.makiba.reads.load(Ordering::SeqCst) == 1
    })
    .await;
    rig.say("stop").await;
    rig.say("resume").await;
    rig.makiba.hold(false);
    sent.await.unwrap();
    assert_eq!(rig.states(), ["not_sent"]);
    assert_eq!(rig.makiba.calls(), vec![]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_form_that_waited_for_another_over_a_stop_uses_no_try() {
    let rig = Rig::asked("stop-waiting").await;
    let rounds = slow_rounds(&rig);
    rig.set_pin(rounds);
    let (a, b) = (
        rig.open(&rig.pin_yes()).await,
        rig.open(&rig.pin_yes()).await,
    );
    let a = rig.submit(&a, WRONG);
    rig.until("the first is being tried", |r| r.wrong() == 1)
        .await;
    let b = rig.submit(&b, WRONG);
    rig.until("the second came", |r| r.discord.acks() == 2)
        .await;
    rig.say("stop").await;
    rig.say("resume").await;
    a.await.unwrap();
    b.await.unwrap();
    assert_eq!(rig.wrong(), 1);
    let old = text_of("answer_form_old");
    assert_eq!(rig.discord.replies().pop().unwrap(), old);
}

// ---- which entries

/// One DM for each entry, one after the other: whether it has PIN buttons.
async fn offered(rig: &mut Rig, mut e: Value) -> bool {
    let id = rig.discord.sent() as i64 + 1;
    e["id"] = json!(id);
    rig.show(&[e]);
    rig.read().await;
    let dm = rig.discord.now(id as usize);
    assert_eq!(press_buttons(&dm), Vec::<String>::new());
    let with = pin_buttons(&dm).len();
    let footer = if with > 0 {
        "answer_footer_pin"
    } else {
        "pending_footer"
    };
    assert!(says(&dm, footer), "{}", words(&dm));
    with == 2
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_named_stops_ask_for_the_pin_and_only_whole_and_exact() {
    let mut rig = Rig::new("which");
    for stop in ["transfer", "read_path"] {
        assert!(offered(&mut rig, entry(0, json!(stop))).await, "{stop}");
    }
    for stop in [
        "admit",
        "push_gate",
        "local_proof",
        "auto_mode",
        "tests",
        "tracked_write",
        "gate",
        "pause",
        "deps_fetch",
        "test_first",
        "a new one",
    ] {
        assert!(!offered(&mut rig, entry(0, json!(stop))).await, "{stop}");
    }

    type Change = fn(&mut Value);
    let changes: [(&str, Change); 22] = [
        ("a shell step", |e| e["shell"] = json!("makiba pass 7")),
        ("a prompt", |e| e["lines"]["explain"] = Value::Null),
        ("a new field", |e| e["grants"] = json!("a path")),
        ("a new field of plain", |e| {
            e["plain"]["warning"] = json!("it is sent")
        }),
        ("no plain", |e| e["plain"] = Value::Null),
        ("no question in plain", |e| {
            e["plain"]["question"] = Value::Null
        }),
        ("another question", |e| {
            e["question"] = json!("別の質問ですか？")
        }),
        ("another yes", |e| {
            e["if_yes"] = json!("別のことが起きます。")
        }),
        ("yes and no swapped", |e| {
            let (yes, no) = (e["if_yes"].clone(), e["if_no"].clone());
            e["plain"]["if_yes"] = no;
            e["plain"]["if_no"] = yes;
        }),
        ("a long question", |e| say(e, "question", &"長".repeat(500))),
        ("a long background", |e| {
            e["plain"]["background"] = json!("長".repeat(950))
        }),
        ("a long text as asked", |e| {
            e["background"] = json!("長".repeat(650))
        }),
        ("two spaces", |e| {
            say(e, "question", "/a  b を読ませますか？")
        }),
        ("a space at the end", |e| {
            say(e, "question", "読ませますか？ /a ")
        }),
        ("a space of no width", |e| {
            say(e, "question", "/a\u{200b}b を読ませますか？")
        }),
        ("a joiner of graphemes", |e| {
            say(e, "if_yes", "/a\u{34f}b を読みます。")
        }),
        ("a selector", |e| {
            say(e, "question", "/a\u{fe00}b を読ませますか？")
        }),
        // kureha#426.
        ("a filler", |e| {
            say(e, "question", "/a\u{16fe4}b を読ませますか？")
        }),
        ("a notehead that is nothing", |e| {
            say(e, "if_yes", "/a\u{1d159}b を読みます。")
        }),
        ("a mirroring mark", |e| {
            say(e, "question", "/a\u{13440}b を読ませますか？")
        }),
        ("an emoji's selector", |e| {
            say(e, "question", "/❤\u{fe0f} を読ませますか？")
        }),
        ("a keycap", |e| {
            e["background"] = json!("/1\u{fe0f}\u{20e3}")
        }),
    ];
    for (what, change) in changes {
        let mut e = transfer(0);
        change(&mut e);
        assert!(!offered(&mut rig, e).await, "{what}");
    }
    // Blank lines, and a field that is not known but null, are no reason.
    let mut e = transfer(0);
    let blank = "/a を読ませますか？\n\n以後も読めます。";
    say(&mut e, "question", blank);
    e["grants"] = Value::Null;
    assert!(offered(&mut rig, e).await);

    let mut rig = Rig::without_pin("which-none");
    assert!(!offered(&mut rig, transfer(0)).await);
}

#[test]
fn no_entry_is_answered_both_by_a_press_and_with_the_pin() {
    let stops = [Value::Null, json!("decision"), json!("transfer"), json!(1)];
    let offers: Vec<(bool, bool)> = stops
        .into_iter()
        .map(|stop| {
            let offers = screen::offers(&screen_of(&[entry(8, stop)])).unwrap();
            (offers[&8].by_button, offers[&8].by_pin)
        })
        .collect();
    let (press, with_pin) = ((true, false), (false, true));
    assert_eq!(offers, [press, press, with_pin, (false, false)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pin_card_shows_background_and_original_whole_beside_others() {
    let mut rig = Rig::new("whole");
    let mut e = transfer(8);
    let (background, original) = ("背".repeat(440), "元".repeat(440));
    e["plain"]["background"] = json!(background);
    e["background"] = json!(original);
    let mut entries = vec![e];
    for id in 9..12 {
        let mut other = plain_question(id);
        other["plain"]["background"] = json!("他".repeat(1400));
        entries.push(other);
    }
    rig.show(&entries);
    rig.read().await;
    let dm = rig.discord.now(1);
    let frames = dm.as_array().unwrap().iter();
    let mut cards = frames.filter(|p| !pin_buttons(&p["components"]).is_empty());
    let card = cards.next().expect("a frame with PIN buttons").to_string();
    assert!(card.contains(&background) && card.contains(&original));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_press_without_the_pin_never_answers_an_entry_that_needs_it() {
    let rig = Rig::asked("bypass").await;
    let id = rig.pin_yes().replace("answer-pin:", "answer:");
    rig.press(&id).await.unwrap();
    assert_eq!(rig.makiba.calls(), vec![]);
    assert_eq!(rig.states(), ["refused_gone"]);

    // One that needed none when it was shown, and does now.
    let mut rig = Rig::new("bypass-later");
    rig.show(&[plain_question(8)]);
    rig.read().await;
    rig.show(&[transfer(8)]);
    let id = press_buttons(&rig.discord.now(1))[0].clone();
    rig.press(&id).await.unwrap();
    assert_eq!(rig.makiba.calls(), vec![]);
}

// ---- the lock and the DMs

/// Turns the buttons off as a fifth wrong PIN does, with its DM already gone out.
fn lock(rig: &Rig) {
    let sql = "UPDATE answer_pin SET wrong = 5, locked_at = '2026-12-24T00:00:00Z'";
    rig.conn.execute(sql, []).unwrap();
}

fn unlock(rig: &Rig) -> Unlock {
    pin::unlock(&rig.conn, Timestamp::now()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dm_sent_while_locked_has_no_buttons_and_gets_them_back_without_makiba() {
    for replayed in [false, true] {
        let mut rig = Rig::new(&format!("queued-{replayed}"));
        rig.discord.fail_sends.store(true, Ordering::SeqCst);
        rig.show(&[plain_question(7), transfer(8)]);
        rig.announce().await;
        rig.until("a send failed", |r| {
            r.discord.failed_sends.load(Ordering::SeqCst) > 0
        })
        .await;
        lock(&rig);
        if replayed {
            rig = rig.restart();
            rig.discord.fail_sends.store(false, Ordering::SeqCst);
            rig.bot.resend_queued(&mut rig.conn).await.unwrap();
        } else {
            rig.discord.fail_sends.store(false, Ordering::SeqCst);
        }
        rig.until("it is sent", |r| r.queued() == 0).await;
        let dm = rig.discord.now(1);
        assert_eq!(press_buttons(&dm), Vec::<String>::new());
        assert_eq!(pin_buttons(&dm), Vec::<String>::new());
        assert!(says(&dm, "pending_footer"), "{}", words(&dm));

        rig.makiba.unreadable.store(true, Ordering::SeqCst);
        assert_eq!(unlock(&rig), Unlock::Done);
        rig.follow();
        rig.until("the buttons come", |r| {
            let dm = r.discord.now(1);
            press_buttons(&dm).len() == 2 && pin_buttons(&dm).len() == 2
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_that_failed_while_locked_has_its_buttons_when_it_is_made_after_it() {
    let mut rig = Rig::new("retried");
    lock(&rig);
    rig.discord.fail_sends.store(true, Ordering::SeqCst);
    rig.show(&[transfer(8)]);
    rig.announce().await;
    rig.until("a send failed", |r| {
        r.discord.failed_sends.load(Ordering::SeqCst) > 0
    })
    .await;
    assert_eq!(unlock(&rig), Unlock::Done);
    rig.discord.fail_sends.store(false, Ordering::SeqCst);
    rig.until("it is sent", |r| r.queued() == 0).await;
    assert_eq!(rig.discord.forms_of(1), 1, "not by an edit");
    assert_eq!(pin_buttons(&rig.discord.now(1)).len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_dm_on_the_lock_is_sent_once_and_not_after_the_unlock() {
    // Still queued at a start: the replay leaves it to the loop, which sends it in its frame.
    let rig = Rig::asked("told").await;
    for _ in 0..5 {
        rig.answer_with(WRONG).await;
    }
    assert_eq!((rig.queued(), rig.discord.sent()), (1, 1));
    let mut rig = rig.restart();
    assert_eq!(rig.bot.resend_queued(&mut rig.conn).await.unwrap(), Some(0));
    rig.follow();
    rig.until("it is sent", |r| r.queued() == 0).await;
    assert_eq!((rig.discord.sent(), rig.warnings()), (2, 1));
    assert_eq!(rig.discord.now(2)[0]["type"], 17);
    // One that was sent is not made again.
    rig.follow();
    rig.until("the buttons are off", |r| {
        pin_buttons(&r.discord.now(1)).is_empty()
    })
    .await;
    assert_eq!(rig.count("SELECT count(*) FROM notice"), 2);

    // A stop drops one that was not sent; it is made again once the gate is open.
    let mut rig = Rig::asked("told-stop").await;
    for _ in 0..5 {
        rig.answer_with(WRONG).await;
    }
    rig.say("stop").await;
    assert_eq!(rig.queued(), 0);
    rig.say("resume").await;
    rig.follow();
    rig.until("it is sent", |r| r.warnings() == 1).await;

    // The unlock drops one that was not sent, for good.
    let mut rig = Rig::asked("told-unlock").await;
    for _ in 0..5 {
        rig.answer_with(WRONG).await;
    }
    assert_eq!((rig.queued(), unlock(&rig)), (1, Unlock::Done));
    assert_eq!(rig.queued(), 0);
    rig.follow();
    rig.answer_with(PIN).await;
    assert_eq!(rig.states(), ["taken"]);
    assert_eq!(rig.count("SELECT count(*) FROM notice"), 2);
    assert_eq!(rig.discord.sent(), 1);
}

// ---- the machine

#[test]
fn the_pin_is_kept_as_a_salted_slow_hash_and_set_only_when_it_fits() {
    let conn = store::open(Path::new(":memory:")).unwrap();
    for bad in ["48291", "48291a", "", "123456789012345678901"] {
        assert!(!pin::set(&conn, &typed(bad), Timestamp::now()).unwrap());
    }
    assert!(!pin::is_set(&conn).unwrap());
    assert_eq!(pin::unlock(&conn, Timestamp::now()).unwrap(), Unlock::NoPin);

    let row = || -> (Vec<u8>, Vec<u8>, i64) {
        let sql = "SELECT salt, hash, rounds FROM answer_pin";
        conn.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
    };
    assert!(pin::set(&conn, &typed(PIN), Timestamp::now()).unwrap());
    let first = row();
    assert_eq!((first.0.len(), first.1.len(), first.2), (16, 32, 600_000));
    // The same PIN again is another row in all that is kept, and the only one.
    assert!(pin::set(&conn, &typed(PIN), Timestamp::now()).unwrap());
    let second = row();
    assert!(first.0 != second.0 && first.1 != second.1);
    let rows: i64 = conn
        .query_row("SELECT count(*) FROM answer_pin", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);
}

/// `kureha pin <what>` with `home` as its home; its exit and all it wrote.
fn kureha_pin(home: &Path, what: &str) -> (bool, String) {
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .args(["pin", what])
        .env_clear()
        .env("HOME", home)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let said = [out.stdout, out.stderr].concat();
    (
        out.status.success(),
        String::from_utf8_lossy(&said).into_owned(),
    )
}

#[test]
fn the_command_changes_nothing_it_is_not_sure_of() {
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("answer-pin-home");
    let _ = std::fs::remove_dir_all(&home);
    let settings = home.join(".config/kureha");
    std::fs::create_dir_all(&settings).unwrap();

    // No record: none is made.
    let (ok, said) = kureha_pin(&home, "unlock");
    assert!(!ok && said.contains("記録がありません"), "{said}");
    assert!(!home.join(".local").exists());

    // Two records, both locked; the settings file names the second.
    let locked = |path: &Path| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = store::open(path).unwrap();
        assert!(pin::set_with(&conn, &typed(PIN), 1000, Timestamp::now()).unwrap());
        conn.execute("UPDATE answer_pin SET wrong = 5, locked_at = 'then'", [])
            .unwrap();
        conn
    };
    let usual = locked(&home.join(".local/state/kureha/kureha.db"));
    let named = home.join("other/kureha.db");
    let other = locked(&named);

    std::fs::write(settings.join("env"), "KUREHA_DB\n").unwrap();
    let (ok, said) = kureha_pin(&home, "unlock");
    assert!(!ok, "{said}");
    assert!(pin::locked(&usual).unwrap() && pin::locked(&other).unwrap());

    let line = format!("KUREHA_DB={}\n", named.display());
    std::fs::write(settings.join("env"), line).unwrap();
    let (ok, said) = kureha_pin(&home, "unlock");
    assert!(ok && said.contains(&named.display().to_string()), "{said}");
    assert!(pin::locked(&usual).unwrap() && !pin::locked(&other).unwrap());

    // A PIN is typed at a terminal and nowhere else.
    let (ok, said) = kureha_pin(&home, "set");
    assert!(!ok && said.contains("端末から"), "{said}");
}

// ---- where the PIN must not be

/// Every value of every table of the record, as text.
fn everything(conn: &Connection) -> String {
    let sql = "SELECT name FROM sqlite_master WHERE type = 'table'";
    let mut stmt = conn.prepare(sql).unwrap();
    let tables: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(tables.iter().any(|t| t == "answer_pin"));
    let mut out = String::new();
    for table in tables {
        let mut stmt = conn.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
        let columns = stmt.column_count();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for i in 0..columns {
                let value: rusqlite::types::Value = row.get(i).unwrap();
                out.push_str(&match value {
                    rusqlite::types::Value::Blob(b) => String::from_utf8_lossy(&b).into_owned(),
                    other => format!("{other:?}"),
                });
                out.push('\n');
            }
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_pin_is_written_down_logged_printed_or_given_to_the_model() {
    let rig = Rig::asked("nowhere").await;
    rig.answer_with(WRONG).await;
    rig.answer_with(PIN).await;
    rig.say(PIN).await;
    rig.say("４８２９１３").await;
    rig.until("the person is told why", |r| {
        r.discord.plain.lock().unwrap().len() == 2
    })
    .await;
    let told = rig.discord.plain.lock().unwrap().clone();
    assert_eq!(told, [text_of("pin_in_dm"), text_of("pin_in_dm")]);
    rig.say("こんにちは").await;
    rig.until("the model is asked", |r| r.was_asked("こんにちは"))
        .await;

    let event = Incoming::Form {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: rig.interaction(),
        custom_id: "kureha:answer-form:x".into(),
        typed: typed(PIN),
    };
    let places = [
        ("the record", everything(&rig.conn)),
        ("the log", rig.log.0.lock().unwrap().join("\n")),
        ("a prompt", rig.asked.0.lock().unwrap().join("\n")),
        ("a reply", rig.discord.replies().join("\n")),
        ("the event", format!("{event:?}")),
        ("a DM", format!("{:?}", rig.discord.laid.lock().unwrap())),
    ];
    for (place, text) in places {
        for kept in [PIN, WRONG, "４８２９１３"] {
            assert!(!text.contains(kept), "{place} holds a PIN");
        }
    }

    // With no PIN set a number is a message like any other.
    let rig = Rig::without_pin("number");
    rig.say(PIN).await;
    rig.until("the model is asked", |r| r.was_asked(PIN)).await;
}

/// serenity writes a payload it cannot read to its log, and a form's payload holds the PIN. It
/// goes nowhere as long as nothing takes that log.
#[test]
fn nothing_takes_the_log_of_the_discord_client() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let lock = std::fs::read_to_string(root.join("Cargo.lock")).unwrap();
    for backend in ["tracing-subscriber", "env_logger", "tracing-log", "fern"] {
        let name = format!("name = \"{backend}\"");
        assert!(!lock.contains(&name), "{backend}");
    }
    let mut dirs = vec![root.join("src")];
    let mut files = 0;
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            files += 1;
            let text = std::fs::read_to_string(&path).unwrap();
            for word in ["set_logger", "set_boxed_logger", "set_global_default"] {
                assert!(!text.contains(word), "{word} in {}", path.display());
            }
        }
    }
    assert!(files > 20);
}
