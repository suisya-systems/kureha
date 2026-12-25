//! kureha#305: a press of a send's cancel button, or of "no reply needed", is written without
//! waiting for Discord's acknowledgement, so a Discord that answers it late, never or with a
//! refusal lets no send go that the person cancelled in its undo window, and the person still reads
//! the same words. Discord is a stand-in; no test binds a port. All mail here is made up.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::gate;
use kureha::bot::sender::{DryRunSender, Outgoing as SendOut, Sender};
use kureha::bot::{Bot, Children, Config, Discord, Incoming, InteractionRef, Laid, LaidError};
use kureha::bot::{Log, Model, ModelError, Outgoing};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const CANCEL: &str = "kureha:send-cancel:1";
const NO_REPLY: &str = "kureha:no-reply:1";
const CANCELLED: &str = "送信 #1 を取り消しました。";
const DISMISSED: &str = "返信不要にしました。";
const DISMISSED_SEND: &str = "送信 #1 を取り消しました";
const TOO_LATE: &str = "送信 #1 はもう送信として記録しました";

/// What Discord does with the acknowledgement of a press.
enum Ack {
    Never,
    /// Answers once the test releases it.
    Late(Arc<Notify>),
    /// Refuses it, and then every answer and followup, as Discord does for a press it holds as
    /// unanswered.
    Refused,
}

struct StandIn {
    ack: Ack,
    /// A plain DM is never answered.
    dm_hangs: bool,
    asked: AtomicUsize,
    /// Acknowledgements asked and not yet over.
    unanswered: AtomicUsize,
    /// Answers in the place of an acknowledgement.
    answers: Mutex<Vec<String>>,
    followups: Mutex<Vec<String>>,
    /// Answers and followups asked for, taken or not.
    tried: AtomicUsize,
    sent: Mutex<Vec<(u64, String)>>,
}

impl StandIn {
    fn answers(&self) -> Vec<String> {
        self.answers.lock().unwrap().clone()
    }
    fn followups(&self) -> Vec<String> {
        self.followups.lock().unwrap().clone()
    }
    fn dms(&self) -> Vec<String> {
        let sent = self.sent.lock().unwrap();
        sent.iter()
            .filter(|s| s.0 == DM)
            .map(|s| s.1.clone())
            .collect()
    }
    fn take(&self, into: &Mutex<Vec<String>>, text: String) -> Result<(), String> {
        self.tried.fetch_add(1, Ordering::SeqCst);
        if matches!(self.ack, Ack::Refused) {
            return Err("Unknown Webhook".into());
        }
        into.lock().unwrap().push(text);
        Ok(())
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
        if self.dm_hangs {
            std::future::pending::<()>().await;
        }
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
        self.asked.fetch_add(1, Ordering::SeqCst);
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
        self.take(&self.followups, msg.text)
    }
    async fn answer_deferred(&self, _: &InteractionRef, msg: Laid) -> Result<(), LaidError> {
        self.take(&self.answers, msg.plain.text)
            .map_err(LaidError::Failed)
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

/// Counts what the gate hands over.
#[derive(Default)]
struct Counting(AtomicUsize);

impl Sender for Counting {
    fn send(&self, _: &Connection, _: &SendOut) -> Result<i64, kureha::Error> {
        unreachable!("the gate hands sends over by deliver")
    }
    fn deliver(&self, c: &Connection, n: i64, o: &SendOut) -> Result<(), kureha::Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        DryRunSender.deliver(c, n, o)
    }
}

fn fresh_db(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("press-no-wait-{name}.db"));
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    path
}

/// Matter 1, its draft and the person's live approval of it; send #1 numbered and waiting in its
/// undo window from `t0`.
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

fn read<T: rusqlite::types::FromSql>(path: &Path, sql: &str) -> T {
    store::open(path)
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
}

fn send_state(path: &Path) -> String {
    read(path, "SELECT state FROM send WHERE number = 1")
}

fn matter_state(path: &Path) -> String {
    read(path, "SELECT state FROM matter WHERE id = 1")
}

fn revoked(path: &Path) -> bool {
    read(
        path,
        "SELECT revoked_at IS NOT NULL FROM approval WHERE id = 1",
    )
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

async fn ended(press: JoinHandle<()>) {
    tokio::time::timeout(Duration::from_secs(20), press)
        .await
        .expect("watchdog: the press never ended")
        .unwrap();
}

struct Running {
    bot: Bot<StandIn, NoModel>,
    discord: Arc<StandIn>,
    path: PathBuf,
    t0: Timestamp,
}

/// A bot and a send waiting in its undo window.
fn running(name: &str, ack: Ack, dm_hangs: bool) -> Running {
    let path = fresh_db(name);
    let t0 = Timestamp::now();
    queue_one(&path, t0);
    let events = Arc::new(EventLog::open(&path).unwrap());
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(600),
        stop_limit: Duration::from_secs(5),
    };
    let discord = Arc::new(StandIn {
        ack,
        dm_hangs,
        asked: AtomicUsize::new(0),
        unanswered: AtomicUsize::new(0),
        answers: Mutex::default(),
        followups: Mutex::default(),
        tried: AtomicUsize::new(0),
        sent: Mutex::default(),
    });
    let bot = Bot::with_events(config, discord.clone(), NoModel, Arc::new(Quiet), events);
    assert_eq!(send_state(&path), "waiting");
    Running {
        bot,
        discord,
        path,
        t0,
    }
}

impl Running {
    fn press(&self, custom_id: &str) -> JoinHandle<()> {
        self.bot.handle(Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id: 900,
                token: "interaction-token".into(),
            },
            custom_id: custom_id.into(),
        })
    }

    /// The gate's pass after the send's window has ended; how many sends it handed over.
    fn pass_after_the_window(&self) -> usize {
        let c = store::open(&self.path).unwrap();
        let sender = Counting::default();
        let at = self.t0 + SignedDuration::from_mins(6);
        gate::dispatch_due(&c, &sender, at).unwrap();
        sender.0.load(Ordering::SeqCst)
    }

    /// `done` came while the acknowledgement was still unanswered.
    async fn written_before_the_answer(&self, what: &str, done: impl Fn(&Path) -> bool) {
        wait_for("the acknowledgement", || {
            self.discord.asked.load(Ordering::SeqCst) == 1
        })
        .await;
        wait_for(what, || done(&self.path)).await;
        assert_eq!(
            self.discord.unanswered.load(Ordering::SeqCst),
            1,
            "the press waited for the acknowledgement"
        );
    }
}

fn cancelled(path: &Path) -> bool {
    send_state(path) == "cancelled"
}

fn dismissed(path: &Path) -> bool {
    matter_state(path) == "dropped" && revoked(path) && cancelled(path)
}

fn say(texts: &[String], words: &str) -> bool {
    texts.iter().any(|t| t.contains(words))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_waits_for_no_acknowledgement() {
    let r = running("cancel-never", Ack::Never, false);
    let press = r.press(CANCEL);
    r.written_before_the_answer("the cancelled send", cancelled)
        .await;
    assert_eq!(r.pass_after_the_window(), 0);

    ended(press).await;
    assert!(say(&r.discord.dms(), CANCELLED), "{:?}", r.discord.dms());
    assert!(say(&r.discord.followups(), CANCELLED));
    assert_eq!(r.discord.followups().len(), 1);
    assert_eq!(send_state(&r.path), "cancelled");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dismissal_waits_for_no_acknowledgement() {
    let r = running("dismiss-never", Ack::Never, false);
    let press = r.press(NO_REPLY);
    r.written_before_the_answer("the dismissal", dismissed)
        .await;
    assert_eq!(r.pass_after_the_window(), 0);

    ended(press).await;
    for texts in [r.discord.dms(), r.discord.followups()] {
        assert!(say(&texts, DISMISSED), "{texts:?}");
        assert!(say(&texts, DISMISSED_SEND), "{texts:?}");
    }
}

/// A late acknowledgement: written before it, and then answered in its place.
async fn late(name: &str, button: &str, done: fn(&Path) -> bool, words: &str) {
    let release = Arc::new(Notify::new());
    let r = running(name, Ack::Late(release.clone()), false);
    let press = r.press(button);
    r.written_before_the_answer("the write", done).await;
    assert!(r.discord.answers().is_empty());

    release.notify_one();
    ended(press).await;
    assert!(
        say(&r.discord.answers(), words),
        "{:?}",
        r.discord.answers()
    );
    assert!(r.discord.followups().is_empty());
    assert!(r.discord.dms().is_empty(), "{:?}", r.discord.dms());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_acknowledgement_delays_no_cancel() {
    late("cancel-late", CANCEL, cancelled, CANCELLED).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_acknowledgement_delays_no_dismissal() {
    late("dismiss-late", NO_REPLY, dismissed, DISMISSED).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_words_of_an_unacknowledged_press_reach_the_dm() {
    for (name, button, words) in [
        ("cancel-refused", CANCEL, CANCELLED),
        ("dismiss-refused", NO_REPLY, DISMISSED),
    ] {
        let r = running(name, Ack::Refused, false);
        ended(r.press(button)).await;
        assert_eq!(send_state(&r.path), "cancelled");
        assert!(say(&r.discord.dms(), words), "{:?}", r.discord.dms());
        assert_eq!(r.discord.tried.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_after_the_send_has_gone_says_so() {
    let r = running("gone", Ack::Never, false);
    assert_eq!(r.pass_after_the_window(), 1);
    ended(r.press(CANCEL)).await;
    assert_eq!(send_state(&r.path), "sent");
    assert!(say(&r.discord.dms(), TOO_LATE), "{:?}", r.discord.dms());
    assert!(!say(&r.discord.dms(), CANCELLED));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dm_that_hangs_holds_back_no_followup() {
    let r = running("dm-hangs", Ack::Never, true);
    let press = r.press(CANCEL);
    r.written_before_the_answer("the cancelled send", cancelled)
        .await;
    ended(press).await;
    assert!(say(&r.discord.followups(), CANCELLED));
}
