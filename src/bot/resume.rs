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
    let makiba = inner.health.lock().unwrap().makiba();
    // Taken under the lock: the replies come in the order in which the gate moved.
    let turn = inner.outbox.replies.turn();
    // Released before the reply: a slow or hung send must not hold back a stop.
    drop(op);
    let alone = (!makiba).then(|| without_makiba(&reply)).flatten();
    let mut dm = said::fixed(reply);
    if let Some(words) = alone {
        dm.plain.text = words;
    }
    super::send_direct(&inner, turn, channel, dm).await;
}

/// The plain words of a resume where makiba is not connected: with no count of its list DMs
/// (kureha#413). The framed reply names none.
fn without_makiba(reply: &Text) -> Option<String> {
    let (name, sends, calls) = match reply {
        Text::Resumed { sends, calls, .. } => ("resumed_alone", sends, calls),
        Text::ResumedReminders { sends, calls, .. } => ("resumed_reminders_alone", sends, calls),
        _ => return None,
    };
    let holes = [("sends", sends.to_string()), ("calls", calls.to_string())];
    Some(super::text::laid(name, &holes))
}
