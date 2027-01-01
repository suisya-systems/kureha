//! Tells the person of a look-up's end (kureha#320, `docs/outside-job.md`, section 6): the page that the
//! outside program wrote, below a frame of kureha's own, or that there is none and why.
//!
//! It writes no table. Which jobs are still to be told, and that one was, is for `job.rs`. Its rules:
//!
//! - **What is to be told stands in the record alone.** Nothing of it is queued: the loop of the cards
//!   ([`Bot::look_up_loop`], so there is one sender) looks for it each time. A page that arrived before
//!   a stop is therefore told after the resume, unlike what work that asked kureha's own model had
//!   ready.
//! - **Every new message goes through [`Bot::hand_in`]**, which looks at the row, at the gate and at the
//!   stops immediately before. A stop between two parts ends the telling, and after the resume the whole
//!   comes again, from the frame on.
//! - **The person's `中止` ends a telling at the next message** (kureha#322): that look at the row is by
//!   [`super::job`]'s one condition, which knows both marks. What is on its way may still come. The card
//!   has the button before the first message goes out, where Discord takes the card; while the record
//!   does not read or take what the card needs, the page waits.
//! - What Discord took is known to this run alone, so after a restart the whole comes again too. A part
//!   can come twice; none is lost.
//!
//! The page is text from outside. It goes to Discord as plain text and nowhere else: into no event, log
//! line, `utterance` or prompt, and nothing here reads what it says.

use super::card::{Made, Waits, put};
use super::job::{Ending, Jobs, Stage};
use super::layout::LaidError;
use super::layout::look_up as drawn;
use super::{Bot, Discord, Model, Outgoing};
use crate::Error;
use std::collections::HashMap;
use std::sync::Arc;

/// What this run knows of the ends that are being told.
#[derive(Default)]
pub(super) struct Tellings {
    begun: HashMap<i64, Begun>,
    waits: Waits,
    /// The job of which a message was handed to Discord last, unless a new card was since.
    last: Option<i64>,
}

impl Tellings {
    /// A new card is on its way: a part of a page would stand below it.
    pub(super) fn new_card(&mut self) {
        self.last = None;
    }
}

/// How far the telling of one end came.
struct Begun {
    /// How many stops had been asked for as it began.
    stops: u64,
    /// How many of its messages Discord took: the frame, then the parts of the page.
    taken: usize,
    /// All of them. Only `told_at` is still to be written.
    whole: bool,
}

/// What became of one message.
enum Handed {
    Taken,
    /// It was not sent: the row is no longer to be told, or a stop came.
    Held,
}

/// Runs `f`, a look at or a write to the jobs, off the runtime.
async fn aside<T: Send + 'static>(
    jobs: &Arc<Jobs>,
    f: impl FnOnce(&Jobs) -> Result<T, Error> + Send + 'static,
) -> Result<T, String> {
    let jobs = jobs.clone();
    tokio::task::spawn_blocking(move || f(&jobs))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

impl<D: Discord, M: Model> Bot<D, M> {
    /// Tells each end that is still to be told, as far as it goes now.
    pub(super) async fn tell_ends(&self, jobs: &Arc<Jobs>, tellings: &mut Tellings) {
        let log = &self.inner.log;
        let due = match aside(jobs, |jobs| jobs.to_tell()).await {
            Ok(due) => due,
            Err(e) => return log.line(&format!("the look-ups' ends could not be read: {e}")),
        };
        tellings.begun.retain(|id, _| due.contains(id));
        tellings.waits.keep(&due);
        for id in due {
            // The same words for each fault: one that lasts is tried again ever later.
            match self.tell_end(jobs, id, tellings).await {
                Ok(()) => {}
                Err(e) => {
                    log.line(&format!("look-up {id}: its end is not told yet: {e}"));
                    tellings.waits.failed(id, "");
                }
            }
        }
    }

    async fn tell_end(
        &self,
        jobs: &Arc<Jobs>,
        id: i64,
        tellings: &mut Tellings,
    ) -> Result<(), String> {
        let inner = &self.inner;
        // Read before the gate is, so a stop from here on is seen at each message.
        let stops = inner.stops.asked();
        if let Some(begun) = tellings.begun.get(&id)
            && !begun.whole
            && begun.stops != stops
        {
            tellings.begun.remove(&id);
            tellings.waits.done(id);
        }
        if tellings.waits.waits(id, "") {
            return Ok(());
        }
        let whole = tellings.begun.get(&id).is_some_and(|b| b.whole);
        if !whole {
            if !inner.may_send() {
                return Ok(());
            }
            let Some(end) = aside(jobs, move |jobs| jobs.ending(id)).await? else {
                return Ok(());
            };
            // The button that holds the page back comes before the page, which waits while the record
            // keeps the card from it. A press from here on is seen at each message.
            let first = tellings.begun.get(&id).is_none_or(|b| b.taken == 0);
            if first && end.stage == Stage::Done {
                self.button_first(jobs, id, tellings).await?;
            }
            if !self.tell_parts(jobs, &end, stops, tellings).await? {
                return Ok(());
            }
        }
        aside(jobs, move |jobs| jobs.told(id)).await?;
        tellings.begun.remove(&id);
        tellings.waits.done(id);
        Ok(())
    }

    /// Sends what Discord does not have yet of `end`; whether it has all of it now.
    async fn tell_parts(
        &self,
        jobs: &Arc<Jobs>,
        end: &Ending,
        stops: u64,
        tellings: &mut Tellings,
    ) -> Result<bool, String> {
        let id = end.id;
        let (parts, cut) = drawn::page_parts(end.page.as_deref().unwrap_or_default());
        // Below another job's message a part would seem to be of that job's page.
        let between = tellings.last != Some(id);
        let begun = tellings.begun.entry(id).or_insert(Begun {
            stops,
            taken: 0,
            whole: false,
        });
        if between {
            begun.taken = 0;
        }
        tellings.last = Some(id);
        if begun.taken == 0 {
            let currency = end.currency.clone();
            // The page comes also beside a row of the month that does not read.
            let used = aside(jobs, move |jobs| jobs.used(&currency)).await.ok();
            let frame = drawn::ended(end, (parts.len(), cut), used, jobs.settings());
            let plain = frame.plain.clone();
            let handed = match self.hand_in(jobs, end, stops, Made::Laid(frame)).await {
                Err(LaidError::Refused(e)) => {
                    let line = format!("look-up {id}: the frame of its end goes plain: {e}");
                    self.inner.log.line(&line);
                    self.hand_in(jobs, end, stops, Made::Plain(plain)).await
                }
                handed => handed,
            };
            match handed.map_err(|e| e.to_string())? {
                Handed::Taken => begun.taken = 1,
                Handed::Held => return Ok(false),
            }
        }
        for part in parts.into_iter().skip(begun.taken - 1) {
            let made = Made::Plain(Outgoing::model_answer(part));
            let handed = self.hand_in(jobs, end, stops, made).await;
            match handed.map_err(|e| e.to_string())? {
                Handed::Taken => begun.taken += 1,
                Handed::Held => return Ok(false),
            }
        }
        begun.whole = true;
        Ok(true)
    }

    /// Hands one new message of `end` to Discord, unless the end is no longer to be told, the gate is
    /// closed or a stop came since the telling began. The only way for such a message.
    async fn hand_in(
        &self,
        jobs: &Arc<Jobs>,
        end: &Ending,
        stops: u64,
        made: Made,
    ) -> Result<Handed, LaidError> {
        let (inner, id) = (&self.inner, end.id);
        let due = aside(jobs, move |jobs| Ok(jobs.ending(id)?.is_some())).await;
        // Nothing waits between this look at the gate and the call.
        if !due.map_err(LaidError::Failed)? || !inner.may_send() || inner.stops.asked() != stops {
            return Ok(Handed::Held);
        }
        put(inner, end.channel, None, made).await?;
        Ok(Handed::Taken)
    }
}
