//! The first job (kureha#13): when makiba has a new pending entry, DM the person the ordered
//! pending list, once per new observation.
//!
//! The message goes to the person's DM only, carries no button, and says that answers stay
//! `makiba answer` in the person's own shell. kureha only reads makiba's screen; nothing is
//! answered or approved from here.

use super::text::{Text, pending_line, with_why};
use super::{Bot, Discord, Model, ModelError, Outgoing, why};
use crate::{Error, order, screen, store};
use jiff::Timestamp;
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet};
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
    message_with(view, new, &BTreeMap::new())
}

/// As [`message`], with the model's checked "why now" under the entry whose makiba id it is
/// keyed by.
pub fn message_with(view: &screen::View, new: usize, why: &BTreeMap<i64, String>) -> Outgoing {
    let ranked = order::ranked(&order::items(view));
    // With nothing to order by, the list is in arrival order, and the heading says so.
    let ordered = ranked
        .iter()
        .any(|i| i.affects.is_some() || i.alone.is_some());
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
        let mut line = pending_line(n + 1, item);
        if let Some(why) = why.get(&item.pending.id) {
            line = with_why(line, why);
        }
        line.push('\n');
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
            let why = self.why_now(source, &view).await;
            // The queued event is written before the notice is published to the sender; when it
            // cannot be written the notice is not queued and the record is taken back as well.
            let queued = self.inner.outbox.enqueue_notice(
                channel,
                message_with(&view, new, &why),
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

    /// The model's checked "why now" per entry, from one model call. Empty when the call fails,
    /// the gate is closed, the limit passes, the answer does not read through the schema, or the
    /// source cannot be read again to see which entries are still current.
    async fn why_now<S: Source>(
        &self,
        source: &Arc<S>,
        view: &screen::View,
    ) -> BTreeMap<i64, String> {
        let Some(handed) = why::handed(view) else {
            return BTreeMap::new();
        };
        // The deadline ends the model's child too, not only this wait.
        let ask = self
            .inner
            .ask_model("why_now", handed.prompt.clone(), Some(why::LIMIT));
        let answer = match ask.await {
            Ok(answer) => answer,
            Err(ModelError::Failed(reason)) => {
                self.inner
                    .log
                    .line(&format!("why now: model failed: {reason}"));
                return BTreeMap::new();
            }
            // Past the day's cap the "why now" is left out without a word to the person.
            Err(ModelError::GateClosed | ModelError::Stopped | ModelError::CapReached(_)) => {
                return BTreeMap::new();
            }
            Err(ModelError::TimedOut) => {
                self.inner.log.line("why now: the model passed its limit");
                return BTreeMap::new();
            }
        };
        // Which entries are current is read again now: the model took time.
        let src = source.clone();
        // The read is bounded too: a stalled one must not hold the DM back.
        let read = tokio::time::timeout(
            why::REREAD_LIMIT,
            tokio::task::spawn_blocking(move || src.read()),
        )
        .await;
        let current: Option<BTreeSet<i64>> = read
            .ok()
            .and_then(Result::ok)
            .and_then(Result::ok)
            .and_then(|text| screen::read(&text).ok())
            .map(|v| handed.current(&v));
        match current {
            Some(current) => why::shown(&answer, &handed.ids, &current),
            None => BTreeMap::new(),
        }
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
