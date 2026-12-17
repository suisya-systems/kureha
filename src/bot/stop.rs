//! Stop: no model call, and no lock held while a model runs. It closes the gate, kills every
//! model process group, cancels every waiting send and aborts the work in flight, then replies
//! directly, past the closed gate.

use super::{Discord, Inner, InteractionRef, Model, Outgoing};
use std::sync::Arc;

pub(super) enum Origin {
    Channel(u64),
    Interaction(InteractionRef),
}

pub(super) async fn run<D: Discord, M: Model>(inner: Arc<Inner<D, M>>, origin: Origin) {
    // A button press is acknowledged before any wait, inside Discord's 3 seconds.
    if let Origin::Interaction(i) = &origin
        && let Err(e) = inner.discord.defer(i).await
    {
        inner.log.line(&format!("defer failed: {e}"));
    }

    let stopped = inner.children.stop_all(inner.config.stop_limit).await;
    let cancelled = inner.outbox.cancel_all();
    for work in inner.work.lock().unwrap().drain(..) {
        work.abort();
    }

    // The aborted work cannot edit its note: no note keeps a stop button for work that is gone.
    for (channel, id) in inner.outbox.end_all_notes("Stopped.") {
        super::edit_ended(&inner, channel, id, "Stopped.").await;
    }

    let text = if !stopped.was_open && stopped.asked == 0 && cancelled == 0 {
        "Already stopped.".to_string()
    } else {
        let mut text = format!(
            "Stopped. Gate closed; {cancelled} waiting sends cancelled; {} model processes asked to stop.",
            stopped.asked
        );
        if stopped.left > 0 {
            text.push_str(&format!(" {} did not confirm in time.", stopped.left));
        }
        text.push_str(" Restart kureha to open the gate again.");
        text
    };
    let msg = Outgoing::text(text);
    let sent = match &origin {
        Origin::Channel(channel) => inner.discord.send(*channel, msg).await,
        Origin::Interaction(i) => inner.discord.followup(i, msg).await,
    };
    if let Err(e) = sent {
        inner.log.line(&format!("stop reply failed: {e}"));
    }
}
