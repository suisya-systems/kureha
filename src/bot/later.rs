//! "Not yet" (kureha#44): the two buttons on a pending DM put the entries that DM announced off,
//! to an hour from now or to 9:00 the next day in the person's time zone. A press writes one
//! `promise` row per entry (decision D4: a promise is a row with a review time) and is answered
//! within Discord's 3 seconds, also while the gate is closed; the same interaction twice is one
//! row. The promise loop wakes at the earliest review time, read from the table at every wake,
//! so a restart rebuilds it; at the time, an entry still pending comes back as a DM of its own,
//! with the same two buttons, and with those that answer it as a new one has (kureha#9).

use super::layout::Layout;
use super::layout::reminders::{Reminder, from_row};
use super::outbox::{Notice, NoticeKind};
use super::text::{Text, returned_text};
use super::{Bot, Button, Discord, Inner, InteractionRef, Model, Outgoing};
use crate::store::{NoticeBody, PutOff};
use crate::{Error, order};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use std::cell::LazyCell;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

/// Where the bot reads the wall time: the press and the promise loop take "now" from here.
pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> Timestamp;
}

/// The system's clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

/// The longest the promise loop sleeps between two reads of the table, so that a host's suspend
/// makes a return late by no more.
const MAX_WAIT: Duration = Duration::from_secs(60);

/// The prefix of a put-off button's custom id: `kureha:later:<when>:<notice id>`.
const PREFIX: &str = "kureha:later:";

/// When a put-off press brings its entries back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum When {
    /// An hour from the press.
    Hour,
    /// 9:00 on the day after the press, in the person's time zone.
    Morning,
}

impl When {
    fn key(self) -> &'static str {
        match self {
            When::Hour => "1h",
            When::Morning => "9am",
        }
    }

    /// The absolute time the entries come back, for a press at `now`.
    fn review_at(self, now: Timestamp, zone: &TimeZone) -> Result<Timestamp, jiff::Error> {
        match self {
            When::Hour => now.checked_add(SignedDuration::from_hours(1)),
            When::Morning => {
                let tomorrow = zone.to_datetime(now).date().tomorrow()?;
                // A 9:00 that a daylight-saving change skips or repeats is taken as jiff's
                // "compatible" reading.
                zone.to_timestamp(tomorrow.at(9, 0, 0, 0))
            }
        }
    }
}

/// The two put-off buttons of notice `notice`.
pub(super) fn buttons(notice: i64) -> Vec<Button> {
    [
        (When::Hour, Text::LaterHourLabel),
        (When::Morning, Text::LaterMorningLabel),
    ]
    .into_iter()
    .map(|(when, label)| Button {
        custom_id: format!("{PREFIX}{}:{notice}", when.key()),
        label: label.render(),
    })
    .collect()
}

/// A notice's text with its put-off buttons.
pub(super) fn with_buttons(text: String, notice: i64) -> Outgoing {
    Outgoing {
        text,
        buttons: buttons(notice),
    }
}

/// The press a custom id names, if it is a put-off button's.
pub(super) fn parse(custom_id: &str) -> Option<(When, i64)> {
    let (when, notice) = custom_id.strip_prefix(PREFIX)?.split_once(':')?;
    let when = match when {
        "1h" => When::Hour,
        "9am" => When::Morning,
        _ => return None,
    };
    Some((when, notice.parse().ok()?))
}

/// `t` as the person reads it: month, day and time in their zone.
pub(super) fn local(t: Timestamp, zone: &TimeZone) -> String {
    zone.to_datetime(t).strftime("%-m月%-d日 %H:%M").to_string()
}

/// One put-off press: acknowledged at once, written down off the runtime, then answered. No
/// outbox and no gate: a closed gate does not stop the person from putting an entry off.
pub(super) async fn run<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    interaction: InteractionRef,
    when: When,
    notice: i64,
) {
    if let Err(e) = inner.discord.defer(&interaction).await {
        inner.log.line(&format!("defer failed: {e}"));
    }
    let reply = put_off(&inner, interaction.id, when, notice).await;
    if let Err(e) = inner
        .discord
        .followup(&interaction, Outgoing::fixed(reply))
        .await
    {
        inner.log.line(&format!("put-off reply failed: {e}"));
    }
    inner.promise_wake.notify_one();
}

async fn put_off<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    interaction: u64,
    when: When,
    notice: i64,
) -> Text {
    let Some(events) = inner.events.clone() else {
        inner
            .log
            .line("a put-off press, but this bot keeps no database to remember it in");
        return Text::LaterFailed;
    };
    let now = inner.now();
    let zone = inner.zone();
    let review_at = match when.review_at(now, &zone) {
        Ok(t) => t,
        Err(e) => {
            inner
                .log
                .line(&format!("could not compute the put-off time: {e}"));
            return Text::LaterFailed;
        }
    };
    let written = tokio::task::spawn_blocking(move || {
        events.put_off(notice, interaction, review_at, "person", now)
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r.map_err(|e| e.to_string()));
    match written {
        Ok(PutOff::Made { n, review_at }) => Text::LaterMade {
            n,
            at: local(review_at, &zone),
        },
        Ok(PutOff::Gone) => Text::LaterGone,
        Ok(PutOff::Away) => Text::LaterAway,
        Err(e) => {
            inner
                .log
                .line(&format!("could not write the put-off down: {e}"));
            Text::LaterFailed
        }
    }
}

impl<D: Discord, M: Model> Bot<D, M> {
    /// Sets where the bot reads the wall time (default the system's clock).
    pub fn set_clock(&self, clock: Arc<dyn Clock>) {
        *self.inner.outbox.clock.lock().unwrap() = clock.clone();
        *self.inner.clock.lock().unwrap() = clock;
    }

    /// Sets the person's time zone, in which "tomorrow 9:00" is read (default the system's).
    pub fn set_time_zone(&self, zone: TimeZone) {
        *self.inner.zone.lock().unwrap() = zone;
    }

    /// Returns put-off entries at their time, until the task is dropped. Each wake, while the
    /// gate is open, it fires the due promises and hands every queued return notice it has not
    /// handed in this run to the outbox; then it sleeps until the earliest review time, at most
    /// [`MAX_WAIT`], or until a press or a resume wakes it. A bot without an event log keeps no
    /// promise and returns at once. What the person asked in words to be told of has its step here
    /// too ([`Bot::remind`], kureha#359).
    pub async fn promise_loop(&self) {
        let Some(events) = self.inner.events.clone() else {
            return;
        };
        // The return notices handed to the outbox in this run: never handed twice. A new run
        // starts with none, and takes over those an earlier run left `queued`.
        let mut handed: HashSet<i64> = HashSet::new();
        let mut wakes = super::remind::Wakes::default();
        loop {
            // What the person asked to be told of: a step of its own, whatever fails in the other.
            let reminder = self.remind(&mut wakes).await;
            let now = self.inner.now();
            let mut unhanded = false;
            if self.inner.children.is_open() {
                let ev = events.clone();
                let limit = *self.inner.non_urgent_cap.lock().unwrap();
                // Without the day's bounds the cap cannot be held: nothing is returned now, and
                // the due promises stay `waiting`.
                match super::morning::day_cap(now, &self.inner.zone(), limit) {
                    Ok(cap) => {
                        let view = self.inner.last_view.lock().unwrap().clone();
                        // Of the same read as the words.
                        let offers = view.as_ref().map(|v| self.offers(v)).unwrap_or_default();
                        let explains = view.as_ref().map(|v| self.explains(v));
                        let explains = explains.unwrap_or_default();
                        let fired = tokio::task::spawn_blocking(move || {
                            // Worked out once, and only when an entry is due.
                            let held = LazyCell::new(|| view.as_ref().map(order::items));
                            ev.return_due(now, Some(cap), |o, open| {
                                let mut layout = Layout::returned(o, held.as_deref(), now);
                                // One already answered by a button gets none again.
                                let cards = match open {
                                    true => layout.offer_all(&offers, &explains),
                                    false => Vec::new(),
                                };
                                NoticeBody {
                                    text: returned_text(o),
                                    layout: layout.stored(),
                                    cards,
                                }
                            })
                        })
                        .await;
                        if let Some(e) = blocking_error(fired) {
                            self.inner
                                .log
                                .line(&format!("could not return the due entries: {e}"));
                        }
                    }
                    Err(e) => self
                        .inner
                        .log
                        .line(&format!("could not compute the day's bounds: {e}")),
                }
                unhanded = self.hand_returns(&events, &mut handed).await;
            }
            let ev = events.clone();
            let next = match tokio::task::spawn_blocking(move || ev.next_review()).await {
                Ok(Ok(next)) => next,
                Ok(Err(e)) => {
                    self.inner
                        .log
                        .line(&format!("could not read the promises: {e}"));
                    None
                }
                Err(e) => {
                    self.inner
                        .log
                        .line(&format!("could not read the promises: {e}"));
                    None
                }
            };
            let next = next.filter(|_| !unhanded);
            let mut wait = MAX_WAIT;
            if self.inner.children.is_open()
                && let Some(next) = [next, reminder].into_iter().flatten().min()
            {
                let left = now.duration_until(next);
                wait = if left.is_positive() {
                    wait.min(left.unsigned_abs())
                } else {
                    // Came due since `now`: read again soon, never in a busy loop.
                    Duration::from_secs(1)
                };
            }
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.inner.promise_wake.notified() => {}
            }
        }
    }

    /// Hands the queued return notices not yet handed in this run to the outbox. Returns whether
    /// any is left unhanded (the DM could not be opened, or the gate refused it).
    async fn hand_returns(
        &self,
        events: &Arc<crate::store::EventLog>,
        handed: &mut HashSet<i64>,
    ) -> bool {
        let ev = events.clone();
        let rows = match tokio::task::spawn_blocking(move || ev.queued_returns()).await {
            Ok(Ok(rows)) => rows,
            Ok(Err(e)) => {
                self.inner
                    .log
                    .line(&format!("could not read the return notices: {e}"));
                return false;
            }
            Err(e) => {
                self.inner
                    .log
                    .line(&format!("could not read the return notices: {e}"));
                return false;
            }
        };
        let rows: Vec<_> = rows
            .into_iter()
            .filter(|r| !handed.contains(&r.id))
            .collect();
        if rows.is_empty() {
            return false;
        }
        let Some(channel) = self.dm_channel().await else {
            return true;
        };
        for row in rows {
            let notice = Notice {
                kind: NoticeKind::Return,
                id: Some(row.id),
                reference: row.reference,
            };
            let plain = with_buttons(row.body, row.id);
            // Whether its answer buttons go with it is asked at the send.
            let msg = from_row(plain, row.layout.as_deref(), Reminder::Return);
            if !self.enqueue_or_drop(channel, msg, notice).await {
                return true;
            }
            handed.insert(row.id);
        }
        false
    }
}

/// The error of a blocking store call, if it failed.
fn blocking_error<T>(r: Result<Result<T, Error>, tokio::task::JoinError>) -> Option<String> {
    match r {
        Ok(Ok(_)) => None,
        Ok(Err(e)) => Some(e.to_string()),
        Err(e) => Some(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::tz;

    #[test]
    fn a_button_id_reads_back_and_others_do_not() {
        for b in buttons(42) {
            assert!(parse(&b.custom_id).is_some_and(|(_, n)| n == 42), "{b:?}");
        }
        assert_eq!(parse("kureha:stop"), None);
        assert_eq!(parse("kureha:later:2h:1"), None);
        assert_eq!(parse("kureha:later:1h:x"), None);
    }

    #[test]
    fn tomorrow_nine_is_read_in_the_persons_zone() {
        let zone = TimeZone::fixed(tz::offset(9));
        // 00:30 on the 19th there is still the 19th: tomorrow is the 20th.
        let now: Timestamp = "2026-12-18T15:30:00Z".parse().unwrap();
        assert_eq!(
            When::Morning.review_at(now, &zone).unwrap(),
            "2026-12-20T00:00:00Z".parse::<Timestamp>().unwrap()
        );
        assert_eq!(
            When::Hour.review_at(now, &zone).unwrap(),
            "2026-12-18T16:30:00Z".parse::<Timestamp>().unwrap()
        );
        assert_eq!(
            local("2026-12-20T00:00:00Z".parse().unwrap(), &zone),
            "12月20日 09:00"
        );
    }
}
