//! kureha#288: a press of the stop button stops everything from its arrival. The acknowledgement
//! goes beside the stop, so a Discord that answers it late, never or with a refusal delays neither
//! the closed gate, nor the end of the model's process, nor the cancel of a waiting send, and the
//! person still reads that kureha stopped. Discord is a stand-in; no test binds a port. All mail
//! here is made up.

use jiff::Timestamp;
use kureha::bot::gate;
use kureha::bot::{Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model};
use kureha::bot::{ModelError, Outgoing, STOP_ID};
use kureha::store::{self, EventLog};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const STOPPED: &str = "停止しました。ゲートを閉じました";

/// What Discord does with the acknowledgement of a press.
enum Ack {
    Never,
    /// Answers once the test releases it.
    Late(Arc<Notify>),
    /// Refuses it, and then every followup, as Discord does for a press it holds as unanswered.
    Refused,
}

struct StandIn {
    ack: Ack,
    /// Acknowledgements asked and not yet over.
    unanswered: AtomicUsize,
    asked: AtomicBool,
    followups: Mutex<Vec<String>>,
    sent: Mutex<Vec<(u64, String)>>,
}

impl StandIn {
    fn new(ack: Ack) -> Arc<Self> {
        Arc::new(StandIn {
            ack,
            unanswered: AtomicUsize::new(0),
            asked: AtomicBool::new(false),
            followups: Mutex::default(),
            sent: Mutex::default(),
        })
    }
    fn followups(&self) -> Vec<String> {
        self.followups.lock().unwrap().clone()
    }
    fn sent(&self) -> Vec<(u64, String)> {
        self.sent.lock().unwrap().clone()
    }
}

/// Counts down when the call is over, however it ends.
struct Unanswered<'a>(&'a AtomicUsize);

impl Drop for Unanswered<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push((channel, msg.text));
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        self.unanswered.fetch_add(1, Ordering::SeqCst);
        let _call = Unanswered(&self.unanswered);
        self.asked.store(true, Ordering::SeqCst);
        match &self.ack {
            Ack::Never => std::future::pending().await,
            Ack::Late(release) => {
                release.notified().await;
                Ok(())
            }
            Ack::Refused => Err("the stand-in takes no acknowledgement".into()),
        }
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        if matches!(self.ack, Ack::Refused) {
            return Err("Unknown Webhook".into());
        }
        self.followups.lock().unwrap().push(msg.text);
        Ok(())
    }
}

/// A model whose child is a real process that does not end by itself.
struct ChildModel;

impl Model for ChildModel {
    async fn ask(&self, children: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        let argv = ["sleep".to_string(), "600".to_string()];
        let answer = children.run(&argv, prompt, None)?;
        answer.await.map_err(|_| ModelError::Stopped)?
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

fn fresh_db(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("stop-ack-{name}.db"));
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    path
}

/// A mail, its open matter, a draft and the person's live approval of it; the send numbered and
/// waiting in its undo window.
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
    gate::shown(&c, number, t0).unwrap();
}

fn gate_row_open(path: &Path) -> bool {
    store::open(path)
        .unwrap()
        .query_row("SELECT open FROM gate WHERE id = 1", [], |r| r.get(0))
        .unwrap()
}

fn send_state(path: &Path) -> String {
    store::open(path)
        .unwrap()
        .query_row("SELECT state FROM send WHERE number = 1", [], |r| r.get(0))
        .unwrap()
}

/// The time cap is only a hang watchdog.
async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "watchdog: {what} not within 20 s"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

struct Running {
    bot: Bot<StandIn, ChildModel>,
    discord: Arc<StandIn>,
    path: PathBuf,
    child: i32,
}

/// A bot with a model child at work and a send waiting in its undo window.
async fn running(name: &str, ack: Ack) -> Running {
    let path = fresh_db(name);
    queue_one(&path, Timestamp::now());
    let events = Arc::new(EventLog::open(&path).unwrap());
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(600),
        stop_limit: Duration::from_secs(5),
    };
    let discord = StandIn::new(ack);
    let bot = Bot::with_events(config, discord.clone(), ChildModel, Arc::new(Quiet), events);
    let _work = bot.handle(Incoming::Message {
        author: PERSON,
        guild: None,
        channel: DM,
        text: "think".into(),
    });
    wait_for("the model child", || !bot.children().pids().is_empty()).await;
    let child = bot.children().pids()[0];
    assert_eq!(send_state(&path), "waiting");
    Running {
        bot,
        discord,
        path,
        child,
    }
}

fn press_stop(r: &Running) -> tokio::task::JoinHandle<()> {
    r.bot.handle(Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id: 900,
            token: "interaction-token".into(),
        },
        custom_id: STOP_ID.into(),
    })
}

/// Whether the process has ended and was reaped, as a stop leaves the children it kills.
fn reaped(pid: i32) -> bool {
    // SAFETY: signal 0 sends nothing; it only asks whether the process is there.
    unsafe { libc::kill(pid, 0) == -1 }
}

/// The stop has acted: the gate closed and written, the child ended, the send cancelled.
async fn stopped(r: &Running) {
    wait_for("the closed gate", || !r.bot.children().is_open()).await;
    wait_for("the written gate", || !gate_row_open(&r.path)).await;
    wait_for("the child's end", || reaped(r.child)).await;
    wait_for("the cancelled send", || send_state(&r.path) == "cancelled").await;
}

/// The stop has acted while the acknowledgement is still unanswered, and no followup, which
/// Discord would refuse before it, has gone out.
async fn stopped_before_the_answer(r: &Running) {
    wait_for("the acknowledgement", || {
        r.discord.asked.load(Ordering::SeqCst)
    })
    .await;
    stopped(r).await;
    assert_eq!(
        r.discord.unanswered.load(Ordering::SeqCst),
        1,
        "the stop waited for the acknowledgement"
    );
    assert!(r.discord.followups().is_empty());
}

fn says_stopped(texts: &[String]) -> bool {
    texts.iter().any(|t| t.starts_with(STOPPED))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_acknowledgement_that_never_returns_delays_nothing_of_a_stop() {
    let r = running("never", Ack::Never).await;
    let stop = press_stop(&r);
    stopped_before_the_answer(&r).await;

    // The acknowledgement runs out of time and the reply goes all the same.
    tokio::time::timeout(Duration::from_secs(20), stop)
        .await
        .expect("watchdog: the stop never ended")
        .unwrap();
    assert_eq!(r.discord.unanswered.load(Ordering::SeqCst), 0);
    assert!(says_stopped(&r.discord.followups()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_acknowledgement_delays_nothing_of_a_stop() {
    let release = Arc::new(Notify::new());
    let r = running("late", Ack::Late(release.clone())).await;
    let stop = press_stop(&r);
    stopped_before_the_answer(&r).await;

    release.notify_one();
    tokio::time::timeout(Duration::from_secs(20), stop)
        .await
        .expect("watchdog: the stop never ended")
        .unwrap();
    assert!(says_stopped(&r.discord.followups()));
    let in_dm: Vec<String> = r.discord.sent().into_iter().map(|s| s.1).collect();
    assert!(!says_stopped(&in_dm), "{in_dm:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_reply_of_an_unacknowledged_stop_reaches_the_dm() {
    let r = running("refused", Ack::Refused).await;
    let stop = press_stop(&r);
    stopped(&r).await;
    tokio::time::timeout(Duration::from_secs(20), stop)
        .await
        .expect("watchdog: the stop never ended")
        .unwrap();
    let in_dm: Vec<String> = r
        .discord
        .sent()
        .into_iter()
        .filter(|s| s.0 == DM)
        .map(|s| s.1)
        .collect();
    assert!(says_stopped(&in_dm), "{in_dm:?}");
}
