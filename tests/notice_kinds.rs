//! kureha#166: every kind of notice (`NoticeKind::ALL`) takes the same paths: live delivery, the
//! cancel of a stop (in the outbox's memory, and in the record), the replay at a restart, and
//! the day's cap of non-urgent notices. A kind added to the list does not build here until this
//! test drives it: `scenario` matches on the kind without a default arm.
//!
//! A row is written in the shape its writer leaves, with the writer's own constants; the loops
//! that own the kinds then run as `kureha bot` runs them. All text is made up.

use jiff::Timestamp;
use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use kureha::Error;
use kureha::bot::checks::Checks;
use kureha::bot::gate::{self, OFFERED_EVENT};
use kureha::bot::no_model::{self, Why};
use kureha::bot::{
    AtStart, Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Log, Model,
    ModelError, NoticeKind, Outgoing, Source, draft, money,
};
use kureha::store::{self, DayCap, EventLog};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

#[path = "common/note.rs"]
mod note;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
/// 08:00 in the person's zone (UTC+9).
const EIGHT: &str = "2026-12-18T23:00:00Z";
const ANN: &str = "ann@example.com";

/// Discord stand-in. With `hold`, the send of a chat answer (`echo: ...`) never returns, so every
/// notice after it waits in the outbox.
struct StandIn {
    hold: bool,
    sent: Mutex<Vec<Outgoing>>,
    /// The gate to close when the DM channel is opened: a stop that comes between a loop's check
    /// of the gate and its hand-over.
    close_on_open: Mutex<Option<Arc<Children>>>,
    /// Lets the held send return.
    release: tokio::sync::Notify,
}

impl StandIn {
    fn new(hold: bool) -> Arc<Self> {
        Arc::new(StandIn {
            hold,
            sent: Mutex::new(Vec::new()),
            close_on_open: Mutex::new(None),
            release: tokio::sync::Notify::new(),
        })
    }
    /// The sends so far that are not a chat answer.
    fn notices(&self) -> Vec<Outgoing> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|m| !m.text.starts_with("echo:"))
            .cloned()
            .collect()
    }
    fn chat_sends(&self) -> usize {
        let sent = self.sent.lock().unwrap();
        sent.iter().filter(|m| m.text.starts_with("echo:")).count()
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        let chat = msg.text.starts_with("echo:");
        self.sent.lock().unwrap().push(msg);
        if self.hold && chat {
            self.release.notified().await;
        }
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

/// Answers a chat "hi" with an echo, and anything else as the partner raising one notice on
/// row 7.
struct Mixed;

impl Model for Mixed {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        if note::without(&prompt) == "hi" {
            return Ok("echo: hi".to_string());
        }
        Ok(
            r#"[{"decide": "Answer r1", "why_now": "It blocks two.", "observation_ids": [7]}]"#
                .to_string(),
        )
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct TestClock {
    base: Timestamp,
    start: tokio::time::Instant,
}

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        let elapsed = jiff::SignedDuration::try_from(self.start.elapsed()).unwrap();
        self.base.checked_add(elapsed).unwrap()
    }
}

/// makiba's screen: entry 7 pending, or nothing pending.
struct Screen(bool);

impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        let entries = if self.0 {
            r#"{"id": 7, "version": "v7", "task_id": "r1-7", "project": "a", "age_s": 60, "recommended_answer": "yes"}"#
        } else {
            ""
        };
        Ok(format!(
            r#"{{"interface": 3, "model": {{"answers": {{"entries": [{entries}]}}}}}}"#
        ))
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
}

fn fresh_db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("notice-kinds-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn at(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn make_bot(path: &Path, discord: &Arc<StandIn>) -> Bot<StandIn, Mixed> {
    let bot = Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        Mixed,
        Arc::new(Quiet),
        Arc::new(EventLog::open(path).unwrap()),
    );
    bot.set_clock(Arc::new(TestClock {
        base: at(EIGHT),
        start: tokio::time::Instant::now(),
    }));
    bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
    bot.set_list_times(Vec::new());
    // No check of the gate, so no DM that one is not in use among the notices counted here.
    bot.set_checks(Checks::default());
    bot
}

/// The loops `kureha bot` runs, with no list time and nothing pending: they hand over and
/// replay what is in the record, and write nothing of their own.
struct Owners(Vec<JoinHandle<()>>);

impl Drop for Owners {
    fn drop(&mut self) {
        for t in &self.0 {
            t.abort();
        }
    }
}

fn owners(bot: &Bot<StandIn, Mixed>, path: &Path) -> Owners {
    let empty = Arc::new(Screen(false));
    let mut tasks = Vec::new();
    let (b, s, conn) = (bot.clone(), empty.clone(), store::open(path).unwrap());
    tasks.push(tokio::spawn(async move {
        b.announce_loop(s, conn, Duration::from_secs(1)).await
    }));
    let (b, s) = (bot.clone(), empty.clone());
    tasks.push(tokio::spawn(async move { b.morning_loop(s).await }));
    let b = bot.clone();
    tasks.push(tokio::spawn(async move { b.promise_loop().await }));
    let (b, s, db) = (bot.clone(), empty, path.to_path_buf());
    tasks.push(tokio::spawn(async move { b.notice_loop(s, db).await }));
    let (b, db) = (bot.clone(), path.to_path_buf());
    tasks.push(tokio::spawn(async move { b.money_loop(db).await }));
    let b = bot.clone();
    tasks.push(tokio::spawn(async move { b.no_model_loop().await }));
    let b = bot.clone();
    tasks.push(tokio::spawn(async move { gate::run(b).await }));
    Owners(tasks)
}

/// Only the loop that owns `kind`'s queued rows (a kind a start sends). Its own open of the DM is
/// then the one that closes the gate in the closed-gate test, between its check and its hand-over,
/// whatever order the other loops would run in. No default arm: a new kind stops the build.
fn owner_of(kind: NoticeKind, bot: &Bot<StandIn, Mixed>, path: &Path) -> Owners {
    let empty = Arc::new(Screen(false));
    let b = bot.clone();
    let task = match kind {
        NoticeKind::PendingList | NoticeKind::DraftRefusal => {
            let (s, conn) = (empty, store::open(path).unwrap());
            tokio::spawn(async move { b.announce_loop(s, conn, Duration::from_secs(1)).await })
        }
        NoticeKind::MorningList => tokio::spawn(async move { b.morning_loop(empty).await }),
        NoticeKind::Return => tokio::spawn(async move { b.promise_loop().await }),
        NoticeKind::MoneyCap => {
            let db = path.to_path_buf();
            tokio::spawn(async move { b.money_loop(db).await })
        }
        NoticeKind::Partner
        | NoticeKind::Gate
        | NoticeKind::RefusedHost
        | NoticeKind::NoModel
        | NoticeKind::Reminder => {
            unreachable!("{kind:?} is not sent at a start")
        }
    };
    Owners(vec![task])
}

fn dm(text: &str) -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: PERSON,
        text: text.into(),
    }
}

/// Lets `secs` of the paused clock pass, a step at a time; after each step the blocking pool
/// gets a real moment, so the loops' reads of the record are not outrun by the clock when the
/// machine is busy.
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

/// The notice rows: (state, body).
fn rows(path: &Path) -> Vec<(String, String)> {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT state, body FROM notice ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn count_state(path: &Path, state: &str) -> usize {
    rows(path).iter().filter(|(s, _)| s == state).count()
}

/// How a kind is written down and driven.
struct Scenario {
    /// Writes one queued notice of the kind as its writer does; returns its body. A kind with no
    /// row writes nothing and returns `None`.
    seed: fn(&Connection, &str) -> Option<String>,
    /// Drives one notice of the kind through the real writer of a running bot, with the owners'
    /// loops where the kind has one: returns the text that marks it among the sends.
    live: Live,
}

/// A queued notice row, written at `now` with `body`.
fn notice_row(c: &Connection, body: &str) -> i64 {
    c.execute(
        "INSERT INTO notice (state, body, created_at) VALUES ('queued', ?1, ?2)",
        params![body, EIGHT],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn event(c: &Connection, kind: &str, reference: &str, detail: &str) {
    store::append(c, at(EIGHT), kind, reference, detail).unwrap();
}

fn seed_pending(c: &Connection, body: &str) -> Option<String> {
    let id = notice_row(c, body);
    event(
        c,
        "notice_queued",
        &store::notice_ref(at(EIGHT)),
        &format!("1 new observation(s), notice {id}"),
    );
    Some(body.to_string())
}

fn seed_morning(c: &Connection, body: &str) -> Option<String> {
    let id = notice_row(c, body);
    c.execute(
        "INSERT INTO list_slot (slot, notice_id) VALUES (?1, ?2)",
        params![format!("2026-12-19 09:00 #{id}"), id],
    )
    .unwrap();
    Some(body.to_string())
}

fn seed_return(c: &Connection, body: &str) -> Option<String> {
    let id = notice_row(c, body);
    c.execute(
        "INSERT INTO return_notice (notice_id, \"ref\") VALUES (?1, ?2)",
        params![id, format!("promise-dm@{EIGHT}#{id}")],
    )
    .unwrap();
    Some(body.to_string())
}

fn seed_partner(c: &Connection, body: &str) -> Option<String> {
    let id = notice_row(c, body);
    event(
        c,
        "notice_queued",
        &format!("{}notice 2026-12-19 09:00#{id}", store::PARTNER_NOTICE_REF),
        "partner notice resting on rows 7",
    );
    Some(body.to_string())
}

fn seed_money(c: &Connection, body: &str) -> Option<String> {
    let id = notice_row(c, body);
    event(c, money::TOLD, &format!("day@2026-12-19#{id}"), "day cap");
    Some(body.to_string())
}

fn seed_gate(c: &Connection, body: &str) -> Option<String> {
    let id = notice_row(c, body);
    event(c, OFFERED_EVENT, "approval@1", &format!("notice={id}"));
    Some(body.to_string())
}

fn seed_refusal(c: &Connection, body: &str) -> Option<String> {
    let id = notice_row(c, body);
    event(
        c,
        draft::TOLD,
        "matter@1",
        &format!("outcome=x notice={id}"),
    );
    Some(body.to_string())
}

fn seed_no_model(c: &Connection, body: &str) -> Option<String> {
    let id = notice_row(c, body);
    event(c, no_model::TOLD, &format!("unset#{id}"), "");
    Some(body.to_string())
}

/// The receipt of a reminder that waits for the next day.
fn seed_reminder(c: &Connection, body: &str) -> Option<String> {
    let due = "2026-12-20T08:00:00Z";
    c.execute(
        "INSERT INTO reminder (account, name, body, state, choices, due_at, late, made_at)
         VALUES (1, ?1, ?1, 'waiting', '', ?2, 0, ?3)",
        params![body, due, EIGHT],
    )
    .unwrap();
    let reminder = c.last_insert_rowid();
    let id = notice_row(c, body);
    c.execute(
        "INSERT INTO reminder_notice (notice_id, account, reminder_id, what, due_at)
         VALUES (?1, 1, ?2, 'receipt', ?3)",
        params![id, reminder, due],
    )
    .unwrap();
    Some(body.to_string())
}

fn seed_none(_: &Connection, _: &str) -> Option<String> {
    None
}

type Live = for<'a> fn(
    &'a Bot<StandIn, Mixed>,
    &'a Path,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = &'static str> + 'a>>;

fn live_pending<'a>(
    bot: &'a Bot<StandIn, Mixed>,
    path: &'a Path,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = &'static str> + 'a>> {
    Box::pin(async move {
        let mut conn = store::open(path).unwrap();
        let source = Arc::new(Screen(true));
        assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
        // The sender is a task of its own: the send comes after the call returns.
        settle(5).await;
        "r1-7"
    })
}

macro_rules! live_from_loops {
    ($name:ident, $seed:ident, $body:expr) => {
        fn $name<'a>(
            bot: &'a Bot<StandIn, Mixed>,
            path: &'a Path,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = &'static str> + 'a>> {
            Box::pin(async move {
                let _loops = owners(bot, path);
                settle(5).await;
                $seed(&store::open(path).unwrap(), $body);
                settle(130).await;
                $body
            })
        }
    };
}

live_from_loops!(live_morning, seed_morning, "MORNING-LIST-166");
live_from_loops!(live_return, seed_return, "RETURN-166");
live_from_loops!(live_money, seed_money, "MONEY-CAP-166");

fn live_partner<'a>(
    bot: &'a Bot<StandIn, Mixed>,
    path: &'a Path,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = &'static str> + 'a>> {
    Box::pin(async move {
        bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
        let looper = bot.clone();
        let db = path.to_path_buf();
        let task =
            tokio::spawn(async move { looper.notice_loop(Arc::new(Screen(true)), db).await });
        settle(3600 + 150).await;
        task.abort();
        "Answer r1"
    })
}

/// A mail from Ann, its needs-reply matter, a draft back to her and the person's approval of it.
fn approved(c: &Connection) -> i64 {
    let body = "Friday works for me.";
    let detail = serde_json::json!({ "thread": "t1", "from": ANN, "subject": "Lunch" }).to_string();
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', '<m1@example.com>', 'v1', 'Lunch on Friday?', ?1, '2026-12-20T09:00:00Z')",
        params![detail],
    )
    .unwrap();
    let row = c.last_insert_rowid();
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', 'Lunch', ?1, 'open', 'ai', '2026-12-20T09:00:00Z')",
        [row],
    )
    .unwrap();
    let matter = c.last_insert_rowid();
    let recipients = serde_json::json!([ANN]).to_string();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, ?3, 'v1', '2026-12-20T09:30:00Z')",
        params![matter, body, recipients],
    )
    .unwrap();
    let draft = c.last_insert_rowid();
    c.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
         VALUES (1, ?1, ?2, ?3, 'v1', 'discord_button', '2026-12-20T09:40:00Z')",
        params![draft, body, recipients],
    )
    .unwrap();
    let approval = c.last_insert_rowid();
    c.execute(
        "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, source_version, at)
         VALUES (1, ?1, 'bound', ?2, ?3, 'v1', '2026-12-20T09:40:00Z')",
        params![draft, body, recipients],
    )
    .unwrap();
    let shown_row = c.last_insert_rowid();
    store::append(
        c,
        at("2026-12-20T09:40:00Z"),
        "approval_bound",
        &approval.to_string(),
        &serde_json::json!({ "shown": shown_row }).to_string(),
    )
    .unwrap();
    approval
}

fn live_gate<'a>(
    bot: &'a Bot<StandIn, Mixed>,
    path: &'a Path,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = &'static str> + 'a>> {
    Box::pin(async move {
        approved(&store::open(path).unwrap());
        gate::pass(bot, true).await;
        settle(5).await;
        ann_marker()
    })
}

fn ann_marker() -> &'static str {
    ANN
}

fn live_refusal<'a>(
    bot: &'a Bot<StandIn, Mixed>,
    path: &'a Path,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = &'static str> + 'a>> {
    // The draft pass writes this row and hands it over itself (tests/draft_pass.rs drives that
    // writer); here the row is one an earlier pass left `queued`, which a start replays.
    Box::pin(async move {
        seed_refusal(&store::open(path).unwrap(), "DRAFT-REFUSED-166");
        let mut conn = store::open(path).unwrap();
        bot.resend_queued(&mut conn).await.unwrap();
        settle(5).await;
        "DRAFT-REFUSED-166"
    })
}

fn live_refused_host<'a>(
    bot: &'a Bot<StandIn, Mixed>,
    _: &'a Path,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = &'static str> + 'a>> {
    Box::pin(async move {
        let looper = bot.clone();
        tokio::spawn(async move { looper.egress_loop(vec!["api.example.com".into()]).await });
        settle(1).await;
        bot.children().note_refused(Some("login.test".into()));
        settle(5).await;
        "login.test"
    })
}

fn live_no_model<'a>(
    bot: &'a Bot<StandIn, Mixed>,
    path: &'a Path,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = &'static str> + 'a>> {
    Box::pin(async move {
        bot.children().set_no_model(Why::Unset);
        let _loops = owners(bot, path);
        settle(130).await;
        "KUREHA_DESK_DIR"
    })
}

fn live_reminder<'a>(
    bot: &'a Bot<StandIn, Mixed>,
    path: &'a Path,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = &'static str> + 'a>> {
    Box::pin(async move {
        let _loops = owners(bot, path);
        settle(5).await;
        let ask = dm("明日の夕方に、振り込みのこと言って");
        bot.handle(ask).await.unwrap();
        settle(130).await;
        "振り込み"
    })
}

/// Whether the owner of `kind` makes a notice again that a stop or a restart dropped. Only what the
/// person asked for themself is (kureha#359): the reminder still waits, so its DM is still owed.
fn comes_again(kind: NoticeKind) -> bool {
    kind == NoticeKind::Reminder
}

/// The one place each kind is matched: no default arm, so a new kind stops the build here.
fn scenario(kind: NoticeKind) -> Scenario {
    match kind {
        NoticeKind::PendingList => Scenario {
            seed: seed_pending,
            live: live_pending,
        },
        NoticeKind::MorningList => Scenario {
            seed: seed_morning,
            live: live_morning,
        },
        NoticeKind::Return => Scenario {
            seed: seed_return,
            live: live_return,
        },
        NoticeKind::Partner => Scenario {
            seed: seed_partner,
            live: live_partner,
        },
        NoticeKind::MoneyCap => Scenario {
            seed: seed_money,
            live: live_money,
        },
        NoticeKind::Gate => Scenario {
            seed: seed_gate,
            live: live_gate,
        },
        NoticeKind::DraftRefusal => Scenario {
            seed: seed_refusal,
            live: live_refusal,
        },
        NoticeKind::RefusedHost => Scenario {
            seed: seed_none,
            live: live_refused_host,
        },
        NoticeKind::NoModel => Scenario {
            seed: seed_no_model,
            live: live_no_model,
        },
        NoticeKind::Reminder => Scenario {
            seed: seed_reminder,
            live: live_reminder,
        },
    }
}

fn marked(discord: &StandIn, marker: &str) -> usize {
    discord
        .notices()
        .iter()
        .filter(|m| m.text.contains(marker))
        .count()
}

/// Asserts `n` sends carry `marker`.
fn expect_sends(discord: &StandIn, kind: NoticeKind, marker: &str, n: usize) {
    let got = marked(discord, marker);
    assert_eq!(got, n, "{kind:?}: {:?}", discord.notices());
}

/// Asserts `n` notice rows are in `state`.
fn expect_rows(path: &Path, kind: NoticeKind, state: &str, n: usize) {
    assert_eq!(count_state(path, state), n, "{kind:?}: {:?}", rows(path));
}

#[test]
fn the_list_holds_each_kind_once_and_its_facts_agree() {
    let mut seen = std::collections::HashSet::new();
    for kind in NoticeKind::ALL {
        assert!(seen.insert(format!("{kind:?}")), "{kind:?} is listed twice");
        // A kind with no row replays nothing; every other kind is sent or dropped at a start.
        assert_eq!(
            kind.has_row(),
            kind.at_start() != AtStart::NoRow,
            "{kind:?}"
        );
        assert!(!kind.counts_to_cap() || kind.has_row(), "{kind:?}");
        // The scenario's seed writes a row exactly when the kind has one.
        let path = fresh_db(&format!("facts-{kind:?}"));
        let conn = store::open(&path).unwrap();
        assert_eq!(
            (scenario(kind).seed)(&conn, "body").is_some(),
            kind.has_row()
        );
    }
    assert_eq!(seen.len(), NoticeKind::ALL.len());
}

/// The day's cap counts exactly the kinds that say they count.
#[test]
fn the_daily_cap_counts_the_kinds_that_say_so() {
    for kind in NoticeKind::ALL {
        let path = fresh_db(&format!("cap-{kind:?}"));
        let conn = store::open(&path).unwrap();
        (scenario(kind).seed)(&conn, "body");
        let day = DayCap {
            from: at("2026-12-18T15:00:00Z"),
            to: at("2026-12-19T15:00:00Z"),
            limit: 9,
        };
        assert_eq!(
            store::non_urgent_count(&conn, day).unwrap(),
            u32::from(kind.counts_to_cap()),
            "{kind:?}"
        );
    }
}

/// A kind is delivered once by the bot running, and what it delivered is marked sent.
#[test]
fn each_kind_is_delivered_live_once() {
    for kind in NoticeKind::ALL {
        let path = fresh_db(&format!("live-{kind:?}"));
        let discord = StandIn::new(false);
        runtime().block_on(async {
            let bot = make_bot(&path, &discord);
            let marker = (scenario(kind).live)(&bot, &path).await;
            expect_sends(&discord, kind, marker, 1);
            if kind.has_row() {
                expect_rows(&path, kind, "queued", 0);
                expect_rows(&path, kind, "sent", 1);
            }
        });
    }
}

/// A stop cancels what the outbox holds: it is not sent, and its row is `dropped`. Of a kind that
/// comes again, its owner sends one new notice after the resume.
#[test]
fn a_stop_cancels_each_kind_the_outbox_holds() {
    for kind in NoticeKind::ALL {
        let path = fresh_db(&format!("memory-{kind:?}"));
        let discord = StandIn::new(true);
        runtime().block_on(async {
            let bot = make_bot(&path, &discord);
            // A chat answer whose send hangs: what is queued after it waits in the outbox.
            bot.handle(dm("hi")).await.unwrap();
            settle(1).await;
            assert_eq!(discord.chat_sends(), 1);
            let marker = (scenario(kind).live)(&bot, &path).await;
            expect_sends(&discord, kind, marker, 0);
            bot.handle(dm("stop")).await.unwrap();
            settle(10).await;
            let again = usize::from(comes_again(kind));
            if comes_again(kind) {
                expect_rows(&path, kind, "dropped", 1);
            }
            let _loops = comes_again(kind).then(|| owners(&bot, &path));
            // The held send returns and the person resumes: what the stop cancelled is not sent.
            bot.handle(dm("resume")).await.unwrap();
            discord.release.notify_waiters();
            settle(200).await;
            expect_sends(&discord, kind, marker, again);
            expect_rows(&path, kind, "queued", 0);
            if comes_again(kind) {
                expect_rows(&path, kind, "dropped", 1);
                expect_rows(&path, kind, "sent", 1);
            }
        });
    }
}

/// A stop also cancels a row the outbox never held: after it, neither a restart nor a resume
/// sends it. Of a kind that comes again, its owner sends one new notice.
#[test]
fn a_stop_cancels_each_kinds_queued_row_in_the_record() {
    for kind in NoticeKind::ALL {
        let again = usize::from(comes_again(kind));
        let path = fresh_db(&format!("record-{kind:?}"));
        let body = format!("RECORD-{kind:?}-166");
        let seeded = (scenario(kind).seed)(&store::open(&path).unwrap(), &body);
        let discord = StandIn::new(false);
        runtime().block_on(async {
            let bot = make_bot(&path, &discord);
            bot.handle(dm("stop")).await.unwrap();
            settle(5).await;
        });
        if seeded.is_some() {
            expect_rows(&path, kind, "dropped", 1);
            expect_rows(&path, kind, "queued", 0);
        }
        // The restart keeps the gate closed; the resume word opens it; the loops run.
        let discord = StandIn::new(false);
        runtime().block_on(async {
            let bot = make_bot(&path, &discord);
            assert!(!bot.children().is_open());
            bot.handle(dm("resume")).await.unwrap();
            settle(1).await;
            let _loops = owners(&bot, &path);
            settle(200).await;
            expect_sends(&discord, kind, &body, again);
        });
        if seeded.is_some() {
            expect_rows(&path, kind, "sent", again);
            expect_rows(&path, kind, "dropped", 1);
        }
    }
}

/// A restart takes over what an earlier run left `queued`, as its kind says: sent once, or
/// dropped for its owner to make again.
#[test]
fn a_restart_replays_each_kind_as_its_kind_says() {
    for kind in NoticeKind::ALL {
        let path = fresh_db(&format!("replay-{kind:?}"));
        let body = format!("REPLAY-{kind:?}-166");
        let seeded = (scenario(kind).seed)(&store::open(&path).unwrap(), &body);
        let discord = StandIn::new(false);
        runtime().block_on(async {
            let bot = make_bot(&path, &discord);
            let _loops = owners(&bot, &path);
            settle(200).await;
        });
        match (kind.at_start(), seeded) {
            (AtStart::Sent, Some(_)) => {
                expect_sends(&discord, kind, &body, 1);
                expect_rows(&path, kind, "sent", 1);
            }
            (AtStart::Dropped, Some(_)) => {
                let again = usize::from(comes_again(kind));
                expect_sends(&discord, kind, &body, again);
                expect_rows(&path, kind, "sent", again);
                expect_rows(&path, kind, "dropped", 1);
            }
            (AtStart::NoRow, None) => expect_sends(&discord, kind, &body, 0),
            (at, seeded) => panic!("{kind:?}: {at:?} with seed {seeded:?}"),
        }
    }
}

/// A stop that closes the gate between a loop's check and its hand-over: the outbox refuses the
/// notice, and its row is `dropped`, not left `queued` for a restart or a resume to send.
#[test]
fn a_notice_the_closed_gate_refused_is_dropped_for_each_kind_a_loop_hands_over() {
    for kind in NoticeKind::ALL {
        if kind.at_start() != AtStart::Sent {
            continue;
        }
        let path = fresh_db(&format!("refused-{kind:?}"));
        let body = format!("REFUSED-{kind:?}-166");
        (scenario(kind).seed)(&store::open(&path).unwrap(), &body).unwrap();
        let discord = StandIn::new(false);
        runtime().block_on(async {
            let bot = make_bot(&path, &discord);
            *discord.close_on_open.lock().unwrap() = Some(bot.children().clone());
            // The owner alone first: its own open of the DM closes the gate between its check
            // and its hand-over. Then every loop, under the closed gate.
            let _owner = owner_of(kind, &bot, &path);
            settle(5).await;
            assert!(!bot.children().is_open());
            let _loops = owners(&bot, &path);
            settle(200).await;
            assert!(!bot.children().is_open());
        });
        expect_sends(&discord, kind, &body, 0);
        expect_rows(&path, kind, "queued", 0);
        expect_rows(&path, kind, "dropped", 1);
    }
}
