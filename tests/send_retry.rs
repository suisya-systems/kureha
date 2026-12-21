//! kureha#69: a notice is marked as told only once Discord has accepted it, so a send that fails
//! is sent again: the observation DM, the outage alert and the recovery DM each arrive after one
//! failed send.

use kureha::bot::text::Text;
use kureha::bot::{Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Outgoing, Source};
use kureha::{Error, store};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;

/// A Discord whose next `fail_sends` sends fail; the others arrive on `tx`.
struct StandIn {
    tx: mpsc::UnboundedSender<(u64, Outgoing)>,
    fail_sends: AtomicUsize,
    attempts: AtomicUsize,
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        // CI's toolchain renames `fetch_update` to `try_update` and marks the old name deprecated.
        #[allow(deprecated)]
        let failing = self
            .fail_sends
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if failing {
            return Err("discord is down".into());
        }
        let _ = self.tx.send((channel, msg));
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

/// A source that can be made unreadable.
struct Flaky(AtomicBool);

impl Source for Flaky {
    fn read(&self) -> Result<String, Error> {
        if self.0.load(Ordering::SeqCst) {
            Err(Error::Command("makiba: not found on PATH".into()))
        } else {
            Ok(r#"{"interface": 3, "model": {"answers": {"entries": [
                {"id": 1, "version": "v1", "task_id": "r1-11", "project": "a", "age_s": 5}]}}}"#
                .to_string())
        }
    }
}

type Sent = mpsc::UnboundedReceiver<(u64, Outgoing)>;

fn setup() -> (Bot<StandIn, NoModel>, Arc<StandIn>, Sent) {
    let (tx, rx) = mpsc::unbounded_channel();
    let discord = Arc::new(StandIn {
        tx,
        fail_sends: AtomicUsize::new(0),
        attempts: AtomicUsize::new(0),
    });
    let config = Config {
        person: 1,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::new(config, discord.clone(), NoModel, Arc::new(Quiet));
    (bot, discord, rx)
}

/// Everything that arrived within `wait` (the clock is paused).
async fn arrived(rx: &mut Sent, wait: Duration) -> Vec<String> {
    tokio::time::sleep(wait).await;
    let mut out = Vec::new();
    while let Ok((_, msg)) = rx.try_recv() {
        out.push(msg.text);
    }
    out
}

fn memory() -> rusqlite::Connection {
    store::open(std::path::Path::new(":memory:")).unwrap()
}

#[tokio::test(start_paused = true)]
async fn an_observation_dm_that_failed_is_sent_again() {
    let (bot, discord, mut rx) = setup();
    let mut conn = memory();
    let source = Arc::new(Flaky(AtomicBool::new(false)));
    discord.fail_sends.store(1, Ordering::SeqCst);

    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
    // The first send failed; nothing has arrived yet.
    assert!(arrived(&mut rx, Duration::from_secs(1)).await.is_empty());
    // The observation is recorded, so the next read does not announce it again.
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 0);

    let got = arrived(&mut rx, Duration::from_secs(60)).await;
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].contains("r1-11") || got[0].contains('1'), "{got:?}");
    assert_eq!(discord.attempts.load(Ordering::SeqCst), 2);
    // Delivered once it arrived: no third send.
    assert!(arrived(&mut rx, Duration::from_secs(600)).await.is_empty());
    assert_eq!(discord.attempts.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn an_outage_alert_that_failed_is_sent_again() {
    let (bot, discord, mut rx) = setup();
    let mut conn = memory();
    let source = Arc::new(Flaky(AtomicBool::new(false)));
    bot.announce_pending(&source, &mut conn).await.unwrap();
    assert_eq!(arrived(&mut rx, Duration::from_secs(1)).await.len(), 1);

    // Unreadable past the limit; the alert's first send fails.
    source.0.store(true, Ordering::SeqCst);
    discord.fail_sends.store(1, Ordering::SeqCst);
    assert!(bot.announce_pending(&source, &mut conn).await.is_err());
    tokio::time::advance(Duration::from_secs(700)).await;
    assert!(bot.announce_pending(&source, &mut conn).await.is_err());
    assert!(arrived(&mut rx, Duration::from_secs(1)).await.is_empty());

    // Still down, so nothing new is queued; the alert itself is sent again and arrives.
    let got = arrived(&mut rx, Duration::from_secs(60)).await;
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].contains("makiba: not found on PATH"), "{got:?}");
    assert_eq!(discord.attempts.load(Ordering::SeqCst), 3);
    assert!(arrived(&mut rx, Duration::from_secs(600)).await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_recovery_dm_that_failed_is_sent_again() {
    let (bot, discord, mut rx) = setup();
    let mut conn = memory();
    let source = Arc::new(Flaky(AtomicBool::new(false)));
    bot.announce_pending(&source, &mut conn).await.unwrap();
    source.0.store(true, Ordering::SeqCst);
    assert!(bot.announce_pending(&source, &mut conn).await.is_err());
    tokio::time::advance(Duration::from_secs(700)).await;
    assert!(bot.announce_pending(&source, &mut conn).await.is_err());
    assert_eq!(arrived(&mut rx, Duration::from_secs(1)).await.len(), 2);

    // Readable again; the recovery DM's first send fails.
    source.0.store(false, Ordering::SeqCst);
    discord.fail_sends.store(1, Ordering::SeqCst);
    bot.announce_pending(&source, &mut conn).await.unwrap();
    assert!(arrived(&mut rx, Duration::from_secs(1)).await.is_empty());

    let got = arrived(&mut rx, Duration::from_secs(60)).await;
    let recovered = Text::SourceRecovered { pending: 1 }.render();
    assert_eq!(got, vec![recovered], "{got:?}");
    assert!(arrived(&mut rx, Duration::from_secs(600)).await.is_empty());
}
