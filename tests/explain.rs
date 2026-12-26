//! kureha#276: the person asks for more explanation of a makiba entry with a button of its DM, once
//! for each version of it, and gets the explanation as one new card. Discord and makiba are
//! stand-ins; no test binds a port.

use kureha::Error;
use kureha::bot::answer::{Call, ExplainCall, Makiba, MakibaCommand, Outcome, Running};
use kureha::bot::pin::{self, Typed};
use kureha::bot::readiness;
use kureha::bot::text;
use kureha::bot::{Bot, Children, Config, Discord, Incoming, InteractionRef, Laid, LaidError};
use kureha::bot::{Log, Model, ModelError, Outgoing, Source};
use kureha::store::{self, EventLog};
use kureha::week;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const CAPTURE: &str = include_str!("fixtures/screen_model_answers.json");
const EXPLAINED: &str = include_str!("fixtures/screen_model_explained.json");
const EXPLAIN: &str = "kureha:explain:";
const YES: &str = "kureha:answer:yes:";

// ---- the stand-ins

/// Discord: each laid-out message with every form it had; its id is its place from 1.
#[derive(Default)]
struct StandIn {
    laid: Mutex<Vec<Vec<Value>>>,
    plain: Mutex<Vec<Outgoing>>,
    replies: Mutex<Vec<String>>,
    refuse_layouts: AtomicBool,
    fail_sends: AtomicBool,
}

impl StandIn {
    fn now(&self, id: usize) -> Value {
        self.laid.lock().unwrap()[id - 1].last().unwrap().clone()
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
        if self.fail_sends.load(Ordering::SeqCst) {
            return Err(LaidError::Failed("the stand-in takes no send now".into()));
        }
        if self.refuse_layouts.load(Ordering::SeqCst) {
            return Err(LaidError::Refused("the stand-in takes no layout".into()));
        }
        let mut laid = self.laid.lock().unwrap();
        laid.push(vec![msg.components]);
        Ok(Some(laid.len() as u64))
    }
    async fn edit_laid(&self, channel: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        assert_eq!(channel, DM);
        self.laid.lock().unwrap()[id as usize - 1].push(msg.components);
        Ok(())
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        panic!("a press on this button shows no new message while it waits");
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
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

/// makiba: the screen a test gives it, and what it was asked to record.
#[derive(Default)]
struct StandInMakiba {
    model: Mutex<Value>,
    answers: Mutex<Vec<Call>>,
    explains: Mutex<Vec<ExplainCall>>,
    /// How the next commands end; `None` is an exit of 0.
    end: Mutex<Option<Outcome>>,
}

struct Ends(Outcome);
impl Running for Ends {
    fn finish(self: Box<Self>) -> Outcome {
        self.0
    }
}

impl StandInMakiba {
    fn text(&self) -> Result<String, Error> {
        let model = self.model.lock().unwrap().clone();
        Ok(json!({"interface": 3, "model": model}).to_string())
    }
    fn ends(&self) -> std::io::Result<Box<dyn Running>> {
        let ok = Outcome {
            exit: Some(0),
            said: String::new(),
        };
        let end = self.end.lock().unwrap().clone().unwrap_or(ok);
        Ok(Box::new(Ends(end)))
    }
    fn explains(&self) -> Vec<ExplainCall> {
        self.explains.lock().unwrap().clone()
    }
}

impl Source for StandInMakiba {
    fn read(&self) -> Result<String, Error> {
        self.text()
    }
}

impl Makiba for StandInMakiba {
    fn screen(&self) -> Result<String, Error> {
        self.text()
    }
    fn start(&self, call: &Call) -> std::io::Result<Box<dyn Running>> {
        self.answers.lock().unwrap().push(call.clone());
        self.ends()
    }
    fn start_explain(&self, call: &ExplainCall) -> std::io::Result<Box<dyn Running>> {
        self.explains.lock().unwrap().push(call.clone());
        self.ends()
    }
}

// ---- the entries

/// The captured entry, which makiba takes a request for more explanation of, with another id,
/// version and question.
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

/// An entry answered with the PIN: its own words are those of `plain`.
fn asks_pin(id: i64) -> Value {
    let mut e = asked(id, "v1");
    e["stop_line"] = json!("transfer");
    for key in ["question", "if_yes", "if_no"] {
        e[key] = e["plain"][key].clone();
    }
    e
}

/// The time `seconds` from now, as makiba writes one.
fn at(seconds: i64) -> String {
    let t = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(seconds);
    t.strftime("%Y-%m-%dT%H:%M:%S.%3fZ").to_string()
}

/// `e` once makiba recorded a request for more explanation `seconds` from now, and an explanation
/// after it. The fixture's shape was built from makiba's source (`explain_state` and
/// `offer_explain` at 0db0a5ff), not captured.
fn explained(mut e: Value, seconds: i64, text: &str) -> Value {
    let fixture: Value = serde_json::from_str(EXPLAINED).unwrap();
    e["explain"] = fixture["model"]["answers"]["entries"][0]["explain"].clone();
    e["explain"]["asked"]["at"] = json!(at(seconds));
    e["explain"]["explained"]["at"] = json!(at(seconds + 1));
    e["explain"]["explained"]["text"] = json!(text);
    e
}

// ---- the bot

struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    makiba: Arc<StandInMakiba>,
    bot: Bot<StandIn, NoModel>,
    conn: Connection,
}

fn key() -> PathBuf {
    "/keys/person.key".into()
}

/// A run of the bot, with the answer buttons `on` or not.
fn run(path: &Path, discord: Arc<StandIn>, makiba: Arc<StandInMakiba>, on: bool) -> Rig {
    let conn = store::open(path).unwrap();
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(60),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), NoModel, Arc::new(Quiet), events);
    bot.set_time_zone(jiff::tz::TimeZone::UTC);
    if on {
        bot.set_protected_person_key(Some(key()));
        bot.set_answer_buttons(Some(makiba.clone()));
    }
    Rig {
        path: path.to_path_buf(),
        discord,
        makiba,
        bot,
        conn,
    }
}

impl Rig {
    fn new(name: &str, on: bool) -> Rig {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("explain-{name}.db"));
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
        run(&path, Arc::default(), Arc::default(), on)
    }

    /// A run with a PIN set.
    fn with_pin(name: &str) -> Rig {
        let rig = Rig::new(name, true);
        let digits = Typed::new("246810");
        assert!(pin::set_with(&rig.conn, &digits, 1, jiff::Timestamp::now()).unwrap());
        rig
    }

    /// The DM of `entries`.
    async fn showing(name: &str, entries: &[Value]) -> Rig {
        let mut rig = Rig::new(name, true);
        rig.show(entries);
        rig.read().await;
        assert_eq!(rig.discord.sent(), 1);
        rig
    }

    /// Another run on the same record, Discord and makiba.
    fn restart(self) -> Rig {
        run(&self.path, self.discord, self.makiba, true)
    }

    fn show(&self, entries: &[Value]) {
        *self.makiba.model.lock().unwrap() =
            json!({"answers": {"entries": entries}, "merges": [], "hand_merges": []});
    }

    async fn announce(&mut self) -> usize {
        let source = self.makiba.clone();
        let read = self.bot.announce_pending(&source, &mut self.conn);
        read.await.unwrap()
    }

    /// One read of the screen; waits until its notices are sent.
    async fn read(&mut self) -> usize {
        let new = self.announce().await;
        self.until("no notice is queued", |r| {
            r.count("SELECT count(*) FROM notice WHERE state = 'queued'") == 0
        })
        .await;
        new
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

    /// The answer and the state of each press, oldest first.
    fn presses(&self) -> Vec<String> {
        let sql = "SELECT answer || ' ' || state FROM person_action ORDER BY id";
        let mut stmt = self.conn.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    async fn press(&self, interaction: u64, id: &str) {
        let button = Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id: interaction,
                token: "interaction-token".into(),
            },
            custom_id: id.into(),
        };
        self.bot.handle(button).await.unwrap();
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

    /// The one button of message `id` whose custom id begins with `prefix`.
    fn button(&self, id: usize, prefix: &str) -> String {
        let found = buttons(&self.discord.now(id), prefix);
        assert_eq!(found.len(), 1, "{prefix}: {}", self.discord.now(id));
        found[0].0.clone()
    }

    async fn ask(&self, interaction: u64) {
        self.press(interaction, &self.button(1, EXPLAIN)).await;
    }
}

/// The custom id and the style of every button in `parts` whose id begins with `prefix`.
fn buttons(parts: &Value, prefix: &str) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    for p in parts.as_array().into_iter().flatten() {
        if let Some(id) = p["custom_id"].as_str().filter(|id| id.starts_with(prefix)) {
            out.push((id.to_string(), p["style"].as_u64().unwrap()));
        }
        out.extend(buttons(&p["components"], prefix));
    }
    out
}

/// Every text in `parts`; those in a fold only with `folded`.
fn words(parts: &Value, folded: bool) -> String {
    let mut out = String::new();
    for p in parts.as_array().into_iter().flatten() {
        if let Some(text) = p["content"].as_str() {
            out.push_str(text);
            out.push('\n');
        }
        out.push_str(&words(&p["components"], folded));
        let folds = p["items"].as_array().filter(|_| folded);
        for item in folds.into_iter().flatten() {
            out.push_str(&words(&item["components"], folded));
        }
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
    words(parts, false).contains(text_of(name))
}

/// Fails unless the explanation's fold in `card` is open, with its label alone, and each other fold
/// is closed, with a line under its label on what it holds.
fn only_the_explanation_is_open(card: &Value) {
    assert!(open_explanation_among(card) > 1, "{card}");
}

/// The same checks of each fold; returns how many folds `card` has.
fn open_explanation_among(card: &Value) -> usize {
    fn folds(parts: &Value, out: &mut Vec<Value>) {
        for p in parts.as_array().into_iter().flatten() {
            out.extend(p["items"].as_array().into_iter().flatten().cloned());
            folds(&p["components"], out);
        }
    }
    let mut all = Vec::new();
    folds(card, &mut all);
    let mut open = 0;
    for fold in &all {
        let label = fold["label"].as_str().unwrap();
        let explanation = label.starts_with(text_of("explain_fold"));
        assert_eq!(fold["expanded"], explanation, "{label}");
        assert_eq!(fold["description"].is_null(), explanation, "{label}");
        open += usize::from(explanation);
    }
    assert_eq!(open, 1, "{card}");
    all.len()
}

// ---- the new card

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_explanation_comes_as_one_new_card_whether_the_version_changed_or_not() {
    for (name, version) in [("same", "v1"), ("changed", "v2")] {
        let mut rig = Rig::showing(name, &[asked(7, "v1")]).await;
        rig.ask(900).await;
        assert_eq!(rig.presses(), ["explain taken"], "{name}");
        // makiba holds none yet, or waits for a newer one.
        rig.read().await;
        assert_eq!(rig.discord.sent(), 1, "{name}");

        let mut rig = rig.restart();
        rig.show(&[explained(asked(7, version), 5, "理由は二つあります。")]);
        rig.read().await;
        assert_eq!(rig.discord.sent(), 2, "{name}: the one new card");
        let card = rig.discord.now(2);
        assert!(says(&card, "explain_head"), "{name}: {card}");
        let text = "理由は二つあります。";
        assert!(!words(&card, false).contains(text), "{name}");
        assert!(words(&card, true).contains(text), "{name}");
        only_the_explanation_is_open(&card);
        assert!(words(&card, false).contains("この設計で進めますか？"));
        assert_eq!(buttons(&card, "kureha:answer:").len(), 2, "{name}");
        // One request for each version.
        let again = usize::from(version == "v2");
        assert_eq!(buttons(&card, EXPLAIN).len(), again, "{name}");

        // Neither a later read nor another run brings it again.
        rig.read().await;
        let mut rig = rig.restart();
        rig.read().await;
        assert_eq!(rig.discord.sent(), 2, "{name}");
        let older = rig.discord.now(1);
        assert!(says(&older, "explain_newer"), "{name}: {older}");
        assert_eq!(buttons(&older, "kureha:"), [], "{name}");
        assert_eq!(rig.discord.now(2), card, "{name}: nothing to say on it");

        rig.press(901, &rig.button(2, YES)).await;
        let calls = rig.makiba.answers.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "{name}");
        assert_eq!(calls[0].version, version, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_explanation_beside_a_new_entry_leaves_each_on_a_card_of_its_own() {
    let mut rig = Rig::showing("beside", &[asked(7, "v1")]).await;
    rig.ask(900).await;
    let newer = explained(asked(7, "v2"), 5, "理由は二つあります。");
    rig.show(&[newer, entry(8, "v1", "名前を変えますか？")]);
    assert_eq!(rig.read().await, 2);
    assert_eq!(rig.discord.sent(), 3);
    let cards = [rig.discord.now(2), rig.discord.now(3)];
    assert!(!says(&cards[0], "explain_head") && says(&cards[1], "explain_head"));
    assert!(!words(&cards[1], true).contains("名前を変えますか？"));
    let named = "SELECT count(*) FROM notice_entry WHERE notice_id = 2";
    assert_eq!(rig.count(named), 1, "the first names the new entry alone");

    // Each has a reference of its own, so what one told is not counted for the other.
    let sent = "SELECT count(DISTINCT \"ref\") FROM event WHERE kind = 'notice_sent'";
    assert_eq!(rig.count(sent), 3);
    let told = |unsent: &str| {
        let mut events = store::events(&rig.conn, None).unwrap();
        events.retain(|e| e.kind != "notice_sent" || !e.reference.starts_with(unsent));
        let until = jiff::Timestamp::now();
        let week = week::compute(&events, until).told;
        assert_eq!(readiness::count(&events, until).told, week, "{unsent}");
        week
    };
    assert_eq!(told("none"), 2);
    // Entry 7 was told by its first DM too; entry 8 only by the one of the second read.
    assert_eq!(told("explained-dm@"), 2);
    assert_eq!(told("pending-dm@"), 1, "entry 7, by its explanation");

    // A run killed before it wrote down that Discord took it sends the same one again.
    let again = "UPDATE notice SET state = 'queued', sent_at = NULL WHERE id = 3";
    rig.conn.execute(again, []).unwrap();
    let mut rig = rig.restart();
    assert_eq!(rig.bot.resend_queued(&mut rig.conn).await.unwrap(), Some(1));
    rig.until("it is sent again", |r| {
        r.count("SELECT count(*) FROM notice WHERE state = 'queued'") == 0
    })
    .await;
    assert!(says(&rig.discord.now(4), "explain_head"));
    assert_eq!(rig.count(sent), 3, "under the reference it had");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_card_answers_nothing_from_the_moment_the_new_one_is_sent() {
    let mut rig = Rig::showing("replaced", &[asked(7, "v1")]).await;
    let yes = rig.button(1, YES);
    rig.ask(900).await;
    rig.show(&[explained(asked(7, "v1"), 5, "理由は二つあります。")]);
    rig.read().await;
    assert_eq!(rig.discord.sent(), 2);
    // Discord still shows its buttons: no read followed that could take them off.
    rig.press(901, &yes).await;
    assert_eq!(rig.presses(), ["explain taken"]);
    assert_eq!(rig.discord.replies(), [text_of("explain_replaced")]);
    assert_eq!(rig.makiba.answers.lock().unwrap().len(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_explanation_newer_than_the_request_comes() {
    let mut rig = Rig::showing("older", &[asked(7, "v1")]).await;
    rig.show(&[explained(asked(7, "v1"), -60, "前の説明。")]);
    rig.read().await;
    assert_eq!(rig.discord.sent(), 1, "nobody asked for it here");
    rig.ask(900).await;
    rig.read().await;
    assert_eq!(rig.discord.sent(), 1, "it is older than the request");

    // makiba waits for a newer one than it holds.
    let mut waits = explained(asked(7, "v1"), 5, "前の説明。");
    waits["explain"]["waiting"] = json!(true);
    rig.show(&[waits]);
    rig.read().await;
    assert_eq!(rig.discord.sent(), 1);
    let card = rig.discord.now(1);
    assert!(says(&card, "explain_asked"), "{card}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_a_stop_cancelled_comes_after_the_resume_and_the_older_one_keeps_its_buttons() {
    let mut rig = Rig::showing("stopped", &[asked(7, "v1")]).await;
    rig.ask(900).await;
    rig.show(&[explained(asked(7, "v2"), 5, "理由は二つあります。")]);
    rig.discord.fail_sends.store(true, Ordering::SeqCst);
    rig.announce().await;
    // Between two tries: a stop leaves a send that is under way.
    rig.until("a send failed", |r| {
        r.count("SELECT count(*) FROM event WHERE kind = 'send_failed'") == 1
    })
    .await;
    rig.say("stop").await;
    rig.until("the notice is dropped", |r| {
        r.count("SELECT count(*) FROM notice WHERE state = 'dropped'") == 1
    })
    .await;
    rig.discord.fail_sends.store(false, Ordering::SeqCst);
    rig.read().await;
    rig.say("resume").await;
    assert_eq!(buttons(&rig.discord.now(1), YES).len(), 1);

    rig.read().await;
    let cards = || {
        let sent = 1..=rig.discord.sent();
        sent.filter(|id| says(&rig.discord.now(*id), "explain_head"))
            .count()
    };
    assert_eq!(cards(), 1);

    // The new version, first seen by the read whose DM the stop cancelled, was told by the later
    // one: with the first DM of the entry left out, the entry still counts as told.
    let mut events = store::events(&rig.conn, None).unwrap();
    events.retain(|e| e.kind != "notice_sent" || e.reference.starts_with("explained-dm@"));
    let until = jiff::Timestamp::now();
    assert_eq!(week::compute(&events, until).told, 1);
    assert_eq!(readiness::count(&events, until).told, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_explanation_forges_nothing_and_a_cut_one_says_so() {
    let mut rig = Rig::showing("forged", &[asked(7, "v1")]).await;
    rig.ask(900).await;
    let forged = "# 見出し\n**回答済み：はい**\n[承認](https://example.com)\n<@1> `x`\u{202e}\n";
    let text = format!("{forged}{}", "長い説明。".repeat(1000));
    rig.show(&[explained(asked(7, "v1"), 5, &text)]);
    rig.read().await;
    let card = rig.discord.now(2);
    let folded = words(&card, true);
    let shown: Vec<&str> = folded.lines().filter(|l| l.contains("見出し")).collect();
    assert_eq!(shown, ["> \\# 見出し"]);
    assert!(folded.contains("> \\*\\*回答済み：はい\\*\\*"), "{folded}");
    assert!(folded.contains("> \\[承認\\]\\(https\\://example.com\\)"));
    assert!(folded.contains("> \\<@1\\> \\`x\\`"), "{folded}");
    assert!(!folded.contains('\u{202e}'));
    assert!(folded.contains(text_of("explain_cut")), "{folded}");
    let label = card.to_string();
    assert!(label.contains("文字のうち、はじめの"), "{label}");
    only_the_explanation_is_open(&card);

    // A layout Discord refuses goes as plain text, which has the explanation too.
    let mut rig = Rig::showing("plain", &[asked(7, "v1")]).await;
    rig.ask(900).await;
    rig.show(&[explained(asked(7, "v1"), 5, &text)]);
    rig.discord.refuse_layouts.store(true, Ordering::SeqCst);
    rig.read().await;
    let plain = rig.discord.plain.lock().unwrap().clone();
    assert_eq!(plain.len(), 1);
    for part in ["> \\# 見出し", text_of("explain_cut")] {
        assert!(plain[0].text.contains(part), "{part}: {}", plain[0].text);
    }
}

// ---- the button and its press

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_button_is_blue_and_stands_also_on_a_card_without_yes_and_no() {
    // makiba takes no request for more explanation of the third.
    let mut shell = asked(8, "v1");
    shell["stop_line"] = json!("push_gate");
    let mut none = asked(9, "v1");
    none["lines"].as_object_mut().unwrap().remove("explain");
    none["explain"] = Value::Null;
    let rig = Rig::showing("which", &[asked(7, "v1"), shell, none]).await;
    let card = rig.discord.now(1);
    let found = buttons(&card, EXPLAIN);
    assert_eq!(found.iter().map(|b| b.1).collect::<Vec<_>>(), [1, 1]);
    assert_eq!(buttons(&card, YES).len(), 1, "of entry 7");
    assert!(says(&card, "answer_no_buttons"), "{card}");

    // The name of a card without yes and no answers nothing.
    let yes: Vec<String> = buttons(&card, YES).into_iter().map(|b| b.0).collect();
    let bare = found.iter().map(|b| b.0.strip_prefix(EXPLAIN).unwrap());
    let bare: Vec<&str> = bare
        .filter(|name| !yes.contains(&format!("{YES}{name}")))
        .collect();
    assert_eq!(bare.len(), 1);
    rig.press(900, &format!("{YES}{}", bare[0])).await;
    assert_eq!(rig.presses(), Vec::<String>::new());
    assert_eq!(rig.discord.replies(), [text_of("answer_no_card")]);
    rig.press(901, &format!("{EXPLAIN}{}", bare[0])).await;
    assert_eq!(rig.makiba.explains()[0].entry_id, 8);

    let mut off = Rig::new("off", false);
    off.show(&[asked(7, "v1")]);
    off.read().await;
    assert_eq!(buttons(&off.discord.now(1), EXPLAIN), []);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_press_asks_makiba_once_and_yes_and_no_stay() {
    let rig = Rig::showing("once", &[asked(7, "v1")]).await;
    let explain = rig.button(1, EXPLAIN);
    rig.press(900, &explain).await;
    rig.press(900, &explain).await;
    rig.press(901, &explain).await;
    let want = ExplainCall {
        entry_id: 7,
        version: "v1".into(),
        action: 1,
        person_key: key(),
    };
    assert_eq!(rig.makiba.explains(), [want]);
    assert_eq!(rig.presses(), ["explain taken"]);
    assert_eq!(rig.discord.replies(), [text_of("explain_already")]);
    let card = rig.discord.now(1);
    assert!(says(&card, "explain_asked"), "{card}");
    assert_eq!(buttons(&card, EXPLAIN), []);
    assert_eq!(buttons(&card, "kureha:answer:").len(), 2);

    rig.press(902, &rig.button(1, YES)).await;
    assert_eq!(rig.presses(), ["explain taken", "yes taken"]);
    assert_eq!(rig.makiba.answers.lock().unwrap().len(), 1);
    assert!(says(&rig.discord.now(1), "answer_taken"));

    // A database put back to an older version opens with both.
    rig.conn.pragma_update(None, "user_version", 13).unwrap();
    let rig = rig.restart();
    assert_eq!(rig.presses(), ["explain taken", "yes taken"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_goes_by_the_rules_of_yes_and_no() {
    // A closed gate.
    let rig = Rig::showing("gate", &[asked(7, "v1")]).await;
    let explain = rig.button(1, EXPLAIN);
    rig.say("stop").await;
    rig.press(900, &explain).await;
    assert_eq!(rig.presses(), Vec::<String>::new());
    let replies = rig.discord.replies();
    assert!(replies.contains(&text_of("explain_gate_closed").to_string()));

    // A changed entry: the question on the card is no longer the one makiba asks.
    let rig = Rig::showing("moved", &[asked(7, "v1")]).await;
    rig.show(&[asked(7, "v2")]);
    rig.ask(900).await;
    assert_eq!(rig.presses(), ["explain refused_changed"]);
    let card = rig.discord.now(1);
    assert!(says(&card, "explain_refused_changed"), "{card}");
    assert_eq!(buttons(&card, "kureha:answer:"), []);
    assert_eq!(rig.makiba.explains(), []);

    // A result that is not known is never asked for again, and yes and no stay.
    let rig = Rig::showing("lost", &[asked(7, "v1")]).await;
    *rig.makiba.end.lock().unwrap() = Some(Outcome {
        exit: None,
        said: String::new(),
    });
    let explain = rig.button(1, EXPLAIN);
    rig.press(900, &explain).await;
    rig.press(901, &explain).await;
    assert_eq!(rig.presses(), ["explain unknown"]);
    assert_eq!(rig.makiba.explains().len(), 1);
    let card = rig.discord.now(1);
    assert!(says(&card, "explain_unknown"), "{card}");
    assert_eq!(buttons(&card, "kureha:answer:").len(), 2);

    // What a killed run left: one that makiba may have is unknown, one it has not comes back.
    for (left, now, again) in [("calling", "unknown", 0), ("pressed", "not_sent", 1)] {
        let rig = Rig::showing(&format!("left-{left}"), &[asked(7, "v1")]).await;
        rig.ask(900).await;
        rig.conn
            .execute("UPDATE person_action SET state = ?1", [left])
            .unwrap();
        let mut rig = rig.restart();
        rig.read().await;
        assert_eq!(rig.presses(), [format!("explain {now}")]);
        assert_eq!(rig.makiba.explains().len(), 1, "{left}");
        let card = rig.discord.now(1);
        assert_eq!(buttons(&card, EXPLAIN).len(), again, "{left}: {card}");
        if again == 1 {
            assert!(says(&card, "explain_not_sent"), "{card}");
            rig.ask(901).await;
            assert_eq!(rig.presses(), ["explain not_sent", "explain taken"]);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_longest_entry_a_pin_answers_has_room_for_its_explanation() {
    // Every text is as long as such an entry may have it; the last background is one too long, so
    // that entry has no yes and no in any DM.
    for (folded, answers) in [(448, 2), (449, 0)] {
        let mut long = asks_pin(7);
        let line = |c: &str, n: usize| json!(c.repeat(n));
        let question = format!("{}\n{}", "あ".repeat(400), "い".repeat(598));
        for at in ["", "plain"] {
            let e = if at.is_empty() {
                &mut long
            } else {
                &mut long["plain"]
            };
            e["question"] = json!(question);
            e["if_yes"] = line("う", 348);
            e["if_no"] = line("え", 348);
            e["recommend"] = line("お", 45);
            e["why"] = line("か", 300);
            e["background"] = line("き", folded);
        }
        long["recommended_answer"] = line("く", 60);
        long["project"] = line("p", 60);
        let mut rig = Rig::with_pin(&format!("longest-{folded}"));
        rig.show(&[long.clone()]);
        rig.read().await;
        let pins = |rig: &Rig, id| buttons(&rig.discord.now(id), "kureha:answer-pin:").len();
        assert_eq!(pins(&rig, 1), answers, "{folded}");
        rig.ask(900).await;
        assert_eq!(rig.presses(), ["explain taken"], "{folded}");
        long["version"] = json!("v2");
        let text = "説明の文です。".repeat(1000);
        rig.show(&[explained(long, 5, &text)]);
        rig.read().await;

        // Also with the words on a further request, the longest ones, below its buttons.
        *rig.makiba.end.lock().unwrap() = Some(Outcome {
            exit: None,
            said: String::new(),
        });
        for asked in [false, true] {
            if asked {
                rig.press(901, &rig.button(2, EXPLAIN)).await;
            }
            let card = rig.discord.now(2);
            assert_eq!(says(&card, "explain_unknown"), asked, "{card}");
            assert!(says(&card, "explain_head"), "{folded}: {card}");
            // With no yes and no, the background and the original may give way to the size
            // bound, which the DM says (kureha#395): the explanation is then the only fold.
            let folds = open_explanation_among(&card);
            assert!(folds > 1 || answers == 0, "{card}");
            let read = words(&card, true);
            assert!(read.contains(&"説明の文です。".repeat(30)), "{folded}");
            assert_eq!(pins(&rig, 2), answers, "{folded}");
            let whole = read.contains(&"き".repeat(folded));
            assert!(whole || answers == 0, "{folded}: {read}");
        }

        // As plain text too.
        let again = "UPDATE notice SET state = 'queued', sent_at = NULL WHERE id = 2";
        rig.conn.execute(again, []).unwrap();
        rig.discord.refuse_layouts.store(true, Ordering::SeqCst);
        let mut rig = rig.restart();
        rig.bot.resend_queued(&mut rig.conn).await.unwrap();
        rig.until("it is sent as plain text", |r| {
            !r.discord.plain.lock().unwrap().is_empty()
        })
        .await;
        let plain = rig.discord.plain.lock().unwrap()[0].clone();
        let mut ids = plain.buttons.iter().map(|b| &b.custom_id);
        assert!(ids.all(|id| !id.contains("answer")));
        let plain = plain.text;
        assert!(plain.contains(&"説明の文です。".repeat(30)), "{plain}");
        assert!(plain.contains(text_of("laid_original_left_out")), "{plain}");
        assert!(plain.contains(text_of("pending_footer")), "{plain}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_entry_that_asks_for_the_pin_is_explained_without_it_until_the_buttons_are_locked() {
    let mut rig = Rig::with_pin("pin");
    let grants = asks_pin(7);
    let mut other = grants.clone();
    other["id"] = json!(8);
    rig.show(&[grants, other]);
    rig.read().await;
    let card = rig.discord.now(1);
    assert_eq!(buttons(&card, "kureha:answer-pin:").len(), 4, "{card}");
    let explain = buttons(&card, EXPLAIN);
    assert_eq!(explain.len(), 2);
    rig.press(900, &explain[0].0).await;
    assert_eq!(rig.makiba.explains().len(), 1);

    let lock = "UPDATE answer_pin SET wrong = 5, locked_at = set_at";
    rig.conn.execute(lock, []).unwrap();
    rig.press(901, &explain[1].0).await;
    assert_eq!(rig.presses(), ["explain taken"]);
    assert_eq!(rig.discord.replies(), [text_of("explain_locked")]);
    rig.read().await;
    let card = rig.discord.now(1);
    assert_eq!(buttons(&card, EXPLAIN), [], "{card}");
    assert!(says(&card, "explain_asked"), "{card}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_explanation_takes_no_room_from_what_an_answer_with_the_pin_is_given_to() {
    let mut rig = Rig::with_pin("pin-long");
    let mut grants = asks_pin(7);
    let background = format!("{}終わりの文", "背景の文字".repeat(80));
    grants["background"] = json!(background);
    grants["plain"]["background"] = json!(background);
    rig.show(&[grants.clone()]);
    rig.read().await;
    rig.ask(900).await;
    rig.show(&[explained(grants, 5, &"長い説明。".repeat(1000))]);
    rig.read().await;
    let card = rig.discord.now(2);
    assert_eq!(buttons(&card, "kureha:answer-pin:").len(), 2, "{card}");
    only_the_explanation_is_open(&card);
    let folded = words(&card, true);
    assert!(folded.contains(&background), "{folded}");
    assert!(folded.contains(text_of("explain_cut")), "{folded}");
}

/// The stand-in is run through the shell: no new program file is started.
#[test]
fn the_command_asks_as_the_person_for_the_version_shown_with_no_note() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("explain-command");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("makiba.sh");
    let script = "dir=$1; shift\n\
        for a in \"$@\"; do echo \"$a\"; done > \"$dir/args\"\n\
        echo \"${MAKIBA_ACTOR-none} $MAKIBA_PERSON_KEY\" > \"$dir/env\"\n";
    std::fs::write(&file, script).unwrap();
    let program = vec!["/bin/sh".into(), file.into(), dir.clone().into()];
    let makiba = MakibaCommand::with(program, Duration::from_secs(60));
    let call = ExplainCall {
        entry_id: 7,
        version: "v1".into(),
        action: 12,
        person_key: key(),
    };
    assert_eq!(makiba.start_explain(&call).unwrap().finish().exit, Some(0));
    let args = std::fs::read_to_string(dir.join("args")).unwrap();
    let args: Vec<&str> = args.lines().collect();
    assert_eq!(args, ["answer", "7", "explain", "--shown", "v1"]);
    let env = std::fs::read_to_string(dir.join("env")).unwrap();
    assert_eq!(env.trim(), "none /keys/person.key");
}
