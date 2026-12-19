//! The outbox: every send of work waits here and is sent by one sender task, one at a time.
//! The gate is checked immediately before each send, the last point where a send can still be
//! withheld; stop empties the queue.
//!
//! A "working" note is a send that carries the stop button and is edited without it when its
//! work ends. The outbox tracks each note from its queueing to its end, so that the button never
//! outlives the work whatever the order of the send and the end: ended before it is sent, the
//! note is never sent; ended while it is being sent, it is edited as soon as it is sent.

use super::health::{Health, HealthDm};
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
    /// A notice (see [`Outbox::enqueue_notice`]).
    notice: Option<Notice>,
    /// A health DM (see [`Outbox::enqueue_health`]).
    health: Option<HealthDm>,
}

/// A queued notice: its `notice` row when it has one, and its event reference.
#[derive(Debug, Clone)]
pub(super) struct Notice {
    pub(super) id: Option<i64>,
    pub(super) reference: String,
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

    /// Queues a health DM; returns false, dropping it, when the gate is closed. One already
    /// waiting for the same source and kind is not queued twice. Queueing marks nothing: the
    /// sender asks [`Health`] at hand-over and marks it once Discord took it.
    pub(super) fn enqueue_health(&self, channel: u64, msg: Outgoing, dm: HealthDm) -> bool {
        let mut queue = self.queue.lock().unwrap();
        // Checked under the queue's lock, which stop's cancel takes too.
        if !self.gate.is_open() {
            return false;
        }
        if queue.iter().any(|i| i.health.as_ref() == Some(&dm)) {
            return true;
        }
        queue.push_back(Item {
            channel,
            msg,
            note: None,
            notice: None,
            health: Some(dm),
        });
        drop(queue);
        self.ready.notify_one();
        true
    }

    /// Queues a message for a channel; returns false, dropping it, when the gate is closed.
    /// The work path sends through this; so may a test.
    pub fn enqueue(&self, channel: u64, msg: Outgoing) -> bool {
        let mut queue = self.queue.lock().unwrap();
        // Checked under the queue's lock, which stop's cancel takes too: a send is either queued
        // before the cancel, which drops it, or refused. None is left behind for a resume to send.
        if !self.gate.is_open() {
            return false;
        }
        queue.push_back(Item {
            channel,
            msg,
            note: None,
            notice: None,
            health: None,
        });
        drop(queue);
        self.ready.notify_one();
        true
    }

    /// Queues a notice whose queueing is already written down. Returns false, leaving it out,
    /// when the gate is closed; its row, if it has one, then stays `queued` and is sent at the
    /// next start.
    pub(super) fn enqueue_notice(&self, channel: u64, msg: Outgoing, notice: Notice) -> bool {
        let mut queue = self.queue.lock().unwrap();
        // Checked under the queue's lock, which stop's cancel takes too.
        if !self.gate.is_open() {
            return false;
        }
        queue.push_back(Item {
            channel,
            msg,
            note: None,
            notice: Some(notice),
            health: None,
        });
        drop(queue);
        self.ready.notify_one();
        true
    }

    /// Queues a note whose buttons are to be removed when its work ends; `None`, dropping it,
    /// when the gate is closed.
    pub(super) fn enqueue_note(&self, channel: u64, msg: Outgoing) -> Option<NoteToken> {
        // The queue's lock first, then the notes', as stop's cancel takes them; the gate is
        // checked under both.
        let mut queue = self.queue.lock().unwrap();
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
        queue.push_back(Item {
            channel,
            msg,
            note: Some(token),
            notice: None,
            health: None,
        });
        drop(queue);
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
        self.cancel_all_notices().0
    }

    /// Empties the queue; returns how many waiting sends it dropped, and the notices among them
    /// that have a row, as (id, event reference).
    pub(super) fn cancel_all_notices(&self) -> (usize, Vec<(i64, String)>) {
        let mut queue = self.queue.lock().unwrap();
        let n = queue.len();
        let mut notes = self.notes.lock().unwrap();
        let mut notices = Vec::new();
        // A health DM dropped here was never handed to Discord, so it marked nothing.
        for item in queue.drain(..) {
            if let Some(token) = item.note {
                notes.states.remove(&token);
            }
            if let Some(Notice {
                id: Some(id),
                reference,
            }) = item.notice
            {
                notices.push((id, reference));
            }
        }
        (n, notices)
    }

    /// How many sends are waiting.
    pub fn len(&self) -> usize {
        self.queue.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The next send, or `None` while the queue is empty or the gate is closed: the last point
    /// where a send can be withheld. A closed gate leaves the queue as it is, under the queue's
    /// lock, so a stop's cancel (which comes after the gate closes) finds every waiting send,
    /// counts it and marks its notice dropped; at a shutdown its notice stays `queued` for the
    /// next start.
    fn pop(&self) -> Option<Item> {
        let mut queue = self.queue.lock().unwrap();
        if !self.gate.is_open() {
            return None;
        }
        queue.pop_front()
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
    health: Arc<Mutex<Health>>,
) {
    let log_for = events.clone();
    let event = move |kind: &str, reference: &str, detail: &str| {
        if let Some(events) = &log_for {
            events.record(kind, reference, detail);
        }
    };
    tokio::spawn(async move {
        loop {
            let Some(item) = outbox.pop() else {
                // `notify_one` keeps a permit, so an item queued since `pop` is not missed. With
                // the gate closed nothing is queued again, so the sender waits for good.
                outbox.ready.notified().await;
                continue;
            };
            let Item {
                channel,
                msg,
                note,
                notice,
                health: dm,
            } = item;
            // A health DM goes only while its source is still where it would put it: the owner
            // of the mark decides here, the last point before Discord.
            if let Some(dm) = &dm
                && !health
                    .lock()
                    .unwrap()
                    .hand_over(dm, tokio::time::Instant::now())
            {
                continue;
            }
            let reference = notice
                .as_ref()
                .map(|n| n.reference.clone())
                .unwrap_or_else(|| "reply".to_string());
            let Some(token) = note else {
                match discord.send(channel, msg).await {
                    // Discord accepted it: only now is the row marked `sent`, or the health DM's
                    // source marked. A kill before the mark leaves the row `queued`, so the
                    // person may get this DM twice; accepted.
                    Ok(()) => match (&notice, &events, &dm) {
                        (
                            Some(Notice {
                                id: Some(id),
                                reference,
                            }),
                            Some(events),
                            _,
                        ) => events.notice_sent(*id, reference, &format!("channel {channel}")),
                        (Some(_), _, _) => {
                            event(kind::NOTICE_SENT, &reference, &format!("channel {channel}"))
                        }
                        (None, _, Some(dm)) => health.lock().unwrap().delivered(dm),
                        (None, _, None) => {}
                    },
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The gate closes at the start of a stop, which then waits for the model processes before
    /// it empties the queue. A notice still waiting then must be left for that cancel to count
    /// and mark dropped, not taken by the sender and thrown away unmarked.
    #[tokio::test]
    async fn a_closed_gate_leaves_a_waiting_notice_to_the_stops_cancel() {
        let gate = Arc::new(Children::new());
        let outbox = Outbox::new(gate.clone());
        let notice = Notice {
            id: Some(5),
            reference: "pending-dm@x".into(),
        };
        assert!(outbox.enqueue_notice(1, Outgoing::fixed(Text::NoteDone), notice));
        gate.stop_all(Duration::from_secs(1)).await;
        assert!(outbox.pop().is_none());
        assert_eq!(
            outbox.cancel_all_notices(),
            (1, vec![(5, "pending-dm@x".to_string())])
        );
    }
}
