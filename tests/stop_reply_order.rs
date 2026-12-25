//! kureha#288: what a person reads after a stop button whose acknowledgement Discord refuses or
//! never answers. The reply goes to the DM and comes before a resume's, also with another reply or
//! a second press between them, and a followup to the press that hangs holds nothing up. Discord
//! is a stand-in; no test binds a port.

use kureha::bot::{Bot, Children, Config, Discord, Incoming, InteractionRef, Laid, LaidError};
use kureha::bot::{Log, Model, ModelError, Outgoing, STOP_ID};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const STOPPED: &str = "停止しました。";

#[derive(Default)]
struct StandIn {
    /// The messages of the DM, in the order in which Discord took them.
    dm: Mutex<Vec<String>>,
    /// The followups to a press asked for; none is ever answered.
    followups: AtomicUsize,
    /// Refuses the acknowledgement; else it is never answered.
    refuse_ack: bool,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.dm.lock().unwrap().push(msg.text);
        Ok(())
    }
    /// The layout of a stop's reply is never answered; any other is taken.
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
        if self.refuse_ack {
            return Err("the stand-in takes no acknowledgement".into());
        }
        std::future::pending().await
    }
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        self.followups.fetch_add(1, Ordering::SeqCst);
        std::future::pending().await
    }
    async fn followup_laid(&self, _: &InteractionRef, _: Laid) -> Result<(), LaidError> {
        self.followups.fetch_add(1, Ordering::SeqCst);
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

fn press() -> Incoming {
    Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id: 900,
            token: "interaction-token".into(),
        },
        custom_id: STOP_ID.into(),
    }
}

fn dm(text: &str) -> Incoming {
    Incoming::Message {
        author: PERSON,
        guild: None,
        channel: DM,
        text: text.into(),
    }
}

fn bot(refuse_ack: bool) -> (Bot<StandIn, NoModel>, Arc<StandIn>) {
    let discord = Arc::new(StandIn {
        refuse_ack,
        ..StandIn::default()
    });
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(600),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::new(config, discord.clone(), NoModel, Arc::new(Quiet));
    (bot, discord)
}

/// Hands each of `events` to the bot, 100 ms apart, and returns the DM once all are over.
async fn dm_after(events: Vec<Incoming>) -> Vec<String> {
    let (bot, discord) = bot(false);
    let mut tasks = Vec::new();
    for event in events {
        tasks.push(bot.handle(event));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for task in tasks {
        task.await.unwrap();
    }
    discord.dm.lock().unwrap().clone()
}

fn stop_first_and_resume_last(replies: &[String], n: usize) {
    assert_eq!(replies.len(), n, "{replies:?}");
    assert!(replies[0].contains(STOPPED), "{replies:?}");
    assert!(replies[n - 1].starts_with("再開しました"), "{replies:?}");
}

#[tokio::test(start_paused = true)]
async fn a_resume_reply_comes_after_the_reply_of_a_stop_discord_is_slow_to_take() {
    let replies = dm_after(vec![press(), dm("resume")]).await;
    stop_first_and_resume_last(&replies, 2);
}

#[tokio::test(start_paused = true)]
async fn a_reply_between_them_lets_no_resume_reply_pass_the_stop() {
    let replies = dm_after(vec![press(), dm("are you there?"), dm("resume")]).await;
    stop_first_and_resume_last(&replies, 3);
}

#[tokio::test(start_paused = true)]
async fn a_resume_reply_comes_after_the_replies_of_two_presses() {
    let replies = dm_after(vec![press(), press(), dm("resume")]).await;
    stop_first_and_resume_last(&replies, 3);
    // The second press's reply: already stopped.
    assert_eq!(replies[1], "すでに停止しています。", "{replies:?}");
}

#[tokio::test(start_paused = true)]
async fn a_hanging_followup_holds_up_no_later_reply() {
    let (bot, discord) = bot(false);
    let start = Instant::now();
    let stop = bot.handle(press());
    tokio::time::sleep(Duration::from_millis(100)).await;
    bot.handle(dm("resume")).await.unwrap();
    // The acknowledgement's 3 seconds and the DM's layout: not the followup's time as well.
    assert!(
        start.elapsed() < Duration::from_secs(7),
        "{:?}",
        start.elapsed()
    );
    stop_first_and_resume_last(&discord.dm.lock().unwrap().clone(), 2);
    stop.await.unwrap();
    assert_eq!(discord.followups.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_refused_acknowledgement_is_followed_by_no_followup() {
    let (bot, discord) = bot(true);
    bot.handle(press()).await.unwrap();
    assert_eq!(discord.followups.load(Ordering::SeqCst), 0);
    let replies = discord.dm.lock().unwrap().clone();
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert!(replies[0].contains(STOPPED), "{replies:?}");
}
