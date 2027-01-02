//! What the person does in the DM goes by the id that Discord gave it, as a stop and a resume do: an act
//! from after the resume counts. Here the presses on a question and on a draft, the reminders and the
//! talk; `act_ids_desk.rs` has the rest.
//!
//! Driven through `Bot::handle_message` and `Bot::handle`, with stand-ins for Discord, the model and who
//! takes an answer. No test binds a port; the clock is paused, and all mail is made up.

use jiff::Timestamp;
use jiff::tz::{self, TimeZone};
use kureha::Error;
use kureha::bot::answer::{Call, ExplainCall, Makiba, Outcome, Running};
use kureha::bot::pin::{self, Typed};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Form, Incoming, InteractionRef, Laid, LaidError, Log,
    Model, ModelError, Outgoing, Source, WordsForm,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::task::JoinHandle;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const PIN: &str = "482913";
const CAPTURE: &str = include_str!("fixtures/screen_model_answers.json");
/// 10:00 on a Saturday in the person's zone.
const NOW: &str = "2026-12-26T01:00:00Z";

const TALK: &str = "ごみっていつ出すんだっけ";
const REMIND: &str = "18:00に、振り込みのこと言って";

const NOT_SENT: &str = "止める操作があったため、受け付けていません。記録も送信もしていません。送るには、もう一度ボタンを押してください。";
const NO_ANSWER: &str = "回答は送っていません。kureha は停止しています。再び開くには「resume」か「再開」と送り、そのあとでもう一度押してください。";
const NOT_ASKED: &str = "説明は頼んでいません。kureha は停止しています。再び開くには「resume」か「再開」と送り、そのあとでもう一度押してください。";
const NO_TALK: &str = "停止したので、答えていません。もう一度送ってください。";
const NO_REMINDER: &str =
    "🔴 覚えていません。kureha は停止していました。「再開」と送ったあとで、もう一度お願いします。";
const NOT_FIXED: &str =
    "🔴 直していません。kureha は停止していました。「再開」と送ったあとで、もう一度お願いします。";

// ---- the order of the acts

/// The stop is made at second 10 and the resume at second 20. An act is from before both, or from between
/// the two; each is taken in after them.
const EARLIER: [(&str, u64); 2] = [("before", 9), ("between", 15)];
const AFTER: u64 = 30;

/// The id that Discord gives what is made `second` seconds after some moment.
fn id(second: u64) -> u64 {
    (1_000_000_000 + second * 1_000) << 22
}

/// The same, `second` seconds after this moment. Discord's ids count from the start of 2015.
fn id_from_now(second: u64) -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    (now.as_millis() as u64 - 1_420_070_400_000 + second * 1_000) << 22
}

// ---- the stand-ins

#[derive(Default)]
struct StandIn {
    /// Every DM, in its plain form.
    sent: Mutex<Vec<Outgoing>>,
    /// The id of every button of the laid-out ones.
    laid: Mutex<Vec<String>>,
    replies: Mutex<Vec<String>>,
    pins: Mutex<Vec<Form>>,
    forms: Mutex<Vec<WordsForm>>,
    /// Discord takes no acknowledgement.
    no_ack: AtomicBool,
}

impl StandIn {
    fn ack(&self) -> Result<(), String> {
        match self.no_ack.load(Ordering::SeqCst) {
            true => Err("unknown interaction".to_string()),
            false => Ok(()),
        }
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.send_note(channel, msg).await.map(|_| ())
    }
    async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        assert_eq!(channel, DM);
        let mut sent = self.sent.lock().unwrap();
        sent.push(msg);
        Ok(Some(sent.len() as u64))
    }
    async fn send_laid_note(&self, channel: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        self.laid.lock().unwrap().extend(ids(&msg.components));
        let sent = self.send_note(channel, msg.plain).await;
        sent.map_err(LaidError::Failed)
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        self.ack()
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
        self.ack()
    }
    async fn ask_pin(&self, _: &InteractionRef, form: Form) -> Result<(), String> {
        self.pins.lock().unwrap().push(form);
        Ok(())
    }
    async fn ask_words(&self, _: &InteractionRef, form: WordsForm) -> Result<(), String> {
        self.forms.lock().unwrap().push(form);
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
}

/// The id of every button in `parts`.
fn ids(parts: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for p in parts.as_array().into_iter().flatten() {
        out.extend(p["custom_id"].as_str().map(str::to_string));
        out.extend(ids(&p["components"]));
    }
    out
}

/// Counts what it is asked.
#[derive(Clone, Default)]
struct Talks(Arc<AtomicUsize>);

impl Model for Talks {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok("an answer".to_string())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Still;
impl Clock for Still {
    fn now(&self) -> Timestamp {
        NOW.parse().unwrap()
    }
}

/// Who takes the answers: shows `entries`, and counts what it is given.
#[derive(Default)]
struct Takes {
    entries: Mutex<Vec<Value>>,
    given: AtomicUsize,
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

impl Source for Takes {
    fn read(&self) -> Result<String, Error> {
        let entries = self.entries.lock().unwrap().clone();
        let model = json!({"answers": {"entries": entries}, "merges": [], "hand_merges": []});
        Ok(json!({"interface": 3, "model": model}).to_string())
    }
}

impl Makiba for Takes {
    fn screen(&self) -> Result<String, Error> {
        self.read()
    }
    fn start(&self, _: &Call) -> std::io::Result<Box<dyn Running>> {
        self.given.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Ends))
    }
    fn start_explain(&self, _: &ExplainCall) -> std::io::Result<Box<dyn Running>> {
        self.given.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Ends))
    }
}

/// A question that is answered with a button, and whose answer may be explained first.
fn question() -> Value {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let mut e = capture["model"]["answers"]["entries"][0].clone();
    e["id"] = json!(7);
    e["version"] = json!("v1");
    e["plain"]["question"] = json!("この設計で進めますか？");
    e["plain"]["if_yes"] = json!("作業者が作り始めます。");
    e["plain"]["if_no"] = json!("作業は止まります。");
    e
}

/// One that is answered with the PIN.
fn with_pin() -> Value {
    let mut e = question();
    e["stop_line"] = json!("transfer");
    for key in ["question", "if_yes", "if_no"] {
        e[key] = e["plain"][key].clone();
    }
    e
}

// ---- the rig

struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    model: Talks,
    takes: Arc<Takes>,
    bot: Bot<StandIn, Talks>,
    task: JoinHandle<()>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A bot on a record of its own.
fn rig(name: &str) -> Rig {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("act-ids-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    on(path)
}

fn on(path: PathBuf) -> Rig {
    let (discord, takes) = (Arc::new(StandIn::default()), Arc::new(Takes::default()));
    let model = Talks::default();
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(300),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(
        config,
        discord.clone(),
        model.clone(),
        Arc::new(Quiet),
        events,
    );
    bot.set_clock(Arc::new(Still));
    bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
    bot.set_protected_person_key(Some("/keys/person.key".into()));
    bot.set_answer_buttons(Some(takes.clone()));
    let looper = bot.clone();
    let task = tokio::spawn(async move { looper.promise_loop().await });
    Rig {
        path,
        discord,
        model,
        takes,
        bot,
        task,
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
    /// Says `text` in a message with the id `id`.
    async fn say(&self, id: u64, text: &str) {
        let message = Incoming::Message {
            author: PERSON,
            guild: None,
            channel: DM,
            text: text.into(),
        };
        self.bot.handle_message(id, message).await.unwrap();
        settle(3).await;
    }

    async fn press(&self, id: u64, custom_id: &str) {
        let press = Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: interaction(id),
            custom_id: custom_id.into(),
        };
        self.bot.handle(press).await.unwrap();
        settle(3).await;
    }

    /// Sends `form` back with other words.
    async fn fill(&self, id: u64, form: &WordsForm) {
        let words = Incoming::Words {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: interaction(id),
            custom_id: form.custom_id.clone(),
            when: "18:00".into(),
            what: "家賃の支払い".into(),
        };
        self.bot.handle(words).await.unwrap();
        settle(3).await;
    }

    async fn stopped_and_resumed(&self) {
        self.say(id(10), "停止").await;
        assert!(!self.bot.children().is_open());
        self.say(id(20), "再開").await;
        assert!(self.bot.children().is_open());
    }

    /// Shows `entry` in the DM, with a PIN set.
    async fn shows(&self, entry: Value) {
        let mut conn = store::open(&self.path).unwrap();
        let set = pin::set_with(&conn, &Typed::new(PIN), 1, NOW.parse().unwrap());
        assert!(set.unwrap());
        *self.takes.entries.lock().unwrap() = vec![entry];
        let read = self.bot.announce_pending(&self.takes, &mut conn).await;
        read.unwrap();
        settle(3).await;
    }

    /// The id of the first button that begins with `prefix` and holds `part`.
    fn button(&self, prefix: &str, part: &str) -> String {
        let laid = self.discord.laid.lock().unwrap();
        let found = laid
            .iter()
            .find(|id| id.starts_with(prefix) && id.contains(part));
        found.expect("no such button").clone()
    }

    /// How often the person was told `words`, in the DM or in the answer to a press.
    fn told(&self, words: &str) -> usize {
        let sent = self.discord.sent.lock().unwrap();
        let replies = self.discord.replies.lock().unwrap();
        let sent = sent.iter().map(|m| &m.text);
        sent.chain(replies.iter()).filter(|t| *t == words).count()
    }

    fn asked(&self) -> usize {
        self.model.0.load(Ordering::SeqCst)
    }

    fn given(&self) -> usize {
        self.takes.given.load(Ordering::SeqCst)
    }

    /// The first column of each row of `sql`.
    fn rows(&self, sql: &str) -> Vec<String> {
        let conn = Connection::open(&self.path).unwrap();
        let mut stmt = conn.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn reminders(&self) -> Vec<String> {
        self.rows("SELECT state FROM reminder ORDER BY id")
    }

    fn bodies(&self) -> Vec<String> {
        self.rows("SELECT body FROM reminder ORDER BY id")
    }

    fn forms(&self) -> Vec<WordsForm> {
        self.discord.forms.lock().unwrap().clone()
    }
}

fn interaction(id: u64) -> InteractionRef {
    InteractionRef {
        id,
        token: format!("t{id}"),
    }
}

/// Mail, its open matter, a draft written from it and the person's live approval of the draft. Returns the
/// approval's id.
fn approved(path: &Path) -> i64 {
    let c = store::open(path).unwrap();
    let detail = json!({ "thread": "t1", "from": "ann@example.com", "subject": "予定" });
    let recipients = json!(["ann@example.com"]).to_string();
    let (body, when) = ("金曜で結構です。", "2026-12-20T09:40:00Z");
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
        &c,
        when.parse().unwrap(),
        "approval_bound",
        &approval.to_string(),
        &json!({ "shown": c.last_insert_rowid() }).to_string(),
    )
    .unwrap();
    approval
}

// ---- a draft

/// Also where Discord takes no acknowledgement, which a press to send goes on without.
#[tokio::test(start_paused = true)]
async fn a_press_to_send_goes_by_its_id() {
    for (case, at) in EARLIER {
        for no_ack in [false, true] {
            let r = rig(&format!("send-{case}-{no_ack}"));
            let send = format!("kureha:send:{}", approved(&r.path));
            r.discord.no_ack.store(no_ack, Ordering::SeqCst);
            r.stopped_and_resumed().await;
            let sends = || r.rows("SELECT state FROM send").len();

            r.press(id(at), &send).await;
            assert_eq!(sends(), 0, "{case}");
            assert_eq!(r.told(NOT_SENT), 1, "{case}");
            r.press(id(AFTER), &send).await;
            assert_eq!(sends(), 1, "{case}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_press_to_send_over_a_warning_goes_by_its_id() {
    for (case, at) in EARLIER {
        let r = rig(&format!("anyway-{case}"));
        let send = format!("kureha:send-anyway:{}:999", approved(&r.path));
        r.stopped_and_resumed().await;

        r.press(id(at), &send).await;
        assert_eq!(r.told(NOT_SENT), 1, "{case}");
        // One from after the resume is looked at, and told something else: no such warning was shown.
        r.press(id(AFTER), &send).await;
        assert_eq!(r.told(NOT_SENT), 1, "{case}");
    }
}

// ---- a question

#[tokio::test(start_paused = true)]
async fn an_answer_and_a_wish_for_more_go_by_their_ids() {
    for (what, prefix, part, words) in [
        ("yes", "kureha:answer:", ":yes:", NO_ANSWER),
        ("no", "kureha:answer:", ":no:", NO_ANSWER),
        ("more", "kureha:explain:", "", NOT_ASKED),
    ] {
        for (case, at) in EARLIER {
            let r = rig(&format!("{what}-{case}"));
            r.shows(question()).await;
            let button = r.button(prefix, part);
            r.stopped_and_resumed().await;

            r.press(id(at), &button).await;
            assert_eq!(r.given(), 0, "{what} {case}");
            assert_eq!(r.told(words), 1, "{what} {case}");
            r.press(id(AFTER), &button).await;
            assert_eq!(r.given(), 1, "{what} {case}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_press_that_asks_for_the_pin_goes_by_its_id() {
    for (case, at) in EARLIER {
        let r = rig(&format!("pin-{case}"));
        r.shows(with_pin()).await;
        let button = r.button("kureha:answer-pin:", ":yes:");
        r.stopped_and_resumed().await;
        let opened = || r.discord.pins.lock().unwrap().len();

        r.press(id(at), &button).await;
        assert_eq!(opened(), 0, "{case}");
        assert_eq!(r.told(NO_ANSWER), 1, "{case}");
        r.press(id(AFTER), &button).await;
        assert_eq!(opened(), 1, "{case}");
    }
}

// ---- the reminders

#[tokio::test(start_paused = true)]
async fn a_message_to_be_reminded_goes_by_its_id() {
    for (case, at) in EARLIER {
        let r = rig(&format!("remind-{case}"));
        r.stopped_and_resumed().await;

        r.say(id(at), REMIND).await;
        assert_eq!(r.reminders(), Vec::<String>::new(), "{case}");
        assert_eq!(r.told(NO_REMINDER), 1, "{case}");
        r.say(id(AFTER), REMIND).await;
        assert_eq!(r.reminders().len(), 1, "{case}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_time_chosen_on_a_card_goes_by_its_id() {
    for (case, at) in EARLIER {
        let r = rig(&format!("time-{case}"));
        r.say(id(1), "夕方に、振り込みのこと言って").await;
        let button = r.button("kureha:remind:take:", "");
        r.stopped_and_resumed().await;

        r.press(id(at), &button).await;
        assert_eq!(r.reminders(), ["asked"], "{case}");
        assert_eq!(r.told(NO_REMINDER), 1, "{case}");
        r.press(id(AFTER), &button).await;
        assert_ne!(r.reminders(), ["asked"], "{case}");
    }
}

/// One that remembers [`REMIND`] with its list in the DM, and the button that corrects it.
async fn listed(name: &str) -> (Rig, String) {
    let r = rig(name);
    r.say(id(1), REMIND).await;
    r.say(id(2), "お知らせ").await;
    let sent = r.discord.sent.lock().unwrap().clone();
    let mut buttons = sent.iter().flat_map(|m| &m.buttons);
    let fix = buttons.find(|b| b.label == "1 直す").expect("no list");
    (r, fix.custom_id.clone())
}

#[tokio::test(start_paused = true)]
async fn a_press_to_correct_a_reminder_goes_by_its_id() {
    for (case, at) in EARLIER {
        let (r, fix) = listed(&format!("fix-{case}")).await;
        r.stopped_and_resumed().await;

        r.press(id(at), &fix).await;
        assert!(r.forms().is_empty(), "{case}");
        assert_eq!(r.told(NOT_FIXED), 1, "{case}");
        r.press(id(AFTER), &fix).await;
        assert_eq!(r.forms().len(), 1, "{case}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_form_that_corrects_a_reminder_goes_by_its_id() {
    for (case, at) in EARLIER {
        let (r, fix) = listed(&format!("form-{case}")).await;
        r.press(id(3), &fix).await;
        let before = r.bodies();
        r.stopped_and_resumed().await;

        r.fill(id(at), &r.forms()[0]).await;
        assert_eq!(r.bodies(), before, "{case}");
        assert_eq!(r.told(NOT_FIXED), 1, "{case}");
        r.press(id(AFTER), &fix).await;
        r.fill(id(AFTER + 1), &r.forms()[1]).await;
        assert_eq!(r.bodies(), ["家賃の支払い"], "{case}");
    }
}

// ---- the talk, and the edges of the order

#[tokio::test(start_paused = true)]
async fn a_talk_message_goes_by_its_id() {
    for (case, at) in EARLIER {
        let r = rig(&format!("talk-{case}"));
        r.stopped_and_resumed().await;

        r.say(id(at), TALK).await;
        assert_eq!(r.asked(), 0, "{case}");
        assert_eq!(r.told(NO_TALK), 1, "{case}");
        r.say(id(AFTER), TALK).await;
        assert_eq!(r.asked(), 1, "{case}");
        assert_eq!(r.told(NO_TALK), 1, "{case}");
    }
}

/// Only a resume that opened the closed gate divides the acts, and the latest of these.
#[tokio::test(start_paused = true)]
async fn the_latest_resume_that_opened_the_gate_divides_the_acts() {
    let r = rig("edges");
    r.say(1, TALK).await;
    assert_eq!(r.asked(), 1, "no stop yet, so any id counts");

    r.stopped_and_resumed().await;
    // A millisecond after the resume.
    r.say(id(20) + (1 << 22), TALK).await;
    assert_eq!(r.asked(), 2);

    r.say(id(40), "停止").await;
    r.say(id(50), "再開").await;
    assert!(r.bot.children().is_open());
    r.say(id(30), TALK).await;
    assert_eq!(r.asked(), 2, "from between the first resume and the stop");

    // One more resume at the open gate moves nothing.
    r.say(id(70), "再開").await;
    r.say(id(60), TALK).await;
    assert_eq!(r.asked(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_restart_begins_the_order_anew() {
    let r = rig("restart");
    r.say(id(10), "停止").await;
    let path = r.path.clone();
    drop(r);
    settle(1).await;

    // A start with a closed gate counts as a stop of that moment.
    let r = on(path.clone());
    assert!(!r.bot.children().is_open());
    r.say(id_from_now(3_600), "再開").await;
    assert!(r.bot.children().is_open());
    r.say(id_from_now(1_800), TALK).await;
    assert_eq!(r.asked(), 0);
    assert_eq!(r.told(NO_TALK), 1);
    r.say(id_from_now(5_400), TALK).await;
    assert_eq!(r.asked(), 1);
    drop(r);
    settle(1).await;

    // With an open gate no resume divides the acts.
    let r = on(path);
    r.say(id_from_now(1_800), TALK).await;
    assert_eq!(r.asked(), 1);
}
