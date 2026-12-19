//! kureha#99: a cap notice written after the bot started reaches the person, once, and the
//! announcer's replay at start leaves it to the money loop.

use kureha::bot::money::{self, Price, Priced, Settings};
use kureha::bot::{
    Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

struct StandIn(mpsc::UnboundedSender<(u64, Outgoing)>);

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        let _ = self.0.send((channel, msg));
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

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Silent;
impl Model for Silent {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok("ok".to_string())
    }
}

#[tokio::test]
async fn a_cap_notice_written_after_start_is_sent_once_and_not_replayed() {
    let dir = std::env::temp_dir().join(format!("kureha-money-notice-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("kureha.db");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let bot = Bot::with_events(
        Config {
            person: 1,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        Arc::new(StandIn(tx)),
        Silent,
        Arc::new(Quiet),
        Arc::new(EventLog::open(&path).unwrap()),
    );
    let looper = bot.clone();
    let db = path.clone();
    let task = tokio::spawn(async move { looper.money_loop(db).await });
    // The loop has looked once and found nothing; only now is the cap reached.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut prices = BTreeMap::new();
    prices.insert(
        "m".to_string(),
        Price {
            currency: "USD".into(),
            per_call_micros: 20_000,
        },
    );
    let priced = Priced::new(
        Silent,
        &path,
        Settings {
            model: Some("m".into()),
            prices,
            currency: Some("USD".into()),
            day_cap_micros: Some(30_000),
            month_cap_micros: Some(10_000_000),
            zone: jiff::tz::TimeZone::UTC,
        },
    )
    .unwrap();
    let children = Arc::new(Children::default());
    assert!(priced.ask(&children, "a".into()).await.is_ok());
    assert!(priced.ask(&children, "b".into()).await.is_err());
    assert!(priced.ask(&children, "c".into()).await.is_err());
    // The replay at start reads the queue once; it leaves this notice to the loop.
    let conn = store::open(&path).unwrap();
    assert!(store::queued_notices(&conn).unwrap().is_empty());
    let (_, msg) = tokio::time::timeout(Duration::from_secs(60), rx.recv())
        .await
        .expect("the notice is sent")
        .unwrap();
    assert!(msg.text.contains("0.03 USD"), "{}", msg.text);
    // Sent, so marked sent, and not sent again.
    for _ in 0..50 {
        let sent: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM notice WHERE state = 'sent'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        if sent == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let sent: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM notice WHERE state = 'sent'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sent, 1);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), rx.recv())
            .await
            .is_err(),
        "sent twice"
    );
    assert_eq!(money::TOLD, "money_cap_told");
    task.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
