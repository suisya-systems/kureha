//! Stop: no model call, and no lock held while a model runs. It closes the gate, kills every
//! model process group, cancels every waiting send and aborts the work in flight, then replies
//! directly, past the closed gate.

use super::text::{Text, stop_reply};
use super::{Discord, Inner, InteractionRef, Model, Outgoing};
use crate::store::kind;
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
    let (cancelled, notices) = inner.outbox.cancel_all_notices();
    for work in inner.work.lock().unwrap().drain(..) {
        work.abort();
    }

    // The cancelled notices are marked `dropped` before the reply says they were cancelled, so
    // that a restart does not send them. When that cannot be written they stay `queued`, and
    // the person is told after the reply that they may be sent after a restart.
    let mut unsaved = 0;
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

    // The aborted work cannot edit its note: no note keeps a stop button for work that is gone.
    for (channel, id) in inner.outbox.end_all_notes(Text::NoteStopped) {
        super::edit_ended(&inner, channel, id, Text::NoteStopped).await;
    }

    let msg = Outgoing::fixed(stop_reply(&stopped, cancelled));
    let sent = match &origin {
        Origin::Channel(channel) => inner.discord.send(*channel, msg).await,
        Origin::Interaction(i) => inner.discord.followup(i, msg).await,
    };
    if let Err(e) = sent {
        inner.log.line(&format!("stop reply failed: {e}"));
    }
    if unsaved > 0 {
        let msg = Outgoing::fixed(Text::StopDropUnsaved { n: unsaved });
        let sent = match &origin {
            Origin::Channel(channel) => inner.discord.send(*channel, msg).await,
            Origin::Interaction(i) => inner.discord.followup(i, msg).await,
        };
        if let Err(e) = sent {
            inner.log.line(&format!("stop reply failed: {e}"));
        }
    }

    // Written last and off the async runtime, so a slow or contended log delays neither the
    // stop nor its reply.
    if let Some(events) = inner.events.clone() {
        let how = match &origin {
            Origin::Channel(_) => "stop word",
            Origin::Interaction(_) => "stop button",
        };
        let _ = tokio::task::spawn_blocking(move || events.record(kind::STOP, "bot", how)).await;
    }
}
