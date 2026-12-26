//! Resume: the person's resume word (`text::RESUME_WORDS`) opens a closed gate again, with no
//! model call. The open gate is written down before it opens; when that cannot be written the
//! gate stays closed. The reply says what the stops had dropped; nothing dropped is sent, except
//! notices whose drop the stop could not write down and said so, and the DMs of what the person
//! asked to be told of, which the reply then names (`remind.rs`).

use super::layout::said;
use super::text::Text;
use super::{Discord, Inner, Model};
use crate::store::Dropped;
use std::sync::Arc;

pub(super) async fn run<D: Discord, M: Model>(inner: Arc<Inner<D, M>>, channel: u64) {
    let op = inner.gate_op.lock().await;
    let reply = if inner.children.is_open() {
        Text::AlreadyOpen
    } else {
        let opened = match inner.events.clone() {
            Some(events) => tokio::task::spawn_blocking(move || events.gate_opened())
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string())),
            None => Ok(Dropped::default()),
        };
        match opened {
            Ok(stored) => {
                // What this run's stops could not write to the gate row is added here.
                let kept = std::mem::take(&mut *inner.dropped.lock().unwrap());
                inner.children.set_open(true);
                // Promises that came due while the gate was closed return now.
                inner.promise_wake.notify_one();
                let dropped = Dropped {
                    sends: stored.sends + kept.sends,
                    notices: stored.notices + kept.notices,
                    calls: stored.calls + kept.calls,
                };
                super::remind::resumed(&inner, dropped).await
            }
            Err(e) => {
                inner.log.line(&format!(
                    "could not write the gate open, so it stays closed: {e}"
                ));
                Text::ResumeFailed
            }
        }
    };
    // Taken under the lock: the replies come in the order in which the gate moved.
    let turn = inner.outbox.replies.turn();
    // Released before the reply: a slow or hung send must not hold back a stop.
    drop(op);
    super::send_direct(&inner, turn, channel, said::fixed(reply)).await;
}
