//! kureha#496: once a "stop" has come since the message with a decision arrived, what went wrong with its
//! draft is not said: the person reads that it was stopped, also when a resume has followed. A child
//! that the stop itself ended stays silent (kureha#483); tests/stop_before_child.rs and
//! tests/decision_card.rs hold that.
//!
//! No network, no child; every decision is made up.

#[path = "common/decisions.rs"]
mod decisions;

use decisions::*;
use jiff::tz::{self, TimeZone};
use kureha::bot::{
    Bot, Children, Config, Discord, InteractionRef, Laid, LaidError, Model, ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

const STOPPED: &str =
    "停止したので、決めごとは何も残していません。残すときは、もう一度書いてください。";
const UNUSABLE: &str = "AI の下書きが決まった形になっていなかったため、使いませんでした。決めごとは何も残していません。もう一度書いてください。";
const SAY: &str = "決めた：それでいこう";

/// The next send says that it is there, and waits to be let go.
type Hold = (oneshot::Sender<()>, oneshot::Receiver<()>);

/// Discord as [`StandIn`], but a message is taken only after the sending task has yielded once: a
/// task that a stop has aborted sends nothing.
#[derive(Default)]
struct Yields {
    taken: StandIn,
    hold: Mutex<Option<Hold>>,
}

impl Yields {
    async fn on_the_way(&self) {
        tokio::task::yield_now().await;
        let hold = self.hold.lock().unwrap().take();
        if let Some((there, go)) = hold {
            there.send(()).unwrap();
            go.await.unwrap();
        }
    }

    fn texts(&self) -> Vec<String> {
        let sent = self.taken.messages.lock().unwrap().clone();
        sent.into_iter().map(|m| m.text).collect()
    }
}

impl Discord for Yields {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.on_the_way().await;
        self.taken.send(channel, msg).await
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.on_the_way().await;
        self.taken.send_laid(channel, msg).await
    }
    async fn respond(&self, to: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.taken.respond(to, msg).await
    }
    async fn defer(&self, to: &InteractionRef) -> Result<(), String> {
        self.taken.defer(to).await
    }
    async fn followup(&self, to: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.taken.followup(to, msg).await
    }
}

/// A model that does `act` during its one call and then returns `answer`.
#[derive(Clone, Default)]
struct Ends {
    act: Arc<Mutex<Option<Act>>>,
    answer: Arc<Mutex<Option<Result<String, ModelError>>>>,
}

impl Model for Ends {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        let act = self.act.lock().unwrap().take();
        if let Some(act) = act {
            act();
        }
        self.answer.lock().unwrap().take().expect("one call")
    }
}

struct Set {
    bot: Bot<Yields, Ends>,
    discord: Arc<Yields>,
    model: Ends,
    path: PathBuf,
}

fn set(name: &str, answer: Result<String, ModelError>) -> Set {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("decision-stop-said-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    let discord = Arc::new(Yields::default());
    let model = Ends::default();
    *model.answer.lock().unwrap() = Some(answer);
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(300),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::with_events(
        config,
        discord.clone(),
        model.clone(),
        Arc::new(Lines::default()),
        Arc::new(EventLog::open(&path).unwrap()),
    );
    bot.set_clock(Arc::new(Wall {
        now: Mutex::new(NOW.parse().unwrap()),
        act: Mutex::default(),
    }));
    bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
    Set {
        bot,
        discord,
        model,
        path,
    }
}

impl Set {
    /// A "stop" and a "resume", each carried out whole during the model's call; only for a runtime of
    /// several threads.
    fn stopped_during_the_call(&self) {
        let (bot, runtime) = (self.bot.clone(), tokio::runtime::Handle::current());
        *self.model.act.lock().unwrap() = Some(Box::new(move || {
            let all = std::thread::spawn(move || {
                for word in ["stop", "resume"] {
                    let task = {
                        let _in = runtime.enter();
                        bot.handle(dm(word))
                    };
                    runtime.block_on(task).unwrap();
                }
            });
            all.join().unwrap();
        }));
    }

    /// What was sent, once `count` messages are there and any further one had the time to arrive.
    async fn sent(&self, count: usize) -> Vec<String> {
        // The cap only catches a hang; the assertions say what is missing.
        for _ in 0..1000 {
            if self.discord.texts().len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        self.discord.texts()
    }

    /// The message with a decision, stopped during the call, leads to the word of the stop alone.
    async fn says_only_that_it_was_stopped(&self) {
        self.stopped_during_the_call();
        let _ = self.bot.handle(dm(SAY)).await;
        let sent = self.sent(3).await;
        assert!(self.model.act.lock().unwrap().is_none(), "no stop came");
        assert!(self.bot.children().is_open());
        assert_eq!(sent.len(), 3, "the two replies and the word: {sent:?}");
        assert!(sent[0].contains("停止しました。"), "{sent:?}");
        assert!(sent[1].contains("再開しました。"), "{sent:?}");
        assert_eq!(sent[2], STOPPED, "{sent:?}");
        let rows: i64 = store::open(&self.path)
            .unwrap()
            .query_row("SELECT count(*) FROM decision", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }
}

fn unusable() -> Result<String, ModelError> {
    Ok("no draft".to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unusable_draft_is_said_only_when_no_stop_has_come() {
    set("unusable", unusable())
        .says_only_that_it_was_stopped()
        .await;

    // With no stop it is said, and a "stop" that comes while it is sent is answered behind it.
    let s = set("unusable-first", unusable());
    let ((there, reached), (go, gone)) = (oneshot::channel(), oneshot::channel());
    *s.discord.hold.lock().unwrap() = Some((there, gone));
    let said = s.bot.handle(dm(SAY));
    tokio::time::timeout(Duration::from_secs(10), reached)
        .await
        .expect("nothing was sent")
        .unwrap();
    let stop = s.bot.handle(dm("stop"));
    // Less than the time after which a layout is sent again as plain text.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        s.discord.texts(),
        Vec::<String>::new(),
        "the stop went first"
    );
    go.send(()).expect("the send was given up");
    let _ = said.await;
    stop.await.unwrap();
    let sent = s.sent(2).await;
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[0], UNUSABLE);
    assert!(sent[1].contains("停止しました。"), "{sent:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_that_failed_is_not_said_after_a_stop() {
    let failures = [
        ("failed", ModelError::Failed("made up".to_string())),
        ("timed-out", ModelError::TimedOut),
        ("cap", ModelError::CapReached(3)),
        // Of the call itself: the look before it finds a model.
        ("no-model", ModelError::NoModel),
    ];
    for (name, failure) in failures {
        set(name, Err(failure))
            .says_only_that_it_was_stopped()
            .await;
    }
}

/// The draft is good, and the write finds that something is missing: after the gate closed and opened
/// during the call, the word of the stop is said in place of that.
async fn kept_after_a_stop(r: &Rig, spoil: impl FnOnce() + Send + 'static) {
    let (close, path) = (r.closes_and_opens(), r.path.clone());
    *r.model.during.lock().unwrap() = Some(Box::new(move || {
        assert!(path.exists());
        spoil();
        close();
    }));
    let before = r.texts().len();
    r.decide(PROGRAM, "決めた：ごみのログの時刻もそれで").await;
    assert!(r.model.during.lock().unwrap().is_none(), "no stop came");
    assert_eq!(r.texts()[before..], [STOPPED]);
}

fn run(path: &std::path::Path, sql: &str) {
    store::open(path).unwrap().execute_batch(sql).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_source_that_is_gone_is_not_said_after_a_stop() {
    let r = rig("gone");
    let path = r.path.clone();
    kept_after_a_stop(&r, move || run(&path, "DELETE FROM utterance")).await;
    r.nothing_kept();
}

#[tokio::test(start_paused = true)]
async fn a_used_decision_that_is_gone_is_not_said_after_a_stop() {
    let r = rig("other-gone");
    r.confirmed().await;
    let path = r.path.clone();
    kept_after_a_stop(&r, move || {
        assert!(kureha(&path, &["forget", "--decision", "1"]).0);
    })
    .await;
    assert_eq!(
        r.rows("SELECT * FROM decision WHERE state = 'draft'").len(),
        0
    );
}

#[tokio::test(start_paused = true)]
async fn a_draft_that_cannot_be_written_is_not_said_after_a_stop() {
    let r = rig("unwritten");
    let path = r.path.clone();
    // The look for the source turn fails, before the look at the stops.
    let rename = "ALTER TABLE utterance RENAME TO utterance_away";
    kept_after_a_stop(&r, move || run(&path, rename)).await;
    let log = r.log.0.lock().unwrap().clone();
    let unwritten = |l: &String| l.contains("could not be written down");
    assert!(log.iter().any(unwritten), "{log:?}");
}
