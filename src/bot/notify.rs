//! The first job (kureha#13): when makiba has a new pending entry, DM the person the ordered
//! pending list, once per new observation.
//!
//! The message goes to the person's DM only, carries no button, and says that answers stay
//! `makiba answer` in the person's own shell. kureha only reads makiba's screen; nothing is
//! answered or approved from here.

use super::text::{Text, pending_line};
use super::{Bot, Discord, Model, Outgoing};
use crate::{Error, order, screen, store};
use jiff::Timestamp;
use rusqlite::Connection;
use std::sync::Arc;

/// Where the bot reads makiba's pending entries: the text of one `makiba screen model` output.
pub trait Source: Send + Sync + 'static {
    fn read(&self) -> Result<String, Error>;
}

/// The real source: runs `makiba screen model`.
pub struct MakibaSource;

impl Source for MakibaSource {
    fn read(&self) -> Result<String, Error> {
        screen::read_from_makiba()
    }
}

/// Discord refuses message content over this many characters.
const LIMIT: usize = 2000;

/// The one message announcing `new` new observations: the ranked list with what each entry
/// unblocks, cut to fit one Discord message. Every fixed part comes from the text table.
pub fn message(view: &screen::View, new: usize) -> Outgoing {
    let ranked = order::ranked(&order::items(view));
    // With nothing to order by, the list is in arrival order, and the heading says so.
    let ordered = ranked
        .iter()
        .any(|i| i.pending.deadline.is_some() || i.affects.is_some() || i.alone.is_some());
    // The list holds every current entry, so the heading counts those as well as the new ones.
    let total = ranked.len();
    let head = if ordered {
        Text::PendingHeadCounted { new, total }
    } else {
        Text::PendingHeadCountedUnordered { new, total }
    };
    let head = format!("{}\n", head.render());
    let foot = format!("\n{}", Text::PendingFooter.render());
    let mut text = head;
    for (n, item) in ranked.iter().enumerate() {
        let line = format!("{}\n", pending_line(n + 1, item));
        let more = format!("{}\n", Text::PendingMore { n: total - n }.render());
        let used = text.chars().count() + foot.chars().count();
        if used + line.chars().count() + more.chars().count() > LIMIT {
            text.push_str(&more);
            break;
        }
        text.push_str(&line);
    }
    text.push_str(&foot);
    Outgoing::composed(text)
}

impl<D: Discord, M: Model> Bot<D, M> {
    /// Reads the source once, records the observations, and when any is new queues one DM to the
    /// person with the ordered list. Returns how many observations were new. Nothing is read or
    /// recorded while the gate is closed.
    pub async fn announce_pending<S: Source>(
        &self,
        source: &Arc<S>,
        conn: &mut Connection,
    ) -> Result<usize, Error> {
        if !self.inner.children.is_open() {
            return Ok(0);
        }
        let src = source.clone();
        let text = tokio::task::spawn_blocking(move || src.read())
            .await
            .map_err(|e| Error::Command(e.to_string()))??;
        let view = screen::read(&text)?;
        // The DM is opened before anything is recorded: when it cannot be opened nothing is
        // recorded, so the next read still sees the entries as new.
        let known = *self.inner.dm.lock().unwrap();
        let channel = match known {
            Some(c) => c,
            None => match self.inner.discord.open_dm(self.inner.config.person).await {
                Ok(c) => {
                    *self.inner.dm.lock().unwrap() = Some(c);
                    c
                }
                Err(e) => {
                    self.inner.log.line(&format!("could not open the DM: {e}"));
                    return Ok(0);
                }
            },
        };
        // Stop may have closed the gate while the read was running: record nothing then.
        if !self.inner.children.is_open() {
            return Ok(0);
        }
        let at = Timestamp::now();
        let new = store::record(conn, &view.entries, at)?;
        // The gate can still close between the check above and here; the queue refuses then, and
        // the record is taken back so that the entries are announced if kureha runs again.
        if new > 0 {
            // The queued event is written before the notice is published to the sender; when it
            // cannot be written the notice is not queued and the record is taken back as well.
            let queued = self.inner.outbox.enqueue_notice(
                channel,
                message(&view, new),
                store::notice_ref(at),
                || {
                    store::append(
                        conn,
                        Timestamp::now(),
                        store::kind::NOTICE_QUEUED,
                        &store::notice_ref(at),
                        &format!("{new} new observation(s), to channel {channel}"),
                    )
                },
            );
            match queued {
                Ok(true) => {}
                Ok(false) => {
                    store::forget_at(conn, at)?;
                    return Ok(0);
                }
                Err(e) => {
                    store::forget_at(conn, at)?;
                    return Err(e);
                }
            }
        }
        Ok(new)
    }

    /// Announces new pending entries every `every`, until the task is dropped.
    pub async fn announce_loop<S: Source>(
        &self,
        source: Arc<S>,
        mut conn: Connection,
        every: std::time::Duration,
    ) {
        loop {
            if let Err(e) = self.announce_pending(&source, &mut conn).await {
                self.inner.log.line(&format!("pending read failed: {e}"));
            }
            tokio::time::sleep(every).await;
        }
    }
}
