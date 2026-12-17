//! kureha#13: the failure paths of the announcer: a DM that cannot be opened and a closed gate
//! record nothing, so the entries are announced later.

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
        Ok(r#"{"interface": 2, "model": {"answers": {"entries": [
            {"id": 1, "task_id": "r1-11", "project": "a", "age_s": 5}]}}}"#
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
