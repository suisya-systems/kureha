//! Resume: the person's resume word (`text::RESUME_WORDS`) opens a closed gate again, with no
//! model call, when its message has a later id than every stop (`Stops::all_before`). The open gate
//! is written down before it opens; when that cannot be written the gate stays closed. The reply
//! says what the stops had dropped; nothing dropped is sent, except notices whose drop the stop could
//! not write down and said so, and the DMs of what the person asked to be told of, which the reply then
//! names (`remind.rs`). It also says what became of each look-up outside that a stop ended; none is
//! started again.

use super::layout::said;
use super::text::Text;
use super::{Discord, Inner, Model, job_card};
use crate::store::Dropped;
use std::sync::Arc;

/// The resume word as it was taken in.
pub(super) struct Arrived {
    /// Discord's id of its message.
    pub(super) id: Option<u64>,
    /// How many stops were asked for by then.
    pub(super) stops: u64,
}

pub(super) async fn run<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    channel: u64,
    arrived: Arrived,
) {
    // The stops taken in before it close the gate first.
    inner.stops.closed_by(arrived.stops).await;
    let op = inner.gate_op.lock().await;
    // One taken in since closes the gate after this, whatever its id.
    if inner.stops.asked() != arrived.stops || !inner.stops.all_before(arrived.id) {
        drop(op);
        return leave(&inner, channel).await;
    }
    // The look-ups outside that stops ended (kureha#324).
    let mut ended = Vec::new();
    let reply = if inner.children.is_open() {
        inner.stops.resumed_by(arrived.id);
        Text::AlreadyOpen
    } else {
        let opened = match inner.events.clone() {
            Some(events) => {
                let inner = inner.clone();
                tokio::task::spawn_blocking(move || job_card::open_gate(&inner, &events))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r.map_err(|e| e.to_string()))
            }
            None => Ok(Default::default()),
        };
        match opened {
            Ok((stored, jobs)) => {
                ended = jobs;
                // What this run's stops could not write to the gate row is added here.
                let kept = std::mem::take(&mut *inner.dropped.lock().unwrap());
                inner.stops.reopens(arrived.id);
                inner.children.set_open(true);
                inner.stops.resumed_by(arrived.id);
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
    let dm = job_card::with_resumed(dm, &ended);
    super::send_direct(&inner, turn, channel, dm).await;
}

/// Leaves the gate as the stops and the resumes with a later id have it, and says how that is.
async fn leave<D: Discord, M: Model>(inner: &Inner<D, M>, channel: u64) {
    inner.stops.all_closed().await;
    // Behind the reply of a stop, which takes its turn under the lock.
    let op = inner.gate_op.lock().await;
    let stands = match inner.children.is_open() {
        true => Text::AlreadyOpen,
        false => Text::Closed,
    };
    let turn = inner.outbox.replies.turn();
    drop(op);
    super::send_direct(inner, turn, channel, said::fixed(stands)).await;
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
