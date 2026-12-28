//! kureha#373: a request to be reminded that only the model can read. In the one call that answers the
//! message the model may end its answer with a line that begins with a word made for that call; the
//! program takes the line out, checks it and shows a card, and only a press on the card remembers.
//!
//! Driven through `Bot::handle`, `Bot::promise_loop` and the record, with a Discord stand-in and a
//! stand-in model that finds the word in its prompt. No makiba, no network; every text is made up. The
//! wall clock starts on Saturday 2026-12-26 at 10:00 in the person's zone (UTC+9).

use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::bot::text::Text;
use kureha::bot::{
    Bot, Button, Children, Clock, Config, Discord, Incoming, InteractionRef, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

#[path = "common/note.rs"]
mod note;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const TEN: &str = "2026-12-26T10:00";

/// The program reads none of these as a request.
const ASK: &str = "週末に、振り込みのこと言って";
/// It sees a request in this one, and cannot read it.
const SEEN: &str = "会議の10分前にリマインドして";
/// This one it reads itself.
const PLAIN: &str = "金曜の夕方に、振り込みのこと言って";

const SUNDAY: &str = r#"{"at":["2026-12-27T17:00"],"what":"振り込み"}"#;
const TAKE: &str = "12月27日（日）17:00 に知らせる";
const ONE: &str = "この日時にお知らせしますか？";
const MANY: &str = "いつお知らせしますか？";

const CARD: &str = "AI が読み取った内容です。";
const NOT_YET: &str =
    "⚪ お知らせは、まだ覚えていません。いつ、何をお知らせするか、そのまま話しかけてください。";
const STOPPED: &str =
    "🔴 覚えていません。kureha は停止していました。「再開」と送ったあとで、もう一度お願いします。";
const CLOSED: &str = "ゲートが閉じています：kureha は停止しました";
const UNREAD: &str = "-# ⚪ 覚えていません ・ お知らせ\n## このメッセージからは、お知らせを覚えていません\nお知らせがほしいときは、内容と日時を1行で送ってください。\n例：金曜の夕方に、振り込みのこと言って";
const UNWRITTEN: &str = "-# 🔴 覚えられませんでした ・ お知らせ\n## お知らせを記録できませんでした\nもう一度送ってください。詳細は kureha のログにあります。";

fn card(title: &str, body: &str) -> String {
    format!(
        "-# 🟡 確かめてください ・ お知らせ\n## {title}\n> {body}\nAI が読み取った内容です。日時や言葉が違うことがあります。まだ覚えていません。ボタンを押すと覚えて、この DM で、あなただけにお知らせします。違うときは「やめる」を押して、そのまま話しかけてください。"
    )
}

// ---- the stand-ins

#[derive(Default)]
struct StandIn {
    /// The DMs Discord took, in order.
    sent: Mutex<Vec<(String, Vec<Button>)>>,
    replies: Mutex<Vec<String>>,
    /// The next send with these words waits for `release`.
    hold: Mutex<Option<&'static str>>,
    release: Notify,
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        assert_eq!(channel, DM);
        let held = {
            let mut hold = self.hold.lock().unwrap();
            let held = hold.is_some_and(|w| msg.text.contains(w));
            if held {
                *hold = None;
            }
            held
        };
        if held {
            self.release.notified().await;
        }
        self.sent.lock().unwrap().push((msg.text, msg.buttons));
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
}

type Act = Box<dyn FnOnce() + Send>;

/// Keeps every prompt; answers with the next of `answers`, in which `{W}` is the word of the call.
#[derive(Default)]
struct Script {
    prompts: Mutex<Vec<String>>,
    /// `None` is a call that fails.
    answers: Mutex<VecDeque<Option<String>>>,
    /// Done during the next call.
    during: Mutex<Option<Act>>,
    /// The calls wait for `go`.
    waits: AtomicBool,
    go: Notify,
}

struct Talks(Arc<Script>);

impl Model for Talks {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        let word = note::word(&prompt).unwrap_or_else(|| "no-word".to_string());
        self.0.prompts.lock().unwrap().push(prompt);
        if self.0.waits.load(Ordering::SeqCst) {
            self.0.go.notified().await;
        }
        if let Some(act) = self.0.during.lock().unwrap().take() {
            act();
        }
        match self.0.answers.lock().unwrap().pop_front() {
            Some(Some(answer)) => Ok(answer.replace("{W}", &word)),
            Some(None) => Err(ModelError::Failed("made up".to_string())),
            None => Ok("an answer".to_string()),
        }
    }
}

#[derive(Default)]
struct Lines {
    lines: Mutex<Vec<String>>,
    /// Done at the first line with these words, before whoever wrote it goes on.
    at: Mutex<Option<(&'static str, Act)>>,
}

impl Log for Lines {
    fn line(&self, line: &str) {
        self.lines.lock().unwrap().push(line.to_string());
        let mut at = self.at.lock().unwrap();
        if at.as_ref().is_some_and(|(words, _)| line.contains(words)) {
            let (_, act) = at.take().unwrap();
            act();
        }
    }
}

/// The wall clock: runs with tokio's, and is moved by [`Wall::set`].
struct Wall(Mutex<(Timestamp, tokio::time::Instant)>);

impl Wall {
    fn set(&self, local: &str) {
        *self.0.lock().unwrap() = (at(local), tokio::time::Instant::now());
    }
}

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        let (base, start) = *self.0.lock().unwrap();
        base.checked_add(SignedDuration::try_from(start.elapsed()).unwrap())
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

fn fresh_db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("reminder-ai-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    model: Arc<Script>,
    log: Arc<Lines>,
    wall: Arc<Wall>,
    bot: Bot<StandIn, Talks>,
    task: JoinHandle<()>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn rig(name: &str) -> Rig {
    rig_on(fresh_db(name), at(TEN))
}

/// A bot on the record at `path` with its promise loop, started at `now`.
fn rig_on(path: PathBuf, now: Timestamp) -> Rig {
    let discord = Arc::new(StandIn::default());
    let model = Arc::new(Script::default());
    let log = Arc::new(Lines::default());
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(300),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::with_events(
        config,
        discord.clone(),
        Talks(model.clone()),
        log.clone(),
        Arc::new(EventLog::open(&path).unwrap()),
    );
    let wall = Arc::new(Wall(Mutex::new((now, tokio::time::Instant::now()))));
    bot.set_clock(wall.clone());
    bot.set_time_zone(zone());
    let looper = bot.clone();
    let task = tokio::spawn(async move { looper.promise_loop().await });
    Rig {
        path,
        discord,
        model,
        log,
        wall,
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

/// Lets `secs` of the paused clock pass; at each step the blocking pool gets a real moment.
async fn settle(secs: u64) {
    let step = if secs > 20 { 5 } else { 1 };
    let mut left = secs;
    while left > 0 {
        let now = left.min(step);
        tokio::time::sleep(Duration::from_secs(now)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2))).await;
        left -= now;
    }
}

/// An answer with one mark.
fn marked(fields: &str) -> String {
    format!("an answer\n{{W}} remind {fields}")
}

impl Rig {
    async fn say(&self, text: &str) {
        self.bot.handle(dm(text)).await.unwrap();
        settle(3).await;
    }

    /// Says `text`, to which the model answers `answer`.
    async fn ask(&self, text: &str, answer: &str) {
        self.will_answer(answer);
        self.say(text).await;
    }

    fn will_answer(&self, answer: &str) {
        let mut answers = self.model.answers.lock().unwrap();
        answers.push_back(Some(answer.to_string()));
    }

    fn during(&self, act: impl FnOnce() + Send + 'static) {
        *self.model.during.lock().unwrap() = Some(Box::new(act));
    }

    fn texts(&self) -> Vec<String> {
        let sent = self.discord.sent.lock().unwrap();
        sent.iter().map(|s| s.0.clone()).collect()
    }

    fn taken(&self, words: &str) -> usize {
        self.texts().iter().filter(|t| t.contains(words)).count()
    }

    fn prompts(&self) -> Vec<String> {
        self.model.prompts.lock().unwrap().clone()
    }

    fn buttons(&self) -> Vec<Button> {
        let sent = self.discord.sent.lock().unwrap();
        sent.iter().flat_map(|s| s.1.clone()).collect()
    }

    fn labels(&self) -> Vec<String> {
        self.buttons().into_iter().map(|b| b.label).collect()
    }

    /// Presses the newest button called `label` and returns what is answered.
    async fn press(&self, label: &str) -> String {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::SeqCst);
        let button = self.buttons().into_iter().rev().find(|b| b.label == label);
        let button = button.unwrap_or_else(|| panic!("no button {label}: {:#?}", self.texts()));
        let press = Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id,
                token: format!("t{id}"),
            },
            custom_id: button.custom_id,
        };
        self.bot.handle(press).await.unwrap();
        settle(3).await;
        let replies = self.discord.replies.lock().unwrap();
        replies.last().cloned().unwrap_or_default()
    }

    /// The states and words in the record.
    fn reminders(&self) -> Vec<(String, String)> {
        let conn = Connection::open(&self.path).unwrap();
        let mut stmt = conn
            .prepare("SELECT state, body FROM reminder ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn count(&self, sql: &str) -> i64 {
        let conn = Connection::open(&self.path).unwrap();
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    async fn come_to(&self, local: &str) {
        self.wall.set(local);
        settle(61).await;
    }
}

fn asked(body: &str) -> Vec<(String, String)> {
    vec![("asked".to_string(), body.to_string())]
}

fn forget(path: &Path, before: Timestamp) {
    let mut conn = store::open(path).unwrap();
    store::forget_before(&mut conn, before, Timestamp::now()).unwrap();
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

// ---- 1. the card

#[tokio::test(start_paused = true)]
async fn what_the_model_reads_is_a_card_and_only_a_press_remembers() {
    let both = r#"{"at":["2026-12-27T17:00","2026-12-27T09:00"],"what":"振り込み"}"#;
    let morning = "12月27日（日）9:00 に知らせる";
    for (n, (fields, title, labels)) in [
        (SUNDAY, ONE, vec![TAKE, "やめる"]),
        (both, MANY, vec![morning, TAKE, "やめる"]),
    ]
    .into_iter()
    .enumerate()
    {
        let r = rig(&format!("card-{n}"));
        r.ask(ASK, &marked(fields)).await;
        let prompts = r.prompts();
        assert_eq!(prompts.len(), 1, "one call");
        assert!(note::word(&prompts[0]).is_some(), "{}", prompts[0]);
        assert_eq!(note::without(&prompts[0]), ASK);
        assert_eq!(
            r.texts(),
            ["an answer".to_string(), card(title, "振り込み")]
        );
        assert_eq!(r.labels(), labels);
        assert_eq!(r.reminders(), asked("振り込み"));

        let took = "🔵 覚えました：12月27日（日）17:00";
        assert_eq!(r.press(TAKE).await, took);
        assert_eq!(r.taken("覚えました ・ お知らせ"), 1);
        r.come_to("2026-12-27T17:00").await;
        r.come_to("2026-12-28T17:00").await;
        let due = "-# 🔔 お知らせの時刻です\n## 振り込み\n12月26日（土）に頼まれた、12月27日（日）17:00 のお知らせです。";
        assert_eq!(r.texts()[3..], [due], "told once");
        assert_eq!(r.prompts().len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_card_that_is_not_pressed_remembers_nothing() {
    let r = rig("unpressed");
    r.ask(ASK, &marked(SUNDAY)).await;
    assert_eq!(r.taken(CARD), 1, "{:#?}", r.texts());
    let declined = "⚪ 覚えていません。この確認は終わりにしました。";
    assert_eq!(r.press("やめる").await, declined);
    r.ask(ASK, &marked(SUNDAY)).await;
    r.come_to("2026-12-27T17:01").await;
    assert_eq!(r.taken("のお知らせです。"), 0, "{:#?}", r.texts());
    let states: Vec<String> = r.reminders().into_iter().map(|s| s.0).collect();
    assert_eq!(states, ["declined", "lapsed"]);
}

/// Also when the loop that shows cards wakes while the answer is still on its way.
#[tokio::test(start_paused = true)]
async fn the_card_comes_under_the_answer() {
    let r = rig("order");
    *r.discord.hold.lock().unwrap() = Some("an answer");
    r.ask(ASK, &marked(SUNDAY)).await;
    settle(130).await;
    assert_eq!(r.texts(), Vec::<String>::new());
    r.discord.release.notify_one();
    settle(3).await;
    assert_eq!(r.texts(), ["an answer".to_string(), card(ONE, "振り込み")]);
}

#[tokio::test(start_paused = true)]
async fn a_request_the_program_reads_asks_no_model() {
    let r = rig("plain");
    r.say(PLAIN).await;
    assert_eq!(r.prompts(), Vec::<String>::new());
    assert_eq!(r.taken("覚えました ・ お知らせ"), 1);
}

// ---- 2. the word

#[tokio::test(start_paused = true)]
async fn the_word_is_new_for_each_call_and_is_shown_and_kept_nowhere() {
    let r = rig("word");
    r.ask(ASK, &marked(SUNDAY)).await;
    r.ask("hi", "one\nthe word is {W} here\ntwo").await;
    r.ask("hi", "three\n{W} other {}").await;
    let words: Vec<String> = r.prompts().iter().filter_map(|p| note::word(p)).collect();
    assert_eq!(words.len(), 3);
    assert!(words[0] != words[1] && words[1] != words[2] && words[0] != words[2]);
    let texts = r.texts();
    assert_eq!(texts[2..], ["one\ntwo", "three", NOT_YET]);
    for word in &words {
        assert!(texts.iter().all(|t| !t.contains(word.as_str())));
        assert_eq!(holding(&r.path, word), Vec::<String>::new());
        let lines = r.log.lines.lock().unwrap();
        assert!(
            lines.iter().all(|l| !l.contains(word.as_str())),
            "{lines:?}"
        );
    }
    // Nor in what a later prompt says of the conversation.
    let last = note::without(&r.prompts()[2]);
    assert!(last.contains("kureha: one\ntwo\n"), "{last}");
}

// ---- 3. what does not read

#[tokio::test(start_paused = true)]
async fn a_line_that_does_not_read_proposes_nothing_and_that_is_said() {
    let long = "あ".repeat(301);
    let one = |fields: &str| marked(fields);
    let what = |what: &str| marked(&format!(r#"{{"at":["2026-12-27T17:00"],"what":"{what}"}}"#));
    let times = |at: &str| marked(&format!(r#"{{"at":{at},"what":"振り込み"}}"#));
    let then = |more: &str| format!("{}\n{more}", marked(SUNDAY));
    let cases = [
        "an answer\n{W} other {}".to_string(),
        one(r#"{"at":["2026-12-27T17:00"],"what":"振り込み","who":"me"}"#),
        one(r#"{"at":["2026-12-27T17:00"],"at":["2026-12-28T17:00"],"what":"振り込み"}"#),
        one(r#"{"at":["2026-12-27T17:00"],"what":"a","what":"b"}"#),
        one(r#"{"at":["2026-12-27T17:00"]}"#),
        one(r#"["2026-12-27T17:00"]"#),
        times(r#""2026-12-27T17:00""#),
        times("[]"),
        times(r#"["tomorrow"]"#),
        times(r#"["YYYY-MM-DDTHH:MM"]"#),
        times(r#"["2026-12-27T17:00:00"]"#),
        times(r#"["2026-12-27T17:00+09:00"]"#),
        times(r#"["2026-02-30T17:00"]"#),
        times(r#"["2026-12-27T17:00","soon"]"#),
        times(
            r#"["2026-12-27T01:00","2026-12-27T02:00","2026-12-27T03:00","2026-12-27T04:00","2026-12-27T05:00"]"#,
        ),
        // Over.
        times(r#"["2026-12-26T09:59"]"#),
        what(""),
        what("、。"),
        what("a\\nb"),
        what(&long),
        what("the {W}"),
        // They show nothing.
        what("\u{3164}"),
        what("振り\u{034f}込み"),
        what("振り\\u034f込み"),
        // Two, and one that was cut off behind a whole one.
        then(&format!("{{W}} remind {SUNDAY}")),
        then("{W} remind []"),
        then("{W}"),
        then("{W} rem"),
        then("{W} remind"),
        then(r#"{W} remind {"at":["2026-12"#),
        // Not alone at the end of the answer.
        format!("{{W}} remind {SUNDAY}\nan answer"),
        format!("an answer\nhere: {{W}} remind {SUNDAY}"),
    ];
    for (n, answer) in cases.iter().enumerate() {
        let r = rig(&format!("unread-{n}"));
        r.ask(ASK, answer).await;
        assert_eq!(r.texts(), ["an answer", NOT_YET], "{answer}");
        assert_eq!(r.reminders(), Vec::new(), "{answer}");
    }
    // Cut off within the word, which the answer's script cannot say.
    let r = rig("unread-word");
    let script = r.model.clone();
    r.during(move || {
        let word = note::word(script.prompts.lock().unwrap().last().unwrap()).unwrap();
        let answer = format!("{}\n{}", marked(SUNDAY), &word[..9]);
        script.answers.lock().unwrap().push_back(Some(answer));
    });
    r.say(ASK).await;
    assert_eq!(r.texts(), ["an answer", NOT_YET]);
    assert_eq!(r.reminders(), Vec::new());
}

/// Ordinary words are not taken for the beginning of one.
#[tokio::test(start_paused = true)]
async fn an_answer_of_words_alone_is_left_as_it_is() {
    let r = rig("words");
    for answer in ["an answer\nm", "an answer\nmark", "```\na\n```", "a\n\nb"] {
        r.ask("hi", answer).await;
        assert_eq!(r.texts().pop().unwrap(), answer);
    }
    assert_eq!(r.texts().len(), 4);
}

#[tokio::test(start_paused = true)]
async fn the_words_remembered_are_the_words_shown() {
    let r = rig("shown");
    let what = "  振\u{200b}り込み \u{3000} の\\t件 ";
    let fields = format!(r#"{{"at":["2026-12-27T17:00"],"what":"{what}"}}"#);
    r.ask(ASK, &marked(&fields)).await;
    assert_eq!(r.texts()[1..], [card(ONE, "振り込み の 件")]);
    assert_eq!(r.reminders(), asked("振り込み の 件"));
}

/// Of several times those that are over by the write are left out, and one that is there twice.
#[tokio::test(start_paused = true)]
async fn a_time_that_is_over_by_the_write_is_not_offered() {
    let r = rig("over");
    let times =
        r#"{"at":["2026-12-26T10:30","2026-12-27T17:00","2026-12-27T17:00"],"what":"振り込み"}"#;
    let wall = r.wall.clone();
    r.during(move || wall.set("2026-12-26T10:31"));
    r.ask(ASK, &marked(times)).await;
    assert_eq!(r.texts()[1..], [card(ONE, "振り込み")]);
    assert_eq!(r.labels(), [TAKE, "やめる"]);
}

// ---- 4. an answer of nothing else

#[tokio::test(start_paused = true)]
async fn an_answer_of_the_line_alone_sends_the_card_alone() {
    for (n, answer) in ["{W} remind ", "```\n{W} remind "].into_iter().enumerate() {
        let r = rig(&format!("alone-{n}"));
        let end = if n == 1 { "\n```" } else { "" };
        r.ask(ASK, &format!("{answer}{SUNDAY}{end}")).await;
        assert_eq!(r.texts(), [card(ONE, "振り込み")]);
        assert_eq!(r.count("SELECT count(*) FROM utterance"), 1);
    }
}

// ---- 5. the crossings

/// The stop ends the call; or it comes with a resume, and the answer still arrives.
#[tokio::test(start_paused = true)]
async fn a_stop_during_the_call_leaves_no_card() {
    for text in [ASK, SEEN] {
        for come_and_gone in [false, true] {
            let r = rig(&format!("stop-{}-{come_and_gone}", text == SEEN));
            r.model.waits.store(true, Ordering::SeqCst);
            r.will_answer(&marked(SUNDAY));
            let talk = r.bot.handle(dm(text));
            settle(3).await;
            assert_eq!(r.prompts().len(), 1);
            if come_and_gone {
                r.bot.children().set_open(false);
                r.bot.children().set_open(true);
            } else {
                r.say("stop").await;
                r.say("resume").await;
            }
            r.model.go.notify_one();
            let _ = talk.await;
            settle(130).await;
            let case = format!("{text} {come_and_gone}: {:#?}", r.texts());
            assert_eq!(r.reminders(), Vec::new(), "{case}");
            assert_eq!(r.taken(CARD), 0, "{case}");
            assert_eq!(r.taken(STOPPED), usize::from(text == SEEN), "{case}");
            assert_eq!(r.taken(NOT_YET), 0, "{case}");
            // The next one is a card again.
            r.model.waits.store(false, Ordering::SeqCst);
            r.ask(ASK, &marked(SUNDAY)).await;
            assert_eq!(r.taken(CARD), 1, "{case}");
        }
    }
}

/// Real time here: the paused clock would run ahead of the other process.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_while_the_card_waits_for_the_record_is_in_time() {
    let r = rig("stop-write");
    // The line that does not read is logged right before the card is written: from there on another
    // process holds the record.
    r.will_answer(&format!(
        "an answer\n{{W}} other {{}}\n{{W}} remind {SUNDAY}"
    ));
    let other = Arc::new(Mutex::new(Connection::open(&r.path).unwrap()));
    let (held, is_held) = std::sync::mpsc::channel();
    let holder = other.clone();
    let hold: Act = Box::new(move || {
        let conn = holder.lock().unwrap();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        held.send(()).unwrap();
    });
    *r.log.at.lock().unwrap() = Some(("was dropped", hold));
    let talk = r.bot.handle(dm(SEEN));
    let waited = tokio::task::spawn_blocking(move || is_held.recv_timeout(Duration::from_secs(60)));
    waited.await.unwrap().expect("watchdog: the card's write");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stop = r.bot.handle(dm("stop"));
    other.lock().unwrap().execute_batch("ROLLBACK").unwrap();
    talk.await.unwrap();
    stop.await.unwrap();
    assert_eq!(r.reminders(), Vec::new());
    let told = r.taken(STOPPED) + r.taken(CLOSED);
    assert_eq!(told, 1, "{:#?}", r.texts());
}

#[tokio::test(start_paused = true)]
async fn a_card_that_was_written_comes_once_after_a_stop_or_a_restart() {
    for restart in [false, true] {
        let r = rig(&format!("written-{restart}"));
        *r.discord.hold.lock().unwrap() = Some("an answer");
        r.ask(SEEN, &marked(SUNDAY)).await;
        assert_eq!(r.reminders(), asked("振り込み"));
        assert_eq!(r.taken(CARD), 0);
        let r = if restart {
            let (path, now) = (r.path.clone(), r.wall.now());
            drop(r);
            rig_on(path, now)
        } else {
            r.say("stop").await;
            r.discord.release.notify_one();
            r.say("resume").await;
            r
        };
        settle(200).await;
        assert_eq!(r.taken(CARD), 1, "{restart}: {:#?}", r.texts());
        assert_eq!(r.taken(STOPPED) + r.taken(NOT_YET), 0, "{restart}");
        assert_eq!(r.press(TAKE).await, "🔵 覚えました：12月27日（日）17:00");
    }
}

#[tokio::test(start_paused = true)]
async fn a_call_that_fails_proposes_nothing() {
    let failed = Text::ModelFailed.render();
    for (text, expected) in [(ASK, vec![]), (SEEN, vec![UNREAD])] {
        let r = rig(&format!("failed-{}", text == SEEN));
        r.model.answers.lock().unwrap().push_back(None);
        r.say(text).await;
        let mut texts = r.texts();
        texts.retain(|t| !t.contains(&failed));
        assert_eq!(texts, expected);
        assert_eq!(r.texts().len(), expected.len() + 1, "{:#?}", r.texts());
        assert_eq!(r.reminders(), Vec::new());
    }
}

/// A forget during the call: of the message itself, or of an earlier turn that the model was handed.
#[tokio::test(start_paused = true)]
async fn a_forget_during_the_call_brings_no_words_back() {
    let r = rig("forget-all");
    let path = r.path.clone();
    r.during(move || forget(&path, at("2100-01-01T00:00")));
    r.ask(ASK, &marked(SUNDAY)).await;
    assert_eq!(r.texts(), ["an answer"]);
    assert_eq!(r.reminders(), Vec::new());
    assert_eq!(holding(&r.path, "振り込み"), Vec::<String>::new());

    let r = rig("forget-turn");
    r.ask(SEEN, "いつの会議ですか？").await;
    r.wall.set("2026-12-26T10:30");
    let path = r.path.clone();
    r.during(move || forget(&path, at("2026-12-26T10:15")));
    let fields = r#"{"at":["2026-12-26T14:50"],"what":"会議"}"#;
    r.ask("15時から", &marked(fields)).await;
    let kept = "SELECT count(*) FROM utterance WHERE body = '15時から'";
    assert_eq!(r.count(kept), 1, "the reply itself stays");
    assert_eq!(r.taken(CARD), 0, "{:#?}", r.texts());
    assert_eq!(r.reminders(), Vec::new());
}

/// The card goes exactly when the message goes, however long the model took.
#[tokio::test(start_paused = true)]
async fn a_forget_afterwards_takes_the_card_with_its_message() {
    for (n, later, left) in [(0, 0, 1), (1, 1, 0)] {
        let r = rig(&format!("forget-after-{n}"));
        let wall = r.wall.clone();
        r.during(move || wall.set("2026-12-26T10:05"));
        r.ask(ASK, &marked(SUNDAY)).await;
        assert_eq!(r.reminders(), asked("振り込み"));
        let conn = Connection::open(&r.path).unwrap();
        let said = "SELECT at FROM utterance WHERE who = 'person'";
        let said: String = conn.query_row(said, [], |r| r.get(0)).unwrap();
        let said: Timestamp = said.parse().unwrap();
        assert!(said >= at(TEN) && said < at("2026-12-26T10:01"), "{said}");
        let mut conn = store::open(&r.path).unwrap();
        let cut = said.checked_add(SignedDuration::from_nanos(later)).unwrap();
        store::forget_all_before(&mut conn, cut, Timestamp::now()).unwrap();
        assert_eq!(r.reminders().len(), left);
        let person = "SELECT count(*) FROM utterance WHERE who = 'person'";
        assert_eq!(r.count(person), left as i64);
    }
}

#[tokio::test(start_paused = true)]
async fn a_card_that_cannot_be_written_is_said() {
    let r = rig("unwritten");
    let conn = store::open(&r.path).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER no_new BEFORE INSERT ON reminder
         BEGIN SELECT RAISE(ABORT, 'no new'); END;",
    )
    .unwrap();
    r.ask(ASK, &marked(SUNDAY)).await;
    let mut texts = r.texts();
    texts.sort();
    assert_eq!(texts, [UNWRITTEN, "an answer"]);
    assert_eq!(r.reminders(), Vec::new());
}

// ---- 6. a request that the program sees and cannot read

#[tokio::test(start_paused = true)]
async fn a_request_the_program_cannot_read_becomes_a_card_at_once_or_by_the_reply() {
    let r = rig("seen");
    let fields = r#"{"at":["2026-12-26T14:50"],"what":"会議"}"#;
    r.ask(SEEN, &marked(fields)).await;
    assert_eq!(r.texts(), ["an answer".to_string(), card(ONE, "会議")]);

    let r = rig("reply");
    r.ask(SEEN, "いつの会議ですか？").await;
    assert_eq!(r.texts(), ["いつの会議ですか？", NOT_YET]);
    r.ask("15時から", &marked(fields)).await;
    assert_eq!(r.texts()[2..], ["an answer".to_string(), card(ONE, "会議")]);
    assert_eq!(
        note::without(&r.prompts()[1]),
        format!(
            "The conversation so far, oldest turn first:\nperson: {SEEN}\nkureha: いつの会議ですか？\n\nThe person's new message:\n15時から"
        )
    );
}
