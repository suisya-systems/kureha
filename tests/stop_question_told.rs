//! kureha#488: a question in the DM that a "stop" left unanswered is told so, once, wherever the stop
//! met it: before the model was asked, while it ran, and with the answer ready and not sent. The word
//! comes behind the reply to the stop, one for each question, and never beside an answer that went out.
//!
//! No makiba, no network, a scripted model; every message is made up.

use jiff::Timestamp;
use kureha::bot::pin;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError,
    Outgoing,
};
use kureha::store::{self, EventLog};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

#[path = "common/note.rs"]
mod note;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const NOT_ANSWERED: &str = "停止したので、答えていません。もう一度送ってください。";
/// The start of a stop's reply, of a resume's, and a part of the one at a closed gate.
const STOPPED: &str = "停止しました。";
const RESUMED: &str = "再開しました";
const CLOSED: &str = "ゲートが閉じています";
/// A request to be reminded that the program sees, and what it says of one that a stop ended.
const REQUEST: &str = "会議の10分前にリマインドして";
const NOT_REMEMBERED: &str = "覚えていません。kureha は停止していました。";
/// A request that is a question too: the program shows the card, and the model answers.
const BOTH: &str = "明日9:00の会議の場所を教えて";
const PIN: &str = "482913";

type Act = Box<dyn FnOnce() + Send>;

/// A Discord that keeps the first send of a text starting with `hold` until `release`.
#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<String>>,
    hold: Mutex<Option<&'static str>>,
    held: Notify,
    release: Notify,
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        assert_eq!(channel, DM);
        let holds = {
            let mut hold = self.hold.lock().unwrap();
            hold.take_if(|start| msg.text.starts_with(*start)).is_some()
        };
        if holds {
            self.held.notify_one();
            self.release.notified().await;
        }
        self.sent.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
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

/// Answers `answer to <message>`; to one that starts with `slow`, and while `never`, not at all; to one
/// with `broken` with a failure; to one with `marks` with lines for the program alone, the first of
/// which does not read; to one with `card` with an answer and a reminder. Counts the calls.
#[derive(Clone, Default)]
struct Scripted {
    calls: Arc<Mutex<usize>>,
    never: Arc<Mutex<bool>>,
}

impl Model for Scripted {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        *self.calls.lock().unwrap() += 1;
        let message = prompt.lines().last().unwrap_or_default().to_string();
        let never = *self.never.lock().unwrap();
        if never || message.starts_with("slow") {
            std::future::pending::<()>().await;
        }
        if message.starts_with("broken") {
            return Err(ModelError::Failed("it broke".to_string()));
        }
        let card = |before: &str| {
            let word = note::word(&prompt).expect("the word of the call");
            let read = r#"{"at":["2099-12-27T17:00"],"what":"会議"}"#;
            Ok(before.replace("{W}", &word) + &format!("\n{word} remind {read}"))
        };
        if message.starts_with("marks") {
            return card("{W} other {}");
        }
        if message.starts_with("card") {
            return card(&format!("answer to {message}"));
        }
        Ok(format!("answer to {message}"))
    }
}

/// The real time, with something done at its next read: `handle` reads it once it has counted the
/// stops, before the work starts.
#[derive(Default)]
struct Wall(Mutex<Option<Act>>);

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        let act = self.0.lock().unwrap().take();
        if let Some(act) = act {
            act();
        }
        Timestamp::now()
    }
}

/// Does something at the next line on a line of the model's that was dropped: right before a card is
/// written.
#[derive(Default)]
struct Lines(Mutex<Option<Act>>);

impl Log for Lines {
    fn line(&self, line: &str) {
        if line.contains("was dropped") {
            let act = self.0.lock().unwrap().take();
            if let Some(act) = act {
                act();
            }
        }
    }
}

struct Rig {
    bot: Bot<StandIn, Scripted>,
    discord: Arc<StandIn>,
    model: Scripted,
    wall: Arc<Wall>,
    log: Arc<Lines>,
    path: PathBuf,
}

fn rig(name: &str) -> Rig {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("stop-question-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    let (discord, model) = (Arc::new(StandIn::default()), Scripted::default());
    let log = Arc::new(Lines::default());
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(300),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::with_events(
        config,
        discord.clone(),
        model.clone(),
        log.clone(),
        Arc::new(EventLog::open(&path).unwrap()),
    );
    let wall = Arc::new(Wall::default());
    bot.set_clock(wall.clone());
    Rig {
        bot,
        discord,
        model,
        wall,
        log,
        path,
    }
}

fn dm(text: &str) -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: PERSON,
        text: text.to_string(),
    }
}

fn count(sent: &[String], words: &str) -> usize {
    sent.iter().filter(|t| t.contains(words)).count()
}

impl Rig {
    fn sent(&self) -> Vec<String> {
        self.discord.sent.lock().unwrap().clone()
    }

    /// What was sent, once whatever is on its way had the time to arrive.
    async fn settled(&self) -> Vec<String> {
        tokio::time::sleep(Duration::from_millis(400)).await;
        self.sent()
    }

    /// Sends `text` and waits for its work, however it ends.
    async fn say(&self, text: &str) {
        let _ = self.bot.handle(dm(text)).await;
    }

    async fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while !done(self) {
            assert!(std::time::Instant::now() < end, "{what}: {:?}", self.sent());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn calls(&self) -> usize {
        *self.model.calls.lock().unwrap()
    }

    /// Sends `text`, whose call never ends, and waits until the model has it.
    async fn runs(&self, text: &str) {
        let before = self.calls();
        drop(self.bot.handle(dm(text)));
        self.until("the model was not asked", |r| r.calls() == before + 1)
            .await;
    }

    /// Sends `text`, whose answer stays with Discord until the release.
    async fn in_flight(&self, text: &str) {
        *self.discord.hold.lock().unwrap() = Some("answer to");
        self.say(text).await;
        self.is_held().await;
    }

    async fn is_held(&self) {
        let held = tokio::time::timeout(Duration::from_secs(20), self.discord.held.notified());
        assert!(held.await.is_ok(), "never sent: {:?}", self.sent());
    }

    /// Sends a stop and comes back once the gate is closed.
    fn stops(&self) -> Act {
        let (bot, runtime) = (self.bot.clone(), tokio::runtime::Handle::current());
        Box::new(move || {
            // On a thread of its own: past the count of the stop it waits for the clock, which may be
            // held here.
            let gate = bot.children().clone();
            std::thread::spawn(move || {
                let _in = runtime.enter();
                drop(bot.handle(dm("stop")));
            });
            let end = std::time::Instant::now() + Duration::from_secs(20);
            while gate.is_open() {
                assert!(std::time::Instant::now() < end, "the stop did not come");
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    }

    /// Has a stop close the gate between the arrival of the next message and the start of its work.
    fn stop_between(&self) {
        *self.wall.0.lock().unwrap() = Some(self.stops());
    }
}

/// The stop's reply, then `n` times the word on a question, and nothing else.
fn told(sent: &[String], n: usize) {
    assert_eq!(sent.len(), n + 1, "{sent:?}");
    assert!(sent[0].starts_with(STOPPED), "{sent:?}");
    assert!(sent[1..].iter().all(|t| t == NOT_ANSWERED), "{sent:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_that_a_stop_met_before_the_model_was_asked() {
    let r = rig("before");
    r.stop_between();
    r.say("a question").await;
    told(&r.settled().await, 1);
    assert_eq!(r.calls(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_that_a_stop_met_while_the_model_ran() {
    let r = rig("while");
    r.runs("slow question").await;
    r.say("stop").await;
    told(&r.settled().await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_whose_answer_was_ready_and_not_sent() {
    let r = rig("ready");
    r.in_flight("the first").await;
    r.say("the second").await;
    assert_eq!(r.calls(), 2);
    r.say("stop").await;
    told(&r.settled().await, 1);
    // The first went out: no word beside it.
    r.discord.release.notify_one();
    let sent = r.settled().await;
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert_eq!(sent[2], "answer to the first");
}

/// The words of a failure are all that is said to a question, so one that a stop held back is told.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_whose_failure_was_not_said_yet() {
    let r = rig("failure");
    r.in_flight("the first").await;
    r.say("broken question").await;
    assert_eq!(r.calls(), 2);
    r.say("stop").await;
    told(&r.settled().await, 1);
    r.discord.release.notify_one();
}

/// The model gave lines for the program and no words: the card is all that is said to the message. A
/// stop right before it is written leaves nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_whose_only_answer_was_a_card_that_a_stop_kept_from_being_written() {
    let r = rig("card");
    *r.log.0.lock().unwrap() = Some(r.stops());
    r.say("marks").await;
    let sent = r.settled().await;
    assert!(r.log.0.lock().unwrap().is_none(), "no stop came: {sent:?}");
    told(&sent, 1);
}

/// The program has shown a card for the request in it, and the question beside it stays unanswered:
/// with the call running, and with the answer ready.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_beside_a_request_that_the_program_read_itself() {
    let r = rig("both-runs");
    *r.model.never.lock().unwrap() = true;
    r.runs(BOTH).await;
    r.say("stop").await;
    told(&r.settled().await, 1);

    let r = rig("both-ready");
    r.in_flight("the first").await;
    r.say(BOTH).await;
    assert_eq!(r.calls(), 2);
    r.say("stop").await;
    told(&r.settled().await, 1);
    r.discord.release.notify_one();

    // Before the card is written, nothing of the message is done: the word on the reminder, which asks
    // for the message again, is the one word on both.
    let r = rig("both-neither");
    let gate = r.bot.children().clone();
    *r.wall.0.lock().unwrap() = Some(Box::new(move || {
        gate.set_open(false);
        gate.set_open(true);
    }));
    r.say(BOTH).await;
    let sent = r.settled().await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(count(&sent, NOT_REMEMBERED), 1, "{sent:?}");
    assert_eq!(r.calls(), 0);
}

/// An answer goes out in parts of 2000 characters. With the first of them on its way, and then out,
/// the question is not called unanswered; the one that waits behind it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_word_beside_an_answer_that_went_out_in_part() {
    let r = rig("part");
    r.in_flight(&"x".repeat(2500)).await;
    r.runs("slow question").await;
    r.say("stop").await;
    r.discord.release.notify_one();
    let sent = r.settled().await;
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert_eq!(count(&sent, "answer to x"), 1, "{sent:?}");
    assert_eq!(count(&sent, NOT_ANSWERED), 1, "{sent:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_of_several_is_told_once_whatever_follows() {
    let r = rig("several");
    r.in_flight("the first").await;
    r.say("one with its answer ready").await;
    r.runs("slow one").await;
    r.runs("slow two").await;
    r.say("stop").await;
    told(&r.settled().await, 3);
    r.discord.release.notify_one();

    // Neither a resume, nor a further stop, nor the next question brings one again.
    for text in ["再開", "stop", "再開", "and now"] {
        r.say(text).await;
    }
    let sent = r.settled().await;
    assert_eq!(count(&sent, NOT_ANSWERED), 3, "{sent:?}");
    assert_eq!(sent.last().unwrap(), "answer to and now", "{sent:?}");
}

/// Discord never answers for the first word: the second comes all the same, and so does the reply to
/// what the person says next.
#[tokio::test(start_paused = true)]
async fn a_word_that_discord_leaves_unanswered_holds_up_no_other() {
    let r = rig("hangs");
    r.runs("slow one").await;
    r.runs("slow two").await;
    *r.discord.hold.lock().unwrap() = Some(NOT_ANSWERED);
    r.say("stop").await;
    r.is_held().await;
    r.until("the second word", |r| count(&r.sent(), NOT_ANSWERED) == 1)
        .await;
    r.say("再開").await;
    let sent = r.settled().await;
    assert!(sent[0].starts_with(STOPPED), "{sent:?}");
    assert_eq!(count(&sent, RESUMED), 1, "{sent:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resume_right_after_the_stop_changes_nothing() {
    let r = rig("resume");
    r.runs("slow question").await;
    let stop = r.bot.handle(dm("stop"));
    let resume = r.bot.handle(dm("再開"));
    let _ = (stop.await, resume.await);
    let sent = r.settled().await;
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert!(sent[0].starts_with(STOPPED), "{sent:?}");
    assert_eq!(count(&sent, NOT_ANSWERED), 1, "{sent:?}");
    assert_eq!(count(&sent, RESUMED), 1, "{sent:?}");
}

/// What arrives while kureha is stopped is told that it is, and what the stop met is told the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_that_arrives_while_kureha_is_stopped_is_told_that_it_is() {
    let r = rig("closed");
    r.runs("slow question").await;
    r.say("stop").await;
    told(&r.settled().await, 1);
    r.say("a question").await;
    let sent = r.settled().await;
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert!(sent[2].contains(CLOSED), "{sent:?}");
}

/// One that arrives when the stop has and the gate is open still, on one thread: the stop's own task
/// has not run by then. It is told once: that kureha is stopped, as it is when the word is chosen.
#[tokio::test]
async fn one_that_arrives_right_behind_the_stop_is_told_once() {
    let r = rig("behind");
    r.runs("slow question").await;
    let stop = r.bot.handle(dm("stop"));
    assert!(r.bot.children().is_open());
    let question = r.bot.handle(dm("a question"));
    let _ = (stop.await, question.await);
    let sent = r.settled().await;
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert_eq!(count(&sent, CLOSED), 1, "{sent:?}");
    assert_eq!(count(&sent, NOT_ANSWERED), 1, "{sent:?}");
}

/// Nobody is to send a PIN again, wherever the stop met it. With no PIN set, digits are a message as
/// any other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_may_be_a_pin_is_never_asked_for_again() {
    let r = rig("no-pin");
    r.stop_between();
    r.say(PIN).await;
    told(&r.settled().await, 1);

    let r = rig("pin");
    let conn = store::open(&r.path).unwrap();
    assert!(pin::set_with(&conn, &pin::Typed::new(PIN), 1, Timestamp::now()).unwrap());
    r.stop_between();
    r.say(PIN).await;
    told(&r.settled().await, 0);
    // While its work asks whether a PIN is set, or right after.
    for n in 0..10 {
        r.say("再開").await;
        let work = r.bot.handle(dm(PIN));
        tokio::time::sleep(Duration::from_micros(n * 100)).await;
        r.say("stop").await;
        let _ = work.await;
    }
    let sent = r.settled().await;
    assert_eq!(count(&sent, NOT_ANSWERED), 0, "{sent:?}");
}

/// A request to be reminded that the program sees has a word of its own, which says that kureha was
/// stopped and to ask again: during its call, and with its answer and the line behind it both held back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_to_be_reminded_is_told_once_in_its_own_words() {
    let r = rig("reminder-runs");
    r.runs(&format!("slow：{REQUEST}")).await;
    r.runs("slow question").await;
    r.say("stop").await;
    let sent = r.settled().await;
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert_eq!(count(&sent, NOT_REMEMBERED), 1, "{sent:?}");
    assert_eq!(count(&sent, NOT_ANSWERED), 1, "{sent:?}");

    let r = rig("reminder-ready");
    r.in_flight("the first").await;
    drop(r.bot.handle(dm(REQUEST)));
    r.until("its answer and the line", |r| r.bot.outbox().len() == 2)
        .await;
    r.runs("slow question").await;
    r.say("stop").await;
    let sent = r.settled().await;
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert_eq!(count(&sent, NOT_REMEMBERED), 1, "{sent:?}");
    assert_eq!(count(&sent, NOT_ANSWERED), 1, "{sent:?}");
    r.discord.release.notify_one();
}

/// The card is written and the work over by the time the stop cancels the answer beside it: nothing was
/// said of a stop, so the message is told of as any question.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_whose_card_is_written_is_told_that_its_answer_did_not_come() {
    let r = rig("reminder-card");
    r.in_flight("one question").await;
    let request = r.bot.handle(dm(&format!("card：{REQUEST}")));
    let over = tokio::time::timeout(Duration::from_secs(20), request).await;
    over.expect("it waits for Discord").unwrap();
    let conn = store::open(&r.path).unwrap();
    let cards = conn.query_row("SELECT count(*) FROM reminder", [], |r| r.get::<_, i64>(0));
    assert_eq!(cards.unwrap(), 1);
    r.say("stop").await;
    told(&r.settled().await, 1);
    r.discord.release.notify_one();
}

/// Its work is over once the answer is queued, as any other's: it does not wait for Discord.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_to_be_reminded_does_not_wait_for_its_answer_to_be_sent() {
    let r = rig("reminder-held");
    r.in_flight("one question").await;
    let request = r.bot.handle(dm(&format!("broken：{REQUEST}")));
    let over = tokio::time::timeout(Duration::from_secs(20), request).await;
    over.expect("it waits for Discord").unwrap();
    // The words on its failure are still held back, so the stop leaves it unanswered.
    r.say("stop").await;
    let sent = r.settled().await;
    assert_eq!(count(&sent, NOT_ANSWERED), 1, "{sent:?}");
    r.discord.release.notify_one();
}
