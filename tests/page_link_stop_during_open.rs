//! kureha#269: a stop that comes while a DM sent once is still opening the DM channel cancels it,
//! also when a resume follows before the opening ends, whether that opening fails or succeeds.
//! Driven by the refused-host DM, which needs no listening port. The clock is paused.

use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError, Outgoing,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 7;

/// The first opening of the DM channel waits for `release`, then fails if `refuse`.
#[derive(Default)]
struct StandIn {
    opens: AtomicUsize,
    release: tokio::sync::Notify,
    refuse: AtomicBool,
    sent: Mutex<Vec<String>>,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        if self.opens.fetch_add(1, Ordering::SeqCst) == 0 {
            self.release.notified().await;
            if self.refuse.load(Ordering::SeqCst) {
                return Err("refused".to_string());
            }
        }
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
        panic!("no model is asked");
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

#[tokio::test(start_paused = true)]
async fn a_stop_and_resume_during_the_opening_cancel_the_dm() {
    for refuse in [true, false] {
        let discord = Arc::new(StandIn::default());
        discord.refuse.store(refuse, Ordering::SeqCst);
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        };
        let bot = Bot::new(config, discord.clone(), NoModel, Arc::new(Quiet));
        let looper = bot.clone();
        tokio::spawn(async move { looper.egress_loop(vec!["api.anthropic.com".into()]).await });
        bot.children().note_refused(Some("login.test".into()));
        while discord.opens.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        for text in ["停止", "再開"] {
            let message = Incoming::Message {
                author: PERSON,
                guild: None,
                channel: 1000 + PERSON,
                text: text.to_string(),
            };
            bot.handle(message).await.unwrap();
        }
        discord.release.notify_one();
        tokio::time::sleep(Duration::from_secs(3600)).await;
        let sent = discord.sent.lock().unwrap();
        assert!(
            !sent.iter().any(|t| t.contains("login.test")),
            "refuse={refuse}: {sent:?}"
        );
    }
}
