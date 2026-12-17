//! The stop button belongs to running work only: the "working" note carries it while the model
//! runs and is edited without it when the work ends; a finished answer never carries it.
//! Driven with a stand-in for Discord that records sends and edits, and numbers the messages
//! it creates.

use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError, Outgoing,
    STOP_ID,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, mpsc};

const PERSON: u64 = 1;
const CHANNEL: u64 = 10;

#[derive(Debug, Clone)]
#[allow(dead_code)]
enum Call {
    Send {
        channel: u64,
        msg: Outgoing,
    },
    Note {
        channel: u64,
        id: u64,
        msg: Outgoing,
    },
    Edit {
        channel: u64,
        id: u64,
        msg: Outgoing,
    },
}

struct StandIn {
    tx: mpsc::UnboundedSender<Call>,
    next_id: AtomicU64,
}

impl StandIn {
    fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<Call>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Arc::new(StandIn {
                tx,
                next_id: AtomicU64::new(100),
            }),
            rx,
        )
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        let _ = self.tx.send(Call::Send { channel, msg });
        Ok(())
    }

    async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let _ = self.tx.send(Call::Note { channel, id, msg });
        Ok(Some(id))
    }

    async fn edit(&self, channel: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        let _ = self.tx.send(Call::Edit { channel, id, msg });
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

struct Silent;

impl Log for Silent {
    fn line(&self, _: &str) {}
}

/// Answers only once released.
struct HeldModel(Arc<Notify>);

impl Model for HeldModel {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.0.notified().await;
        Ok(format!("answer: {prompt}"))
    }
}

/// Answers at once.
struct Echo;

impl Model for Echo {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        Ok(format!("echo: {prompt}"))
    }
}

/// Fails once released.
struct FailingModel(Arc<Notify>);

impl Model for FailingModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        self.0.notified().await;
        Err(ModelError::Failed("boom".into()))
    }
}

fn config() -> Config {
    Config {
        person: PERSON,
        defer_after: Duration::from_millis(2500),
        stop_limit: Duration::from_secs(5),
    }
}

fn dm(text: &str) -> Incoming {
    Incoming::Message {
        author: PERSON,
        guild: None,
        channel: CHANNEL,
        text: text.to_string(),
    }
}

async fn next(rx: &mut mpsc::UnboundedReceiver<Call>) -> Call {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("watchdog: no outward call within 10 s")
        .expect("stand-in closed")
}

fn has_stop_button(msg: &Outgoing) -> bool {
    msg.buttons.iter().any(|b| b.custom_id == STOP_ID)
}

fn note(call: Call) -> (u64, Outgoing) {
    match call {
        Call::Note { id, msg, .. } => (id, msg),
        other => panic!("expected the working note, got {other:?}"),
    }
}

fn edit(call: Call) -> (u64, Outgoing) {
    match call {
        Call::Edit { id, msg, .. } => (id, msg),
        other => panic!("expected an edit, got {other:?}"),
    }
}

/// Collects calls until `n` are in, in whatever order the bot made them.
async fn take(rx: &mut mpsc::UnboundedReceiver<Call>, n: usize) -> Vec<Call> {
    let mut calls = Vec::new();
    for _ in 0..n {
        calls.push(next(rx).await);
    }
    calls
}

#[tokio::test(start_paused = true)]
async fn the_note_loses_its_button_when_the_answer_is_sent() {
    let (discord, mut rx) = StandIn::new();
    let release = Arc::new(Notify::new());
    let bot = Bot::new(
        config(),
        discord,
        HeldModel(release.clone()),
        Arc::new(Silent),
    );
    let work = bot.handle(dm("slow"));

    let (id, running) = note(next(&mut rx).await);
    assert!(
        has_stop_button(&running),
        "the running message has the button"
    );

    release.notify_one();
    work.await.unwrap();
    let calls = take(&mut rx, 2).await;
    let answer = calls
        .iter()
        .find_map(|c| match c {
            Call::Send { msg, .. } => Some(msg.clone()),
            _ => None,
        })
        .expect("the answer is sent");
    assert_eq!(answer.text, "answer: slow");
    assert!(!has_stop_button(&answer), "a finished answer has no button");
    let (edited_id, ended) = calls
        .iter()
        .find_map(|c| match c {
            Call::Edit { .. } => Some(edit(c.clone())),
            _ => None,
        })
        .expect("the note is edited when the work ends");
    assert_eq!(edited_id, id);
    assert!(ended.buttons.is_empty(), "the edited note has no component");
    assert!(ended.text.contains("Done"), "{}", ended.text);
}

#[tokio::test(start_paused = true)]
async fn a_fast_answer_has_no_button() {
    let (discord, mut rx) = StandIn::new();
    let bot = Bot::new(config(), discord, Echo, Arc::new(Silent));
    bot.handle(dm("fast")).await.unwrap();
    match next(&mut rx).await {
        Call::Send { msg, .. } => {
            assert_eq!(msg.text, "echo: fast");
            assert!(!has_stop_button(&msg));
            assert!(msg.buttons.is_empty());
        }
        other => panic!("expected the answer, got {other:?}"),
    }
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(rx.try_recv().is_err(), "nothing else is sent");
}

#[tokio::test(start_paused = true)]
async fn a_failed_model_edits_the_note_without_a_button() {
    let (discord, mut rx) = StandIn::new();
    let release = Arc::new(Notify::new());
    let bot = Bot::new(
        config(),
        discord,
        FailingModel(release.clone()),
        Arc::new(Silent),
    );
    let work = bot.handle(dm("x"));
    let (id, running) = note(next(&mut rx).await);
    assert!(has_stop_button(&running));
    release.notify_one();
    work.await.unwrap();
    let calls = take(&mut rx, 2).await;
    let failure = calls
        .iter()
        .find_map(|c| match c {
            Call::Send { msg, .. } => Some(msg.clone()),
            _ => None,
        })
        .expect("the failure is sent");
    assert!(
        failure.text.contains("the model failed"),
        "{}",
        failure.text
    );
    assert!(!has_stop_button(&failure));
    let (edited_id, ended) = calls
        .iter()
        .find_map(|c| match c {
            Call::Edit { .. } => Some(edit(c.clone())),
            _ => None,
        })
        .expect("the note is edited");
    assert_eq!(edited_id, id);
    assert!(ended.buttons.is_empty());
    assert!(ended.text.contains("Failed"), "{}", ended.text);
}

#[tokio::test(start_paused = true)]
async fn stop_removes_the_button_from_the_running_note() {
    let (discord, mut rx) = StandIn::new();
    let release = Arc::new(Notify::new());
    let bot = Bot::new(config(), discord, HeldModel(release), Arc::new(Silent));
    let _work = bot.handle(dm("slow"));
    let (id, running) = note(next(&mut rx).await);
    assert!(has_stop_button(&running));

    bot.handle(dm("stop")).await.unwrap();
    let calls = take(&mut rx, 2).await;
    let (edited_id, ended) = calls
        .iter()
        .find_map(|c| match c {
            Call::Edit { .. } => Some(edit(c.clone())),
            _ => None,
        })
        .expect("the note is edited by stop");
    assert_eq!(edited_id, id);
    assert!(ended.buttons.is_empty());
    assert!(ended.text.contains("Stopped"), "{}", ended.text);
    assert!(
        calls.iter().any(|c| matches!(c,
            Call::Send { msg, .. } if msg.text.starts_with("Stopped."))),
        "stop still replies: {calls:?}"
    );
}
