//! Stop and resume go by the ids Discord gives them: the gate opens for a resume whose id is later than
//! that of every stop. Discord and the model are stand-ins; no test binds a port or waits for a time.

use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError, Outgoing,
    STOP_ID,
};
use kureha::store::EventLog;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::task::JoinHandle;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const STOPPED: &str = "停止しました。";
const ALREADY_STOPPED: &str = "すでに停止しています。";
const RESUMED: &str = "再開しました。";
const CLOSED: &str = "ゲートが閉じています";

#[derive(Default)]
struct StandIn(Mutex<Vec<String>>);

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.0.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.0.lock().unwrap().push(msg.text);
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

/// Takes a message without its id where `Bot` has no `handle_message` of its own, which comes first.
#[allow(dead_code)]
trait WithoutId {
    fn handle_message(&self, id: u64, ev: Incoming) -> JoinHandle<()>;
}

impl WithoutId for Bot<StandIn, NoModel> {
    fn handle_message(&self, _: u64, ev: Incoming) -> JoinHandle<()> {
        self.handle(ev)
    }
}

/// An id that Discord gives `ms` milliseconds after some moment: the time stands above the low 22 bits.
fn id(ms: u64) -> u64 {
    (1_000_000_000 + ms) << 22
}

/// The id of a message that Discord takes in an hour from now. Its ids count from the start of 2015.
fn id_in_an_hour() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    (now.as_millis() as u64 - 1_420_070_400_000 + 3_600_000) << 22
}

struct Rig {
    bot: Bot<StandIn, NoModel>,
    discord: Arc<StandIn>,
}

fn config() -> Config {
    Config {
        person: PERSON,
        defer_after: Duration::from_secs(600),
        stop_limit: Duration::from_secs(5),
    }
}

fn rig() -> Rig {
    let discord = Arc::new(StandIn::default());
    let bot = Bot::new(config(), discord.clone(), NoModel, Arc::new(Quiet));
    Rig { bot, discord }
}

/// A bot on the record at `path`.
fn rig_on(path: &Path) -> Rig {
    let discord = Arc::new(StandIn::default());
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(config(), discord.clone(), NoModel, Arc::new(Quiet), events);
    Rig { bot, discord }
}

fn fresh_db(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("resume-by-id-{name}.db"));
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    path
}

fn message(text: &str) -> Incoming {
    Incoming::Message {
        author: PERSON,
        guild: None,
        channel: DM,
        text: text.into(),
    }
}

/// What the person does.
#[derive(Clone, Copy)]
enum Act {
    Stop(u64),
    /// By the button.
    Press(u64),
    Resume(u64),
}

impl Rig {
    fn give(&self, act: Act) -> JoinHandle<()> {
        match act {
            Act::Stop(id) => self.bot.handle_message(id, message("停止")),
            Act::Resume(id) => self.bot.handle_message(id, message("再開")),
            Act::Press(id) => self.bot.handle(Incoming::Button {
                author: PERSON,
                guild: None,
                channel: DM,
                interaction: InteractionRef {
                    id,
                    token: "interaction-token".into(),
                },
                custom_id: STOP_ID.into(),
            }),
        }
    }

    /// Each act once the one before it is done.
    async fn one_by_one(&self, acts: &[Act]) {
        for act in acts {
            self.give(*act).await.unwrap();
        }
    }

    fn open(&self) -> bool {
        self.bot.children().is_open()
    }

    fn replies(&self) -> Vec<String> {
        self.discord.0.lock().unwrap().clone()
    }
}

/// Gives both acts at once, from a task on the runtime's one worker, which runs the task that was made
/// last before the others; then waits until both are done.
async fn at_once(rig: Rig, acts: [Act; 2]) -> Rig {
    tokio::spawn(async move {
        let tasks = acts.map(|act| rig.give(act));
        for task in tasks {
            task.await.unwrap();
        }
        rig
    })
    .await
    .unwrap()
}

fn starts(replies: &[String], with: &[&str]) {
    assert_eq!(replies.len(), with.len(), "{replies:?}");
    for (reply, with) in replies.iter().zip(with) {
        assert!(reply.starts_with(with), "{with}: {replies:?}");
    }
}

#[tokio::test]
async fn the_gate_opens_for_the_later_id() {
    for stop in [Act::Stop(id(10_000)), Act::Press(id(10_000))] {
        // In the order of the ids.
        let r = rig();
        r.one_by_one(&[stop, Act::Resume(id(20_000))]).await;
        assert!(r.open());
        starts(&r.replies(), &[STOPPED, RESUMED]);

        // The resume has the earlier id.
        let r = rig();
        r.one_by_one(&[stop, Act::Resume(id(5_000))]).await;
        assert!(!r.open());
        starts(&r.replies(), &[STOPPED, CLOSED]);
        r.one_by_one(&[Act::Resume(id(20_000))]).await;
        assert!(r.open());
    }
}

/// Of two stops the later id counts, whichever was taken in last.
#[tokio::test]
async fn the_latest_of_several_stops_counts() {
    let r = rig();
    let (late, early) = (Act::Stop(id(30_000)), Act::Press(id(10_000)));
    r.one_by_one(&[late, early, Act::Resume(id(20_000))]).await;
    assert!(!r.open());
    starts(&r.replies(), &[STOPPED, ALREADY_STOPPED, CLOSED]);
}

/// A stop always closes the gate, also one whose id is earlier than that of a resume that was taken in.
#[tokio::test]
async fn a_stop_closes_the_gate_whatever_its_id() {
    let r = rig();
    r.one_by_one(&[Act::Resume(id(20_000)), Act::Stop(id(10_000))])
        .await;
    assert!(!r.open());
    assert!(r.replies().last().unwrap().starts_with(STOPPED));
    r.one_by_one(&[Act::Resume(id(5_000))]).await;
    assert!(!r.open());
    r.one_by_one(&[Act::Resume(id(30_000))]).await;
    assert!(r.open());
}

/// The clocks of Discord's machines are not one: ids within a second of each other leave it stopped.
#[tokio::test]
async fn ids_close_together_leave_the_gate_closed() {
    for (after, open) in [(0, false), (1, false), (1_000, false), (1_001, true)] {
        let r = rig();
        r.one_by_one(&[Act::Press(id(10_000)), Act::Resume(id(10_000 + after))])
            .await;
        assert_eq!(r.open(), open, "{after} ms");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_resume_and_then_a_stop_at_once_end_stopped() {
    let r = rig();
    r.one_by_one(&[Act::Stop(id(10_000))]).await;
    let r = at_once(r, [Act::Resume(id(20_000)), Act::Stop(id(30_000))]).await;
    assert!(!r.open());
    let replies = r.replies();
    assert!(!replies.last().unwrap().starts_with(RESUMED), "{replies:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_stop_and_then_a_resume_at_once_end_open() {
    let r = at_once(rig(), [Act::Stop(id(10_000)), Act::Resume(id(20_000))]).await;
    assert!(r.open());
    starts(&r.replies(), &[STOPPED, RESUMED]);
}

/// A start with a closed gate counts as a stop: a resume from before it does not open the gate, one
/// from after it does.
#[tokio::test]
async fn after_a_restart_only_a_new_resume_opens_the_gate() {
    let path = fresh_db("restart");
    let r = rig_on(&path);
    r.one_by_one(&[Act::Stop(id(10_000))]).await;
    drop(r);

    let r = rig_on(&path);
    // Both ids are of 2015; the second is later than that of the stop.
    r.one_by_one(&[Act::Resume(id(5_000)), Act::Resume(id(20_000))])
        .await;
    assert!(!r.open());
    assert!(!EventLog::open(&path).unwrap().gate_is_open().unwrap());
    starts(&r.replies(), &[CLOSED, CLOSED]);
    r.one_by_one(&[Act::Resume(id_in_an_hour())]).await;
    assert!(r.open());
    assert!(EventLog::open(&path).unwrap().gate_is_open().unwrap());
}
