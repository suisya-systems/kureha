//! kureha#460: once an older record was put back, a button from before does nothing and says so,
//! whatever it is for and however the record came back. After an ordinary restart each works as before.
//!
//! Driven through the program's own start (`kureha::bot::start`), with stand-ins for Discord and makiba
//! and on a record in a folder of its own. The buttons of the DMs that need no model are the ones the
//! bot sent; the others are made of the row they name and of what the bot added to a button it sent in
//! the same run. No case needs a port; every text is made up. The wall clock starts on Saturday
//! 2026-12-26 at 10:00 in the person's zone (UTC+9).

use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::bot::answer::{Call, Makiba, Outcome, Running};
use kureha::bot::desk::{Caller, Limits, Settings};
use kureha::bot::job::Jobs;
use kureha::bot::no_model::Why;
use kureha::bot::pin::{self, Typed};
use kureha::bot::request::{NotStarted, Receiver, Waiting, Words};
use kureha::bot::{
    Bot, Clock, Config, Discord, ForBot, Form, Incoming, InteractionRef, Laid, LaidError, Log,
    Model, ModelError, Outgoing, STOP_ID, Source, StartedModel, WordsForm, gate,
};
use kureha::store::{self, EventLog};
use kureha::{Error, backup};
use rusqlite::{Connection, params, types};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinSet;

const PERSON: u64 = 1;
const DM: u64 = 1001;
/// The id of the first message; Discord's ids grow with time.
const FIRST: u64 = 5000;
const CAPTURE: &str = include_str!("fixtures/screen_model_answers.json");

const OLD: &str = "このボタンは、古い記録を戻す前か、kureha を更新する前のものなので、もう使えません。何もしていません。いまの状態を見るには「screen」か「画面」と送ってください。";

/// Opens the gate, which a start on a record that was put back closes (kureha#475).
const RESUME: &str = "再開";

const TODAY: &str = "18:00に、振り込みのこと言って";
const LATER: &str = "10時間後に、電話のこと言って";
const THIRD: &str = "19:00に、家賃のこと言って";
const CHOICE: &str = "夕方に、買い物のこと言って";
const CANCEL: &str = "kureha:remind:cancel:";
const RECEIPT: &str = "覚えました ・ お知らせ";
const CARD: &str = "確かめてください ・ お知らせ";

// ---- the stand-ins

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Shown {
    text: String,
    /// The custom id of each button.
    buttons: Vec<String>,
}

fn plain(msg: Outgoing) -> Shown {
    Shown {
        text: msg.text,
        buttons: msg.buttons.into_iter().map(|b| b.custom_id).collect(),
    }
}

fn laid(msg: Laid) -> Shown {
    fn walk(parts: &Value, out: &mut Shown) {
        for p in parts.as_array().into_iter().flatten() {
            if let Some(text) = p["content"].as_str() {
                out.text.push_str(text);
                out.text.push('\n');
            }
            if let Some(id) = p["custom_id"].as_str() {
                out.buttons.push(id.to_string());
            }
            walk(&p["components"], out);
        }
    }
    let mut out = Shown::default();
    walk(&msg.components, &mut out);
    out
}

/// Discord, the same one for every run of a case.
#[derive(Default)]
struct StandIn {
    /// Each message as it is now; its id is its place from [`FIRST`].
    messages: Mutex<Vec<Shown>>,
    /// The ids of the messages that were edited.
    edited: Mutex<Vec<u64>>,
    replies: Mutex<Vec<Shown>>,
    forms: Mutex<Vec<Form>>,
    /// The forms that correct a reminder.
    corrections: AtomicUsize,
}

impl StandIn {
    fn take(&self, msg: Shown) -> u64 {
        let mut messages = self.messages.lock().unwrap();
        messages.push(msg);
        FIRST + messages.len() as u64 - 1
    }
    fn change(&self, id: u64, msg: Shown) {
        self.messages.lock().unwrap()[(id - FIRST) as usize] = msg;
        self.edited.lock().unwrap().push(id);
    }
    fn reply(&self, msg: Shown) {
        self.replies.lock().unwrap().push(msg);
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.take(plain(msg));
        Ok(())
    }
    async fn send_note(&self, _: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        Ok(Some(self.take(plain(msg))))
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        self.take(laid(msg));
        Ok(())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        Ok(Some(self.take(laid(msg))))
    }
    async fn edit(&self, _: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        self.change(id, plain(msg));
        Ok(())
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.change(id, laid(msg));
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.reply(plain(msg));
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn ask_pin(&self, _: &InteractionRef, form: Form) -> Result<(), String> {
        self.forms.lock().unwrap().push(form);
        Ok(())
    }
    async fn ask_words(&self, _: &InteractionRef, _: WordsForm) -> Result<(), String> {
        self.corrections.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.reply(plain(msg));
        Ok(())
    }
    async fn followup_laid(&self, _: &InteractionRef, msg: Laid) -> Result<(), LaidError> {
        self.reply(laid(msg));
        Ok(())
    }
    async fn answer_deferred(&self, _: &InteractionRef, msg: Laid) -> Result<(), LaidError> {
        self.reply(laid(msg));
        Ok(())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// Runs with tokio's paused clock.
struct Wall(Timestamp, tokio::time::Instant);
impl Clock for Wall {
    fn now(&self) -> Timestamp {
        self.0 + SignedDuration::try_from(self.1.elapsed()).unwrap()
    }
}

/// makiba: the entries on its screen, and each answer it was asked to record.
#[derive(Default)]
struct StandInMakiba {
    entries: Mutex<Vec<Value>>,
    calls: Mutex<Vec<Call>>,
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

impl Source for StandInMakiba {
    fn read(&self) -> Result<String, Error> {
        let entries = self.entries.lock().unwrap().clone();
        let model = json!({"answers": {"entries": entries}, "merges": [], "hand_merges": []});
        Ok(json!({"interface": 3, "model": model}).to_string())
    }
}

impl Makiba for StandInMakiba {
    fn screen(&self) -> Result<String, Error> {
        self.read()
    }
    fn start(&self, call: &Call) -> std::io::Result<Box<dyn Running>> {
        self.calls.lock().unwrap().push(call.clone());
        Ok(Box::new(Taken))
    }
}

/// Entry `id`, with a question; with `by_pin` it lets something through.
fn entry(id: i64, by_pin: bool) -> Value {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let mut e = capture["model"]["answers"]["entries"][0].clone();
    e["id"] = json!(id);
    e["version"] = json!("v1");
    e["stop_line"] = if by_pin {
        json!("transfer")
    } else {
        Value::Null
    };
    e["lines"]["explain"] = json!(format!("makiba answer {id} explain"));
    for (key, words) in [
        ("question", "この設計で進めますか？"),
        ("if_yes", "作り始めます。"),
        ("if_no", "止まります。"),
    ] {
        e[key] = json!(words);
        e["plain"][key] = json!(words);
    }
    e
}

/// Takes new work, and counts what was handed over.
#[derive(Default)]
struct Bench(AtomicUsize);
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
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(NotStarted::Stopped)
    }
}

/// For the record of a kureha of before, which is not started through `kureha::bot::start`.
struct Idle;
impl Model for Idle {
    async fn ask(&self, _: &Arc<kureha::bot::Children>, _: String) -> Result<String, ModelError> {
        Err(ModelError::Failed("not used".into()))
    }
}

// ---- the rig

fn zone() -> TimeZone {
    TimeZone::fixed(tz::offset(9))
}

fn at(local: &str) -> Timestamp {
    zone().to_timestamp(local.parse().unwrap()).unwrap()
}

/// Lets `secs` of the paused clock pass; the blocking pool gets a real moment at each.
async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2))).await;
    }
}

/// One record, and what is the same over all runs on it.
struct World {
    dir: PathBuf,
    db: PathBuf,
    discord: Arc<StandIn>,
    makiba: Arc<StandInMakiba>,
    bench: Arc<Bench>,
}

fn fresh_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("put-back-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn config() -> Config {
    Config {
        person: PERSON,
        defer_after: Duration::from_secs(60),
        stop_limit: Duration::from_secs(5),
    }
}

/// `name` with `more` at its end.
fn beside(path: &Path, more: &str) -> PathBuf {
    PathBuf::from(format!("{}{more}", path.display()))
}

impl World {
    fn new(name: &str) -> World {
        let dir = fresh_dir(name);
        let db = dir.join("kureha.db");
        drop(store::open(&db).unwrap());
        World {
            dir,
            db,
            discord: Arc::default(),
            makiba: Arc::default(),
            bench: Arc::default(),
        }
    }

    /// A start of `kureha bot` on the record.
    fn start(&self) -> Run<StartedModel> {
        self.start_at(&self.db, "2026-12-26T10:00")
    }

    fn start_at(&self, db: &Path, now: &str) -> Run<StartedModel> {
        let isolated = ForBot::NoModel {
            why: Why::Unset,
            said: "made up".to_string(),
            person_key: None,
        };
        let bot = kureha::bot::start(
            isolated,
            |_| panic!("a start with no model made one"),
            config(),
            self.discord.clone(),
            db,
            Arc::new(Quiet),
            Arc::new(EventLog::open(db).unwrap()),
        )
        .unwrap();
        self.run(bot, db, now)
    }

    /// A run of a kureha from before this change: its buttons carry nothing.
    fn start_before(&self) -> Run<Idle> {
        let events = Arc::new(EventLog::open(&self.db).unwrap());
        let discord = self.discord.clone();
        let bot = Bot::with_events(config(), discord, Idle, Arc::new(Quiet), events);
        self.run(bot, &self.db, "2026-12-26T10:00")
    }

    fn run<M: Model>(&self, bot: Bot<StandIn, M>, db: &Path, now: &str) -> Run<M> {
        bot.set_clock(Arc::new(Wall(at(now), tokio::time::Instant::now())));
        bot.set_time_zone(zone());
        bot.set_protected_person_key(Some("/keys/person.key".into()));
        bot.set_answer_buttons(Some(self.makiba.clone()));
        bot.set_receiver(Some(self.bench.clone()));
        let run = Run {
            bot,
            db: db.to_path_buf(),
            discord: self.discord.clone(),
            makiba: self.makiba.clone(),
            loops: JoinSet::new(),
        };
        run.look_ups(30_000_000);
        run
    }

    /// Copies the record as it is now to `name`.
    fn copy(&self, name: &str) -> PathBuf {
        let to = self.dir.join(name);
        std::fs::copy(&self.db, &to).unwrap();
        to
    }

    /// The way back of `docs/release.md`, section 5: the record and its journal are moved aside, and
    /// the older one is copied to its place.
    fn put_back(&self, older: &Path) {
        std::fs::rename(&self.db, beside(&self.db, ".newer")).unwrap();
        let journal = beside(&self.db, "-journal");
        if journal.exists() {
            std::fs::rename(&journal, beside(&self.db, ".newer-journal")).unwrap();
        }
        std::fs::copy(older, &self.db).unwrap();
    }

    /// What was handed to makiba, to the receiver of new work, and how many forms were opened.
    fn acts(&self) -> (usize, usize, usize) {
        let corrections = self.discord.corrections.load(Ordering::SeqCst);
        (
            self.makiba.calls.lock().unwrap().len(),
            self.bench.0.load(Ordering::SeqCst),
            self.discord.forms.lock().unwrap().len() + corrections,
        )
    }
}

/// One run of the bot. Its loops end with it.
struct Run<M: Model> {
    bot: Bot<StandIn, M>,
    db: PathBuf,
    discord: Arc<StandIn>,
    makiba: Arc<StandInMakiba>,
    loops: JoinSet<()>,
}

impl<M: Model> Run<M> {
    /// Look-ups with a month of `month` millionths; their program is never there.
    fn look_ups(&self, month: i64) {
        let settings = Settings::On {
            command: vec!["/nowhere/desk".to_string()],
            limits: Limits {
                job_minutes: 20,
                job_cost_micros: 1_000_000,
                wait_hours: 24,
                month_cost_micros: month,
                currency: "USD".to_string(),
                stop_work_minutes: 30,
                stop_hours: 26,
            },
        };
        let caller = Caller::within(Arc::new(Quiet), Duration::from_secs(120));
        let jobs = Jobs::new(&self.db, settings, zone(), caller, Arc::new(Quiet)).unwrap();
        let jobs = jobs.with_clock(|| at("2026-12-26T10:00"));
        self.bot.set_look_ups(Arc::new(jobs));
    }

    /// The loops that send and draw cards.
    fn loops(&mut self) {
        let b = self.bot.clone();
        self.loops.spawn(async move { b.promise_loop().await });
        let b = self.bot.clone();
        self.loops.spawn(async move { b.request_loop().await });
        let b = self.bot.clone();
        self.loops.spawn(async move { b.look_up_loop().await });
    }

    async fn end(self) {
        drop(self);
        settle(2).await;
    }

    async fn say(&self, text: &str) {
        let said = Incoming::Message {
            channel: DM,
            guild: None,
            author: PERSON,
            text: text.into(),
        };
        self.bot.handle(said).await.unwrap();
        settle(4).await;
    }

    /// Presses the button `id` and gives what is answered.
    async fn press(&self, id: &str) -> Vec<Shown> {
        self.act(|interaction| Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction,
            custom_id: id.to_string(),
        })
        .await
    }

    async fn act(&self, ev: impl FnOnce(InteractionRef) -> Incoming) -> Vec<Shown> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::SeqCst);
        let before = self.discord.replies.lock().unwrap().len();
        let ev = ev(InteractionRef {
            id,
            token: format!("t{id}"),
        });
        self.bot.handle(ev).await.unwrap();
        settle(3).await;
        self.discord.replies.lock().unwrap()[before..].to_vec()
    }

    /// One read of makiba's screen with `entries` on it.
    async fn read(&self, entries: &[Value]) {
        *self.makiba.entries.lock().unwrap() = entries.to_vec();
        let mut conn = store::open(&self.db).unwrap();
        let read = self.bot.announce_pending(&self.makiba, &mut conn).await;
        read.unwrap();
        settle(3).await;
    }

    fn messages(&self) -> Vec<Shown> {
        self.discord.messages.lock().unwrap().clone()
    }

    /// The buttons whose id begins with `prefix`, those of the newest message last.
    fn buttons(&self, prefix: &str) -> Vec<String> {
        let all = self.messages().into_iter().flat_map(|m| m.buttons);
        all.filter(|id| id.starts_with(prefix)).collect()
    }

    fn button(&self, prefix: &str) -> String {
        let found = self.buttons(prefix).pop();
        found.unwrap_or_else(|| panic!("no {prefix}: {:#?}", self.messages()))
    }

    fn taken(&self, words: &str) -> usize {
        let all = self.messages();
        all.iter().filter(|m| m.text.contains(words)).count()
    }

    /// Asks plainly to be reminded, and gives the cancel button of the receipt.
    async fn remembered(&self, text: &str) -> String {
        let before = self.messages().len();
        self.say(text).await;
        // Receipts of others may come in the same moment, once an older record was put back.
        let (_, about) = text.split_once("に、").unwrap();
        let about = format!("> {}\n", about.strip_suffix("のこと言って").unwrap());
        let sent = self.messages().split_off(before);
        let own: Vec<_> = sent.iter().filter(|m| m.text.contains(&about)).collect();
        assert_eq!(own.len(), 1, "{sent:#?}");
        assert!(own[0].buttons[0].starts_with(CANCEL), "{sent:#?}");
        own[0].buttons[0].clone()
    }

    fn conn(&self) -> Connection {
        store::open(&self.db).unwrap()
    }

    /// Every row of every table but the event log.
    fn tables(&self) -> BTreeMap<String, Vec<String>> {
        let conn = self.conn();
        let names: Vec<String> = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table'
                 AND name NOT IN ('event', 'sqlite_sequence')",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let rows = |table: &String| {
            let mut stmt = conn.prepare(&format!("SELECT * FROM {table}")).unwrap();
            let n = stmt.column_count();
            let rows = stmt.query_map([], |r| {
                let cells = (0..n).map(|i| r.get::<_, types::Value>(i));
                let cells: rusqlite::Result<Vec<_>> = cells.collect();
                Ok(format!("{:?}", cells?))
            });
            rows.unwrap().map(Result::unwrap).collect::<Vec<_>>()
        };
        names.iter().map(|t| (t.clone(), rows(t))).collect()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

fn said(replies: &[Shown]) -> Vec<&str> {
    replies.iter().map(|r| r.text.trim()).collect()
}

/// What the bot added to the id of a button it sent, from a reminder's: its name is 32 hex digits.
fn added(cancel: &str) -> String {
    cancel[CANCEL.len() + 32..].to_string()
}

// ---- the rows the buttons name

/// A mail, its open matter and a draft to its sender with `body`; the numbers of the last two.
fn drafted(c: &Connection, n: u32, body: &str) -> (i64, i64) {
    let detail = json!({"thread": format!("t{n}"), "from": "ann@example.com", "subject": "Lunch",
                        "date": "2026-12-26T00:00:00Z"});
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', 'Lunch on Friday?', ?2, '2026-12-26T00:00:00Z')",
        params![format!("<m{n}@example.com>"), detail.to_string()],
    )
    .unwrap();
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', 'Lunch', ?1, 'open', 'ai', '2026-12-26T00:00:00Z')",
        [c.last_insert_rowid()],
    )
    .unwrap();
    let matter = c.last_insert_rowid();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, '[\"ann@example.com\"]', 'v1', '2026-12-26T00:10:00Z')",
        params![matter, body],
    )
    .unwrap();
    (matter, c.last_insert_rowid())
}

/// The row an approval of `draft` is held to, and the event that names it; the event's number.
fn shown_row(c: &Connection, draft: i64, body: &str, kind: &str, named: i64) -> i64 {
    c.execute(
        "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, source_version, at)
         VALUES (1, ?1, ?2, ?3, '[\"ann@example.com\"]', 'v1', '2026-12-26T00:20:00Z')",
        params![draft, kind, body],
    )
    .unwrap();
    let detail = json!({"shown": c.last_insert_rowid()}).to_string();
    let (now, event) = (at("2026-12-26T09:20"), format!("approval_{kind}"));
    store::append(c, now, &event, &named.to_string(), &detail).unwrap();
    c.last_insert_rowid()
}

/// The person's live approval of a new draft with `body`; its number.
fn approved(c: &Connection, n: u32, body: &str) -> i64 {
    let (_, draft) = drafted(c, n, body);
    c.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
         VALUES (1, ?1, ?2, '[\"ann@example.com\"]', 'v1', 'discord_button',
                 '2026-12-26T00:20:00Z')",
        params![draft, body],
    )
    .unwrap();
    let approval = c.last_insert_rowid();
    shown_row(c, draft, body, "bound", approval);
    assert!(kureha::bot::approval::live(c, approval).unwrap());
    approval
}

/// The drafted decision `decision`, waiting on its card.
fn decided(c: &Connection, name: &str) -> i64 {
    c.execute(
        "INSERT INTO decision
             (account, title, what, why, words, decided_on, drafted_by, state, made_at, name, channel,
              form, drawn, adrift, owed)
         VALUES (1, 'ごみ出しの日', '火曜の朝に出す', '', '[]', '2026-12-26', 'kureha/ai', 'draft',
                 '2026-12-26T00:00:00Z', ?1, ?2, 'laid', 'draft', 0, '')",
        params![name, DM as i64],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// A look-up that waits on its card, which the loop sends; a run with no model makes no new one.
fn look_up(c: &Connection) {
    c.execute(
        "INSERT INTO job (account, key, request, state, made_at, minutes, cost_limit_micros,
             currency, wait_hours, stop_work_minutes, stop_hours, desk, folder, command, taken,
             worked_seconds, cost_micros, cost_final, asked_no)
         VALUES (1, 'k', '灯台の高さは何で測るか', 'offered', '2026-12-26T00:00:00Z', 20, 1000000,
             'USD', 24, 30, 26, 'd', '/f', '[\"/nowhere/desk\"]', 0, 0, 0, 0, 0)",
        [],
    )
    .unwrap();
    c.execute(
        "INSERT INTO job_card (job_id, account, name, channel, form)
         VALUES (?1, 1, '0123456789abcdef0123456789abcdef', ?2, 'laid')",
        params![c.last_insert_rowid(), DM as i64],
    )
    .unwrap();
}

/// A look-up whose text was handed over, and that has not ended; the loop sends its card too.
fn look_up_under_way(c: &Connection) {
    c.execute(
        "INSERT INTO job (account, key, request, state, made_at, minutes, cost_limit_micros,
             currency, wait_hours, stop_work_minutes, stop_hours, desk, folder, command, called_at,
             wait_from, taken, worked_seconds, cost_micros, cost_final, asked_no)
         VALUES (1, 'k2', '潮の満ち引きは何で決まるか', 'open', '2026-12-26T00:00:00Z', 20, 1000000,
             'USD', 24, 30, 26, 'd', '/f', '[\"/nowhere/desk\"]', '2026-12-26T00:00:00Z',
             '2026-12-26T00:00:00Z', 1, 0, 0, 0, 1)",
        [],
    )
    .unwrap();
    c.execute(
        "INSERT INTO job_card (job_id, account, name, channel, form)
         VALUES (?1, 1, 'fedcba9876543210fedcba9876543210', ?2, 'laid')",
        params![c.last_insert_rowid(), DM as i64],
    )
    .unwrap();
}

/// Reminders called `name` in the state `state`; one that was deleted can be taken back by its name.
fn reminder(c: &Connection, name: &str, state: &str) {
    c.execute(
        "INSERT INTO reminder (account, name, body, state, choices, due_at, late, made_at)
         VALUES (1, ?1, ?1, ?2, '', '2026-12-26T00:30:00Z', 0, '2026-12-26T00:00:00Z')",
        params![name, state],
    )
    .unwrap();
    if state == "deleted" {
        c.execute(
            "INSERT INTO reminder_deleted (reminder_id, account, name, was, until)
             VALUES (?1, 1, ?2, 'told', '2026-12-27T00:30:00Z')",
            params![c.last_insert_rowid(), name],
        )
        .unwrap();
    }
}

/// A button of every kind, and the table its press writes in where it is still good; for some that is
/// none.
struct Button {
    what: &'static str,
    id: String,
    writes: Option<&'static str>,
}

/// Has the bot send what it sends without a model, writes the rows of the rest, and gives a button of
/// every kind there is but stop.
async fn every_kind<M: Model>(run: &mut Run<M>) -> Vec<Button> {
    look_up(&run.conn());
    look_up_under_way(&run.conn());
    run.loops();
    let cancel = run.remembered(TODAY).await;
    let more = added(&cancel);
    run.say(CHOICE).await;
    run.say("Bench: 棚を直す").await;
    run.say("Bench: 机をふく").await;
    let conn = run.conn();
    pin::set_with(&conn, &Typed::new("482913"), 1000, Timestamp::now()).unwrap();
    run.read(&[entry(7, false), entry(8, false), entry(9, true)])
        .await;

    let sent = |id: &str| -> String { run.button(id) };
    let own = |id: String| format!("{id}{more}");
    let send = approved(&conn, 1, "Friday works for me.");
    let anyway = approved(&conn, 2, "Thanks, see you then.");
    let waiting = approved(&conn, 3, "Yes, gladly.");
    let gate::Submitted::Queued { number, .. } =
        gate::submit(&conn, waiting, at("2026-12-26T10:00")).unwrap()
    else {
        panic!("not numbered");
    };
    let body = "See you at noon.";
    let (_, draft) = drafted(&conn, 4, body);
    let offer = shown_row(&conn, draft, body, "offered", draft);
    let (matter, _) = drafted(&conn, 5, "No reply.");
    let keep = decided(&conn, "aaaa.bbbb");
    let dropped = decided(&conn, "cccc.dddd");
    let old = decided(&conn, "eeee.ffff");
    conn.execute(
        "UPDATE decision SET state = 'confirmed', confirmed_at = made_at, drawn = 'confirmed'
         WHERE id = ?1",
        [old],
    )
    .unwrap();
    let swap = decided(&conn, "gggg.hhhh");
    conn.execute(
        "INSERT INTO decision_replace (new_id, account, old_id) VALUES (?1, 1, ?2)",
        params![swap, old],
    )
    .unwrap();
    let yes = run.buttons("kureha:answer:yes:");
    let no = run.buttons("kureha:answer:no:");
    assert_eq!((yes.len(), no.len()), (2, 2), "{:#?}", run.messages());
    // Told ones come first in the list, so its first buttons are theirs.
    reminder(&conn, "told-a", "told");
    reminder(&conn, "told-b", "told");
    reminder(&conn, "deleted-c", "deleted");
    for n in 0..4 {
        reminder(&conn, &format!("told-{n}"), "told");
    }
    // One that a put-back cut off from its button (kureha#493): the list names it, behind its first page.
    reminder(&conn, "again-deleted-d", "deleted");
    // One that an answer in words marked done (kureha#382), which can be taken back by the answer's name.
    reminder(&conn, "done-e", "done");
    conn.execute(
        "INSERT INTO reminder_answer (reminder_id, account, name, was, due_at, late, until)
         VALUES (?1, 1, 'answer-e', 'told', '2026-12-26T00:30:00Z', 0, '2026-12-27T00:30:00Z')",
        [conn.last_insert_rowid()],
    )
    .unwrap();
    run.say("お知らせ").await;
    let of_list = |what: &str| run.buttons(&format!("kureha:remind:list:{what}:"));

    let kinds = [
        ("send", own(format!("kureha:send:{send}")), Some("send")),
        (
            "send anyway",
            own(format!("kureha:send-anyway:{anyway}:1")),
            None,
        ),
        (
            "cancel a send",
            own(format!("kureha:send-cancel:{number}")),
            Some("send"),
        ),
        (
            "approve",
            own(format!("kureha:approve:{draft}:{offer}")),
            Some("approval"),
        ),
        (
            "no reply needed",
            own(format!("kureha:no-reply:{matter}")),
            Some("matter"),
        ),
        ("put off 1 h", sent("kureha:later:1h:"), Some("promise")),
        ("put off 9:00", sent("kureha:later:9am:"), Some("promise")),
        ("useful", own("kureha:notice:useful:1".into()), None),
        ("not needed", own("kureha:notice:unneeded:1".into()), None),
        ("yes", yes[0].clone(), Some("person_action")),
        ("no", no[1].clone(), Some("person_action")),
        ("yes with the PIN", sent("kureha:answer-pin:yes:"), None),
        ("no with the PIN", sent("kureha:answer-pin:no:"), None),
        ("explain", sent("kureha:explain:"), Some("person_action")),
        ("take new work", sent("kureha:request:take:1:"), None),
        ("no new work", sent("kureha:request:no:2:"), Some("request")),
        (
            "keep a decision",
            own(format!("kureha:decision:keep:{keep}:aaaa.bbbb")),
            Some("decision"),
        ),
        (
            "drop a decision",
            own(format!("kureha:decision:drop:{dropped}:cccc.dddd")),
            Some("decision"),
        ),
        (
            "replace a decision",
            own(format!("kureha:decision:swap:{swap}:gggg.hhhh")),
            Some("decision_replace"),
        ),
        ("take a look-up", sent("kureha:lookup:take:"), None),
        ("no look-up", sent("kureha:lookup:no:"), Some("job")),
        (
            "cancel a look-up",
            sent("kureha:lookup:cancel:"),
            Some("job"),
        ),
        ("cancel a reminder", cancel, Some("reminder")),
        (
            "take a time",
            sent("kureha:remind:take:0:"),
            Some("reminder"),
        ),
        ("no reminder", sent("kureha:remind:no:"), None),
        (
            "done in the list",
            of_list("done")[0].clone(),
            Some("reminder"),
        ),
        (
            "delete in the list",
            of_list("delete")[1].clone(),
            Some("reminder"),
        ),
        ("correct in the list", of_list("fix")[2].clone(), None),
        ("turn the list", of_list("page")[0].clone(), None),
        (
            "take a deletion back",
            own("kureha:remind:back:deleted-c".into()),
            Some("reminder"),
        ),
        (
            "take a deletion back from the list",
            own("kureha:remind:list:back:0:again-deleted-d".into()),
            Some("reminder"),
        ),
        (
            "take an answer back",
            own("kureha:remind:undo:answer-e".into()),
            Some("reminder"),
        ),
        ("open the page", own("kureha:approval-page".into()), None),
    ];
    kinds
        .into_iter()
        .map(|(what, id, writes)| Button { what, id, writes })
        .collect()
}

/// Every button still does what it is for: what the refusals are held against.
async fn all_work<M: Model>(run: &Run<M>, buttons: &[Button]) {
    for b in buttons {
        let before = run.tables();
        let replies = run.press(&b.id).await;
        assert!(!said(&replies).contains(&OLD), "{}: {replies:#?}", b.what);
        if let Some(table) = b.writes {
            let now = run.tables();
            assert_ne!(before[table], now[table], "{}: {replies:#?}", b.what);
        }
    }
    let forms = run.discord.forms.lock().unwrap().len();
    assert_eq!(forms, 2, "the two answers with the PIN open a form");
    let corrections = run.discord.corrections.load(Ordering::SeqCst);
    assert_eq!(corrections, 1, "the one that corrects opens one too");
}

/// Every button is refused with the words, and nothing else comes of it.
async fn all_refused<M: Model>(world: &World, run: &Run<M>, buttons: &[Button]) {
    let mut acted = Vec::new();
    for b in buttons {
        let (before, acts) = (run.tables(), world.acts());
        let sent = run.messages();
        let replies = run.press(&b.id).await;
        let still = before == run.tables() && acts == world.acts() && sent == run.messages();
        if said(&replies) != [OLD] || !still {
            acted.push((b.what, said(&replies).join(" / ")));
        }
    }
    assert!(acted.is_empty(), "not refused: {acted:#?}");
}

// ---- 1. every kind, and every way a record comes back

/// The buttons of a run, pressed in the next one, and then once more with the record of before those
/// presses put back by `back`.
async fn copied_while_stopped(name: &str, back: impl FnOnce(&World, &Path) -> PathBuf) {
    let world = World::new(name);
    let mut run = world.start();
    let buttons = every_kind(&mut run).await;
    run.end().await;
    let older = world.copy("older.db");
    let run = world.start();
    all_work(&run, &buttons).await;
    run.end().await;
    let db = back(&world, &older);
    let run = world.start_at(&db, "2026-12-26T10:00");
    all_refused(&world, &run, &buttons).await;
}

#[tokio::test(start_paused = true)]
async fn every_button_is_refused_after_the_documented_way_back() {
    copied_while_stopped("documented", |world, older| {
        std::fs::write(beside(&world.db, "-journal"), "").unwrap();
        world.put_back(older);
        world.db.clone()
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn every_button_is_refused_after_the_record_was_written_over() {
    copied_while_stopped("over", |world, older| {
        std::fs::copy(older, &world.db).unwrap();
        world.db.clone()
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn every_button_is_refused_when_the_start_names_the_record_by_a_link() {
    copied_while_stopped("link", |world, older| {
        std::fs::copy(older, &world.db).unwrap();
        let link = fresh_dir("link-elsewhere").join("other.db");
        std::os::unix::fs::symlink(&world.db, &link).unwrap();
        link
    })
    .await;
}

/// The copy the bot makes itself is of the very run whose buttons are pressed.
#[tokio::test(start_paused = true)]
async fn every_button_is_refused_after_a_daily_copy_was_written_over_the_record() {
    let world = World::new("daily");
    let mut run = world.start();
    let buttons = every_kind(&mut run).await;
    run.loops.shutdown().await;
    settle(2).await;
    let events = Arc::new(EventLog::open(&world.db).unwrap());
    let every = Duration::from_secs(100_000);
    run.loops
        .spawn(backup::daily_loop(world.db.clone(), events, every));
    let daily = || {
        let files = std::fs::read_dir(&world.dir).unwrap();
        let mut files = files.map(|f| f.unwrap().path());
        files.find(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            name.starts_with("kureha.db.daily.") && !name.ends_with(".tmp")
        })
    };
    let mut copy = None;
    for _ in 0..600 {
        copy = daily();
        if copy.is_some() {
            break;
        }
        settle(1).await;
    }
    let copy = copy.expect("watchdog: no daily copy was made");
    all_work(&run, &buttons).await;
    run.end().await;
    std::fs::copy(copy, &world.db).unwrap();
    all_refused(&world, &world.start(), &buttons).await;
}

/// What nothing tells apart by itself: a copy made while kureha ran. The mark is deleted before the
/// start, as `docs/release.md` asks.
#[tokio::test(start_paused = true)]
async fn every_button_is_refused_once_the_mark_was_deleted() {
    let world = World::new("mark");
    let mut run = world.start();
    let buttons = every_kind(&mut run).await;
    run.loops.shutdown().await;
    settle(2).await;
    let older = world.copy("older.db");
    all_work(&run, &buttons).await;
    run.end().await;
    std::fs::copy(older, &world.db).unwrap();
    let _ = std::fs::remove_file(beside(&world.db, ".mark"));
    all_refused(&world, &world.start(), &buttons).await;
}

// ---- 2. the update

#[tokio::test(start_paused = true)]
async fn every_button_of_a_kureha_from_before_is_refused_at_the_first_start() {
    let world = World::new("update");
    let mut run = world.start_before();
    let buttons = every_kind(&mut run).await;
    run.end().await;
    all_refused(&world, &world.start(), &buttons).await;
}

// ---- 3. a send

#[tokio::test(start_paused = true)]
async fn a_send_that_was_pressed_is_not_numbered_again() {
    let world = World::new("send");
    let run = world.start();
    approved(&run.conn(), 1, "Friday works for me.");
    run.end().await;
    let older = world.copy("older.db");
    let mut run = world.start();
    run.loops.spawn(gate::run(run.bot.clone()));
    settle(5).await;
    let send = run.button("kureha:send:");
    run.press(&send).await;
    assert_eq!(run.count("SELECT count(*) FROM send"), 1);
    run.end().await;
    world.put_back(&older);
    let run = world.start();
    let replies = run.press(&send).await;
    assert_eq!(said(&replies), [OLD]);
    assert_eq!(run.count("SELECT count(*) FROM send"), 0);
}

// ---- 4. the same number again

#[tokio::test(start_paused = true)]
async fn a_number_given_out_again_is_only_numbered_by_its_own_button() {
    let world = World::new("again");
    world.start().end().await;
    let older = world.copy("older.db");
    let offered = async |n: u32, body: &str| {
        let mut run = world.start();
        run.say(RESUME).await;
        assert_eq!(approved(&run.conn(), n, body), 1);
        run.loops.spawn(gate::run(run.bot.clone()));
        settle(5).await;
        let button = run.button("kureha:send:1");
        (run, button)
    };
    let (run, first) = offered(1, "Friday works for me.").await;
    run.end().await;
    world.put_back(&older);
    let (run, second) = offered(2, "Another draft.").await;
    let replies = run.press(&first).await;
    assert_eq!(said(&replies), [OLD]);
    assert_eq!(run.count("SELECT count(*) FROM send"), 0);
    run.press(&second).await;
    assert_eq!(run.count("SELECT count(*) FROM send"), 1);
}

// ---- 5. a record that went on

#[tokio::test(start_paused = true)]
async fn an_older_record_that_grew_and_the_newer_one_put_back_after_it_are_both_seen() {
    let world = World::new("grown");
    let mut run = world.start();
    run.loops();
    let first = run.remembered(TODAY).await;
    let older = world.copy("older.db");
    run.remembered(LATER).await;
    run.end().await;
    world.put_back(&older);
    {
        let conn = store::open(&world.db).unwrap();
        for n in 0..200 {
            let now = at("2026-12-26T10:00");
            store::append(&conn, now, "made_up", &n.to_string(), "").unwrap();
        }
    }
    let mut run = world.start();
    assert_eq!(said(&run.press(&first).await), [OLD], "the older one");
    run.say(RESUME).await;
    run.loops();
    let second = run.remembered(THIRD).await;
    run.end().await;
    // The newer one comes back as the very file it was.
    std::fs::rename(beside(&world.db, ".newer"), &world.db).unwrap();
    let run = world.start();
    for button in [&first, &second] {
        assert_eq!(said(&run.press(button).await), [OLD], "the newer one");
    }
    let waiting = "SELECT count(*) FROM reminder WHERE state = 'waiting'";
    assert_eq!(run.count(waiting), 2);
}

// ---- 6. a card from before that is drawn again

#[tokio::test(start_paused = true)]
async fn a_card_from_before_that_is_drawn_again_gets_no_working_button() {
    let world = World::new("drawn");
    let mut run = world.start();
    look_up(&run.conn());
    run.loops();
    settle(3).await;
    run.read(&[entry(7, false)]).await;
    run.end().await;
    let older = world.copy("older.db");
    let run = world.start();
    run.end().await;
    world.put_back(&older);
    world.discord.edited.lock().unwrap().clear();

    let mut run = world.start();
    run.say(RESUME).await;
    // With no room in the month the card is drawn without its first button.
    run.look_ups(1);
    run.loops();
    settle(5).await;
    // With the answer buttons off and on again the DM loses them and gets them back.
    run.bot.set_answer_buttons(None);
    run.read(&[entry(7, false)]).await;
    assert_eq!(run.buttons("kureha:answer:"), Vec::<String>::new());
    run.bot.set_answer_buttons(Some(world.makiba.clone()));
    run.read(&[entry(7, false)]).await;
    let mut edited = world.discord.edited.lock().unwrap().clone();
    edited.sort_unstable();
    edited.dedup();
    assert_eq!(edited.len(), 2, "both were drawn again");
    assert_eq!(run.buttons("kureha:lookup:take:"), Vec::<String>::new());
    run.loops.shutdown().await;
    settle(2).await;

    let before = run.tables();
    for prefix in ["kureha:lookup:no:", "kureha:answer:yes:"] {
        let replies = run.press(&run.button(prefix)).await;
        assert_eq!(said(&replies), [OLD], "{prefix}");
    }
    assert_eq!(before, run.tables());
    assert_eq!(world.acts(), (0, 0, 0));
}

// ---- 7. as before

#[tokio::test(start_paused = true)]
async fn after_an_ordinary_restart_every_button_works_as_before() {
    let world = World::new("restart");
    let conn = store::open(&world.db).unwrap();
    pin::set_with(&conn, &Typed::new("482913"), 1000, Timestamp::now()).unwrap();
    let mut run = world.start();
    run.say(RESUME).await;
    run.loops();
    let first = run.remembered(TODAY).await;
    let second = run.remembered(LATER).await;
    let third = run.remembered(THIRD).await;
    run.read(&[entry(7, false), entry(9, true)]).await;
    run.press(&run.button("kureha:answer-pin:yes:")).await;
    let form = world.discord.forms.lock().unwrap()[0].custom_id.clone();
    run.end().await;
    let older = world.copy("older.db");

    let waiting = "SELECT count(*) FROM reminder WHERE state = 'waiting'";
    let run = world.start();
    let replies = run.press(&first).await;
    assert!(!said(&replies).contains(&OLD), "{replies:#?}");
    assert_eq!(run.count(waiting), 2);
    run.end().await;
    // A second restart, on a card that is drawn again there.
    let run = world.start();
    run.bot.set_answer_buttons(None);
    run.read(&[entry(7, false), entry(9, true)]).await;
    run.bot.set_answer_buttons(Some(world.makiba.clone()));
    run.read(&[entry(7, false), entry(9, true)]).await;
    run.press(&run.button("kureha:answer:yes:")).await;
    assert_eq!(world.makiba.calls.lock().unwrap().len(), 1);
    run.press(&second).await;
    assert_eq!(run.count(waiting), 1);
    // No receipt went twice.
    assert_eq!(run.taken(RECEIPT), 3);
    run.end().await;

    world.put_back(&older);
    let mut run = world.start();
    assert_eq!(said(&run.press(&third).await), [OLD]);
    assert_eq!(run.count(waiting), 3);
    let submit = |interaction| Incoming::Form {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction,
        custom_id: form.clone(),
        typed: Typed::new("482913"),
    };
    let replies = run.act(submit).await;
    assert_eq!(replies.len(), 1, "{replies:#?}");
    assert!(!said(&replies).contains(&OLD), "{replies:#?}");
    assert_eq!(world.makiba.calls.lock().unwrap().len(), 1);
    run.say(RESUME).await;
    run.loops();
    let new = run.remembered("21:00に、宿題のこと言って").await;
    run.end().await;
    let run = world.start();
    let before = run.count(waiting);
    run.press(&new).await;
    assert_eq!(run.count(waiting), before - 1);
    // The button of a "working" note of long ago.
    let replies = run.press(STOP_ID).await;
    assert!(!said(&replies).contains(&OLD), "{replies:#?}");
    assert!(!run.bot.children().is_open());
}

// ---- 8. the reminders that wait

/// Three that wait, one of them by a card's time, and a card.
async fn reminders<M: Model>(run: &mut Run<M>) -> Vec<String> {
    run.loops();
    run.remembered(TODAY).await;
    run.remembered(LATER).await;
    run.say(CHOICE).await;
    run.press(&run.button("kureha:remind:take:0:")).await;
    run.say("夕方に、本のこと言って").await;
    let mut all = run.buttons(CANCEL);
    assert_eq!(all.len(), 3, "{:#?}", run.messages());
    all.push(run.button("kureha:remind:take:0:"));
    all
}

/// The next start refuses `old`, sends each its DM once more, and never again.
async fn reminders_come_again(world: &World, old: &[String]) -> Vec<String> {
    let mut run = world.start();
    let states = "SELECT count(*) FROM reminder WHERE state IN ('waiting', 'asked')";
    assert_eq!(run.count(states), 4);
    for button in old {
        assert_eq!(said(&run.press(button).await), [OLD], "{button}");
    }
    assert_eq!(run.count(states), 4);
    run.say(RESUME).await;
    let (receipts, cards) = (run.taken(RECEIPT), run.taken(CARD));
    let there = run.buttons(CANCEL).len();
    run.loops();
    settle(130).await;
    run.end().await;
    let mut run = world.start();
    run.loops();
    settle(130).await;
    assert_eq!(run.taken(RECEIPT), receipts + 3, "each once more");
    assert_eq!(run.taken(CARD), cards + 1, "the card once more");
    let mut new = run.buttons(CANCEL).split_off(there);
    new.push(run.button("kureha:remind:take:0:"));
    run.end().await;
    new
}

#[tokio::test(start_paused = true)]
async fn a_reminder_that_waits_comes_once_more_with_a_button_that_works() {
    let world = World::new("reminders");
    let mut run = world.start_before();
    let old = reminders(&mut run).await;
    run.end().await;
    // The update.
    let new = reminders_come_again(&world, &old).await;
    let older = world.copy("older.db");
    world.start().end().await;
    world.put_back(&older);
    let newest = reminders_come_again(&world, &new).await;
    let run = world.start();
    let cancelled = "SELECT count(*) FROM reminder WHERE state = 'cancelled'";
    for (n, button) in newest[..3].iter().enumerate() {
        run.press(button).await;
        assert_eq!(run.count(cancelled), n as i64 + 1);
    }
    run.press(&newest[3]).await;
    let waiting = "SELECT count(*) FROM reminder WHERE state = 'waiting'";
    assert_eq!(run.count(waiting), 1);
}

// ---- 9. another place and back

#[tokio::test(start_paused = true)]
async fn a_record_used_in_another_place_and_moved_back_is_seen() {
    let mut world = World::new("moved");
    world.start().end().await;
    let first = world.db.clone();
    let there = fresh_dir("moved-there").join("kureha.db");
    std::fs::rename(&first, &there).unwrap();
    world.db = there.clone();
    let mut run = world.start();
    run.say(RESUME).await;
    run.loops();
    let button = run.remembered(TODAY).await;
    run.loops.shutdown().await;
    settle(2).await;
    // The daily copy, as the bot makes it.
    let daily = backup::daily(&there, at("2026-12-26T10:00"), &zone());
    let copy = daily.unwrap().expect("a copy");
    let replies = run.press(&button).await;
    assert!(!said(&replies).contains(&OLD), "{replies:#?}");
    let waiting = "SELECT count(*) FROM reminder WHERE state = 'waiting'";
    assert_eq!(run.count(waiting), 0);
    run.end().await;
    std::fs::copy(copy, &there).unwrap();
    std::fs::rename(&there, &first).unwrap();
    world.db = first;
    let run = world.start();
    assert_eq!(said(&run.press(&button).await), [OLD]);
    assert_eq!(run.count(waiting), 1);
}
