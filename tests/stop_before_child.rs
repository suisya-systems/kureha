//! kureha#483: work that began before a "stop" starts no model child and sends nothing, also when a
//! resume has followed by the time the child would start. A message begins as it arrives, a timer's
//! work with its pass; each place that asks the model is here.
//!
//! The stop comes right before the child is started, unless a test says otherwise: in the model's own
//! call, past every other look at the gate. No makiba, no network; the model is a shell line behind
//! the money caps, and `spawned` counts the processes. All mail and entries are made up.

#[path = "common/decisions.rs"]
mod decisions;

use decisions::*;
use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use kureha::bot::money::{Price, Priced, Settings};
use kureha::bot::{
    Bot, ChildModel, Children, Config, Model, ModelError, Source, about_you, awaited, methods,
};
use kureha::store::{self, EventLog, Who};
use rusqlite::{Connection, params};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ME: &str = "me@example.com";
const ANN: &str = "ann@example.com";
const ADDR: &str = "127.0.0.1:4000";
/// What a call costs, in millionths.
const PRICE: i64 = 1_000;
/// The person's next day.
const TOMORROW: &str = "2026-12-27T05:05:00Z";
/// What a talk that a stop left unanswered is told, behind the stop's reply (kureha#488).
const NOT_ANSWERED: &str = "停止したので、答えていません。もう一度送ってください。";

/// A real child, with something done right before it is started, once.
#[derive(Clone)]
struct Before {
    child: ChildModel,
    act: Arc<Mutex<Option<Act>>>,
}

impl Model for Before {
    async fn ask(&self, children: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        let act = self.act.lock().unwrap().take();
        if let Some(act) = act {
            act();
        }
        self.child.ask(children, prompt).await
    }
}

struct Set {
    bot: Bot<StandIn, Priced<Before>>,
    discord: Arc<StandIn>,
    wall: Arc<Wall>,
    act: Arc<Mutex<Option<Act>>>,
    dir: PathBuf,
}

fn set(name: &str) -> Set {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("stop-before-child-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    for folder in ["cur", "new"] {
        std::fs::create_dir_all(dir.join("mail").join(folder)).unwrap();
    }
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    let argv = ["sh", "-c", "cat >/dev/null; echo an answer"];
    let act: Arc<Mutex<Option<Act>>> = Arc::default();
    let model = Before {
        child: ChildModel::new(argv.map(String::from).to_vec()),
        act: act.clone(),
    };
    let price = Price {
        currency: "USD".to_string(),
        per_call_micros: PRICE,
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
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(300),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::with_events(
        config,
        discord.clone(),
        Priced::new(model, &path, settings).unwrap(),
        Arc::new(Lines::default()),
        Arc::new(EventLog::open(&path).unwrap()),
    );
    let wall = Arc::new(Wall {
        now: Mutex::new(NOW.parse().unwrap()),
        act: Mutex::default(),
    });
    bot.set_clock(wall.clone());
    bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
    bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    bot.set_handover_model(Some("m1".to_string()));
    Set {
        bot,
        discord,
        wall,
        act,
        dir,
    }
}

impl Set {
    fn conn(&self) -> Connection {
        store::open(&self.dir.join("kureha.db")).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// The calls counted today, and what they cost.
    fn paid(&self) -> (i64, i64) {
        (
            self.count("SELECT count(*) FROM model_start"),
            self.count("SELECT coalesce(sum(amount_micros), 0) FROM spend"),
        )
    }

    fn spawned(&self) -> u64 {
        self.bot.children().spawned()
    }

    /// Has `act` done right before the next child would start.
    fn before_the_child(&self, act: Act) {
        *self.act.lock().unwrap() = Some(act);
    }

    fn acted(&self) -> bool {
        self.act.lock().unwrap().is_none()
    }

    /// The person's `words`, each carried out whole on another thread while the caller waits; only for
    /// a runtime of several threads.
    fn says(&self, words: &'static [&'static str]) -> Act {
        let (bot, runtime) = (self.bot.clone(), tokio::runtime::Handle::current());
        Box::new(move || {
            let all = std::thread::spawn(move || {
                for word in words {
                    let task = {
                        let _in = runtime.enter();
                        bot.handle(dm(word))
                    };
                    runtime.block_on(task).unwrap();
                }
            });
            all.join().unwrap();
        })
    }

    /// The gate closed and opened, as a stop and a resume leave it.
    fn closes_and_opens(&self) -> Act {
        let gate = self.bot.children().clone();
        Box::new(move || {
            gate.set_open(false);
            gate.set_open(true);
        })
    }

    fn texts(&self) -> Vec<String> {
        let sent = self.discord.messages.lock().unwrap().clone();
        sent.into_iter().map(|m| m.text).collect()
    }

    /// What was sent, once whatever is on its way had the time to arrive.
    async fn sent(&self) -> Vec<String> {
        tokio::time::sleep(Duration::from_millis(500)).await;
        self.texts()
    }

    /// Says whose each recorded turn is, and whether it is recorded as stopped.
    fn turns(&self) -> Vec<(String, bool)> {
        let conn = self.conn();
        let mut rows = conn
            .prepare("SELECT who, stopped FROM utterance ORDER BY id")
            .unwrap();
        let rows = rows.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.map(Result::unwrap).collect()
    }
}

/// A person's turn whose answer a stop ended.
fn ended() -> Vec<(String, bool)> {
    vec![("person".to_string(), false), ("kureha".to_string(), true)]
}

// ---- a talk

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_let_no_talk_from_before_through_and_the_next_is_answered() {
    let s = set("talk");
    s.before_the_child(s.says(&["stop", "resume"]));
    let _ = s.bot.handle(dm("こんにちは")).await;
    let sent = s.sent().await;
    assert!(s.acted(), "no stop came between");
    assert!(s.bot.children().is_open());
    assert_eq!(s.spawned(), 0, "a child started: {sent:?}");
    assert_eq!(sent.len(), 3, "the two replies and the word: {sent:?}");
    assert!(sent[0].contains("停止しました。"), "{sent:?}");
    let words = sent.iter().filter(|t| *t == NOT_ANSWERED).count();
    assert_eq!(words, 1, "{sent:?}");
    assert_eq!(s.turns(), ended());

    // What begins after the resume is new work.
    s.bot.handle(dm("もう一度")).await.unwrap();
    let sent = s.sent().await;
    assert_eq!(s.spawned(), 1);
    assert_eq!(sent.len(), 4, "{sent:?}");
    assert!(sent[3].contains("an answer"), "{sent:?}");
}

/// On one thread, so that the stop's own task cannot run before the child would start.
#[tokio::test]
async fn a_stop_that_has_arrived_and_not_closed_the_gate_yet_lets_no_child_start() {
    let s = set("arrived");
    let (bot, gate) = (s.bot.clone(), s.bot.children().clone());
    s.before_the_child(Box::new(move || {
        drop(bot.handle(dm("stop")));
        assert!(gate.is_open(), "the stop was over at once");
    }));
    let _ = s.bot.handle(dm("こんにちは")).await;
    let sent = s.sent().await;
    assert!(s.acted(), "no stop came between");
    assert_eq!(s.spawned(), 0, "a child started: {sent:?}");
    assert_eq!(sent.len(), 2, "the stop's reply and the word: {sent:?}");
    assert_eq!(sent[1], NOT_ANSWERED);
}

/// The stop's `handle` waits in the clock, which writes down that the person used kureha.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_counts_before_it_waits_for_anything() {
    let s = set("clock");
    let (bot, wall) = (s.bot.clone(), s.wall.clone());
    let runtime = tokio::runtime::Handle::current();
    let (reads, read) = mpsc::channel();
    let (go, gone) = mpsc::channel::<()>();
    s.before_the_child(Box::new(move || {
        *wall.act.lock().unwrap() = Some(Box::new(move || {
            let reader = std::thread::current().name().map(str::to_string);
            reads.send(reader).unwrap();
            // Until the test has seen what came of the child; the cap only catches a hang.
            let _ = gone.recv_timeout(Duration::from_secs(20));
        }));
        let stop = std::thread::Builder::new().name("the stop".to_string());
        stop.spawn(move || {
            let _in = runtime.enter();
            drop(bot.handle(dm("stop")));
        })
        .unwrap();
        let reader = read.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(reader.as_deref(), Some("the stop"));
    }));
    let talk = s.bot.handle(dm("こんにちは"));
    // A child that starts does so at once after the hook.
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while !s.acted() {
        assert!(std::time::Instant::now() < end, "the model was not asked");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let spawned = s.spawned();
    go.send(()).unwrap();
    let _ = talk.await;
    let sent = s.sent().await;
    assert_eq!(spawned, 0, "a child started: {sent:?}");
    assert_eq!(sent.len(), 2, "the stop's reply and the word: {sent:?}");
    assert_eq!(sent[1], NOT_ANSWERED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_with_no_resume_answers_for_itself_alone() {
    let s = set("stop-alone");
    s.before_the_child(s.says(&["stop"]));
    let _ = s.bot.handle(dm("こんにちは")).await;
    let sent = s.sent().await;
    assert!(s.acted(), "no stop came between");
    assert!(!s.bot.children().is_open());
    assert_eq!(s.spawned(), 0, "a child started: {sent:?}");
    assert_eq!(sent.len(), 2, "the stop's reply and the word: {sent:?}");
    assert_eq!(sent[1], NOT_ANSWERED);
    assert_eq!(s.turns(), ended());
}

/// The clock is read as the message arrives, and next by its work, before the model is asked.
#[tokio::test]
async fn a_stop_and_a_resume_before_the_model_is_asked_cost_no_call() {
    let s = set("before-the-call");
    let (wall, act) = (s.wall.clone(), s.closes_and_opens());
    *s.wall.act.lock().unwrap() = Some(Box::new(move || {
        *wall.act.lock().unwrap() = Some(act);
    }));
    let _ = s.bot.handle(dm("こんにちは")).await;
    let sent = s.sent().await;
    assert!(s.wall.act.lock().unwrap().is_none(), "no stop came between");
    assert_eq!(s.spawned(), 0, "a child started: {sent:?}");
    assert_eq!(s.paid(), (0, 0));
    // No stop was asked for here, so the word is all there is.
    assert_eq!(sent, [NOT_ANSWERED]);
    assert_eq!(s.turns(), ended());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_talk_that_asks_for_a_reminder_is_told_once_that_a_stop_ended_it() {
    let s = set("reminder");
    s.before_the_child(s.says(&["stop", "resume"]));
    let _ = s.bot.handle(dm("会議の10分前にリマインドして")).await;
    let sent = s.sent().await;
    assert!(s.acted(), "no stop came between");
    assert_eq!(s.spawned(), 0, "a child started: {sent:?}");
    let told = |t: &&String| t.contains("覚えていません。kureha は停止していました。");
    assert_eq!(sent.iter().filter(told).count(), 1, "{sent:?}");
    assert_eq!(sent.len(), 3, "{sent:?}");
}

/// A call past the first look is counted and its price kept back before the child would start: a stop
/// then costs that one call and its price, and no more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_right_before_the_child_costs_one_call_at_most() {
    let s = set("cost");
    s.before_the_child(s.says(&["stop", "resume"]));
    let _ = s.bot.handle(dm("こんにちは")).await;
    let sent = s.sent().await;
    assert!(s.acted(), "no stop came between");
    assert_eq!(s.spawned(), 0, "a child started: {sent:?}");
    assert_eq!(s.paid(), (1, PRICE));
}

// ---- a decision

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_let_no_decision_from_before_be_drafted() {
    let s = set("decision");
    s.before_the_child(s.says(&["stop", "resume"]));
    let _ = s.bot.handle(dm("決めた：それでいこう")).await;
    let sent = s.sent().await;
    assert!(s.acted(), "no stop came between");
    assert_eq!(s.spawned(), 0, "a child started: {sent:?}");
    assert_eq!(sent.len(), 2, "more than the two replies: {sent:?}");
    assert_eq!(s.count("SELECT count(*) FROM decision"), 0);
}

// ---- makiba's entries

/// makiba's screen with one entry; something is done during its first read.
struct Screen(Mutex<Option<Act>>);

impl Source for Screen {
    fn read(&self) -> Result<String, kureha::Error> {
        let act = self.0.lock().unwrap().take();
        if let Some(act) = act {
            act();
        }
        Ok(r#"{"interface": 3, "model": {"answers": {"entries": [
            {"id": 7, "version": "v7", "task_id": "r1-7", "project": "a", "age_s": 60,
             "recommended_answer": "yes"}]}}}"#
            .to_string())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_during_the_read_of_makiba_leave_the_list_to_the_next_read() {
    let s = set("why-now-read");
    let mut conn = s.conn();
    let source = Arc::new(Screen(Mutex::new(Some(s.says(&["stop", "resume"])))));
    assert_eq!(s.bot.announce_pending(&source, &mut conn).await.unwrap(), 0);
    let sent = s.sent().await;
    assert!(source.0.lock().unwrap().is_none(), "no stop came between");
    assert_eq!(s.spawned(), 0, "a child started: {sent:?}");
    assert_eq!(s.paid(), (0, 0));
    assert_eq!(sent.len(), 2, "more than the two replies: {sent:?}");

    // The next read is new work: it asks, and brings the list.
    assert_eq!(s.bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
    assert_eq!(s.spawned(), 1);
    assert_eq!(s.sent().await.len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_before_the_why_now_leave_the_list_to_the_next_read() {
    let s = set("why-now-child");
    let mut conn = s.conn();
    let source = Arc::new(Screen(Mutex::default()));
    s.before_the_child(s.says(&["stop", "resume"]));
    assert_eq!(s.bot.announce_pending(&source, &mut conn).await.unwrap(), 0);
    let sent = s.sent().await;
    assert!(s.acted(), "no stop came between");
    assert_eq!(s.spawned(), 0, "a child started: {sent:?}");
    assert_eq!(sent.len(), 2, "more than the two replies: {sent:?}");

    assert_eq!(s.bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
    assert_eq!(s.spawned(), 1);
    assert_eq!(s.sent().await.len(), 3);
}

/// The loop wakes at least once a minute.
#[tokio::test(start_paused = true)]
async fn a_stop_and_a_resume_leave_the_notice_to_the_next_wake() {
    let s = set("notice");
    s.before_the_child(s.closes_and_opens());
    let (bot, db) = (s.bot.clone(), s.dir.join("kureha.db"));
    let source = Arc::new(Screen(Mutex::default()));
    let wakes = tokio::spawn(async move { bot.notice_loop(source, db).await });
    settle(10).await;
    assert!(s.acted(), "the model was not asked");
    assert_eq!(s.spawned(), 0, "a child started");
    let slots = "SELECT count(*) FROM list_slot WHERE slot LIKE 'notice %'";
    assert_eq!(s.count(slots), 0);
    assert_eq!(s.texts(), Vec::<String>::new());

    settle(60).await;
    assert_eq!(s.spawned(), 1, "the slot was not asked again");
    wakes.abort();
}

// ---- mail, and what is learned from the person

/// A mail from Ann, set down as read, and its open matter.
fn matter(conn: &Connection, name: &str) -> i64 {
    let detail = serde_json::json!({
        "thread": format!("t-{name}"), "from": ANN, "subject": "Lunch",
        "date": "2026-12-25T09:00:00Z",
    });
    conn.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', 'Lunch on Friday?', ?2, '2026-12-25T09:00:00Z')",
        params![format!("<{name}@example.com>"), detail.to_string()],
    )
    .unwrap();
    let row = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', 'Lunch', ?1, 'open', 'ai', '2026-12-25T09:00:00Z')",
        [row],
    )
    .unwrap();
    conn.last_insert_rowid()
}

/// A draft back to Ann that the person changed and approved.
fn edited(conn: &Connection, name: &str) {
    let to = serde_json::json!([ANN]).to_string();
    let at = "2026-12-25T10:00:00Z";
    let matter = matter(conn, name);
    conn.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, 'Tuesday works.', ?2, 'v1', ?3)",
        params![matter, to, at],
    )
    .unwrap();
    let draft = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
         VALUES (1, ?1, 'Tuesday, then.', ?2, 'v1', 'discord_button', ?3)",
        params![draft, to, at],
    )
    .unwrap();
    let approval = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, source_version, at)
         VALUES (1, ?1, 'bound', 'Tuesday, then.', ?2, 'v1', ?3)",
        params![draft, to, at],
    )
    .unwrap();
    let shown = serde_json::json!({ "shown": conn.last_insert_rowid() }).to_string();
    let bound = at.parse().unwrap();
    store::append(conn, bound, "approval_bound", &approval.to_string(), &shown).unwrap();
    conn.execute(
        "INSERT INTO track_record (account, kind, draft_id, stage, edited, edit_amount, by, at)
         VALUES (1, ?1, ?2, 'show_only', 1, 5, 'screen', ?3)",
        params![methods::draft_kind(1, &[]), draft, at],
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_let_no_method_be_asked_for_until_the_next_day() {
    let s = set("method");
    for n in 0..3 {
        edited(&s.conn(), &format!("e{n}"));
    }
    let tokens = methods::Tokens::new();
    s.before_the_child(s.says(&["stop", "resume"]));
    s.bot.method_pass(&tokens, ADDR).await.unwrap();
    let sent = s.sent().await;
    assert!(s.acted(), "no stop came between");
    assert_eq!(s.spawned(), 0, "a child started: {sent:?}");
    assert_eq!(sent.len(), 2, "more than the two replies: {sent:?}");

    s.bot.method_pass(&tokens, ADDR).await.unwrap();
    assert_eq!(s.spawned(), 0, "asked twice in a day");
    s.wall.set(TOMORROW);
    s.bot.method_pass(&tokens, ADDR).await.unwrap();
    assert_eq!(s.spawned(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_let_no_about_you_be_asked_for_until_the_next_day() {
    let s = set("about-you");
    let at = "2026-12-25T20:00:00Z".parse().unwrap();
    store::utterance_add(&s.conn(), at, Who::Person, "I start at nine.", false).unwrap();
    let tokens = about_you::Tokens::new();
    s.before_the_child(s.says(&["stop", "resume"]));
    s.bot.about_you_pass(&tokens, ADDR).await.unwrap();
    let sent = s.sent().await;
    assert!(s.acted(), "no stop came between");
    assert_eq!(s.spawned(), 0, "a child started: {sent:?}");
    assert_eq!(sent.len(), 2, "more than the two replies: {sent:?}");

    s.bot.about_you_pass(&tokens, ADDR).await.unwrap();
    assert_eq!(s.spawned(), 0, "asked twice in a day");
    s.wall.set(TOMORROW);
    s.bot.about_you_pass(&tokens, ADDR).await.unwrap();
    assert_eq!(s.spawned(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_leave_the_draft_to_the_next_pass() {
    let s = set("draft");
    matter(&s.conn(), "waits");
    s.before_the_child(s.says(&["stop", "resume"]));
    let pass = s.bot.draft_matters().await.unwrap();
    let sent = s.sent().await;
    assert!(s.acted(), "no stop came between");
    assert_eq!(s.spawned(), 0, "a child started: {sent:?}");
    assert_eq!((pass.drafts, pass.told), (0, 0));
    assert_eq!(sent.len(), 2, "more than the two replies: {sent:?}");

    s.bot.draft_matters().await.unwrap();
    assert_eq!(s.spawned(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stop_and_a_resume_leave_new_mail_to_be_judged_by_the_next_pass() {
    let s = set("mail");
    let mail = format!(
        "From: Ann <{ANN}>\r\nTo: {ME}\r\nSubject: Question\r\n\
         Date: Fri, 25 Dec 2026 09:00:00 +0900\r\nMessage-ID: <m1@example.com>\r\n\
         MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nWill you come?\r\n"
    );
    let folder = s.dir.join("mail");
    std::fs::write(folder.join("cur/m1@example.com:2,S"), mail).unwrap();
    s.bot.set_awaited(awaited::Settings {
        mail_dir: Some(folder),
        self_addrs: vec![ME.to_string()],
        days: 3,
    });
    s.bot.set_mail_interval(Duration::from_secs(60));
    s.before_the_child(s.closes_and_opens());
    let bot = s.bot.clone();
    let passes = tokio::spawn(async move { bot.mail_loop().await });
    settle(10).await;
    assert!(s.acted(), "the model was not asked");
    assert_eq!(s.spawned(), 0, "a child started");
    assert_eq!(s.texts(), Vec::<String>::new());

    settle(60).await;
    assert_eq!(s.spawned(), 1, "the mail was not judged again");
    passes.abort();
}
