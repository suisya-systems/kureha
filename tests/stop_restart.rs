//! kureha#41: the gate a stop closed stays closed across a restart, until the person's resume
//! word (`resume`, or saikai U+518D U+958B) opens it, with no model call. The reply says what
//! the stop dropped; a notice queued at the stop is `dropped` and never sent on resume.
//! From kureha#19: "already stopped" is said only when no model process is left unconfirmed.
//!
//! Each bot runs on a runtime of its own; `shutdown_background` of that runtime is the kill.

use kureha::Error;
use kureha::bot::text::{self, Text};
use kureha::bot::{Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Incoming, Outgoing, Source, Stopped};
use kureha::store::{self, EventLog};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "common/note.rs"]
mod note;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
/// U+518D U+958B.
const SAIKAI: &str = "\u{518D}\u{958B}";

/// Discord stand-in: records every send; when `hold_first`, the first send never returns.
struct StandIn {
    hold_first: bool,
    sent: Mutex<Vec<(u64, String)>>,
}

impl StandIn {
    fn new(hold_first: bool) -> Arc<Self> {
        Arc::new(StandIn {
            hold_first,
            sent: Mutex::new(Vec::new()),
        })
    }
    fn sent(&self) -> Vec<(u64, String)> {
        self.sent.lock().unwrap().clone()
    }
    fn texts(&self) -> Vec<String> {
        self.sent().into_iter().map(|(_, t)| t).collect()
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        let n = {
            let mut sent = self.sent.lock().unwrap();
            sent.push((channel, msg.text));
            sent.len()
        };
        if self.hold_first && n == 1 {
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

/// A model that answers with its prompt and counts its calls; no child process.
#[derive(Clone, Default)]
struct Echo(Arc<AtomicUsize>);

impl Model for Echo {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(format!("echo: {prompt}"))
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// makiba's screen, with a count of reads.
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
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("stop-restart-{name}.db"));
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

fn dm(text: &str) -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: PERSON,
        text: text.into(),
    }
}

/// The notice rows: (state, body).
fn notices(path: &Path) -> Vec<(String, String)> {
    let conn = rusqlite::Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT state, body FROM notice ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn count(path: &Path, kind: &str) -> usize {
    let conn = store::open(path).unwrap();
    store::events(&conn, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == kind)
        .count()
}

/// A bot on `path` with an event log, as `kureha bot` makes it.
fn bot_on(path: &Path, discord: Arc<StandIn>, model: Echo) -> Bot<StandIn, Echo> {
    let events = Arc::new(EventLog::open(path).unwrap());
    Bot::with_events(config(), discord, model, Arc::new(Quiet), events)
}

#[test]
fn gate_stays_closed_after_restart_until_resume() {
    let path = fresh_db("until_resume");

    // Bot 1: a first notice's send hangs, a second waits behind it; the person stops; the
    // process is killed.
    let rt = runtime();
    let discord = StandIn::new(true);
    let d = discord.clone();
    let p = path.clone();
    rt.block_on(async move {
        let bot = bot_on(&p, d.clone(), Echo::default());
        let mut conn = store::open(&p).unwrap();
        let source = Screen::new(&[7]);
        assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
        until("the first send to start", || d.sent().len() == 1).await;
        source.set(&[7, 8]);
        assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
        assert_eq!(bot.outbox().len(), 1);
        bot.handle(dm("stop")).await.unwrap();
        assert!(!bot.children().is_open());
    });
    rt.shutdown_background();
    let rows = notices(&path);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1].0, "dropped", "{rows:?}");
    let dropped_body = rows[1].1.clone();

    // Bot 2 on the same DB: the gate starts closed.
    let rt = runtime();
    let discord = StandIn::new(false);
    let model = Echo::default();
    let d = discord.clone();
    let m = model.clone();
    let p = path.clone();
    rt.block_on(async move {
        let bot = bot_on(&p, d.clone(), m.clone());
        assert!(!bot.children().is_open(), "a restart keeps the gate closed");

        // Its announce loop, as `kureha bot` runs it, reads and sends nothing while closed.
        let source = Screen::new(&[7, 8, 9]);
        let conn = store::open(&p).unwrap();
        let announcer = bot.clone();
        let src = source.clone();
        let task = tokio::spawn(async move {
            announcer
                .announce_loop(src, conn, Duration::from_millis(20))
                .await
        });

        // Work at the closed gate: the closed reply, no model call.
        bot.handle(dm("hello")).await.unwrap();
        assert_eq!(d.texts(), vec![Text::Closed.render()]);
        assert_eq!(m.0.load(Ordering::SeqCst), 0);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            source.reads(),
            0,
            "nothing is read while the gate is closed"
        );
        assert_eq!(d.sent().len(), 1, "{:?}", d.sent());

        // The Japanese resume word opens it, with no model call, and says what the stop dropped.
        bot.handle(dm(&format!(" {SAIKAI}\n"))).await.unwrap();
        assert!(bot.children().is_open(), "{SAIKAI} opens the gate");
        assert_eq!(m.0.load(Ordering::SeqCst), 0, "resume asks no model");
        let reply = d.texts()[1].clone();
        assert_eq!(
            reply,
            Text::Resumed {
                sends: 1,
                notices: 1,
                calls: 0
            }
            .render()
        );
        assert!(text::is_from_table(&reply), "{reply}");
        assert_eq!(count(&p, "resume"), 1);

        // After the resume: the first notice (its send result unknown) goes once, the new entry
        // is announced, and the notice the stop dropped is never sent.
        until("the announce loop to run after resume", || {
            source.reads() >= 3 && count(&p, "notice_sent") >= 2
        })
        .await;
        task.abort();
        assert!(
            d.texts().iter().all(|t| *t != dropped_body),
            "{:?}",
            d.texts()
        );

        // Work goes to the model again (the new entry's "why now" may have asked it already).
        let before = m.0.load(Ordering::SeqCst);
        bot.handle(dm("hello")).await.unwrap();
        until("the answer", || {
            let texts = d.texts();
            let mut echoes = texts.iter().filter_map(|t| t.strip_prefix("echo: "));
            echoes.any(|t| note::without_echoed(t) == "hello")
        })
        .await;
        assert_eq!(m.0.load(Ordering::SeqCst), before + 1);
    });
    rt.shutdown_background();
    assert_eq!(notices(&path)[1].0, "dropped");

    // Bot 3 on the same DB starts open, and the counters were cleared by the resume.
    let rt = runtime();
    let p = path.clone();
    rt.block_on(async move {
        let bot = bot_on(&p, StandIn::new(false), Echo::default());
        assert!(bot.children().is_open(), "the resume was written down");
    });
    rt.shutdown_background();
}

#[test]
fn the_english_word_opens_and_an_open_gate_says_so() {
    let path = fresh_db("english");
    let rt = runtime();
    let discord = StandIn::new(false);
    let model = Echo::default();
    let d = discord.clone();
    let m = model.clone();
    rt.block_on(async move {
        let bot = bot_on(&path, d.clone(), m.clone());

        // At an open gate the resume word changes nothing.
        bot.handle(dm("resume")).await.unwrap();
        assert_eq!(d.texts(), vec![Text::AlreadyOpen.render()]);
        assert_eq!(count(&path, "resume"), 0);

        bot.handle(dm("stop")).await.unwrap();
        assert!(!bot.children().is_open());
        // A message that only contains the word is work, refused at the closed gate.
        bot.handle(dm("please resume")).await.unwrap();
        assert!(!bot.children().is_open());
        assert_eq!(d.texts().last().unwrap(), &Text::Closed.render());

        bot.handle(dm("Resume")).await.unwrap();
        assert!(bot.children().is_open(), "ASCII case is ignored");
        assert_eq!(
            d.texts().last().unwrap(),
            &Text::Resumed {
                sends: 0,
                notices: 0,
                calls: 0
            }
            .render()
        );
        assert_eq!(m.0.load(Ordering::SeqCst), 0, "no model call for any of it");
    });
    rt.shutdown_background();
}

#[test]
fn the_stop_reply_names_the_way_to_open_the_gate() {
    for t in [
        Text::Closed,
        Text::Stopped {
            cancelled: 0,
            asked: 0,
        },
        Text::StoppedLeft {
            cancelled: 0,
            asked: 1,
            left: 1,
        },
    ] {
        let ja = t.render();
        assert!(ja.contains("「resume」"), "{ja}");
        assert!(ja.contains(&format!("「{SAIKAI}」")), "{ja}");
        assert!(
            !ja.contains("再起動"),
            "a restart no longer opens the gate: {ja}"
        );
    }
}

#[test]
fn a_gate_row_that_cannot_be_read_starts_closed() {
    let path = fresh_db("unreadable");
    store::open(&path).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("DELETE FROM gate", [])
        .unwrap();
    let rt = runtime();
    let discord = StandIn::new(false);
    let d = discord.clone();
    rt.block_on(async move {
        let bot = bot_on(&path, d.clone(), Echo::default());
        assert!(!bot.children().is_open());
        // Nothing to write the open gate to: it stays closed and says so.
        bot.handle(dm("resume")).await.unwrap();
        assert!(!bot.children().is_open());
        assert_eq!(d.texts(), vec![Text::ResumeFailed.render()]);
    });
    rt.shutdown_background();
}

/// kureha#19: a second stop, while a model process of the first is still not confirmed ended,
/// is not "already stopped": it names the unconfirmed process.
#[test]
fn a_second_stop_with_an_unconfirmed_child_names_it() {
    let second = Stopped {
        was_open: false,
        asked: 0,
        left: 1,
    };
    let reply = text::stop_reply_naming(&second, 0, &[4242]);
    assert_ne!(reply, Text::AlreadyStopped);
    let ja = reply.render();
    assert!(ja.contains("4242"), "{ja}");
    assert!(ja.contains("1件"), "{ja}");
    assert!(text::is_from_table(&ja), "{ja}");

    let confirmed = Stopped {
        was_open: false,
        asked: 0,
        left: 0,
    };
    assert_eq!(
        text::stop_reply_naming(&confirmed, 0, &[]),
        Text::AlreadyStopped
    );
}
