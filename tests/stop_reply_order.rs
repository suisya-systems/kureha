//! kureha#288: the reply of a resume does not pass the reply of a stop button whose
//! acknowledgement and layouts Discord never answers, also with another reply between them or
//! when the stop's reply has to go to the DM. Discord is a stand-in; no test binds a port.

use kureha::bot::{Bot, Children, Config, Discord, Incoming, InteractionRef, Laid, LaidError};
use kureha::bot::{Log, Model, ModelError, Outgoing, STOP_ID};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const STOPPED: &str = "停止しました。";

#[derive(Default)]
struct StandIn {
    /// The replies, in the order in which Discord took them.
    taken: Mutex<Vec<String>>,
    /// Refuses every followup, as Discord does for a press it holds as unanswered.
    refuse_followups: bool,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.taken.lock().unwrap().push(msg.text);
        Ok(())
    }
    /// The layout of the stop's reply is never answered; any other is taken.
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        if msg.plain.text.contains(STOPPED) {
            std::future::pending::<()>().await;
        }
        let sent = self.send(channel, msg.plain).await;
        sent.map_err(LaidError::Failed)
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        std::future::pending().await
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        if self.refuse_followups {
            return Err("Unknown Webhook".into());
        }
        self.taken.lock().unwrap().push(msg.text);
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

fn dm(text: &str) -> Incoming {
    Incoming::Message {
        author: PERSON,
        guild: None,
        channel: DM,
        text: text.into(),
    }
}

/// Presses stop, then says each of `then` while the stop's reply is still on its way; returns the
/// replies as Discord took them.
async fn stop_then(refuse_followups: bool, then: &[&str]) -> Vec<String> {
    let discord = Arc::new(StandIn {
        refuse_followups,
        ..StandIn::default()
    });
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(600),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::new(config, discord.clone(), NoModel, Arc::new(Quiet));
    let mut tasks = vec![bot.handle(Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id: 900,
            token: "interaction-token".into(),
        },
        custom_id: STOP_ID.into(),
    })];
    for text in then {
        tokio::time::sleep(Duration::from_millis(100)).await;
        tasks.push(bot.handle(dm(text)));
    }
    for task in tasks {
        task.await.unwrap();
    }
    discord.taken.lock().unwrap().clone()
}

fn stop_first_and_resume_last(replies: &[String], n: usize) {
    assert_eq!(replies.len(), n, "{replies:?}");
    assert!(replies[0].contains(STOPPED), "{replies:?}");
    assert!(replies[n - 1].starts_with("再開しました"), "{replies:?}");
}

#[tokio::test(start_paused = true)]
async fn a_resume_reply_comes_after_the_reply_of_a_stop_discord_is_slow_to_take() {
    stop_first_and_resume_last(&stop_then(false, &["resume"]).await, 2);
}

#[tokio::test(start_paused = true)]
async fn a_reply_between_them_lets_no_resume_reply_pass_the_stop() {
    stop_first_and_resume_last(&stop_then(false, &["are you there?", "resume"]).await, 3);
}

#[tokio::test(start_paused = true)]
async fn a_resume_reply_comes_after_a_stop_reply_that_had_to_go_to_the_dm() {
    stop_first_and_resume_last(&stop_then(true, &["resume"]).await, 2);
}
