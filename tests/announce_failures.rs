//! kureha#13: the failure paths of the announcer: a DM that cannot be opened and a closed gate
//! record nothing, so the entries are announced later.

use kureha::bot::text::Text;
use kureha::bot::{Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Outgoing, Source};
use kureha::{Error, store};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;

struct StandIn {
    tx: mpsc::UnboundedSender<(u64, Outgoing)>,
    fail_open: AtomicBool,
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        let _ = self.tx.send((channel, msg));
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        if self.fail_open.load(Ordering::SeqCst) {
            Err("down".into())
        } else {
            Ok(1000 + user)
        }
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

struct One;
impl Source for One {
    fn read(&self) -> Result<String, Error> {
        Ok(r#"{"interface": 3, "model": {"answers": {"entries": [
            {"id": 1, "version": "v1", "task_id": "r1-11", "project": "a", "age_s": 5}]}}}"#
            .to_string())
    }
}

type Sent = mpsc::UnboundedReceiver<(u64, Outgoing)>;

fn setup() -> (Bot<StandIn, NoModel>, Arc<StandIn>, Sent) {
    let (tx, rx) = mpsc::unbounded_channel();
    let discord = Arc::new(StandIn {
        tx,
        fail_open: AtomicBool::new(false),
    });
    let config = Config {
        person: 1,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    (
        Bot::new(config, discord.clone(), NoModel, Arc::new(Quiet)),
        discord,
        rx,
    )
}

#[tokio::test]
async fn a_dm_that_cannot_be_opened_records_nothing_and_the_next_tick_announces() {
    let (bot, discord, mut rx) = setup();
    let mut conn = store::open(std::path::Path::new(":memory:")).unwrap();
    let source = Arc::new(One);
    discord.fail_open.store(true, Ordering::SeqCst);
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 0);
    assert!(store::observations(&conn).unwrap().is_empty());
    discord.fail_open.store(false, Ordering::SeqCst);
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
    let (channel, _) = tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(channel, 1001);
}

#[tokio::test]
async fn a_closed_gate_records_and_sends_nothing() {
    let (bot, _discord, mut rx) = setup();
    let mut conn = store::open(std::path::Path::new(":memory:")).unwrap();
    let source = Arc::new(One);
    bot.shutdown().await;
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 0);
    assert!(store::observations(&conn).unwrap().is_empty());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(rx.try_recv().is_err());
}

/// A source that can be made unreadable, with the error text kureha would get.
struct Flaky(AtomicBool);

impl Source for Flaky {
    fn read(&self) -> Result<String, Error> {
        if self.0.load(Ordering::SeqCst) {
            Err(Error::Command("makiba: not found on PATH".into()))
        } else {
            One.read()
        }
    }
}

/// Everything queued so far, after the sender has had its turn (the clock is paused).
async fn drain(rx: &mut Sent) -> Vec<String> {
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut out = Vec::new();
    while let Ok((_, msg)) = rx.try_recv() {
        out.push(msg.text);
    }
    out
}

#[tokio::test(start_paused = true)]
async fn unreadable_source_is_told_once_and_recovery_once() {
    let (bot, _discord, mut rx) = setup();
    let mut conn = store::open(std::path::Path::new(":memory:")).unwrap();
    let source = Arc::new(Flaky(AtomicBool::new(false)));

    // A good read: nothing to tell.
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
    assert_eq!(drain(&mut rx).await.len(), 1);

    // Unreadable, but under the limit (10 minutes by default): no DM, however many reads fail.
    source.0.store(true, Ordering::SeqCst);
    for _ in 0..3 {
        assert!(bot.announce_pending(&source, &mut conn).await.is_err());
        tokio::time::advance(Duration::from_secs(150)).await;
    }
    assert!(drain(&mut rx).await.is_empty());

    // Past the limit: one DM that names the error text; the failed reads after it say nothing.
    tokio::time::advance(Duration::from_secs(200)).await;
    assert!(bot.announce_pending(&source, &mut conn).await.is_err());
    let told = drain(&mut rx).await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("makiba screen model failed: makiba: not found on PATH"));
    for _ in 0..5 {
        tokio::time::advance(Duration::from_secs(60)).await;
        assert!(bot.announce_pending(&source, &mut conn).await.is_err());
    }
    assert!(drain(&mut rx).await.is_empty());

    // Readable again: one DM says how many entries are pending now; later reads say nothing.
    source.0.store(false, Ordering::SeqCst);
    bot.announce_pending(&source, &mut conn).await.unwrap();
    let back = drain(&mut rx).await;
    let recovered = Text::SourceRecovered { pending: 1 }.render();
    assert_eq!(
        back.iter().filter(|t| **t == recovered).count(),
        1,
        "{back:?}"
    );
    bot.announce_pending(&source, &mut conn).await.unwrap();
    tokio::time::advance(Duration::from_secs(60)).await;
    bot.announce_pending(&source, &mut conn).await.unwrap();
    assert!(drain(&mut rx).await.is_empty());
}
