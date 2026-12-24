//! kureha#288: the reply of a resume does not pass the reply of a stop button whose
//! acknowledgement and layout Discord never answers. Discord is a stand-in; no test binds a port.

use kureha::bot::{Bot, Children, Config, Discord, Incoming, InteractionRef, Laid, LaidError};
use kureha::bot::{Log, Model, ModelError, Outgoing, STOP_ID};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1001;

/// The replies, in the order in which Discord took them.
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
        std::future::pending().await
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.0.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn followup_laid(&self, _: &InteractionRef, _: Laid) -> Result<(), LaidError> {
        std::future::pending().await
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

#[tokio::test(start_paused = true)]
async fn a_resume_reply_comes_after_the_reply_of_a_stop_discord_is_slow_to_take() {
    let discord = Arc::new(StandIn::default());
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(600),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::new(config, discord.clone(), NoModel, Arc::new(Quiet));
    let stop = bot.handle(Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id: 900,
            token: "interaction-token".into(),
        },
        custom_id: STOP_ID.into(),
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!bot.children().is_open());
    let resume = bot.handle(Incoming::Message {
        author: PERSON,
        guild: None,
        channel: DM,
        text: "resume".into(),
    });
    stop.await.unwrap();
    resume.await.unwrap();

    let replies = discord.0.lock().unwrap().clone();
    assert_eq!(replies.len(), 2, "{replies:?}");
    assert!(replies[0].contains("停止しました。"), "{replies:?}");
    assert!(replies[1].starts_with("再開しました"), "{replies:?}");
}
