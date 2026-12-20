//! kureha#107: a send waiting in its undo window is cancelled by "stop", with no model call, and
//! never goes: not after a restart, not after the resume word opens the gate again, and not when
//! its window has long run out. The stop reply says how many sends it cancelled. All mail here
//! is made up. (#105 holds the behaviour; this test pins the whole path for G2.)

use jiff::{SignedDuration, Timestamp};
use kureha::Error;
use kureha::bot::gate::{self, Dispatched, UNDO_WINDOW};
use kureha::bot::sender::{DryRunSender, Outgoing as SendOut, Sender};
use kureha::bot::text;
use kureha::bot::{Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Incoming, Outgoing};
use kureha::store::{self, EventLog};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<String>>,
}

impl StandIn {
    fn texts(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push(msg.text);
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

/// A sender that would succeed, counting its calls.
#[derive(Default)]
struct Counting(AtomicUsize);

impl Sender for Counting {
    fn send(&self, _: &rusqlite::Connection, _: &SendOut) -> Result<i64, Error> {
        unreachable!("the gate hands sends over by deliver")
    }
    fn deliver(&self, c: &rusqlite::Connection, n: i64, o: &SendOut) -> Result<(), Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        DryRunSender.deliver(c, n, o)
    }
}

fn fresh_db(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("stop-undo-{name}.db"));
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    path
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

fn dm(text: &str) -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: PERSON,
        text: text.into(),
    }
}

fn bot_on(path: &Path, discord: Arc<StandIn>, model: Echo) -> Bot<StandIn, Echo> {
    let events = Arc::new(EventLog::open(path).unwrap());
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    Bot::with_events(config, discord, model, Arc::new(Quiet), events)
}

fn state(p: &Path) -> (String, Option<String>) {
    rusqlite::Connection::open(p)
        .unwrap()
        .query_row("SELECT state, result FROM send WHERE number = 1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap()
}

/// A mail, its open matter, a draft and the person's live approval of it; the send numbered and
/// its cancel button shown at `t0`.
fn queue_one(path: &Path, t0: Timestamp) {
    let c = store::open(path).unwrap();
    let ann = "ann@example.com";
    let body = "Friday works for me.";
    let detail = serde_json::json!({
        "thread": "t1", "from": ann, "subject": "Lunch", "date": "2026-12-20T09:00:00Z"
    })
    .to_string();
    let recipients = serde_json::json!([ann]).to_string();
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', '<m1@example.com>', 'v1', 'Lunch?', ?1, '2026-12-20T09:00:00Z')",
        [&detail],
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
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, ?3, 'v1', '2026-12-20T09:30:00Z')",
        rusqlite::params![matter, body, recipients],
    )
    .unwrap();
    let draft = c.last_insert_rowid();
    c.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
         VALUES (1, ?1, ?2, ?3, 'v1', 'discord_button', '2026-12-20T09:40:00Z')",
        rusqlite::params![draft, body, recipients],
    )
    .unwrap();
    let approval = c.last_insert_rowid();
    c.execute(
        "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, source_version, at)
         VALUES (1, ?1, 'bound', ?2, ?3, 'v1', '2026-12-20T09:40:00Z')",
        rusqlite::params![draft, body, recipients],
    )
    .unwrap();
    let shown_row = c.last_insert_rowid();
    store::append(
        &c,
        "2026-12-20T09:40:00Z".parse().unwrap(),
        "approval_bound",
        &approval.to_string(),
        &serde_json::json!({ "shown": shown_row }).to_string(),
    )
    .unwrap();
    let gate::Submitted::Queued { number, .. } = gate::submit(&c, approval, t0).unwrap() else {
        panic!("not queued");
    };
    assert_eq!(number, 1);
    gate::shown(&c, number, t0).unwrap();
}

#[test]
fn send_in_undo_window_never_goes_after_stop() {
    let path = fresh_db("window");
    let t0: Timestamp = "2026-12-20T10:00:00Z".parse().unwrap();
    queue_one(&path, t0);
    assert_eq!(state(&path).0, "waiting");

    // The stop, inside the window: no model call, and the reply counts the send.
    let rt = runtime();
    let model = Echo::default();
    let discord = Arc::new(StandIn::default());
    let (d, m, p) = (discord.clone(), model.clone(), path.clone());
    rt.block_on(async move {
        let bot = bot_on(&p, d.clone(), m.clone());
        bot.handle(dm("stop")).await.unwrap();
        assert!(!bot.children().is_open());
        assert_eq!(m.0.load(Ordering::SeqCst), 0, "stop asks no model");
        let replies = d.texts();
        assert!(
            replies
                .iter()
                .any(|r| r.contains("待機中の送信を1件取り消し")),
            "{replies:?}"
        );
        assert!(
            replies.iter().all(|r| text::is_from_table(r)),
            "{replies:?}"
        );
    });
    rt.shutdown_background();
    assert_eq!(state(&path), ("cancelled".into(), Some("stopped".into())));

    // A restart, then the resume word: the gate is open again.
    let rt = runtime();
    let discord = Arc::new(StandIn::default());
    let (d, p) = (discord.clone(), path.clone());
    rt.block_on(async move {
        let bot = bot_on(&p, d.clone(), Echo::default());
        assert!(!bot.children().is_open(), "a restart keeps the gate closed");
        bot.handle(dm("resume")).await.unwrap();
        assert!(bot.children().is_open());
        let replies = d.texts();
        assert!(
            replies
                .iter()
                .any(|r| r.contains("停止で取り消した送信は1件")),
            "{replies:?}"
        );
    });
    rt.shutdown_background();

    // However long after its window the sender is asked, the cancelled send never goes.
    let c = store::open(&path).unwrap();
    let counting = Counting::default();
    for later in [
        UNDO_WINDOW + SignedDuration::from_mins(1),
        SignedDuration::from_hours(48),
    ] {
        let out = gate::dispatch_due(&c, &counting, t0 + later).unwrap();
        assert!(out.is_empty(), "{out:?}");
        assert!(!out.iter().any(|o| matches!(o, Dispatched::Delivered(_))));
    }
    assert_eq!(counting.0.load(Ordering::SeqCst), 0);
    assert_eq!(state(&path), ("cancelled".into(), Some("stopped".into())));
    let went: i64 = c
        .query_row(
            "SELECT count(*) FROM send WHERE state IN ('sent', 'unknown')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(went, 0);
}
