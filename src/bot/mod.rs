//! The Discord bot: it answers the person's DM only, replies within 3 seconds (a "working" note
//! when the model is slower), and stops everything at once on the word `stop` or the stop button,
//! without asking the model.
//!
//! This module is the transport-free core, driven by [`Incoming`] values and talking to Discord
//! through the [`Discord`] trait; [`discord`] adapts it to serenity.

pub mod config;
pub mod discord;
mod event;
mod filter;
mod model;
mod notify;
mod outbox;
mod stop;

pub use event::{Button, Incoming, InteractionRef, Outgoing};
pub use filter::{Ignored, filter};
pub use model::{ChildModel, Children, Model, ModelError, Stopped};
pub use notify::{MakibaSource, Source, message as pending_message};
pub use outbox::Outbox;

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::{AbortHandle, JoinHandle};

/// The custom id of the stop button.
pub const STOP_ID: &str = "kureha:stop";

/// The note sent when the model takes longer than [`Config::defer_after`].
pub const WORKING_NOTE: &str = "Working on it… (press stop or say \"stop\" to stop everything)";

/// The reply to work asked for while the gate is closed.
pub const CLOSED_REPLY: &str =
    "The gate is closed: kureha was stopped. Restart kureha to open the gate again.";

/// The outward calls the bot makes to Discord.
pub trait Discord: Send + Sync + 'static {
    /// Sends a message to a channel.
    fn send(&self, channel: u64, msg: Outgoing) -> impl Future<Output = Result<(), String>> + Send;
    /// Opens (or finds) the DM channel with a user and returns its channel id. Only the
    /// announcer of new pending entries uses it, and only for the person.
    fn open_dm(&self, _user: u64) -> impl Future<Output = Result<u64, String>> + Send {
        async { Err("this Discord cannot open a DM".to_string()) }
    }
    /// Answers an interaction (a button press) with a message.
    fn respond(
        &self,
        interaction: &InteractionRef,
        msg: Outgoing,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// Acknowledges an interaction now; the answer follows with [`Discord::followup`].
    fn defer(
        &self,
        interaction: &InteractionRef,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// Sends the answer to an interaction acknowledged with [`Discord::defer`].
    fn followup(
        &self,
        interaction: &InteractionRef,
        msg: Outgoing,
    ) -> impl Future<Output = Result<(), String>> + Send;
}

/// Where the bot writes what it ignored or could not send.
pub trait Log: Send + Sync {
    fn line(&self, line: &str);
}

/// Writes log lines to stderr.
pub struct StderrLog;

impl Log for StderrLog {
    fn line(&self, line: &str) {
        eprintln!("kureha bot: {line}");
    }
}

/// What the bot is configured with.
#[derive(Debug, Clone)]
pub struct Config {
    /// The person's Discord user id: the only author answered.
    pub person: u64,
    /// How long work may run before the "working" note goes out.
    pub defer_after: Duration,
    /// How long stop waits for the model processes to be reaped.
    pub stop_limit: Duration,
}

/// The bot. Cloning it gives another handle on the same bot.
pub struct Bot<D: Discord, M: Model> {
    inner: Arc<Inner<D, M>>,
}

impl<D: Discord, M: Model> Clone for Bot<D, M> {
    fn clone(&self) -> Self {
        Bot {
            inner: self.inner.clone(),
        }
    }
}

struct Inner<D, M> {
    config: Config,
    discord: Arc<D>,
    model: M,
    log: Arc<dyn Log>,
    children: Arc<Children>,
    outbox: Arc<Outbox>,
    /// The work tasks in flight; stop aborts them. Finished ones are dropped as new ones come.
    work: Mutex<Vec<AbortHandle>>,
    /// The person's DM channel, once opened.
    dm: Mutex<Option<u64>>,
}

impl<D: Discord, M: Model> Bot<D, M> {
    /// Makes the bot and starts its outbox sender. Must be called inside a tokio runtime.
    pub fn new(config: Config, discord: Arc<D>, model: M, log: Arc<dyn Log>) -> Self {
        let children = Arc::new(Children::new());
        let outbox = Arc::new(Outbox::new(children.clone()));
        outbox::spawn_sender(outbox.clone(), discord.clone(), log.clone());
        Bot {
            inner: Arc::new(Inner {
                config,
                discord,
                model,
                log,
                children,
                outbox,
                work: Mutex::new(Vec::new()),
                dm: Mutex::new(None),
            }),
        }
    }

    /// The registry of model processes, which also holds the gate.
    pub fn children(&self) -> &Arc<Children> {
        &self.inner.children
    }

    /// The queue every work send goes through.
    pub fn outbox(&self) -> &Outbox {
        &self.inner.outbox
    }

    /// Handles one event in a task of its own and returns that task.
    pub fn handle(&self, ev: Incoming) -> JoinHandle<()> {
        if let Err(ignored) = filter(self.inner.config.person, &ev) {
            self.inner.log.line(&ignored.to_string());
            return tokio::spawn(async {});
        }
        let inner = self.inner.clone();
        match ev {
            Incoming::Message { channel, text, .. } if is_stop_word(&text) => {
                tokio::spawn(stop::run(inner, stop::Origin::Channel(channel)))
            }
            Incoming::Button {
                interaction,
                custom_id,
                ..
            } if custom_id == STOP_ID => {
                tokio::spawn(stop::run(inner, stop::Origin::Interaction(interaction)))
            }
            Incoming::Button { interaction, .. } => tokio::spawn(async move {
                if let Err(e) = inner
                    .discord
                    .respond(&interaction, Outgoing::text("unknown button"))
                    .await
                {
                    inner.log.line(&format!("respond failed: {e}"));
                }
            }),
            Incoming::Message { channel, text, .. } => {
                let mut work = self.inner.work.lock().unwrap();
                work.retain(|h| !h.is_finished());
                let task = tokio::spawn(run_work(inner, channel, text));
                work.push(task.abort_handle());
                task
            }
        }
    }

    /// Stops every model process and closes the gate; for the process's own shutdown.
    pub async fn shutdown(&self) -> Stopped {
        self.inner
            .children
            .stop_all(self.inner.config.stop_limit)
            .await
    }
}

fn is_stop_word(text: &str) -> bool {
    text.trim().eq_ignore_ascii_case("stop")
}

/// An answer or note of the work path: it carries the stop button.
fn with_stop(text: impl Into<String>) -> Outgoing {
    Outgoing {
        text: text.into(),
        buttons: vec![Button {
            custom_id: STOP_ID.to_string(),
            label: "stop".to_string(),
        }],
    }
}

async fn run_work<D: Discord, M: Model>(inner: Arc<Inner<D, M>>, channel: u64, text: String) {
    if !inner.children.is_open() {
        send_direct(&inner, channel, Outgoing::text(CLOSED_REPLY)).await;
        return;
    }
    let ask = inner.model.ask(&inner.children, text);
    tokio::pin!(ask);
    let result = tokio::select! {
        r = &mut ask => r,
        _ = tokio::time::sleep(inner.config.defer_after) => {
            inner.outbox.enqueue(channel, with_stop(WORKING_NOTE));
            ask.await
        }
    };
    match result {
        Ok(answer) => {
            for part in answer_parts(&answer) {
                inner.outbox.enqueue(channel, part);
            }
        }
        Err(ModelError::GateClosed) => {
            send_direct(&inner, channel, Outgoing::text(CLOSED_REPLY)).await;
        }
        Err(ModelError::Stopped) => {}
        Err(ModelError::Failed(reason)) => {
            for part in answer_parts(&format!("the model failed: {reason}")) {
                inner.outbox.enqueue(channel, part);
            }
        }
    }
}

/// Discord refuses message content over this many characters.
const MESSAGE_LIMIT: usize = 2000;

/// The messages an answer goes out as, in order: parts of at most [`MESSAGE_LIMIT`] characters,
/// the stop button on the last one only.
fn answer_parts(answer: &str) -> Vec<Outgoing> {
    let chars: Vec<char> = answer.chars().collect();
    let mut parts: Vec<Outgoing> = chars
        .chunks(MESSAGE_LIMIT)
        .map(|c| Outgoing::text(c.iter().collect::<String>()))
        .collect();
    match parts.last_mut() {
        Some(last) => last.buttons = with_stop("").buttons,
        None => parts.push(with_stop(answer)),
    }
    parts
}

async fn send_direct<D: Discord, M: Model>(inner: &Inner<D, M>, channel: u64, msg: Outgoing) {
    if let Err(e) = inner.discord.send(channel, msg).await {
        inner.log.line(&format!("send failed: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_answer_is_split_with_stop_on_the_last_part() {
        // Multi-byte characters: the limit counts characters, not bytes.
        let answer: String = "abcdé\n".chars().cycle().take(4500).collect();
        let parts = answer_parts(&answer);
        assert_eq!(parts.len(), 3);
        for part in &parts {
            assert!(part.text.chars().count() <= MESSAGE_LIMIT);
            assert!(!part.text.is_empty());
        }
        let joined: String = parts.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(joined, answer);
        let (last, rest) = parts.split_last().unwrap();
        assert!(last.buttons.iter().any(|b| b.custom_id == STOP_ID));
        assert!(rest.iter().all(|p| p.buttons.is_empty()));
    }

    #[test]
    fn a_short_answer_is_one_message_with_stop() {
        let parts = answer_parts("short");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].text, "short");
        assert!(parts[0].buttons.iter().any(|b| b.custom_id == STOP_ID));
    }
}
