//! kureha#95: what becomes of a partner notice when its hand-over fails. A notice the closed gate
//! refused, or one an earlier run left `queued`, is dropped (the replay of the announcer would
//! send it with no buttons); a press whose edit Discord refused gets its buttons taken off at a
//! later wake.

use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::Error;
use kureha::bot::{Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Log};
use kureha::bot::{Model, ModelError, Outgoing, Source};
use kureha::store::{self, EventLog};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const EIGHT: &str = "2026-12-18T23:00:00Z";

struct StandIn {
    sent: Mutex<Vec<Outgoing>>,
    edits: Mutex<Vec<Outgoing>>,
    fail_edits: AtomicBool,
}

impl StandIn {
    fn new() -> Arc<Self> {
        Arc::new(StandIn {
            sent: Mutex::new(Vec::new()),
            edits: Mutex::new(Vec::new()),
            fail_edits: AtomicBool::new(false),
        })
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push(msg);
        Ok(())
    }
    async fn send_note(&self, _: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        self.sent.lock().unwrap().push(msg);
        Ok(Some(501))
    }
    async fn edit(&self, _: u64, _: u64, msg: Outgoing) -> Result<(), String> {
        if self.fail_edits.load(Ordering::SeqCst) {
            return Err("refused".into());
        }
        self.edits.lock().unwrap().push(msg);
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
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
}

/// A partner that answers a notice on row 7; with `close`, it closes the gate while it thinks.
struct Partner {
    close: bool,
}

impl Model for Partner {
    async fn ask(&self, children: &Arc<Children>, _: String) -> Result<String, ModelError> {
        if self.close {
            children.set_open(false);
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
        let elapsed = SignedDuration::try_from(self.start.elapsed()).unwrap();
        self.base.checked_add(elapsed).unwrap()
    }
}

struct Screen;
impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        Ok(r#"{"interface": 3, "model": {"answers": {"entries": [{"id": 7, "version": "v7", "task_id": "r1-7", "project": "a", "age_s": 60, "recommended_answer": "yes"}]}}}"#.to_string())
    }
}

fn fresh_db(name: &str) -> PathBuf {
    let path =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("notice-recovery-{name}.db"));
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    path
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
}

fn start(
    path: &Path,
    discord: &Arc<StandIn>,
    close: bool,
) -> (Bot<StandIn, Partner>, Arc<TestClock>) {
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(
        config,
        discord.clone(),
        Partner { close },
        Arc::new(Quiet),
        events,
    );
    let clock = Arc::new(TestClock {
        base: EIGHT.parse().unwrap(),
        start: tokio::time::Instant::now(),
    });
    bot.set_clock(clock.clone());
    bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
    bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    let looper = bot.clone();
    let db = path.to_path_buf();
    tokio::spawn(async move { looper.notice_loop(Arc::new(Screen), db).await });
    (bot, clock)
}

fn count(path: &Path, kind: &str) -> usize {
    let conn = store::open(path).unwrap();
    store::events(&conn, None)
        .unwrap()
        .iter()
        .filter(|e| e.kind == kind)
        .count()
}

fn rows(path: &Path, sql: &str) -> i64 {
    store::open(path)
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
}

/// Lets the loop reach 09:00 and deal with the slot.
async fn to_nine() {
    tokio::time::sleep(Duration::from_secs(3600 + 30)).await;
    tokio::time::sleep(Duration::from_secs(120)).await;
}

#[test]
fn a_notice_the_closed_gate_refused_is_dropped_not_left_queued() {
    let path = fresh_db("gate");
    let discord = StandIn::new();
    runtime().block_on(async {
        let _bot = start(&path, &discord, true);
        to_nine().await;
        assert!(discord.sent.lock().unwrap().is_empty());
        assert_eq!(count(&path, "notice_dropped"), 1);
        assert_eq!(
            rows(&path, "SELECT COUNT(*) FROM notice WHERE state = 'queued'"),
            0
        );
    });
}

#[test]
fn a_notice_an_earlier_run_left_queued_is_dropped_at_the_start() {
    let path = fresh_db("left");
    {
        let conn = store::open(&path).unwrap();
        conn.execute(
            "INSERT INTO notice (state, body, created_at) VALUES ('queued', 'x', '2026-12-18T00:00:00Z')",
            [],
        )
        .unwrap();
        let id = conn.last_insert_rowid();
        store::append(
            &conn,
            "2026-12-18T00:00:00Z".parse().unwrap(),
            "notice_queued",
            &format!("partner-notice@notice 2026-12-18 09:00#{id}"),
            "partner notice resting on rows 7",
        )
        .unwrap();
    }
    let discord = StandIn::new();
    runtime().block_on(async {
        let _bot = start(&path, &discord, false);
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(
            rows(&path, "SELECT COUNT(*) FROM notice WHERE state = 'dropped'"),
            1
        );
        assert_eq!(count(&path, "notice_dropped"), 1);
    });
}

#[test]
fn buttons_a_refused_edit_left_are_taken_off_at_a_later_wake() {
    let path = fresh_db("edit");
    let discord = StandIn::new();
    runtime().block_on(async {
        let (bot, _clock) = start(&path, &discord, false);
        to_nine().await;
        let sent = discord.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "{sent:?}");
        discord.fail_edits.store(true, Ordering::SeqCst);
        bot.handle(Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id: 5,
                token: "t".into(),
            },
            custom_id: sent[0].buttons[0].custom_id.clone(),
        })
        .await
        .unwrap();
        assert_eq!(count(&path, "partner_notice_feedback"), 1);
        assert!(discord.edits.lock().unwrap().is_empty());
        assert_eq!(rows(&path, "SELECT buttons_off FROM notice_message"), 0);
        // Discord takes the edit at the next wake.
        discord.fail_edits.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(120)).await;
        let edits = discord.edits.lock().unwrap().clone();
        assert_eq!(edits.len(), 1, "{edits:?}");
        assert!(edits[0].buttons.is_empty());
        assert_eq!(rows(&path, "SELECT buttons_off FROM notice_message"), 1);
    });
}
