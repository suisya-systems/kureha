//! The outbox: every send of work waits here and is sent by one sender task, one at a time.
//! The gate is checked immediately before each send, the last point where a send can still be
//! withheld; stop empties the queue.
//!
//! A "working" note is a send that carries the stop button and is edited without it when its
//! work ends. The outbox tracks each note from its queueing to its end, so that the button never
//! outlives the work whatever the order of the send and the end: ended before it is sent, the
//! note is never sent; ended while it is being sent, it is edited as soon as it is sent.

use super::text::Text;
use super::{Children, Discord, Log, Outgoing};
use crate::store::{EventLog, kind};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

/// What a queued send is, for [`Outbox::end_note`].
pub type NoteToken = u64;

enum NoteState {
    /// Queued, or being sent.
    Pending,
    /// The work ended before the send finished; the text the note is edited to.
    Ended(Text),
    /// Sent, with its channel and message id, and still carrying the button.
    Sent(u64, u64),
}

struct Item {
    channel: u64,
    msg: Outgoing,
    note: Option<NoteToken>,
    /// The event reference of a notice (see [`Outbox::enqueue_notice`]).
    notice: Option<String>,
}

#[derive(Default)]
struct Notes {
    next: NoteToken,
    states: HashMap<NoteToken, NoteState>,
}

pub struct Outbox {
    queue: Mutex<VecDeque<Item>>,
    notes: Mutex<Notes>,
    ready: Notify,
    gate: Arc<Children>,
}

impl Outbox {
    pub(super) fn new(gate: Arc<Children>) -> Self {
        Outbox {
            queue: Mutex::new(VecDeque::new()),
            notes: Mutex::new(Notes::default()),
            ready: Notify::new(),
            gate,
        }
    }

    /// Queues a message for a channel; returns false, dropping it, when the gate is closed.
    /// The work path sends through this; so may a test.
    pub fn enqueue(&self, channel: u64, msg: Outgoing) -> bool {
        if !self.gate.is_open() {
            return false;
        }
        self.queue.lock().unwrap().push_back(Item {
            channel,
            msg,
            note: None,
            notice: None,
        });
        self.ready.notify_one();
        true
    }

    /// Runs `queued` (no lock held), then queues the notice, so that whatever `queued` writes
    /// comes before anything the sender writes about the same notice. Returns `Ok(false)`,
    /// dropping the notice, when the gate is closed (before `queued`, which then does not run,
    /// or after it); when `queued` fails its error is returned and the notice is not queued.
    pub fn enqueue_notice<E>(
        &self,
        channel: u64,
        msg: Outgoing,
        reference: String,
        queued: impl FnOnce() -> Result<(), E>,
    ) -> Result<bool, E> {
        if !self.gate.is_open() {
            return Ok(false);
        }
        // The write is made with no lock held, so a slow log cannot hold up a stop's cancel.
        queued()?;
        let mut queue = self.queue.lock().unwrap();
        // Stop may have closed the gate meanwhile; the caller then takes its record back.
        if !self.gate.is_open() {
            return Ok(false);
        }
        queue.push_back(Item {
            channel,
            msg,
            note: None,
            notice: Some(reference),
        });
        drop(queue);
        self.ready.notify_one();
        Ok(true)
    }

    /// Queues a note whose buttons are to be removed when its work ends; `None`, dropping it,
    /// when the gate is closed.
    pub(super) fn enqueue_note(&self, channel: u64, msg: Outgoing) -> Option<NoteToken> {
        if !self.gate.is_open() {
            return None;
        }
        let token = {
            let mut notes = self.notes.lock().unwrap();
            notes.next += 1;
            let token = notes.next;
            notes.states.insert(token, NoteState::Pending);
            token
        };
        self.queue.lock().unwrap().push_back(Item {
            channel,
            msg,
            note: Some(token),
            notice: None,
        });
        self.ready.notify_one();
        Some(token)
    }

    /// Ends a note's work with `text`. Returns the note's (channel, message id) when it is sent
    /// and the caller is to edit it; otherwise the sender edits it, or drops it, by itself.
    pub(super) fn end_note(&self, token: NoteToken, text: Text) -> Option<(u64, u64)> {
        let mut notes = self.notes.lock().unwrap();
        match notes.states.get(&token)? {
            NoteState::Pending => {
                notes.states.insert(token, NoteState::Ended(text));
                None
            }
            NoteState::Sent(channel, id) => {
                let sent = (*channel, *id);
                notes.states.remove(&token);
                Some(sent)
            }
            NoteState::Ended(_) => None,
        }
    }

    /// Ends every note not yet ended, as [`Outbox::end_note`] does each; returns the sent ones.
    pub(super) fn end_all_notes(&self, text: Text) -> Vec<(u64, u64)> {
        let tokens: Vec<NoteToken> = self.notes.lock().unwrap().states.keys().copied().collect();
        tokens
            .into_iter()
            .filter_map(|t| self.end_note(t, text.clone()))
            .collect()
    }

    /// Empties the queue; returns how many waiting sends it dropped.
    pub fn cancel_all(&self) -> usize {
        let mut queue = self.queue.lock().unwrap();
        let n = queue.len();
        let mut notes = self.notes.lock().unwrap();
        for item in queue.drain(..) {
            if let Some(token) = item.note {
                notes.states.remove(&token);
            }
        }
        n
    }

    /// How many sends are waiting.
    pub fn len(&self) -> usize {
        self.queue.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn pop(&self) -> Option<Item> {
        self.queue.lock().unwrap().pop_front()
    }

    /// Whether a note is still to be sent: not ended, not cancelled.
    fn note_is_pending(&self, token: NoteToken) -> bool {
        let mut notes = self.notes.lock().unwrap();
        match notes.states.get(&token) {
            Some(NoteState::Pending) => true,
            _ => {
                notes.states.remove(&token);
                false
            }
        }
    }

    /// Records a note's send; returns what to edit it to when its work ended meanwhile.
    fn note_sent(&self, token: NoteToken, channel: u64, id: Option<u64>) -> Option<(u64, Text)> {
        let mut notes = self.notes.lock().unwrap();
        match (notes.states.remove(&token), id) {
            (Some(NoteState::Pending), Some(id)) => {
                notes.states.insert(token, NoteState::Sent(channel, id));
                None
            }
            (Some(NoteState::Ended(text)), Some(id)) => Some((id, text)),
            _ => None,
        }
    }
}

/// Starts the one sender task; it runs as long as the runtime does.
pub(super) fn spawn_sender<D: Discord>(
    outbox: Arc<Outbox>,
    discord: Arc<D>,
    log: Arc<dyn Log>,
    events: Option<Arc<EventLog>>,
) {
    let event = move |kind: &str, reference: &str, detail: &str| {
        if let Some(events) = &events {
            events.record(kind, reference, detail);
        }
    };
    tokio::spawn(async move {
        loop {
            let Some(item) = outbox.pop() else {
                // `notify_one` keeps a permit, so an item queued since `pop` is not missed.
                outbox.ready.notified().await;
                continue;
            };
            // The last point where the send can be withheld.
            if !outbox.gate.is_open() {
                if let Some(token) = item.note {
                    outbox.note_sent(token, item.channel, None);
                }
                continue;
            }
            let Item {
                channel,
                msg,
                note,
                notice,
            } = item;
            let reference = notice.clone().unwrap_or_else(|| "reply".to_string());
            let Some(token) = note else {
                match discord.send(channel, msg).await {
                    Ok(()) if notice.is_some() => {
                        event(kind::NOTICE_SENT, &reference, &format!("channel {channel}"))
                    }
                    Ok(()) => {}
                    Err(e) => {
                        log.line(&format!("send failed: {e}"));
                        event(kind::SEND_FAILED, &reference, &e);
                    }
                }
                continue;
            };
            if !outbox.note_is_pending(token) {
                continue;
            }
            match discord.send_note(channel, msg).await {
                Ok(id) => {
                    if let Some((id, text)) = outbox.note_sent(token, channel, id)
                        && let Err(e) = discord.edit(channel, id, Outgoing::fixed(text)).await
                    {
                        log.line(&format!("edit failed: {e}"));
                    }
                }
                Err(e) => {
                    outbox.note_sent(token, channel, None);
                    log.line(&format!("send failed: {e}"));
                    event(kind::SEND_FAILED, &reference, &e);
                }
            }
        }
    });
}
