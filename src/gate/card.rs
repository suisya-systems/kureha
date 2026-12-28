//! What the cards of the DM that hand a text over have in common, whoever takes it: a request for new
//! work (`request.rs`, kureha#353) and a look-up (`job_card.rs`, kureha#319). How a card is sent and
//! edited, how its press is acknowledged, when a message that failed is tried again.
//!
//! It writes no table and knows no state of a card: what an approval holds for, and when a button
//! counts, is each file's own.

use super::layout::{Laid, LaidError};
use super::outbox::EDIT_WAIT;
use super::{Discord, Inner, InteractionRef, Model, Outgoing};
use crate::Error;
use crate::store::EventLog;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::collections::HashMap;
use std::time::Duration;
use tokio::time::Instant;

/// How long Discord may take to acknowledge a press.
const ACK_WAIT: Duration = Duration::from_secs(3);
/// How often a loop looks when nothing wakes it.
pub(super) const WAKE: Duration = Duration::from_secs(30);
/// The longest a message that keeps failing waits for its next try.
const LONGEST_WAIT: Duration = Duration::from_secs(3600);

/// What follows `word` and a colon at the beginning of `text`.
pub(super) fn after_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let text = text.trim_start();
    let head = text.get(..word.len()).filter(|_| !word.is_empty())?;
    if !head.eq_ignore_ascii_case(word) {
        return None;
    }
    text[word.len()..].strip_prefix(['：', ':'])
}

/// `n` with a comma at each thousand.
pub(super) fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

// ---- the record

pub(super) fn begin(conn: &Connection) -> Result<Transaction<'_>, Error> {
    Ok(Transaction::new_unchecked(
        conn,
        TransactionBehavior::Immediate,
    )?)
}

/// Runs `f` on the record, off the runtime.
pub(super) async fn blocking<D: Discord, M: Model, T: Send + 'static>(
    inner: &Inner<D, M>,
    f: impl FnOnce(&Connection) -> Result<T, Error> + Send + 'static,
) -> Result<T, String> {
    let Some(events) = inner.events.clone() else {
        return Err("this bot keeps no database".to_string());
    };
    tokio::task::spawn_blocking(move || EventLog::with_conn(&events, f))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

// ---- Discord

/// Past the outbox, as every answer without a row.
pub(super) async fn say<D: Discord, M: Model>(inner: &Inner<D, M>, channel: u64, words: String) {
    let turn = inner.outbox.replies.turn();
    super::send_direct(inner, turn, channel, Outgoing::composed(words).into()).await;
}

/// Acknowledges a press; the error says why there is none, and then nothing of it may be done:
/// Discord tells the person that the press failed, and the card can still be pressed.
pub(super) async fn acknowledged<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    interaction: &InteractionRef,
) -> Result<(), String> {
    let ack = inner.discord.acknowledge(interaction);
    tokio::time::timeout(ACK_WAIT, ack)
        .await
        .unwrap_or_else(|_| Err("not acknowledged in time".to_string()))
}

/// One call to Discord; one that is not answered in time may have been taken all the same.
pub(super) async fn in_time<T>(
    call: impl Future<Output = Result<T, LaidError>>,
) -> Result<T, LaidError> {
    let late = || Err(LaidError::Failed("no answer in time".to_string()));
    tokio::time::timeout(EDIT_WAIT, call)
        .await
        .unwrap_or_else(|_| late())
}

impl<D: Discord, M: Model> Inner<D, M> {
    /// Whether a new message may go out: no stop holds and none is on its way.
    pub(super) fn may_send(&self) -> bool {
        self.children.is_open() && !self.stops.on_the_way()
    }
}

/// A card as it is to be made.
pub(super) enum Made {
    Laid(Laid),
    Plain(Outgoing),
}

/// Sends `made`, or puts it in place of `message`, and gives the message's id. A message never
/// changes from one form to the other.
pub(super) async fn put<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    channel: u64,
    message: Option<u64>,
    made: Made,
) -> Result<Option<u64>, LaidError> {
    let discord = &inner.discord;
    match (message, made) {
        (None, Made::Plain(msg)) => {
            let sent = discord.send_note(channel, msg);
            in_time(async { sent.await.map_err(LaidError::Failed) }).await
        }
        (None, Made::Laid(msg)) => in_time(discord.send_laid_note(channel, msg)).await,
        (Some(m), Made::Plain(msg)) => {
            let edited = discord.edit(channel, m, msg);
            let edited = async { edited.await.map_err(LaidError::Failed) };
            in_time(edited).await.map(|()| Some(m))
        }
        (Some(m), Made::Laid(msg)) => in_time(discord.edit_laid(channel, m, msg))
            .await
            .map(|()| Some(m)),
    }
}

// ---- trying again

/// How often the message of a card failed in a row, when it is tried again, and what it was to show.
#[derive(Default)]
pub(super) struct Waits(HashMap<i64, (u32, Instant, String)>);

impl Waits {
    /// Forgets every card that is not among `behind`.
    pub(super) fn keep(&mut self, behind: &[i64]) {
        self.0.retain(|id, _| behind.contains(id));
    }

    /// Whether card `id` still waits to show `look`. One that is to show something else by now waits
    /// no longer, and counts anew.
    pub(super) fn waits(&mut self, id: i64, look: &str) -> bool {
        match self.0.get(&id) {
            Some((_, _, was)) if was != look => {
                self.0.remove(&id);
                false
            }
            Some((_, next, _)) => *next > Instant::now(),
            None => false,
        }
    }

    pub(super) fn done(&mut self, id: i64) {
        self.0.remove(&id);
    }

    pub(super) fn failed(&mut self, id: i64, look: &str) {
        let failed = self.0.get(&id).map_or(0, |w| w.0) + 1;
        let wait = WAKE * (1 << (failed - 1).min(7));
        let next = Instant::now() + wait.min(LONGEST_WAIT) - WAKE;
        self.0.insert(id, (failed, next, look.to_string()));
    }
}
