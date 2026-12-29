//! kureha#335: when the isolation fails because of the outside program's folder alone, the bot starts
//! and starts no model child in that run. Nothing is counted, paid or handed out for a call that is
//! not made, whatever the reason and whatever the gate; the person is told once for each reason, and
//! a message is answered with it; mail stays unjudged and is judged at the next start with a model.
//!
//! The first part marks a bot and drives every place that asks the model. The same drive on a bot
//! with a model is the control: there each of those places leaves its trace. The second part runs the
//! bot's real isolation, each start in a process of its own, as `desk_folder.rs` does.
//!
//! The bot runs on tokio's paused clock, from 08:00 on 2026-12-19 in the person's zone (UTC+9). All
//! mail, entries and paths are made up.

mod common;

use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::Error;
use kureha::bot::isolate::Isolation;
use kureha::bot::money::{Price, Priced, Settings};
use kureha::bot::no_model::{self, Why};
use kureha::bot::{
    Bot, ChildModel, Children, Clock, Config, Discord, ForBot, Incoming, InteractionRef, Log,
    Model, ModelError, Outgoing, Source, StartedModel, about_you, awaited, gate, methods,
};
use kureha::store::{self, EventLog, Who};
use rusqlite::{Connection, params};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const ME: &str = "me@example.com";
const ANN: &str = "ann@example.com";
/// 08:00 on 2026-12-19 in the person's zone.
const EIGHT: &str = "2026-12-18T23:00:00Z";
/// The day's cap of the default settings, and mail's share of it.
const DAY_CAP: usize = 200;
/// A path only the start's log line may show.
const SECRET: &str = "/made-up/desk-folder";

const TOLD: &str = "モデルなしで動いています";
const ANSWERED: &str = "いまはモデルを動かしていないため、回答できません";
const UNJUDGED: &str = "まだ判断できていないメール";
/// The subject of the mail each open matter is about.
const LUNCH: &str = "Lunch";

// ---- the stand-ins ----

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<String>>,
    /// The gate to close when the DM channel is opened: a stop between a loop's check of the gate
    /// and its hand-over.
    close_on_open: Mutex<Option<Arc<Children>>>,
    /// Every send waits for good.
    hold: bool,
}

impl StandIn {
    fn dms(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }
    fn count(&self, words: &str) -> usize {
        self.dms().iter().filter(|t| t.contains(words)).count()
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        if self.hold {
            std::future::pending::<()>().await;
        }
        self.sent.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        if let Some(gate) = self.close_on_open.lock().unwrap().take() {
            gate.set_open(false);
        }
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);
impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

/// Judges every thread as needing no reply, writes a draft when asked for one, and answers anything
/// else with an empty list.
#[derive(Clone, Default)]
struct Script(Arc<Mutex<Vec<String>>>);

impl Model for Script {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        let answer = if prompt.starts_with("You judge whether") {
            r#"{"needs_reply": false}"#
        } else if prompt.starts_with("You write a draft") {
            r#"{"body": "Yes, gladly."}"#
        } else {
            "[]"
        };
        self.0.lock().unwrap().push(prompt);
        Ok(answer.to_string())
    }
}

struct TestClock {
    base: Timestamp,
    start: tokio::time::Instant,
}

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        self.base + SignedDuration::try_from(self.start.elapsed()).unwrap()
    }
}

/// makiba's screen: entry 7 pending, or nothing pending.
struct Screen(bool);

impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        let entry = r#"{"id": 7, "version": "v7", "task_id": "r1-7", "project": "a", "age_s": 60, "recommended_answer": "yes"}"#;
        let entries = if self.0 { entry } else { "" };
        Ok(format!(
            r#"{{"interface": 3, "model": {{"answers": {{"entries": [{entries}]}}}}}}"#
        ))
    }
}

// ---- a record, and bots on it ----

struct Files {
    db: PathBuf,
    mail: PathBuf,
}

fn files(name: &str) -> Files {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("no-model-{name}"));
    let _ = std::fs::remove_dir_all(&root);
    let mail = root.join("mail");
    for dir in ["cur", "new"] {
        std::fs::create_dir_all(mail.join(dir)).unwrap();
    }
    let db = root.join("kureha.db");
    store::open(&db).unwrap();
    Files { db, mail }
}

impl Files {
    fn conn(&self) -> Connection {
        store::open(&self.db).unwrap()
    }

    /// A mail from Ann in a thread of its own, dated `date`.
    fn put_mail(&self, id: &str, date: &str) {
        let text = format!(
            "From: Ann <{ANN}>\r\nTo: {ME}\r\nSubject: Question {id}\r\nDate: {date}\r\n\
             Message-ID: <{id}@example.com>\r\nMIME-Version: 1.0\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\r\nWill you come?\r\n"
        );
        let name = format!("{id}@example.com:2,S");
        std::fs::write(self.mail.join("cur").join(name), text).unwrap();
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn list(&self, sql: &str) -> Vec<String> {
        let conn = self.conn();
        let mut rows = conn.prepare(sql).unwrap();
        let rows = rows.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// What a call leaves behind, by where it is written.
    fn traces(&self) -> [i64; 5] {
        [
            "SELECT count(*) FROM model_start",
            "SELECT count(*) FROM spend",
            "SELECT count(*) FROM handover",
            "SELECT count(*) FROM list_slot WHERE slot LIKE 'notice %'",
            "SELECT count(*) FROM utterance",
        ]
        .map(|sql| self.count(sql))
    }

    /// Seeds one thing to do for every place that asks the model, but for the message and the entry.
    fn seed(&self) {
        // New mail to judge.
        self.put_mail("m1", "Fri, 18 Dec 2026 09:00:00 +0900");
        let conn = self.conn();
        // A matter waiting for its draft.
        matter(&conn, "waits");
        // Three edits of the person's, enough for a method.
        for n in 0..3 {
            let approval = approved(&conn, &format!("e{n}"), "Tuesday works.", "Tuesday, then.");
            conn.execute(
                "INSERT INTO track_record (account, kind, draft_id, stage, edited, edit_amount, by, at)
                 VALUES (1, ?1, (SELECT draft_id FROM approval WHERE id = ?2), 'show_only', 1, 5,
                         'screen', ?3)",
                params![methods::draft_kind(1, &[]), approval, EIGHT],
            )
            .unwrap();
        }
        // Something the person said, for the "about you" pass.
        let at = "2026-12-18T20:00:00Z".parse().unwrap();
        store::utterance_add(&conn, at, Who::Person, "I start at nine.", false).unwrap();
    }
}

/// A mail from Ann, set down as read, and its open matter.
fn matter(conn: &Connection, name: &str) -> i64 {
    let detail = serde_json::json!({
        "thread": format!("t-{name}"), "from": ANN, "subject": LUNCH,
        "date": "2026-12-18T09:00:00Z",
    });
    conn.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', 'Lunch on Friday?', ?2, '2026-12-18T09:00:00Z')",
        params![format!("<{name}@example.com>"), detail.to_string()],
    )
    .unwrap();
    let row = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', 'Lunch', ?1, 'open', 'ai', '2026-12-18T09:00:00Z')",
        [row],
    )
    .unwrap();
    conn.last_insert_rowid()
}

/// A draft back to Ann that the person approved as `body`; returns the approval's id.
fn approved(conn: &Connection, name: &str, draft: &str, body: &str) -> i64 {
    let to = serde_json::json!([ANN]).to_string();
    let at = "2026-12-18T10:00:00Z";
    let matter = matter(conn, name);
    conn.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, ?3, 'v1', ?4)",
        params![matter, draft, to, at],
    )
    .unwrap();
    let draft = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
         VALUES (1, ?1, ?2, ?3, 'v1', 'discord_button', ?4)",
        params![draft, body, to, at],
    )
    .unwrap();
    let approval = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, source_version, at)
         VALUES (1, ?1, 'bound', ?2, ?3, 'v1', ?4)",
        params![draft, body, to, at],
    )
    .unwrap();
    let shown = serde_json::json!({ "shown": conn.last_insert_rowid() }).to_string();
    let at = at.parse().unwrap();
    store::append(conn, at, "approval_bound", &approval.to_string(), &shown).unwrap();
    approval
}

fn config() -> Config {
    Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    }
}

/// The settings of a bot here, its clock starting at `base`.
fn set_up<M: Model>(bot: &Bot<StandIn, M>, files: &Files, base: &str) {
    bot.set_clock(Arc::new(TestClock {
        base: base.parse().unwrap(),
        start: tokio::time::Instant::now(),
    }));
    bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
    bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    bot.set_awaited(awaited::Settings {
        mail_dir: Some(files.mail.clone()),
        self_addrs: vec![ME.to_string()],
        days: 3,
    });
    bot.set_mail_interval(Duration::from_secs(60));
    bot.set_handover_model(Some("m1".to_string()));
}

/// A bot with `model`, each call at a price.
fn bot_with<M: Model>(
    files: &Files,
    model: M,
    base: &str,
) -> (Bot<StandIn, Priced<M>>, Arc<StandIn>) {
    let price = Price {
        currency: "USD".to_string(),
        per_call_micros: 1_000,
    };
    let settings = Settings {
        model: Some("m1".to_string()),
        prices: BTreeMap::from([("m1".to_string(), price)]),
        currency: Some("USD".to_string()),
        day_cap_micros: Some(1_000_000),
        month_cap_micros: Some(10_000_000),
        zone: TimeZone::UTC,
    };
    let discord = Arc::new(StandIn::default());
    let bot = Bot::with_events(
        config(),
        discord.clone(),
        Priced::new(model, &files.db, settings).unwrap(),
        Arc::new(Lines::default()),
        Arc::new(EventLog::open(&files.db).unwrap()),
    );
    set_up(&bot, files, base);
    (bot, discord)
}

/// A start of `kureha bot` whose isolation failed for `why`.
fn started(
    files: &Files,
    why: Why,
    discord: &Arc<StandIn>,
) -> (Bot<StandIn, StartedModel>, Arc<Lines>) {
    let log = Arc::new(Lines::default());
    let isolated = ForBot::NoModel {
        why,
        said: format!("{SECRET} の話"),
        person_key: None,
    };
    let bot = kureha::bot::start(
        isolated,
        |_| panic!("a start with no model made one"),
        config(),
        discord.clone(),
        &files.db,
        log.clone(),
        Arc::new(EventLog::open(&files.db).unwrap()),
    )
    .unwrap();
    set_up(&bot, files, EIGHT);
    (bot, log)
}

fn dm(text: &str) -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: PERSON,
        text: text.into(),
    }
}

/// Lets `secs` of the paused clock pass, a step at a time; after each step the blocking pool gets a
/// real moment, so the loops' reads of the record are not outrun by the clock on a busy machine.
async fn settle(secs: u64) {
    let step = if secs > 200 { 30 } else { 1 };
    let mut left = secs;
    while left > 0 {
        let now = left.min(step);
        tokio::time::sleep(Duration::from_secs(now)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2))).await;
        left -= now;
    }
}

/// Every place that asks the model, driven for more than an hour, past the list time.
async fn drive<M: Model>(bot: &Bot<StandIn, M>, files: &Files) {
    let mut loops = tokio::task::JoinSet::new();
    let b = bot.clone();
    loops.spawn(async move { b.mail_loop().await });
    let (b, db) = (bot.clone(), files.db.clone());
    loops.spawn(async move { b.notice_loop(Arc::new(Screen(true)), db).await });
    let (b, conn) = (bot.clone(), files.conn());
    let every = Duration::from_secs(60);
    loops.spawn(async move { b.announce_loop(Arc::new(Screen(true)), conn, every).await });
    let addr = "127.0.0.1:4000";
    let _ = bot
        .about_you_pass(&about_you::Tokens::new(), addr)
        .await
        .unwrap();
    let _ = bot
        .method_pass(&methods::Tokens::new(), addr)
        .await
        .unwrap();
    bot.handle(dm("Are you there?")).await.unwrap();
    settle(3600 + 300).await;
}

// ---- with a mark ----

#[tokio::test(start_paused = true)]
async fn a_bot_with_a_model_leaves_a_trace_at_every_place_that_asks_it() {
    let files = files("control");
    files.seed();
    let (bot, _) = bot_with(&files, Script::default(), EIGHT);
    drive(&bot, &files).await;
    let traces = files.traces();
    // The message and its answer beside the one seeded.
    assert_eq!(traces[4], 3, "{traces:?}");
    assert!(traces.iter().all(|n| *n > 0), "{traces:?}");
    // Mail judged and drafted, the person's words, and the edits.
    let handed = files.list("SELECT DISTINCT source_table FROM handover ORDER BY 1");
    for table in ["approval", "draft", "source_observation", "utterance"] {
        assert!(handed.iter().any(|t| t == table), "{table}: {handed:?}");
    }
    assert_eq!(
        files.count("SELECT count(*) FROM event WHERE kind = 'needs_reply_judged'"),
        1
    );
    assert!(files.count("SELECT count(*) FROM draft") > 3);
}

#[tokio::test(start_paused = true)]
async fn with_each_reason_no_child_is_started_and_nothing_is_counted_paid_or_handed_over() {
    for why in Why::ALL {
        let files = files(&format!("each-{}", why.word()));
        files.seed();
        let answers = ["/bin/echo", "[]"].map(String::from).to_vec();
        let (bot, discord) = bot_with(&files, ChildModel::new(answers), EIGHT);
        bot.children().set_no_model(why);
        drive(&bot, &files).await;

        assert_eq!(bot.children().spawned(), 0, "{why:?}");
        // The one utterance is the seeded one.
        assert_eq!(files.traces(), [0, 0, 0, 0, 1], "{why:?}");
        let failed = "SELECT count(*) FROM event WHERE kind LIKE '%failed' OR kind LIKE '%asked'";
        assert_eq!(files.count(failed), 0, "{why:?}");
        assert_eq!(files.count("SELECT count(*) FROM draft"), 3, "{why:?}");
        // The mail was read all the same, and the entry told.
        let read = "SELECT count(*) FROM source_observation WHERE source_ref LIKE '%m1@%'";
        assert_eq!(files.count(read), 1, "{why:?}");
        assert!(discord.count("r1-7") > 0, "{why:?}: {:?}", discord.dms());
        // The message was answered, once, with the reason and what to do.
        let answers: Vec<String> = discord.dms();
        let answers: Vec<&String> = answers.iter().filter(|t| t.contains(ANSWERED)).collect();
        assert_eq!(answers.len(), 1, "{why:?}: {answers:?}");
        for words in [why.found(), why.todo(), why.key().unwrap_or_default()] {
            assert!(
                answers[0].contains(words),
                "{why:?}: {words}: {}",
                answers[0]
            );
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_stop_and_a_resume_work_and_the_resume_starts_no_child() {
    let files = files("stop");
    files.seed();
    let model = ChildModel::new(vec!["/bin/echo".to_string()]);
    let (bot, discord) = bot_with(&files, model, EIGHT);
    bot.children().set_no_model(Why::Unset);
    bot.handle(dm("stop")).await.unwrap();
    settle(10).await;
    assert!(!bot.children().is_open());
    assert_eq!(discord.count("停止しました"), 1, "{:?}", discord.dms());
    bot.handle(dm("resume")).await.unwrap();
    settle(10).await;
    assert!(bot.children().is_open());

    // An approved send goes on.
    approved(&files.conn(), "send", "Friday works.", "Friday works.");
    assert_eq!(discord.count(ANN), 0, "{:?}", discord.dms());
    assert!(gate::pass(&bot, true).await);
    settle(5).await;
    assert!(discord.count(ANN) > 0, "{:?}", discord.dms());

    drive(&bot, &files).await;
    assert_eq!(bot.children().spawned(), 0);
    assert_eq!(files.traces(), [0, 0, 0, 0, 1]);
    assert_eq!(discord.count(ANSWERED), 1, "{:?}", discord.dms());
}

#[tokio::test(start_paused = true)]
async fn mail_stays_unjudged_and_is_judged_by_the_next_start_with_a_model() {
    let files = files("mail");
    files.put_mail("new", "Fri, 18 Dec 2026 09:00:00 +0900");
    // Six days old in the run with no model, and nine at the next start.
    files.put_mail("old", "Sun, 13 Dec 2026 09:00:00 +0900");
    let discord = Arc::new(StandIn::default());
    let (bot, _) = started(&files, Why::NotThere, &discord);
    drive(&bot, &files).await;
    drop(bot);
    assert_eq!(
        files.count("SELECT count(*) FROM source_observation WHERE source = 'mail'"),
        2
    );
    let judged = "SELECT count(*) FROM event WHERE kind LIKE 'needs_reply%'";
    assert_eq!(files.count(judged), 0);

    let model = Script::default();
    let (bot, _) = bot_with(&files, model.clone(), "2026-12-21T23:00:00Z");
    let b = bot.clone();
    let task = tokio::spawn(async move { b.mail_loop().await });
    settle(300).await;
    task.abort();
    let prompts = model.0.lock().unwrap().clone();
    assert_eq!(prompts.len(), 1, "{prompts:#?}");
    // The prompt names a mail by its date alone.
    assert!(prompts[0].contains("2026-12-18T"), "{}", prompts[0]);
    assert_eq!(files.count(judged), 1);
}

#[test]
fn each_reason_has_its_words_and_says_first_what_to_do_with_a_key() {
    for why in Why::ALL {
        let moves_nothing = matches!(why, Why::Unlisted | Why::Unproven);
        assert_eq!(why.key().is_none(), moves_nothing, "{why:?}");
        assert!(why.found().contains("KUREHA_DESK_DIR"), "{why:?}");
        for words in [why.found(), why.todo()] {
            assert!(
                !words.is_empty() && !words.ends_with('。'),
                "{why:?}: {words}"
            );
        }
    }
    let words: std::collections::BTreeSet<&str> = Why::ALL.map(Why::word).into();
    assert_eq!(words.len(), Why::ALL.len());
}

// ---- the morning list ----

/// The day's calls are used up, by an earlier run of today.
fn use_up(files: &Files) {
    let conn = files.conn();
    for _ in 0..DAY_CAP {
        let now = Timestamp::now().to_string();
        conn.execute("INSERT INTO model_start (at) VALUES (?1)", [now])
            .unwrap();
    }
}

/// The mail and the morning loop, past the list time.
async fn list<M: Model>(bot: &Bot<StandIn, M>) {
    let mut loops = tokio::task::JoinSet::new();
    let b = bot.clone();
    loops.spawn(async move { b.mail_loop().await });
    let b = bot.clone();
    loops.spawn(async move { b.morning_loop(Arc::new(Screen(false))).await });
    settle(3600 + 300).await;
}

#[tokio::test(start_paused = true)]
async fn the_morning_list_does_not_say_that_the_calls_are_used_up() {
    for (name, marked) in [("list-control", false), ("list", true)] {
        let files = files(name);
        files.put_mail("m1", "Fri, 18 Dec 2026 09:00:00 +0900");
        matter(&files.conn(), "listed");
        use_up(&files);
        let (bot, discord) = bot_with(&files, Script::default(), EIGHT);
        if marked {
            bot.children().set_no_model(Why::Unset);
        }
        list(&bot).await;
        assert_eq!(discord.count(LUNCH), 1, "{name}: {:?}", discord.dms());
        let told = usize::from(!marked);
        assert_eq!(discord.count(UNJUDGED), told, "{name}: {:?}", discord.dms());
    }
}

#[tokio::test(start_paused = true)]
async fn a_list_an_earlier_run_left_queued_no_longer_says_so_either() {
    for (name, more) in [("left-with-more", true), ("left-alone", false)] {
        let files = files(name);
        files.put_mail("m1", "Fri, 18 Dec 2026 09:00:00 +0900");
        if more {
            matter(&files.conn(), "listed");
        }
        use_up(&files);
        // An earlier run writes the list, and ends before Discord takes it.
        std::thread::scope(|s| {
            s.spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .start_paused(true)
                    .build()
                    .unwrap();
                runtime.block_on(async {
                    let discord = Arc::new(StandIn {
                        hold: true,
                        ..StandIn::default()
                    });
                    let bot = Bot::with_events(
                        config(),
                        discord,
                        Script::default(),
                        Arc::new(Lines::default()),
                        Arc::new(EventLog::open(&files.db).unwrap()),
                    );
                    set_up(&bot, &files, EIGHT);
                    list(&bot).await;
                });
                runtime.shutdown_background();
            });
        });
        let said = |column: &str| {
            let sql = format!("SELECT coalesce({column}, '') FROM notice WHERE state = 'queued'");
            files.list(&sql)
        };
        // The stored layout names its sections in English.
        let marks = [("body", UNJUDGED), ("layout", "\"Unjudged\"")];
        for (column, mark) in marks {
            let left = said(column);
            assert_eq!(left.len(), 1, "{name}: {left:?}");
            assert!(left[0].contains(mark), "{name}: {left:?}");
            assert_eq!(left[0].contains(LUNCH), more, "{name}: {left:?}");
        }

        let discord = Arc::new(StandIn::default());
        let (bot, _) = started(&files, Why::Unset, &discord);
        if more {
            for (column, mark) in marks {
                let now = said(column);
                assert_eq!(now.len(), 1, "{now:?}");
                assert!(now[0].contains(LUNCH) && !now[0].contains(mark), "{now:?}");
            }
        } else {
            assert_eq!(said("body"), Vec::<String>::new());
            assert_eq!(files.list("SELECT state FROM notice"), ["dropped"]);
        }
        // The first run left no mark, so the record counts as put back and the gate is closed.
        bot.handle(dm("resume")).await.unwrap();
        list(&bot).await;
        let lists = usize::from(more);
        assert_eq!(discord.count(LUNCH), lists, "{name}: {:?}", discord.dms());
        assert_eq!(discord.count(UNJUDGED), 0, "{name}: {:?}", discord.dms());
    }
}

// ---- the DM ----

/// A start with no model that runs its DM's loop for some minutes; gives what the person got.
async fn told(files: &Files, why: Why) -> Vec<String> {
    let discord = Arc::new(StandIn::default());
    let (bot, log) = started(files, why, &discord);
    let task = tokio::spawn({
        let bot = bot.clone();
        async move { bot.no_model_loop().await }
    });
    settle(120).await;
    task.abort();
    let lines = log.0.lock().unwrap().clone();
    assert_eq!(
        lines.iter().filter(|l| l.contains(SECRET)).count(),
        1,
        "{lines:?}"
    );
    discord.dms()
}

#[tokio::test(start_paused = true)]
async fn the_person_is_told_once_for_each_reason_until_a_start_has_a_model() {
    let files = files("dm");
    for (n, (why, times)) in [
        (Why::Unset, 1),
        (Why::Unset, 0),
        (Why::TooWide, 1),
        (Why::Unset, 0),
        (Why::TooWide, 0),
    ]
    .into_iter()
    .enumerate()
    {
        let dms = told(&files, why).await;
        assert_eq!(dms.len(), times, "start {n}: {dms:?}");
        for dm in dms {
            assert!(dm.contains(TOLD) && dm.contains(why.found()), "{dm}");
            assert!(dm.contains(why.todo()) && !dm.contains(SECRET), "{dm}");
            // What happened, then the repair, then what stops and what goes on.
            let at = |words: &str| dm.find(words).unwrap_or_else(|| panic!("{words}: {dm}"));
            let order = [why.found(), "直し方", why.todo(), "止まるもの", "続くもの"].map(at);
            assert!(order.is_sorted(), "{dm}");
        }
    }
    // As a start with a model writes it.
    let now = Timestamp::now();
    store::append(&files.conn(), now, no_model::MODEL_AGAIN, "bot", "").unwrap();
    assert_eq!(no_model::last(&files.conn()).unwrap(), None);
    assert_eq!(
        told(&files, Why::Unset).await.len(),
        1,
        "again after a model"
    );
    assert_eq!(no_model::last(&files.conn()).unwrap(), Some(Why::Unset));

    // Each start left its event, and none holds a path.
    let starts = files.list("SELECT \"ref\" FROM event WHERE kind = 'no_model' ORDER BY id");
    assert_eq!(
        starts,
        ["unset", "unset", "too_wide", "unset", "too_wide", "unset"]
    );
    let holds = |table: &str, text: &str| {
        files.count(&format!(
            "SELECT count(*) FROM {table} WHERE {text} LIKE '%{SECRET}%'"
        ))
    };
    assert_eq!(holds("event", "\"ref\" || detail"), 0);
    assert_eq!(holds("notice", "body"), 0);
}

#[tokio::test(start_paused = true)]
async fn a_dm_that_a_stop_dropped_is_sent_by_the_next_start() {
    let files = files("dm-stop");
    let discord = Arc::new(StandIn::default());
    let (bot, _) = started(&files, Why::Opened, &discord);
    *discord.close_on_open.lock().unwrap() = Some(bot.children().clone());
    let b = bot.clone();
    let task = tokio::spawn(async move { b.no_model_loop().await });
    settle(120).await;
    task.abort();
    assert_eq!(discord.count(TOLD), 0, "{:?}", discord.dms());
    assert_eq!(files.list("SELECT state FROM notice"), ["dropped"]);
    drop(bot);
    assert_eq!(told(&files, Why::Opened).await.len(), 1);
    assert_eq!(told(&files, Why::Opened).await.len(), 0);
}

// ---- the real isolation, each start in a process of its own ----

/// Tells the second process to start.
const TRY: &str = "KUREHA_TEST_NO_MODEL_TRY";
const CAME: &str = "<<came>>";

const DIR: &str = "KUREHA_DESK_DIR";
const DESK: &str = "KUREHA_DESK";

struct Case {
    root: PathBuf,
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn write(path: &Path, content: &str, mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

type Env = Vec<(&'static str, OsString)>;

/// What came of a start: `model`, a reason's word, or `error: ` and why the bot does not start.
type Came = String;

impl Case {
    fn new(name: &str) -> Case {
        let root = std::env::temp_dir().join(format!("kureha-335c-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "store", "outer", "temp"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let root = root.canonicalize().unwrap();
        write(&root.join("token/discord"), "token\n", 0o600);
        write(&root.join("tools/model"), "#!/bin/sh\necho '[]'\n", 0o755);
        write(&root.join("home/.config/makiba/person.key"), "key\n", 0o600);
        Case { root }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    /// A folder with a key in it.
    fn desk(&self, path: &str) -> PathBuf {
        write(&self.at(path).join("key"), "content-secret\n", 0o600);
        self.at(path)
    }

    fn set(&self, folder: &Path) -> Env {
        vec![(DESK, r#"["/bin/echo"]"#.into()), (DIR, folder.into())]
    }

    fn settings<'a>(&self, command: &'a mut Command, env: &Env) -> &'a mut Command {
        let model = serde_json::json!([self.at("tools/model")]).to_string();
        command
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("TMPDIR", self.at("temp"))
            .env("KUREHA_DB", self.at("store/kureha.db"))
            .env("KUREHA_DISCORD_TOKEN_FILE", self.at("token/discord"))
            .env("KUREHA_MODEL", model)
            .envs(env.iter().map(|(k, v)| (*k, v)))
    }

    /// One start, from the isolation to a bot that was sent a message, run after `before`, a line of
    /// the shell in the process that then becomes it.
    // Every wait of the second process has a deadline of its own.
    #[allow(clippy::disallowed_methods)]
    fn start_after(&self, before: &str, env: &Env) -> Came {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", &format!("{before}\nexec \"$@\""), "sh"])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "in_a_process_of_its_own", "--nocapture"]);
        let out = self
            .settings(&mut command, env)
            .env(TRY, "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        let came = said.split_once(CAME).and_then(|(_, a)| a.lines().next());
        came.unwrap_or_else(|| {
            let err = String::from_utf8_lossy(&out.stderr);
            panic!("the second process failed:\n{said}\n{err}")
        })
        .to_string()
    }

    fn start(&self, env: &Env) -> Came {
        self.start_after("", env)
    }

    /// A start of the built program with the folder set, which stops at another setting and so only
    /// writes the folder down.
    // Its person's id is wrong, so it stops by itself.
    #[allow(clippy::disallowed_methods)]
    fn stopped_start(&self, folder: &Path) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kureha"));
        let command = self.settings(command.arg("bot"), &self.set(folder));
        let out = command.env("KUREHA_PERSON_ID", "nobody").output().unwrap();
        assert!(!out.status.success());
        let rows: i64 = store::open(&self.at("store/kureha.db"))
            .unwrap()
            .query_row(
                "SELECT count(*) FROM desk_folder WHERE path = ?1",
                [folder.to_str().unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 1, "{folder:?} is not in the record");
    }
}

/// Not a test of its own: the second process of the others.
#[tokio::test]
async fn in_a_process_of_its_own() {
    if std::env::var_os(TRY).is_none() {
        return;
    }
    let isolated = match Isolation::for_bot_or_no_model() {
        Ok(isolated) => isolated,
        Err(e) => {
            println!("{CAME}error: {}", e.to_string().replace('\n', " "));
            return;
        }
    };
    let why = match &isolated {
        ForBot::Model(_) => None,
        ForBot::NoModel {
            why, person_key, ..
        } => {
            let home = PathBuf::from(std::env::var_os("HOME").unwrap());
            let key = home.join(".config/makiba/person.key");
            assert_eq!(person_key.as_deref(), Some(&*key), "the person key");
            Some(*why)
        }
    };
    let db = store::db_path().unwrap();
    let discord = Arc::new(StandIn::default());
    let argv = vec!["/bin/echo".to_string()];
    let bot = kureha::bot::start(
        isolated,
        |isolation| Ok(ChildModel::isolated(argv, isolation)),
        config(),
        discord.clone(),
        &db,
        Arc::new(Lines::default()),
        Arc::new(EventLog::open(&db).unwrap()),
    )
    .unwrap();
    assert_eq!(bot.children().no_model(), why);
    assert_eq!(no_model::last(&store::open(&db).unwrap()).unwrap(), why);
    if let Some(why) = why {
        bot.handle(dm("hi")).await.unwrap();
        // The answer comes from a task of its own; the count is a hang watchdog.
        for _ in 0..200 {
            if discord.count(ANSWERED) > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let dms = discord.dms();
        assert!(dms.iter().any(|t| t.contains(why.found())), "{dms:?}");
        assert_eq!(bot.children().spawned(), 0);
    }
    println!("{CAME}{}", why.map_or("model", Why::word));
}

/// Whether each start came out as it should.
fn are(got: Vec<(&str, Came, &str)>) {
    let wrong: Vec<_> = got.iter().filter(|(_, came, want)| came != want).collect();
    assert!(
        wrong.is_empty(),
        "(which, what came, what should): {wrong:#?}"
    );
}

#[test]
fn each_reason_files_can_make_gives_a_bot_with_that_reason_and_the_person_key() {
    if !common::sandbox_gate(
        "each_reason_files_can_make_gives_a_bot_with_that_reason_and_the_person_key",
    ) {
        return;
    }
    let mut got = Vec::new();
    let case = Case::new("reasons");
    let mut start = |what: &'static str, env: Env, want: &'static str| {
        got.push((what, case.start(&env), want));
    };
    start("neither setting", vec![], "model");
    start(
        "no folder set",
        vec![(DESK, r#"["/bin/echo"]"#.into())],
        "unset",
    );
    start(
        "a relative path",
        case.set(Path::new("outer/desk")),
        "not_a_path",
    );
    start(
        "no folder there",
        case.set(&case.at("outer/none")),
        "not_there",
    );
    start("the home", case.set(&case.at("home")), "too_wide");
    start(
        "in a system folder",
        vec![(DIR, "/usr/share/none".into())],
        "within",
    );
    let named = case.desk("outer/デスク");
    start("a name no rule holds", case.set(&named), "name");
    start("a good folder", case.set(&case.desk("outer/good")), "model");
    // Of these the folder is written down, and followed from then on: a record of its own each.
    let shut = Case::new("reasons-shut");
    let desk = shut.desk("outer/desk");
    write(&desk.join("jobs/1"), "content-secret\n", 0o600);
    let mode = |m| {
        let mode = std::fs::Permissions::from_mode(m);
        std::fs::set_permissions(desk.join("jobs"), mode).unwrap();
    };
    mode(0o000);
    let refused = std::fs::read_dir(desk.join("jobs")).is_err();
    got.push(("not listed", shut.start(&shut.set(&desk)), "unlisted"));
    mode(0o700);
    assert!(refused, "this user (root?) lists every folder");
    let linked = Case::new("reasons-linked");
    let desk = linked.desk("outer/desk");
    let outside = linked.at("outer/outside");
    std::fs::hard_link(desk.join("key"), &outside).unwrap();
    got.push((
        "a hard link",
        linked.start(&linked.set(&desk)),
        "second_name",
    ));
    got.push(("the settings gone", linked.start(&vec![]), "second_name"));
    std::fs::remove_file(&outside).unwrap();
    got.push(("the link gone", linked.start(&vec![]), "model"));
    are(got);
}

#[test]
fn a_folder_of_the_record_that_leads_elsewhere_has_a_reason_of_its_own() {
    if !common::sandbox_gate("a_folder_of_the_record_that_leads_elsewhere_has_a_reason_of_its_own")
    {
        return;
    }
    let case = Case::new("turned");
    let (desk, link) = (case.desk("outer/desk"), case.at("outer/link"));
    symlink(&desk, &link).unwrap();
    let mut got = vec![("as it was", case.start(&case.set(&link)), "model")];
    for (what, place, want) in [
        (
            "in a system folder",
            PathBuf::from("/usr/share/none"),
            "within_recorded",
        ),
        ("a system folder", "/usr/share".into(), "too_wide_recorded"),
        (
            "a name no rule holds",
            case.desk("outer/デスク"),
            "name_recorded",
        ),
    ] {
        std::fs::remove_file(&link).unwrap();
        symlink(place, &link).unwrap();
        got.push((what, case.start(&vec![]), want));
    }
    std::fs::remove_file(&link).unwrap();
    symlink(&desk, &link).unwrap();
    got.push(("put back", case.start(&vec![]), "model"));
    are(got);
}

#[test]
fn the_models_command_in_the_folder_is_one_reason_before_it_is_recorded_and_another_after() {
    if !common::sandbox_gate(
        "the_models_command_in_the_folder_is_one_reason_before_it_is_recorded_and_another_after",
    ) {
        return;
    }
    let mut got = Vec::new();
    let inside = |case: &Case, env: Env| -> Env {
        let model = serde_json::json!([case.at("outer/desk/model")]).to_string();
        [env, vec![("KUREHA_MODEL", model.into())]].concat()
    };
    // Never written down: the setting is what to change.
    let case = Case::new("command-new");
    let desk = case.desk("outer/desk");
    write(&desk.join("model"), "#!/bin/sh\n", 0o755);
    let other = case.desk("outer/other");
    got.push((
        "new",
        case.start(&inside(&case, case.set(&desk))),
        "too_wide",
    ));
    let changed = inside(&case, case.set(&other));
    got.push(("new, the setting changed", case.start(&changed), "model"));

    // Written down by a start that then stopped: a change of the setting repairs nothing.
    let case = Case::new("command-recorded");
    let desk = case.desk("outer/desk");
    case.stopped_start(&desk);
    write(&desk.join("model"), "#!/bin/sh\n", 0o755);
    let other = case.desk("outer/other");
    let recorded = "too_wide_recorded";
    got.push((
        "recorded",
        case.start(&inside(&case, case.set(&desk))),
        recorded,
    ));
    let changed = inside(&case, case.set(&other));
    got.push((
        "recorded, the setting changed",
        case.start(&changed),
        recorded,
    ));
    std::fs::remove_file(desk.join("model")).unwrap();
    got.push((
        "the command moved out",
        case.start(&case.set(&desk)),
        "model",
    ));
    are(got);
}

#[test]
fn a_folder_at_a_name_the_starts_own_folders_take_keeps_its_files() {
    if !common::sandbox_gate("a_folder_at_a_name_the_starts_own_folders_take_keeps_its_files") {
        return;
    }
    let case = Case::new("own-names");
    // `$$` stays the process id of what the shell becomes.
    let before = format!(
        "at=\"$TMPDIR/kureha-isolated-$$\"\n\
         for d in \"$at-0\" \"$at-0-proof\" \"$at-1-proof\"; do\n\
         mkdir \"$d\" && echo content-secret > \"$d/key\" || exit 1\n\
         done\n\
         export {DIR}=\"$at-0\""
    );
    let came = case.start_after(&before, &vec![(DESK, r#"["/bin/echo"]"#.into())]);
    let mut left: Vec<String> = std::fs::read_dir(case.at("temp"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .inspect(|dir| {
            let key = std::fs::read_to_string(dir.join("key"));
            assert_eq!(key.ok().as_deref(), Some("content-secret\n"), "{dir:?}");
        })
        .map(|dir| {
            let name = dir.file_name().unwrap().to_str().unwrap().to_string();
            name.splitn(4, '-').nth(3).unwrap().to_string()
        })
        .collect();
    left.sort();
    are(vec![("its own name", came, "within")]);
    assert_eq!(left, ["0", "0-proof", "1-proof"]);
}

#[test]
fn a_start_that_fails_without_the_folder_too_gives_no_bot() {
    if !common::sandbox_gate("a_start_that_fails_without_the_folder_too_gives_no_bot") {
        return;
    }
    let case = Case::new("both");
    let token = case.at("token/discord");
    if cfg!(target_os = "macos") {
        std::fs::hard_link(&token, case.at("token/second")).unwrap();
    } else {
        std::fs::remove_file(&token).unwrap();
    }
    let came = case.start(&vec![(DESK, r#"["/bin/echo"]"#.into())]);
    assert!(came.starts_with("error: "), "{came}");
    // It says what has to be repaired first.
    assert!(!came.contains(DIR), "{came}");
}
