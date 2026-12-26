//! kureha#395, what `dm_size.rs` leaves: a queued DM whose layout is missing or does not read, a
//! refused draft-refusal frame after a restart, and a stop while the refusal cannot be written.
//! All entries and all mail here are made up. The bot runs on tokio's paused clock.

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use kureha::bot::answer::{Call, ExplainCall, Makiba, Outcome, Running};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing, Source,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const CAPTURE: &str = include_str!("fixtures/screen_model_answers.json");
const CLOSED_ONE: &str =
    "お知らせできていなかった判断待ちが1件ありました。どれもすでに片づいています。";

#[derive(Default)]
struct StandIn {
    plain: Mutex<Vec<String>>,
    refuses: AtomicBool,
    /// Refuses the next laid-out message alone.
    refuse_next: AtomicBool,
    plain_down: AtomicBool,
    down: AtomicBool,
    tried: Mutex<usize>,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        if self.down.load(Ordering::SeqCst) || self.plain_down.load(Ordering::SeqCst) {
            return Err("no answer".into());
        }
        self.plain.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        self.send(channel, msg).await.map(|()| Some(9000))
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn send_laid_note(&self, _: u64, _: Laid) -> Result<Option<u64>, LaidError> {
        *self.tried.lock().unwrap() += 1;
        if self.down.load(Ordering::SeqCst) {
            return Err(LaidError::Failed("no answer".into()));
        }
        if self.refuses.load(Ordering::SeqCst) || self.refuse_next.swap(false, Ordering::SeqCst) {
            return Err(LaidError::Refused("too large".into()));
        }
        Ok(Some(1))
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(drop)
    }
    async fn edit_laid(&self, _: u64, _: u64, _: Laid) -> Result<(), LaidError> {
        Ok(())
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

/// Answers what is no draft, so that each matter it is asked about is refused.
struct NoModel;
impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok("not a draft".into())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// What a test does the next time the clock is read.
type Hook = Mutex<Option<Box<dyn FnOnce() + Send>>>;

struct Ticking {
    base: Timestamp,
    start: tokio::time::Instant,
    hook: Arc<Hook>,
}

impl Clock for Ticking {
    fn now(&self) -> Timestamp {
        let hook = self.hook.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
        self.base + SignedDuration::try_from(self.start.elapsed()).unwrap()
    }
}

#[derive(Default)]
struct Screen(Mutex<Vec<Value>>);

impl Screen {
    fn text(&self) -> Result<String, kureha::Error> {
        let entries = self.0.lock().unwrap().clone();
        let model = json!({"answers": {"entries": entries}, "merges": [], "hand_merges": []});
        Ok(json!({"interface": 3, "model": model}).to_string())
    }
}

impl Source for Screen {
    fn read(&self) -> Result<String, kureha::Error> {
        self.text()
    }
}

struct Ends;
impl Running for Ends {
    fn finish(self: Box<Self>) -> Outcome {
        Outcome {
            exit: Some(0),
            said: String::new(),
        }
    }
}

impl Makiba for Screen {
    fn screen(&self) -> Result<String, kureha::Error> {
        self.text()
    }
    fn start(&self, _: &Call) -> std::io::Result<Box<dyn Running>> {
        Ok(Box::new(Ends))
    }
    fn start_explain(&self, _: &ExplainCall) -> std::io::Result<Box<dyn Running>> {
        Ok(Box::new(Ends))
    }
}

fn entry() -> Value {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let mut e = capture["model"]["answers"]["entries"][0].clone();
    e["id"] = json!(1);
    e["version"] = json!("v1");
    e
}

struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    screen: Arc<Screen>,
    bot: Bot<StandIn, NoModel>,
    hook: Arc<Hook>,
}

fn run(path: PathBuf, discord: Arc<StandIn>, screen: Arc<Screen>, at: &str) -> Rig {
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(60),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), NoModel, Arc::new(Quiet), events);
    let hook: Arc<Hook> = Arc::default();
    bot.set_clock(Arc::new(Ticking {
        base: at.parse().unwrap(),
        start: tokio::time::Instant::now(),
        hook: hook.clone(),
    }));
    bot.set_time_zone(TimeZone::UTC);
    bot.set_protected_person_key(Some("/keys/person.key".into()));
    bot.set_answer_buttons(Some(screen.clone()));
    Rig {
        path,
        discord,
        screen,
        bot,
        hook,
    }
}

fn fresh(name: &str) -> Rig {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dm-size-replay-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    run(path, Arc::default(), Arc::default(), "2026-12-24T08:00:00Z")
}

impl Rig {
    fn restart(self) -> Rig {
        run(self.path, self.discord, self.screen, "2026-12-24T08:30:00Z")
    }

    fn show(&self, entries: Vec<Value>) {
        *self.screen.0.lock().unwrap() = entries;
    }

    fn conn(&self) -> Connection {
        let c = Connection::open(&self.path).unwrap();
        c.busy_timeout(Duration::from_secs(10)).unwrap();
        c
    }

    async fn announce(&self) {
        let mut conn = store::open(&self.path).unwrap();
        self.bot
            .announce_pending(&self.screen, &mut conn)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    async fn replay(&self) {
        let mut conn = store::open(&self.path).unwrap();
        self.bot.resend_queued(&mut conn).await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    fn state(&self, notice: i64) -> String {
        let sql = "SELECT state FROM notice WHERE id = ?1";
        self.conn()
            .query_row(sql, params![notice], |r| r.get(0))
            .unwrap()
    }
}

/// A queued DM of one new entry, closed since, whose stored layout is then set to `layout`.
async fn closed_with_layout(name: &str, layout: Option<&str>) {
    let rig = fresh(name);
    rig.discord.down.store(true, Ordering::SeqCst);
    rig.show(vec![entry()]);
    rig.announce().await;
    rig.show(Vec::new());
    rig.announce().await;
    let sql = "UPDATE notice SET layout = ?1 WHERE id = 1";
    rig.conn().execute(sql, params![layout]).unwrap();
    rig.discord.down.store(false, Ordering::SeqCst);
    let rig = rig.restart();
    rig.replay().await;
    assert_eq!(rig.state(1), "dropped");
    assert_eq!(*rig.discord.plain.lock().unwrap(), [CLOSED_ONE]);
}

#[tokio::test(start_paused = true)]
async fn a_closed_entry_is_not_told_as_new_without_a_layout() {
    closed_with_layout("none", None).await;
}

#[tokio::test(start_paused = true)]
async fn a_closed_entry_is_not_told_as_new_with_a_layout_that_does_not_read() {
    closed_with_layout("unread", Some("not a layout")).await;
}

#[tokio::test(start_paused = true)]
async fn a_refused_draft_refusal_frame_is_not_sent_again_after_a_restart() {
    let rig = fresh("sheet");
    rig.conn()
        .execute_batch(
            "INSERT INTO source_observation
                 (account, source, source_ref, version, body, detail, observed_at)
             VALUES (1, 'mail', '<a@example.com>', 'v1', 'hello',
                     '{\"thread\":\"<a@example.com>\",\"from\":\"sender@example.com\",\
                       \"subject\":\"A question\",\"date\":\"2026-12-23T10:00:00Z\"}',
                     '2026-12-23T10:00:00Z');
             INSERT INTO matter (account, kind, summary, source_observation_id, state,
                                 written_by, created_at)
             VALUES (1, 'needs_reply', 'A question', last_insert_rowid(), 'open', 'ai',
                     '2026-12-23T10:00:00Z');",
        )
        .unwrap();
    rig.discord.refuses.store(true, Ordering::SeqCst);
    rig.discord.plain_down.store(true, Ordering::SeqCst);
    assert_eq!(rig.bot.draft_matters().await.unwrap().told, 1);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(*rig.discord.tried.lock().unwrap(), 1);
    rig.discord.refuses.store(false, Ordering::SeqCst);
    rig.discord.plain_down.store(false, Ordering::SeqCst);
    let rig = rig.restart();
    rig.replay().await;
    assert_eq!(*rig.discord.tried.lock().unwrap(), 1);
    assert_eq!(rig.discord.plain.lock().unwrap().len(), 1);
    assert_eq!(rig.state(1), "sent");
}

/// The outbox is cancelled, as a stop cancels it, while the send is in flight: its row is read
/// and the write that replaces it fails.
#[tokio::test(start_paused = true)]
async fn a_send_cancelled_before_discord_drops_its_row() {
    let rig = fresh("flight");
    rig.discord.down.store(true, Ordering::SeqCst);
    rig.show(vec![entry()]);
    rig.announce().await;
    rig.show(Vec::new());
    rig.announce().await;
    rig.conn()
        .execute_batch(
            "CREATE TRIGGER no_line BEFORE INSERT ON event WHEN NEW.detail = 'entries gone'
             BEGIN SELECT RAISE(ABORT, 'no'); END",
        )
        .unwrap();
    rig.discord.down.store(false, Ordering::SeqCst);
    let rig = rig.restart();
    let outbox = rig.bot.clone();
    *rig.hook.lock().unwrap() = Some(Box::new(move || {
        outbox.outbox().cancel_all();
    }));
    rig.replay().await;
    assert!(rig.hook.lock().unwrap().is_none());
    rig.conn().execute_batch("DROP TRIGGER no_line").unwrap();
    assert_eq!(rig.state(1), "dropped");
    let rig = rig.restart();
    rig.replay().await;
    assert_eq!(*rig.discord.plain.lock().unwrap(), Vec::<String>::new());
}

/// Refused one layout, the other notice of the same pass, with the same reference, still has its
/// own tried.
#[tokio::test(start_paused = true)]
async fn a_refusal_counts_for_its_own_notice_alone() {
    let rig = fresh("two");
    for n in ["a", "b"] {
        let sql = "INSERT INTO source_observation
                       (account, source, source_ref, version, body, detail, observed_at)
                   VALUES (1, 'mail', ?1, 'v1', 'hello', ?2, '2026-12-23T10:00:00Z')";
        let id = format!("<{n}@example.com>");
        let detail = json!({"thread": id, "from": "sender@example.com",
                            "subject": n, "date": "2026-12-23T10:00:00Z"});
        let conn = rig.conn();
        conn.execute(sql, params![id, detail.to_string()]).unwrap();
        conn.execute(
            "INSERT INTO matter (account, kind, summary, source_observation_id, state,
                                 written_by, created_at)
             VALUES (1, 'needs_reply', ?1, ?2, 'open', 'ai', '2026-12-23T10:00:00Z')",
            params![n, conn.last_insert_rowid()],
        )
        .unwrap();
    }
    rig.discord.refuse_next.store(true, Ordering::SeqCst);
    assert_eq!(rig.bot.draft_matters().await.unwrap().told, 2);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(*rig.discord.tried.lock().unwrap(), 2);
    let references: i64 = rig
        .conn()
        .query_row(
            "SELECT count(DISTINCT \"ref\") FROM event WHERE kind = 'notice_sent'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(references, 1, "the two share their reference");
}

/// Guard: the stop finds the send waiting for its retry.
#[tokio::test(start_paused = true)]
async fn a_stop_while_the_refusal_cannot_be_written_drops_the_notice() {
    let rig = fresh("stop");
    rig.conn()
        .execute_batch(
            "CREATE TRIGGER no_refusal BEFORE INSERT ON event WHEN NEW.kind = 'layout_refused'
             BEGIN SELECT RAISE(ABORT, 'no'); END",
        )
        .unwrap();
    rig.discord.refuses.store(true, Ordering::SeqCst);
    rig.show(vec![entry()]);
    let mut conn = store::open(&rig.path).unwrap();
    rig.bot
        .announce_pending(&rig.screen, &mut conn)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    // It waits for its retry; the stop cancels it there.
    let stop = Incoming::Message {
        channel: DM,
        guild: None,
        author: PERSON,
        text: "stop".into(),
    };
    rig.bot.handle(stop).await.unwrap();
    tokio::time::sleep(Duration::from_secs(10 * 60)).await;
    assert_eq!(rig.state(1), "dropped");
}
