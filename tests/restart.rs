//! kureha#36: a DM that was queued is kept in the DB, so a kill between "queued" and "sent"
//! loses nothing: the next start sends it, once. A notice the person's stop cancelled is
//! `dropped` and stays unsent after a restart; when that cannot be written, the stop says so.
//!
//! Each bot runs on a runtime of its own; `shutdown_background` of that runtime is the kill.

use kureha::Error;
use kureha::bot::text::Text;
use kureha::bot::{Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Incoming, Outgoing, Source};
use kureha::store::{self, EventLog};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;

/// How the stand-in answers a send.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Every send is taken and never answered: the process dies with its send in flight.
    Hang,
    /// Every send is accepted.
    Accept,
    /// The first send is taken and never answered; every later one is accepted.
    HoldFirst,
}

struct StandIn {
    mode: Mode,
    sent: Mutex<Vec<(u64, String)>>,
}

impl StandIn {
    fn new(mode: Mode) -> Arc<Self> {
        Arc::new(StandIn {
            mode,
            sent: Mutex::new(Vec::new()),
        })
    }
    fn sent(&self) -> Vec<(u64, String)> {
        self.sent.lock().unwrap().clone()
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        let n = {
            let mut sent = self.sent.lock().unwrap();
            sent.push((channel, msg.text));
            sent.len()
        };
        if self.mode == Mode::Hang || (self.mode == Mode::HoldFirst && n == 1) {
            std::future::pending::<()>().await;
        }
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

/// makiba's screen, with a count of how often it was read.
struct Screen {
    text: Mutex<String>,
    reads: AtomicUsize,
}

impl Screen {
    fn new(ids: &[i64]) -> Arc<Self> {
        Arc::new(Screen {
            text: Mutex::new(screen(ids)),
            reads: AtomicUsize::new(0),
        })
    }
    fn set(&self, ids: &[i64]) {
        *self.text.lock().unwrap() = screen(ids);
    }
    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.text.lock().unwrap().clone())
    }
}

fn screen(ids: &[i64]) -> String {
    let entries: Vec<String> = ids
        .iter()
        .map(|id| {
            format!(
                r#"{{"id": {id}, "version": "v{id}", "task_id": "r1-{id}", "project": "a", "age_s": 60, "recommended_answer": "yes"}}"#
            )
        })
        .collect();
    format!(
        r#"{{"interface": 3, "model": {{"answers": {{"entries": [{}]}}}}}}"#,
        entries.join(",")
    )
}

fn fresh_db(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("restart-{name}.db"));
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    path
}

fn config() -> Config {
    Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

/// Waits until `done` holds; the cap only catches a hang.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The notice rows: (id, state, body, sent_at).
fn notices(path: &Path) -> Vec<(i64, String, String, Option<String>)> {
    let conn = rusqlite::Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT id, state, body, sent_at FROM notice ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn kinds(path: &Path) -> Vec<String> {
    let conn = store::open(path).unwrap();
    store::events(&conn, None)
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect()
}

fn count(path: &Path, kind: &str) -> usize {
    kinds(path).iter().filter(|k| *k == kind).count()
}

/// A bot started on `path` that runs its announce loop, as `kureha bot` does, until three
/// reads of the screen have passed after `settled` holds; returns what it sent.
fn start_and_run(
    path: &Path,
    ids: &[i64],
    settled: impl Fn(&Path) -> bool + Send + 'static,
) -> Vec<(u64, String)> {
    run_bot(path, ids, false, settled)
}

/// As [`start_and_run`], after a stop (kureha#41): the restarted bot's gate is still closed,
/// and the person's `resume` opens it first. Its reply, which counts the one cancelled send and
/// `notices` notices marked dropped, is not among the sends returned.
fn start_resume_and_run(
    path: &Path,
    ids: &[i64],
    notices: u64,
    settled: impl Fn(&Path) -> bool + Send + 'static,
) -> Vec<(u64, String)> {
    let mut sent = run_bot(path, ids, true, settled);
    assert_eq!(
        sent.remove(0).1,
        Text::Resumed {
            sends: 1,
            notices,
            calls: 0
        }
        .render(),
        "the resume reply comes first"
    );
    sent
}

fn run_bot(
    path: &Path,
    ids: &[i64],
    resume: bool,
    settled: impl Fn(&Path) -> bool + Send + 'static,
) -> Vec<(u64, String)> {
    let rt = runtime();
    let discord = StandIn::new(Mode::Accept);
    let source = Screen::new(ids);
    let path = path.to_path_buf();
    let d = discord.clone();
    rt.block_on(async move {
        let events = Arc::new(EventLog::open(&path).unwrap());
        let bot = Bot::with_events(config(), d, NoModel, Arc::new(Quiet), events);
        if resume {
            assert!(
                !bot.children().is_open(),
                "the stop's closed gate outlives the restart"
            );
            bot.handle(Incoming::Message {
                channel: DM,
                guild: None,
                author: PERSON,
                text: "resume".into(),
            })
            .await
            .unwrap();
            assert!(bot.children().is_open());
        }
        let conn = store::open(&path).unwrap();
        let src = source.clone();
        let task = tokio::spawn(async move {
            bot.announce_loop(src, conn, Duration::from_millis(20))
                .await
        });
        until("the restarted bot to settle", || settled(&path)).await;
        let after = source.reads();
        until("three more reads", || source.reads() >= after + 3).await;
        task.abort();
    });
    rt.shutdown_background();
    discord.sent()
}

#[test]
fn queued_notice_survives_restart_and_is_sent_once() {
    let path = fresh_db("once");

    // The first bot queues the notice; its send is in flight when the process is killed.
    let rt = runtime();
    let discord = StandIn::new(Mode::Hang);
    let d = discord.clone();
    let p = path.clone();
    rt.block_on(async move {
        let events = Arc::new(EventLog::open(&p).unwrap());
        let bot = Bot::with_events(config(), d.clone(), NoModel, Arc::new(Quiet), events);
        let mut conn = store::open(&p).unwrap();
        let source = Screen::new(&[7]);
        assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
        until("the send to start", || d.sent().len() == 1).await;
    });
    rt.shutdown_background();
    let rows = notices(&path);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].1, "queued");
    assert_eq!(rows[0].3, None);
    let body = rows[0].2.clone();
    assert_eq!(discord.sent(), vec![(DM, body.clone())]);
    assert_eq!(
        store::observations(&store::open(&path).unwrap())
            .unwrap()
            .len(),
        1
    );

    // The restart sends it, once, to the person's DM.
    let sent = start_and_run(&path, &[7], |p| count(p, "notice_sent") >= 1);
    assert_eq!(sent, vec![(DM, body.clone())]);
    let rows = notices(&path);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].1, "sent");
    assert!(rows[0].3.is_some());

    // Another restart sends nothing.
    let sent = start_and_run(&path, &[7], |_| true);
    assert!(sent.is_empty(), "{sent:?}");
    assert_eq!(count(&path, "notice_sent"), 1);
}

/// Bot 1 sends a first notice that hangs, queues a second behind it, and is stopped by the
/// person; then the process is killed. Returns the stand-in's sends and the second body.
fn queue_two_then_stop(
    path: &Path,
    before_stop: impl FnOnce(&Path),
) -> (Vec<(u64, String)>, String) {
    let rt = runtime();
    let discord = StandIn::new(Mode::HoldFirst);
    let d = discord.clone();
    let p = path.to_path_buf();
    rt.block_on(async move {
        let events = Arc::new(EventLog::open(&p).unwrap());
        let bot = Bot::with_events(config(), d.clone(), NoModel, Arc::new(Quiet), events);
        let mut conn = store::open(&p).unwrap();
        let source = Screen::new(&[7]);
        assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
        until("the first send to start", || d.sent().len() == 1).await;
        source.set(&[7, 8]);
        assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
        assert_eq!(bot.outbox().len(), 1);
        before_stop(&p);
        bot.handle(Incoming::Message {
            channel: DM,
            guild: None,
            author: PERSON,
            text: "stop".into(),
        })
        .await
        .unwrap();
    });
    rt.shutdown_background();
    let rows = notices(path);
    assert_eq!(rows.len(), 2, "{rows:?}");
    (discord.sent(), rows[1].2.clone())
}

#[test]
fn a_notice_cancelled_by_stop_is_not_sent_after_restart() {
    let path = fresh_db("stop");
    let (_, second) = queue_two_then_stop(&path, |_| {});
    let rows = notices(&path);
    assert_eq!(rows[1].1, "dropped", "{rows:?}");
    assert_eq!(count(&path, "notice_dropped"), 1);

    // The first notice's result is unknown (its send hung), so it may go once; the cancelled
    // one never does.
    let sent = start_resume_and_run(&path, &[7, 8], 1, |p| count(p, "notice_sent") >= 1);
    assert!(sent.iter().all(|(_, text)| *text != second), "{sent:?}");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(notices(&path)[1].1, "dropped");
}

#[test]
fn a_cancelled_notice_whose_drop_cannot_be_written_is_said_in_the_stop_reply() {
    let path = fresh_db("stop_unsaved");
    let (sent, second) = queue_two_then_stop(&path, |p| {
        rusqlite::Connection::open(p)
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER refuse_drop BEFORE UPDATE ON notice
                 WHEN NEW.state = 'dropped'
                 BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
            )
            .unwrap();
    });
    let unsaved = Text::StopDropUnsaved { n: 1 }.render();
    // The held first send, the stop's reply, then the warning, all in the DM.
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert_eq!(sent[2], (DM, unsaved));
    assert_eq!(notices(&path)[1].1, "queued");
    assert_eq!(count(&path, "notice_dropped"), 0);

    // As the person was told: after a restart the cancelled notice is sent, once.
    let sent = start_resume_and_run(&path, &[7, 8], 0, |p| count(p, "notice_sent") >= 2);
    assert_eq!(
        sent.iter().filter(|(_, text)| *text == second).count(),
        1,
        "{sent:?}"
    );
}

#[test]
fn a_bot_without_an_event_log_writes_no_notice_row() {
    let path = fresh_db("no_log");
    let rt = runtime();
    let discord = StandIn::new(Mode::Accept);
    let d = discord.clone();
    let p = path.clone();
    rt.block_on(async move {
        let bot = Bot::new(config(), d.clone(), NoModel, Arc::new(Quiet));
        let mut conn = store::open(&p).unwrap();
        let source = Screen::new(&[7]);
        assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
        until("the send", || d.sent().len() == 1).await;
    });
    rt.shutdown_background();
    assert_eq!(discord.sent().len(), 1);
    assert!(notices(&path).is_empty());
}
