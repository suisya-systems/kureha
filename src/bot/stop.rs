//! Stop: no model call, and no lock held while a model runs. It closes the gate, kills every
//! model process group, cancels every waiting send and aborts the work in flight, then replies
//! directly, past the closed gate. The closed gate is written down, so that a restart keeps it
//! closed until the person's resume word (`resume.rs`). Nothing of this waits for Discord: a
//! button press is acknowledged beside it (kureha#288). The presses that cancel a send or dismiss a
//! mail acknowledge and reply the same way (kureha#305): [`acknowledge`] and [`answer_press`]. A
//! press that sends waits for the acknowledgement no longer than that (kureha#309).

use super::layout::{Dm, Sheet, said};
use super::text::{Text, stop_reply_naming};
use super::{Children, Discord, Inner, InteractionRef, Model, Outgoing};
use crate::store::{Dropped, kind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::task::JoinHandle;

pub(super) enum Origin {
    Channel(u64),
    /// A button press, and the DM it was pressed in.
    Interaction(InteractionRef, u64),
}

/// Discord takes an acknowledgement for 3 seconds after the press.
const ACK_WAIT: Duration = Duration::from_secs(3);

/// How long the reply to a press holds the line, so that it comes before the ones after it: the
/// acknowledgement, a layout for each of two presses in a row, and the plain sends.
const PRESS_REPLY: Duration = ACK_WAIT
    .saturating_add(super::LAID_WAIT.saturating_mul(2))
    .saturating_add(Duration::from_secs(2));

/// What became of a press's acknowledgement.
#[derive(PartialEq, Eq)]
pub(super) enum Ack {
    Taken,
    Refused,
    /// No answer within [`ACK_WAIT`]: Discord may have taken it or not.
    TimedOut,
}

/// How long the followup to a press whose acknowledgement ran out of time may take.
const LATE_WAIT: Duration = super::LAID_WAIT;

/// The one followup to such a press, laid out when it can be: nothing is tried after it.
pub(super) async fn answer_late<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    press: &InteractionRef,
    msg: Dm,
) {
    let Dm { plain, laying } = msg;
    let followup = async {
        match laying.laid(plain.clone()) {
            Some(laid) => {
                let sent = inner.discord.followup_laid(press, laid).await;
                sent.map_err(|e| e.to_string())
            }
            None => inner.discord.followup(press, plain).await,
        }
    };
    let failed = match tokio::time::timeout(LATE_WAIT, followup).await {
        Ok(sent) => sent.err(),
        Err(_) => Some("no answer in time".to_string()),
    };
    if let Some(e) = failed {
        inner.log.line(&format!("reply to the press failed: {e}"));
    }
}

/// How long the DM in place of an answer to a press may take: its layout and the plain send.
const DM_WAIT: Duration = super::LAID_WAIT.saturating_mul(2);

/// [`reply_press`], for a press that was acted on while it was acknowledged.
pub(super) async fn answer_press<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    press: &InteractionRef,
    channel: u64,
    ack: JoinHandle<Ack>,
    plain: Outgoing,
    sheet: Sheet,
) {
    let ack = ack.await.unwrap_or(Ack::Refused);
    reply_press(inner, press, channel, ack, plain, sheet).await;
}

/// Replies to a press: in the place of the acknowledgement when Discord took it, else in the DM. A
/// press whose acknowledgement ran out of time may have been taken all the same, so it is answered
/// too, after the DM.
pub(super) async fn reply_press<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    press: &InteractionRef,
    channel: u64,
    ack: Ack,
    plain: Outgoing,
    sheet: Sheet,
) {
    if ack == Ack::Taken {
        if let Err(e) = inner.answer(press, plain, &sheet).await {
            inner.log.line(&format!("followup failed: {e}"));
        }
        return;
    }
    let to = Origin::Channel(channel);
    let dm = super::answer_past_stop(inner, &to, Dm::drawn(plain.clone(), sheet.clone()));
    // The plain send has no limit of its own.
    let failed = match tokio::time::timeout(DM_WAIT, dm).await {
        Ok(sent) => sent.err(),
        Err(_) => Some("no answer in time".to_string()),
    };
    if let Some(e) = failed {
        inner
            .log
            .line(&format!("reply to the press in the DM failed: {e}"));
    }
    if ack == Ack::TimedOut {
        answer_late(inner, press, Dm::drawn(plain, sheet)).await;
    }
}

/// Acknowledges a press; the reason goes to the log when it was not taken.
pub(super) async fn acknowledge<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    press: &InteractionRef,
) -> Ack {
    let (ack, why) = match tokio::time::timeout(ACK_WAIT, inner.discord.defer(press)).await {
        Ok(Ok(())) => return Ack::Taken,
        Ok(Err(e)) => (Ack::Refused, e),
        Err(_) => (Ack::TimedOut, "no answer in time".to_string()),
    };
    inner.log.line(&format!("defer failed: {why}"));
    ack
}

/// The stops asked for and those that have closed the gate. An answer to makiba cannot be taken
/// back, so a press on its buttons ends with the stop's arrival, before Discord takes the stop's
/// acknowledgement (kureha#9).
pub(super) struct Stops {
    /// Shared with the registry of the model processes, which asks it where a child would start
    /// (kureha#483).
    asked: Arc<AtomicU64>,
    closed: AtomicU64,
}

impl Stops {
    pub(super) fn of(children: &Children) -> Self {
        Stops {
            asked: children.stops_asked(),
            closed: AtomicU64::new(0),
        }
    }

    pub(super) fn asked(&self) -> u64 {
        self.asked.load(Ordering::SeqCst)
    }

    /// The process ends: a stop that is never over, so that a resume, which can open the gate
    /// again meanwhile, lets no press through.
    pub(super) fn shut_down(&self) {
        self.asked.fetch_add(1, Ordering::SeqCst);
    }

    /// Whether a stop was asked for that has not closed the gate yet.
    pub(super) fn on_the_way(&self) -> bool {
        self.closed.load(Ordering::SeqCst) != self.asked()
    }
}

/// Counts the stop at once, then carries it out in a task of its own.
pub(super) fn start<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    origin: Origin,
) -> JoinHandle<()> {
    inner.stops.asked.fetch_add(1, Ordering::SeqCst);
    tokio::spawn(run(inner, origin))
}

async fn run<D: Discord, M: Model>(inner: Arc<Inner<D, M>>, origin: Origin) {
    // A button press is acknowledged in a task of its own, inside Discord's 3 seconds: the stop
    // does not wait for Discord. Only the replies do, as followups come after it.
    let ack = match &origin {
        Origin::Interaction(press, _) => {
            let (inner, press) = (inner.clone(), press.clone());
            Some(tokio::spawn(
                async move { acknowledge(&inner, &press).await },
            ))
        }
        Origin::Channel(_) => None,
    };
    // A resume cannot write the gate between this stop's writes. It is held for the gate's
    // writes and the kill only, never across a Discord call: a resume holds it for one write,
    // and a second stop waits at most for the first one's kill.
    let op = inner.gate_op.lock().await;

    // The closed gate is written down while the processes are stopped, off the async runtime,
    // so the write never delays the kill.
    let closing = inner
        .events
        .clone()
        .map(|events| tokio::task::spawn_blocking(move || events.gate_closed()));
    let stopped = inner.children.stop_all(inner.config.stop_limit).await;
    let unconfirmed = if stopped.left > 0 {
        inner.children.pids()
    } else {
        Vec::new()
    };
    // The notices being sent now are noted with the cancel, under the queue's lock, and kept
    // through the sweep below, whatever Discord answers meanwhile.
    let (cancelled, notices, sending) = inner.outbox.cancel_noting_in_flight();
    inner.stops.closed.fetch_add(1, Ordering::SeqCst);
    for work in inner.work.lock().unwrap().drain(..) {
        work.abort();
    }
    // The sends that waited in their undo window, cancelled in the record with the closed gate
    // and counted there for the resume reply (kureha#105).
    let mut record_cancelled = 0;
    let gate_unsaved = match closing {
        None => false,
        Some(task) => {
            let failed = match task.await {
                Ok(Ok(n)) => {
                    record_cancelled = n;
                    None
                }
                Ok(Err(e)) => Some(e.to_string()),
                Err(e) => Some(e.to_string()),
            };
            if let Some(e) = &failed {
                inner
                    .log
                    .line(&format!("could not write the gate closed: {e}"));
            }
            failed.is_some()
        }
    };

    // The cancelled notices are marked `dropped` before the reply says they were cancelled, so
    // that neither a restart nor a resume sends them. When that cannot be written they stay
    // `queued`, and the person is told after the reply that they may be sent later.
    let mut unsaved = 0;
    let n_notices = notices.len();
    if !notices.is_empty()
        && let Some(events) = inner.events.clone()
    {
        let n = notices.len();
        let written = tokio::task::spawn_blocking(move || events.notices_dropped(&notices)).await;
        let failed = match written {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(e.to_string()),
            Err(e) => Some(e.to_string()),
        };
        if let Some(e) = failed {
            inner.log.line(&format!(
                "could not mark {n} cancelled notice(s) dropped: {e}"
            ));
            unsaved = n;
        }
    }

    // Then every notice row still `queued` that the outbox never held (kureha#166): neither a
    // restart nor a resume sends it. A row that is queued after this, while the gate is closed,
    // is dropped by the one that wrote it, as the outbox refused it.
    let marked = n_notices - unsaved;
    let mut swept = 0;
    if let Some(events) = inner.events.clone() {
        match tokio::task::spawn_blocking(move || events.queued_notices_dropped(&sending)).await {
            Ok(Ok(n)) => {
                swept = n;
                // The ones the first write could not mark are dropped now, and counted here.
                unsaved = 0;
            }
            Ok(Err(e)) => inner
                .log
                .line(&format!("could not drop the queued notices: {e}")),
            Err(e) => inner
                .log
                .line(&format!("could not drop the queued notices: {e}")),
        }
    }

    // What this stop dropped, for the resume reply.
    let dropped = Dropped {
        sends: cancelled as u64,
        notices: (marked + swept) as u64,
        calls: stopped.asked as u64,
    };
    // Counts that cannot be written to the gate row are kept in memory, where a resume in this
    // run adds them to the row's: the resume reply never leaves out what this run dropped.
    let counted = match inner.events.clone() {
        Some(events) if !gate_unsaved => {
            let written =
                tokio::task::spawn_blocking(move || events.gate_add_dropped(dropped)).await;
            let failed = match written {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(e.to_string()),
                Err(e) => Some(e.to_string()),
            };
            if let Some(e) = &failed {
                inner
                    .log
                    .line(&format!("could not count what the stop dropped: {e}"));
            }
            failed.is_none()
        }
        _ => false,
    };
    // The person is told when the gate row was written but its counts were not: a restart would
    // lose them, and the resume reply would then count too few.
    let count_unsaved = inner.events.is_some() && !gate_unsaved && !counted;
    if !counted {
        let mut d = inner.dropped.lock().unwrap();
        d.sends += dropped.sends;
        d.notices += dropped.notices;
        d.calls += dropped.calls;
    }
    // The aborted work cannot edit its note: no note keeps a stop button for work that is gone.
    // The notes are taken while the lock is held, so none belongs to work begun after a resume.
    let ended = inner.outbox.end_all_notes(Text::NoteStopped);
    // Under the lock too: the replies come in the order in which the gate moved.
    let mut turn = match origin {
        Origin::Interaction(..) => inner.outbox.replies.turn_held(PRESS_REPLY),
        Origin::Channel(_) => inner.outbox.replies.turn(),
    };
    drop(op);

    let mut replies = vec![stop_reply_naming(
        &stopped,
        cancelled + record_cancelled,
        &unconfirmed,
    )];
    if unsaved > 0 {
        replies.push(Text::StopDropUnsaved { n: unsaved });
    }
    if gate_unsaved {
        replies.push(Text::StopGateUnsaved);
    }
    if count_unsaved {
        replies.push(Text::StopCountUnsaved);
    }
    // Each in a task of its own: an edit that Discord does not answer holds back neither the
    // other notes' edits, nor a reply, nor the record of the stop.
    let edits: Vec<_> = ended
        .into_iter()
        .map(|note| {
            let inner = inner.clone();
            tokio::spawn(async move { super::edit_ended(&inner, note, Text::NoteStopped).await })
        })
        .collect();
    // So that the edits are asked for first.
    tokio::task::yield_now().await;
    turn.come().await;
    let ack = match ack {
        Some(task) => task.await.unwrap_or(Ack::Refused),
        None => Ack::Taken,
    };
    let how = match &origin {
        Origin::Channel(_) => "stop word",
        Origin::Interaction(..) => "stop button",
    };
    // A press whose acknowledgement was not taken gets no followup in the reply line: the reply
    // goes to the DM, as a stop word's does. One that ran out of time may have been taken all the
    // same, so its press is answered too, after the line is given up.
    let (to, late) = match origin {
        Origin::Interaction(press, channel) if ack != Ack::Taken => {
            let late = (ack == Ack::TimedOut).then(|| (press, replies[0].clone()));
            (Origin::Channel(channel), late)
        }
        origin => (origin, None),
    };
    for text in replies {
        let sent = super::answer_past_stop(&inner, &to, said::fixed(text)).await;
        if let Err(e) = sent {
            inner.log.line(&format!("stop reply failed: {e}"));
        }
    }
    drop(turn);

    // Written after the reply and off the async runtime, so a slow or contended log delays
    // neither the stop nor its reply.
    if let Some(events) = inner.events.clone() {
        let _ = tokio::task::spawn_blocking(move || events.record(kind::STOP, "bot", how)).await;
    }
    if let Some((press, text)) = late {
        answer_late(&inner, &press, said::fixed(text)).await;
    }
    for edit in edits {
        let _ = edit.await;
    }
}
