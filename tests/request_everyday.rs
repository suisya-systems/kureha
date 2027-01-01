//! kureha#377: everyday words in the DM bring the card of a request to makiba. In the one call that
//! answers the message the model may end its answer with `<word> request {}`. That line says only that a
//! card is to be shown: its text is the person's own message, and only a press on it hands that over.
//!
//! Driven through `Bot::handle`, `Bot::request_loop`, `Bot::promise_loop` and the record, with a Discord
//! stand-in and a stand-in model that finds the word in its prompt. makiba is a `/bin/sh` script made
//! here. No network; every text is made up. The wall clock starts on Saturday 2026-12-26 at 10:00 in the
//! person's zone (UTC+9).

use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::bot::request;
use kureha::bot::to_makiba::ToMakiba;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::VecDeque;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

#[path = "common/note.rs"]
mod note;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const TEN: &str = "2026-12-26T10:00";

const ASK: &str = "READMEの導入を半分に短くしてほしい";
/// The program reads a reminder in this one and hands it to the model too.
const BOTH: &str = "明日9:00の会議の場所を教えて";
/// Of this one it makes a card, and asks no model.
const ANOTHER: &str = "金曜に、振り込みのこと言って";
const SUNDAY: &str = r#"{"at":["2026-12-27T17:00"],"what":"振り込み"}"#;

const TAKE: &str = "この内容で頼む";
const NO: &str = "やめる";
const OPEN: &str = "🟡 まだ渡していません";
const REMINDER: &str = "確かめてください ・ お知らせ";
const NOT_YET: &str = "⚪ お知らせは、まだ覚えていません。";
const NO_CARD: &str = "⚪ 頼みごとのカードは、まだありません。何も渡していません。カードを出すには、「makiba：」に続けて、頼みたいことを書いてください。";
const FENCE: &str = "「```」が入っていると、そのままの形で見せられません。";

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
                let word = |k: &str| p[k].as_str().unwrap_or_default().to_string();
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

#[derive(Default)]
struct StandIn {
    /// Every message Discord took, as it is now, in order; its id is its place from 1.
    messages: Mutex<Vec<Shown>>,
    /// Sends with these words fail.
    refuses: Mutex<Option<&'static str>>,
    /// The next send with these words waits for `release`.
    hold: Mutex<Option<&'static str>>,
    release: Notify,
}

impl StandIn {
    async fn take(&self, channel: u64, msg: Shown) -> Result<Option<u64>, String> {
        assert_eq!(channel, DM);
        if self
            .refuses
            .lock()
            .unwrap()
            .is_some_and(|w| msg.text.contains(w))
        {
            return Err("made up".to_string());
        }
        let held = self
            .hold
            .lock()
            .unwrap()
            .take_if(|w| msg.text.contains(*w))
            .is_some();
        if held {
            self.release.notified().await;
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
        self.take(channel, plain(msg)).await.map(|_| ())
    }
    async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        self.take(channel, plain(msg)).await
    }
    async fn edit(&self, _: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        self.change(id, plain(msg));
        Ok(())
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(|_| ())
    }
    async fn send_laid_note(&self, channel: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let taken = self.take(channel, shown(&msg.components)).await;
        taken.map_err(LaidError::Failed)
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.change(id, shown(&msg.components));
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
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

type Act = Box<dyn FnOnce() + Send>;

/// Keeps every prompt; answers with the next of `answers`, in which `{W}` is the word of the call.
#[derive(Default)]
struct Script {
    prompts: Mutex<Vec<String>>,
    answers: Mutex<VecDeque<String>>,
    /// Done during the next call.
    during: Mutex<Option<Act>>,
}

struct Talks(Arc<Script>);

/// The word of the call, wherever the prompt has it.
fn word(prompt: &str) -> Option<String> {
    prompt.match_indices("mark-").find_map(|(at, head)| {
        let word = prompt.get(at..at + head.len() + 12)?;
        let digits = &word[head.len()..];
        let hex = digits.bytes().all(|b| b.is_ascii_hexdigit());
        hex.then(|| word.to_string())
    })
}

impl Model for Talks {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        let word = word(&prompt).unwrap_or_else(|| "no-word".to_string());
        self.0.prompts.lock().unwrap().push(prompt);
        if let Some(act) = self.0.during.lock().unwrap().take() {
            act();
        }
        let answer = self.0.answers.lock().unwrap().pop_front();
        let answer = answer.unwrap_or_else(|| "an answer".to_string());
        Ok(answer.replace("{W}", &word))
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

/// The wall clock: runs with tokio's, until it is made to stand still.
struct Wall(Mutex<(Timestamp, Option<tokio::time::Instant>)>);

impl Wall {
    fn set(&self, local: &str) {
        *self.0.lock().unwrap() = (at(local), Some(tokio::time::Instant::now()));
    }
    fn stands(&self, local: &str) {
        *self.0.lock().unwrap() = (at(local), None);
    }
}

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        let (base, start) = *self.0.lock().unwrap();
        let run = start.map_or(Duration::ZERO, |s| s.elapsed());
        base.checked_add(SignedDuration::try_from(run).unwrap())
            .unwrap()
    }
}

// ---- the rig

fn zone() -> TimeZone {
    TimeZone::fixed(tz::offset(9))
}

fn at(local: &str) -> Timestamp {
    zone().to_timestamp(local.parse().unwrap()).unwrap()
}

/// Who takes the requests: a makiba that keeps what it is handed in `dir`, one file each, and says that
/// it holds it.
fn makiba(dir: &Path, log: Arc<Lines>) -> ToMakiba {
    let path = dir.join("makiba");
    let script = format!(
        "#!/bin/sh\ncat > '{}/got-'\"$3\"\necho \"{{\\\"at\\\":\\\"x\\\",\\\"key\\\":\\\"$3\\\",\\\"new\\\":true}}\"\n",
        dir.display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (key, deadline) = ("/k/person.key".into(), Duration::from_secs(30));
    ToMakiba::with(vec![path.into()], key, 10, deadline, log)
}

struct Rig {
    dir: PathBuf,
    path: PathBuf,
    discord: Arc<StandIn>,
    model: Arc<Script>,
    log: Arc<Lines>,
    wall: Arc<Wall>,
    bot: Bot<StandIn, Talks>,
    tasks: [JoinHandle<()>; 2],
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.tasks.iter().for_each(JoinHandle::abort);
    }
}

/// With requests on.
fn rig(name: &str) -> Rig {
    let r = bare(name);
    let makiba = makiba(&r.dir, r.log.clone());
    r.bot.set_receiver(Some(Arc::new(makiba)));
    r
}

/// With nobody who takes a request.
fn bare(name: &str) -> Rig {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("request-everyday-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    let discord = Arc::new(StandIn::default());
    let model = Arc::new(Script::default());
    let log = Arc::new(Lines::default());
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(300),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let talks = Talks(model.clone());
    let bot = Bot::with_events(config, discord.clone(), talks, log.clone(), events);
    let start = tokio::time::Instant::now();
    let wall = Arc::new(Wall(Mutex::new((at(TEN), Some(start)))));
    bot.set_clock(wall.clone());
    bot.set_time_zone(zone());
    let (cards, reminders) = (bot.clone(), bot.clone());
    let tasks = [
        tokio::spawn(async move { cards.request_loop().await }),
        tokio::spawn(async move { reminders.promise_loop().await }),
    ];
    Rig {
        dir,
        path,
        discord,
        model,
        log,
        wall,
        bot,
        tasks,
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

/// Lets `secs` of the paused clock pass; at each step the blocking pool gets a real moment.
async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2))).await;
    }
}

/// An answer with the line.
const MARKED: &str = "an answer\n{W} request {}";

fn with_reminder(answer: &str) -> String {
    format!("{answer}{{W}} remind {SUNDAY}\n{{W}} request {{}}")
}

impl Rig {
    async fn say(&self, text: &str) {
        self.bot.handle(dm(text)).await.unwrap();
        settle(4).await;
    }

    /// Says `text`, to which the model answers `answer`.
    async fn ask(&self, text: &str, answer: &str) {
        let answer = answer.to_string();
        self.model.answers.lock().unwrap().push_back(answer);
        self.say(text).await;
    }

    fn during(&self, act: impl FnOnce() + Send + 'static) {
        *self.model.during.lock().unwrap() = Some(Box::new(act));
    }

    fn refuse(&self, words: Option<&'static str>) {
        *self.discord.refuses.lock().unwrap() = words;
    }

    fn messages(&self) -> Vec<Shown> {
        self.discord.messages.lock().unwrap().clone()
    }

    fn texts(&self) -> Vec<String> {
        self.messages().into_iter().map(|m| m.text).collect()
    }

    /// How many messages hold `words`.
    fn taken(&self, words: &str) -> usize {
        self.texts().iter().filter(|t| t.contains(words)).count()
    }

    /// Where the one message with `words` stands.
    fn place(&self, words: &str) -> usize {
        let texts = self.texts();
        assert_eq!(self.taken(words), 1, "{words}: {texts:#?}");
        texts.iter().position(|t| t.contains(words)).unwrap()
    }

    fn prompts(&self) -> Vec<String> {
        self.model.prompts.lock().unwrap().clone()
    }

    /// Presses the newest button called `label`.
    async fn press(&self, label: &str) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::SeqCst);
        let messages = self.messages();
        let mut buttons = messages.iter().rev().flat_map(|m| &m.buttons);
        let button = buttons.find(|b| b.0 == label);
        let button = button.unwrap_or_else(|| panic!("no button {label}: {messages:#?}"));
        let press = Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id,
                token: format!("t{id}"),
            },
            custom_id: button.1.clone(),
        };
        self.bot.handle(press).await.unwrap();
        settle(3).await;
    }

    /// Each text that makiba was handed.
    fn handed(&self) -> Vec<String> {
        let files = std::fs::read_dir(&self.dir).unwrap().map(|f| f.unwrap());
        let got = files.filter(|f| f.file_name().to_string_lossy().starts_with("got-"));
        got.map(|f| std::fs::read_to_string(f.path()).unwrap())
            .collect()
    }

    fn column(&self, sql: &str) -> Vec<String> {
        let conn = Connection::open(&self.path).unwrap();
        let mut stmt = conn.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// State and text of each request in the record.
    fn requests(&self) -> Vec<String> {
        self.column("SELECT state || ' ' || text FROM request ORDER BY id")
    }

    fn reminders(&self) -> Vec<String> {
        self.column("SELECT state FROM reminder ORDER BY id")
    }

    /// What `kureha forget --before` does.
    fn forget(&self, before: Timestamp) {
        forget(&self.path, before);
    }
}

fn forget(path: &Path, before: Timestamp) {
    let mut conn = store::open(path).unwrap();
    store::forget_all_before(&mut conn, before, Timestamp::now()).unwrap();
    request::forget_before(&conn, before, Timestamp::now()).unwrap();
}

/// Where the record holds `words`: every column of every table.
fn holding(path: &Path, words: &str) -> Vec<String> {
    let conn = Connection::open(path).unwrap();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut found = Vec::new();
    for table in tables {
        let mut stmt = conn.prepare(&format!("SELECT * FROM {table}")).unwrap();
        let names: Vec<String> = stmt.column_names().map(|n| n.to_string()).collect();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for (i, name) in names.iter().enumerate() {
                let value: rusqlite::types::Value = row.get(i).unwrap();
                if matches!(&value, rusqlite::types::Value::Text(t) if t.contains(words)) {
                    found.push(format!("{table}.{name}"));
                }
            }
        }
    }
    found
}

fn offered(text: &str) -> Vec<String> {
    vec![format!("offered {text}")]
}

// ---- 1. a mark

#[tokio::test(start_paused = true)]
async fn a_mark_brings_the_card_of_the_persons_own_message() {
    for (n, (said, text, taken_out)) in [
        (ASK, ASK, false),
        (
            " \n朝の一覧を\r\n短く\u{200b}して \n",
            "朝の一覧を\n短くして",
            true,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let r = rig(&format!("mark-{n}"));
        r.ask(said, MARKED).await;
        assert_eq!(r.prompts().len(), 1, "one call");
        let messages = r.messages();
        assert_eq!(messages.len(), 2, "{messages:#?}");
        assert_eq!(messages[0].text, "an answer");
        let card = &messages[1];
        let whole = format!("```\n{text}\n```");
        assert!(
            card.text.contains(OPEN) && card.text.contains(&whole),
            "{}",
            card.text
        );
        let out = "見えない文字を1つ取り除きました。";
        assert_eq!(card.text.contains(out), taken_out, "{}", card.text);
        let labels: Vec<&str> = card.buttons.iter().map(|b| b.0.as_str()).collect();
        assert_eq!(labels, [TAKE, NO]);
        assert_eq!(r.requests(), offered(text));
        settle(60).await;
        assert_eq!(r.handed(), Vec::<String>::new(), "no press, no start");

        r.press(TAKE).await;
        assert_eq!(r.handed(), [text]);
        assert_eq!(r.requests(), [format!("held {text}")]);
    }
}

#[tokio::test(start_paused = true)]
async fn the_word_at_the_start_asks_no_model() {
    let r = rig("word-first");
    r.say(&format!("makiba：{ASK}")).await;
    assert_eq!(r.prompts(), Vec::<String>::new());
    assert_eq!(r.requests(), offered(ASK));
}

/// The line alone is no answer to show: the card is all that is said.
#[tokio::test(start_paused = true)]
async fn the_line_alone_brings_the_card_alone() {
    let r = rig("alone");
    r.ask(ASK, "{W} request {}").await;
    assert_eq!(r.texts().len(), 1, "{:#?}", r.texts());
    assert_eq!(r.taken(OPEN), 1);
}

#[tokio::test(start_paused = true)]
async fn a_text_that_cannot_be_shown_whole_gets_no_card_and_that_is_said() {
    let r = rig("fence");
    r.ask("これを直してほしい\n```\nx\n```", MARKED).await;
    assert_eq!(r.texts(), ["an answer", FENCE]);
    assert_eq!(r.requests(), Vec::<String>::new());
}

// ---- 2. none

#[tokio::test(start_paused = true)]
async fn an_answer_with_no_line_brings_no_card() {
    let r = rig("none");
    r.ask("あれ、頼んで", "何を頼みますか？").await;
    assert_eq!(r.texts(), ["何を頼みますか？"]);
    assert_eq!(r.requests(), Vec::<String>::new());
    // What tells the model to ask.
    let prompt = &r.prompts()[0];
    for words in [
        "makiba, outside this talk, takes new work on the person's own software projects",
        " request {}\n",
        "ask one short question",
    ] {
        assert_eq!(prompt.matches(words).count(), 1, "{words}: {prompt}");
    }
}

// ---- 3. a line that does not count

#[tokio::test(start_paused = true)]
async fn a_line_that_does_not_count_brings_no_card_and_that_is_said_once() {
    let cases = [
        r#"an answer
{W} request {"text":"ほかの文"}"#,
        "an answer\n{W} request []",
        "an answer\n{W} request {}\n{W} request {}",
        "{W} request {}\nan answer",
        "{W} request {}\nan answer\n{W} request {}",
        "- {W} request {}\nan answer\n{W} request {}",
        "an answer\nhere: {W} request {}",
    ];
    for (n, answer) in cases.into_iter().enumerate() {
        let r = rig(&format!("uncounted-{n}"));
        r.ask(ASK, answer).await;
        settle(40).await;
        assert_eq!(r.taken(NO_CARD), 1, "{answer}: {:#?}", r.texts());
        assert_eq!(r.taken(NOT_YET), 0, "{answer}: it was no reminder");
        assert_eq!(r.taken(OPEN), 0, "{answer}");
        assert_eq!(r.requests(), Vec::<String>::new(), "{answer}");
        assert_eq!(holding(&r.path, "ほかの文"), Vec::<String>::new());
    }
}

// ---- 4. beside a reminder

/// The model marks both, or the program read the reminder itself: the message, its answer, what the
/// reminder's card says and its button.
fn beside(model: bool) -> (&'static str, String, &'static str, &'static str) {
    match model {
        true => (
            ASK,
            with_reminder("an answer\n"),
            REMINDER,
            "12月27日（日）17:00 に知らせる",
        ),
        false => (
            BOTH,
            MARKED.to_string(),
            "お知らせの頼みでしたか？",
            "12月27日（日）9:00 に知らせる",
        ),
    }
}

#[tokio::test(start_paused = true)]
async fn a_reminder_and_a_request_get_a_card_each_the_reminders_first() {
    for model in [true, false] {
        for refused in [false, true] {
            let r = rig(&format!("beside-{model}-{refused}"));
            let (text, answer, reminder, remember) = beside(model);
            // Discord takes the reminder's card only later.
            r.refuse(refused.then_some(reminder));
            r.ask(text, &answer).await;
            if refused {
                settle(100).await;
                assert_eq!(r.taken(OPEN), 0, "{:#?}", r.texts());
                r.refuse(None);
                settle(300).await;
            }
            settle(3).await;
            assert!(r.place(reminder) < r.place(OPEN), "{:#?}", r.texts());
            assert!(r.place("an answer") < r.place(OPEN), "{:#?}", r.texts());
            assert_eq!(r.taken(NOT_YET) + r.taken(NO_CARD), 0);

            r.press(remember).await;
            assert_eq!(r.reminders(), ["waiting"]);
            assert_eq!(r.requests(), offered(text), "that press hands nothing over");
            r.press(TAKE).await;
            assert_eq!(r.handed(), [text]);
        }
    }
}

/// Made at the same time by the clock, and by another message.
#[tokio::test(start_paused = true)]
async fn another_reminders_card_holds_up_no_request() {
    let r = rig("another");
    r.wall.stands("2026-12-26T10:01");
    r.refuse(Some(REMINDER));
    r.say(ANOTHER).await;
    assert_eq!(r.reminders(), ["asked"]);
    r.ask(ASK, MARKED).await;
    assert_eq!(r.taken(OPEN), 1, "{:#?}", r.texts());
    r.say("makiba：朝の一覧を短くして").await;
    assert_eq!(r.taken(OPEN), 2, "{:#?}", r.texts());
    assert_eq!(r.taken(REMINDER), 0);
}

#[tokio::test(start_paused = true)]
async fn the_card_comes_behind_the_last_part_of_the_answer() {
    for refused in [false, true] {
        let r = rig(&format!("parts-{refused}"));
        r.refuse(refused.then_some("ああ"));
        *r.discord.hold.lock().unwrap() = Some("いい");
        let (first, second) = ("あ".repeat(2000), "い".repeat(10));
        r.ask(ASK, &format!("{first}{second}\n{{W}} request {{}}"))
            .await;
        settle(40).await;
        assert_eq!(r.taken(OPEN), 0, "{:#?}", r.texts());
        r.discord.release.notify_one();
        settle(4).await;
        assert!(r.place("いい") < r.place(OPEN), "{:#?}", r.texts());
    }
}

#[tokio::test(start_paused = true)]
async fn a_reminders_line_that_does_not_read_takes_no_card_away() {
    let r = rig("reminder-unread");
    r.ask(ASK, "an answer\n{W} remind {}\n{W} request {}").await;
    assert_eq!(r.taken(NOT_YET), 1, "{:#?}", r.texts());
    assert_eq!(r.taken(OPEN), 1, "{:#?}", r.texts());
    assert_eq!(r.taken(NO_CARD), 0, "{:#?}", r.texts());
}

// ---- 5. cut off, and stopped

#[tokio::test(start_paused = true)]
async fn an_answer_that_was_cut_off_brings_no_card() {
    for (n, line) in ["{W}", "{W} req", "{W} request", "{W} request {"]
        .into_iter()
        .enumerate()
    {
        let r = rig(&format!("cut-{n}"));
        r.ask(ASK, &format!("an answer\n{line}")).await;
        settle(40).await;
        assert_eq!(r.texts()[0], "an answer", "{line}");
        assert_eq!(r.taken(NO_CARD), 1, "{line}: {:#?}", r.texts());
        assert_eq!(r.requests(), Vec::<String>::new(), "{line}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_stop_leaves_no_card_also_with_a_resume_since() {
    // During the call.
    for resumed in [false, true] {
        let r = rig(&format!("stop-call-{resumed}"));
        let bot = r.bot.clone();
        r.during(move || {
            drop(bot.handle(dm("stop")));
            if resumed {
                drop(bot.handle(dm("resume")));
            }
        });
        r.ask(ASK, MARKED).await;
        settle(40).await;
        assert_eq!(r.prompts().len(), 1);
        assert_eq!(r.requests(), Vec::<String>::new());
    }
    // Before Discord took the answer, and while the reminder's card is not taken.
    for waits_for_reminder in [false, true] {
        let r = rig(&format!("stop-after-{waits_for_reminder}"));
        if waits_for_reminder {
            r.refuse(Some(REMINDER));
            r.ask(ASK, &with_reminder("an answer\n")).await;
            assert_eq!(r.reminders(), ["asked"]);
        } else {
            *r.discord.hold.lock().unwrap() = Some("an answer");
            r.ask(ASK, MARKED).await;
        }
        r.say("stop").await;
        r.discord.release.notify_one();
        r.say("resume").await;
        r.refuse(None);
        settle(200).await;
        assert_eq!(r.taken("an answer"), 1);
        assert_eq!(r.requests(), Vec::<String>::new());
        assert_eq!(r.taken(OPEN) + r.taken(NO_CARD), 0, "{:#?}", r.texts());
    }
}

/// An answer that was the lines alone has nothing in the DM yet when the stop comes.
#[tokio::test(start_paused = true)]
async fn a_stop_before_the_card_of_an_answer_with_no_words_is_said_once() {
    let r = rig("stop-alone");
    r.refuse(Some(REMINDER));
    r.ask(ASK, &with_reminder("")).await;
    assert_eq!(r.reminders(), ["asked"]);
    let before = r.texts().len();
    r.say("stop").await;
    settle(5).await;
    assert_eq!(r.requests(), Vec::<String>::new());
    let texts = r.texts();
    assert_eq!(texts.len(), before + 2, "the stop's, and one: {texts:#?}");
}

// ---- 6. and 7. whose words are where

#[tokio::test(start_paused = true)]
async fn the_word_is_in_nothing_shown_or_recorded() {
    for (n, answer) in [
        MARKED,
        "an answer\n{W} request {\"a\":1}",
        "{W} request {}\nan answer",
    ]
    .into_iter()
    .enumerate()
    {
        let r = rig(&format!("word-{n}"));
        r.ask(ASK, answer).await;
        assert_eq!(r.texts()[0], "an answer");
        let word = word(&r.prompts()[0]).unwrap();
        assert!(r.texts().iter().all(|t| !t.contains(&word)));
        assert_eq!(holding(&r.path, &word), Vec::<String>::new());
        let lines = r.log.0.lock().unwrap();
        assert!(lines.iter().all(|l| !l.contains(&word)), "{lines:?}");
        assert!(lines.iter().all(|l| !l.contains(ASK)), "{lines:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn no_word_of_the_model_is_on_the_card() {
    let r = rig("model-words");
    let other = "READMEを全部書き直すように頼みます";
    r.ask(ASK, &format!("{other}\n{{W}} request {{}}")).await;
    assert_eq!(r.place(other), 0, "in its answer alone");
    assert_eq!(r.place(OPEN), 1);
    assert_eq!(r.requests(), offered(ASK));
    r.press(TAKE).await;
    assert_eq!(r.handed(), [ASK]);
}

// ---- 8. turned off

#[tokio::test(start_paused = true)]
async fn with_requests_off_the_prompt_is_as_before_and_a_mark_brings_nothing() {
    for off in [false, true] {
        let r = bare(&format!("off-{off}"));
        if off {
            r.bot.set_requests_off("makiba");
        }
        r.ask(ASK, MARKED).await;
        // The rest of the note is compared word for word.
        assert_eq!(note::without(&r.prompts()[0]), ASK);
        assert_eq!(r.texts()[0], "an answer");
        assert_eq!(r.taken(OPEN) + r.taken(NO_CARD), 0, "{:#?}", r.texts());
        assert_eq!(r.requests(), Vec::<String>::new());
    }
}

// ---- 9. a forget

#[tokio::test(start_paused = true)]
async fn a_forgotten_message_brings_no_card() {
    let r = rig("forget-call");
    let path = r.path.clone();
    r.during(move || forget(&path, at("2100-01-01T00:00")));
    r.ask(ASK, MARKED).await;
    assert_eq!(r.texts(), ["an answer"]);
    assert_eq!(r.requests(), Vec::<String>::new());

    // While the card waits for the reminder's.
    let r = rig("forget-wait");
    r.refuse(Some(REMINDER));
    r.ask(ASK, &with_reminder("an answer\n")).await;
    r.forget(at("2100-01-01T00:00"));
    r.refuse(None);
    settle(200).await;
    assert_eq!(r.texts(), ["an answer"]);
    assert_eq!(r.requests(), Vec::<String>::new());
    assert_eq!(holding(&r.path, ASK), Vec::<String>::new());
}

/// The text goes exactly when the message goes, however long the model took.
#[tokio::test(start_paused = true)]
async fn a_forget_afterwards_empties_the_card_with_its_message() {
    for (later, left) in [(0, true), (1, false)] {
        let r = rig(&format!("forget-after-{later}"));
        let wall = r.wall.clone();
        r.during(move || wall.set("2026-12-26T10:05"));
        r.ask(ASK, MARKED).await;
        assert_eq!(r.requests(), offered(ASK));
        let said = &r.column("SELECT at FROM utterance WHERE who = 'person'")[0];
        let said: Timestamp = said.parse().unwrap();
        assert!(said < at("2026-12-26T10:01"), "{said}");
        r.forget(said.checked_add(SignedDuration::from_nanos(later)).unwrap());
        assert_eq!(holding(&r.path, ASK).is_empty(), !left);
        let end = if left {
            format!("offered {ASK}")
        } else {
            "dismissed ".to_string()
        };
        assert_eq!(r.requests(), [end]);
    }
}
