//! The outbox: every send of work waits here and is sent by one sender task, one at a time.
//! The gate is checked immediately before each send, the last point where a send can still be
//! withheld; stop empties the queue.

use super::{Children, Discord, Log, Outgoing};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

pub struct Outbox {
    queue: Mutex<VecDeque<(u64, Outgoing)>>,
    ready: Notify,
    gate: Arc<Children>,
}

impl Outbox {
    pub(super) fn new(gate: Arc<Children>) -> Self {
        Outbox {
            queue: Mutex::new(VecDeque::new()),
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
        self.queue.lock().unwrap().push_back((channel, msg));
        self.ready.notify_one();
        true
    }

    /// Empties the queue; returns how many waiting sends it dropped.
    pub fn cancel_all(&self) -> usize {
        let mut queue = self.queue.lock().unwrap();
        let n = queue.len();
        queue.clear();
        n
    }

    /// How many sends are waiting.
    pub fn len(&self) -> usize {
        self.queue.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn pop(&self) -> Option<(u64, Outgoing)> {
        self.queue.lock().unwrap().pop_front()
    }
}

/// Starts the one sender task; it runs as long as the runtime does.
pub(super) fn spawn_sender<D: Discord>(outbox: Arc<Outbox>, discord: Arc<D>, log: Arc<dyn Log>) {
    tokio::spawn(async move {
        loop {
            let Some((channel, msg)) = outbox.pop() else {
                // `notify_one` keeps a permit, so an item queued since `pop` is not missed.
                outbox.ready.notified().await;
                continue;
            };
            // The last point where the send can be withheld.
            if !outbox.gate.is_open() {
                continue;
            }
            if let Err(e) = discord.send(channel, msg).await {
                log.line(&format!("send failed: {e}"));
            }
        }
    });
}
