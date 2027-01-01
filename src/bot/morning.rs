//! The morning list (kureha#45): a new entry is told at once, and everything after that is a
//! reminder, so reminders go out batched. At each list time one DM lists what is pending and not
//! put off, ranked as `kureha order` ranks it; nothing pending sends nothing.
//!
//! The day's cap of non-urgent notices is held here and in the store, never by the model: a
//! morning list or a return of a put-off entry that would pass it is not queued and is a
//! `capped` event. New-entry DMs and health DMs are not counted.
//!
//! The list also names the reminders that were told and are not done (kureha#375). One that does goes
//! out past the cap too, since the person asked for it, and one of reminders alone is not counted.
//!
//! A list time of a day is a slot (`<date> <HH:MM>` in the person's zone), written to the
//! store when it is dealt with, so a restart does not send it twice.

use super::layout::reminders::{Reminder, from_row};
use super::notify::{AwaitedPart, Source, morning_message};
use super::outbox::{Notice, NoticeKind};
use super::{Bot, Discord, Model, awaited, later, needs_reply, remind};
use crate::Error;
use crate::store::{self, DayCap, MailLines, Morning};
use jiff::Timestamp;
use jiff::civil::Time;
use jiff::tz::TimeZone;
use rusqlite::Connection;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// The list times unless the setting says otherwise: 09:00.
pub fn default_list_times() -> Vec<Time> {
    vec![Time::constant(9, 0, 0, 0)]
}

/// The non-urgent notices allowed a day unless the setting says otherwise.
pub const DEFAULT_NON_URGENT_CAP: u32 = 3;

/// The longest the loop sleeps between two looks at the clock.
const MAX_WAIT: Duration = Duration::from_secs(60);

/// The local day `now` falls on in `zone`, with `limit` non-urgent notices allowed in it.
pub(super) fn day_cap(now: Timestamp, zone: &TimeZone, limit: u32) -> Result<DayCap, jiff::Error> {
    let date = zone.to_datetime(now).date();
    Ok(DayCap {
        from: zone.to_timestamp(date.at(0, 0, 0, 0))?,
        to: zone.to_timestamp(date.tomorrow()?.at(0, 0, 0, 0))?,
        limit,
    })
}

impl<D: Discord, M: Model> Bot<D, M> {
    /// Sets the times of day (in the person's zone) the morning list goes out at.
    pub fn set_list_times(&self, times: Vec<Time>) {
        *self.inner.list_times.lock().unwrap() = times;
    }

    /// Sets how many non-urgent notices (morning lists, returns of put-off entries) may be
    /// queued a day.
    pub fn set_non_urgent_cap(&self, cap: u32) {
        *self.inner.non_urgent_cap.lock().unwrap() = cap;
    }

    /// Sends the morning list at each list time, until the task is dropped. Each wake, while
    /// the gate is open, the latest list time of today that has passed is dealt with unless it
    /// was already; then it sleeps until the next list time, at most [`MAX_WAIT`]. A bot with
    /// no event log keeps no slots and sends none.
    pub async fn morning_loop<S: Source>(&self, source: Arc<S>) {
        let Some(events) = self.inner.events.clone() else {
            return;
        };
        // The morning lists handed to the outbox in this run: never handed twice. A new run
        // starts with none, and takes over those an earlier run left `queued`.
        let mut handed: HashSet<i64> = HashSet::new();
        loop {
            let now = self.inner.now();
            let zone = self.inner.zone();
            let times = self.inner.list_times.lock().unwrap().clone();
            let local = zone.to_datetime(now);
            let date = local.date();
            if self.inner.children.is_open()
                && let Some(t) = times.iter().filter(|t| **t <= local.time()).max()
            {
                let slot = format!("{date} {}", t.strftime("%H:%M"));
                // Its instant; a clock without that time today counts from now.
                let since = zone.to_timestamp(date.to_datetime(*t)).unwrap_or(now);
                self.deal_with_slot(&source, &events, (&slot, since), now, &zone)
                    .await;
            }
            if self.inner.children.is_open() {
                self.hand_lists(&events, &mut handed).await;
            }
            let mut wait = MAX_WAIT;
            if let Some(next) = times.iter().filter(|t| **t > local.time()).min()
                && let Ok(at) =
                    zone.to_timestamp(date.at(next.hour(), next.minute(), next.second(), 0))
            {
                let left = now.duration_until(at);
                if left.is_positive() {
                    wait = wait.min(left.unsigned_abs());
                }
            }
            tokio::time::sleep(wait).await;
        }
    }

    /// Lists what is pending and not put off for `slot`, whose time is `since`, once. A read that
    /// fails, or a DM that cannot be opened, leaves the slot unwritten, so the next wake tries again.
    async fn deal_with_slot<S: Source>(
        &self,
        source: &Arc<S>,
        events: &Arc<crate::store::EventLog>,
        (slot, since): (&str, Timestamp),
        now: Timestamp,
        zone: &TimeZone,
    ) {
        let ev = events.clone();
        let s = slot.to_string();
        match tokio::task::spawn_blocking(move || ev.slot_done(&s)).await {
            Ok(Ok(false)) => {}
            Ok(Ok(true)) => return,
            Ok(Err(e)) => return self.log_morning("read the list slot", &e.to_string()),
            Err(e) => return self.log_morning("read the list slot", &e.to_string()),
        }
        // kureha#205: read before the mail is, and compared when the list is written down.
        let forgets = match events.with_conn(crate::store::last_forget) {
            Ok(id) => id,
            Err(e) => return self.log_morning("read what was forgotten", &e.to_string()),
        };
        // The mail is read, and what is awaited worked out, whether or not makiba can be read.
        self.read_mail_for_list(events, now).await;
        // kureha#444: nor are the events left out for a record that failed.
        let today = match self.events_for_list(events, now, zone).await {
            Ok(today) => today,
            Err(e) => return self.log_morning("read the events", &e),
        };
        let settings = self.inner.awaited.lock().unwrap().clone();
        let days = settings.days;
        let window = self.inner.mail_read.lock().unwrap().window();
        let ev = events.clone();
        let mail = tokio::task::spawn_blocking(move || {
            ev.with_conn(|conn| {
                awaited::awaited_within(conn, 1, now, settings.days, &settings.self_addrs, window)
            })
        })
        .await;
        let list = match mail {
            Ok(list) => list.unwrap_or_else(|e| {
                self.log_morning("work out the awaited replies", &e.to_string());
                Vec::new()
            }),
            Err(e) => {
                self.log_morning("read the mail", &e.to_string());
                Vec::new()
            }
        };
        // kureha#139: the open needs-reply matters, after closing those the person answered.
        let self_addrs = self.inner.awaited.lock().unwrap().self_addrs.clone();
        let ev = events.clone();
        let unread_addrs = self_addrs.clone();
        let open = tokio::task::spawn_blocking(move || {
            ev.with_conn(|conn| {
                needs_reply::close_answered(conn, 1, &self_addrs, now)?;
                needs_reply::open_matters(conn, 1)
            })
        })
        .await;
        let replies = match open {
            Ok(Ok(replies)) => replies,
            Ok(Err(e)) => {
                self.log_morning("read the mail that needs a reply", &e.to_string());
                Vec::new()
            }
            Err(e) => {
                self.log_morning("read the mail that needs a reply", &e.to_string());
                Vec::new()
            }
        };
        // kureha#150: the mail that could not be read and so was not judged.
        let ev = events.clone();
        let unread = tokio::task::spawn_blocking(move || {
            ev.with_conn(|conn| needs_reply::undecodable_rows(conn, 1, &unread_addrs, now))
        })
        .await;
        let unread = match unread {
            Ok(Ok(unread)) => unread,
            Ok(Err(e)) => {
                self.log_morning("read the mail that could not be read", &e.to_string());
                Vec::new()
            }
            Err(e) => {
                self.log_morning("read the mail that could not be read", &e.to_string());
                Vec::new()
            }
        };
        // kureha#228: the mail not judged yet, when that is for want of a model call; not so in a run
        // with no model, whatever an earlier run of the day used up (kureha#335).
        let for_want_of_a_call = self.inner.children.no_model().is_none()
            && settings.mail_dir.is_some()
            && !self.inner.mail_calls_left();
        let unjudged = if for_want_of_a_call {
            let addrs = self.inner.awaited.lock().unwrap().self_addrs.clone();
            let ev = events.clone();
            let n = tokio::task::spawn_blocking(move || {
                ev.with_conn(|conn| needs_reply::unjudged(conn, 1, &addrs, now))
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()));
            n.unwrap_or_else(|e| {
                self.log_morning("count the mail not judged yet", &e);
                0
            })
        } else {
            0
        };
        // kureha#375: never left out for a read that failed; the next wake tries again.
        let (ev, z) = (events.clone(), zone.clone());
        let open = tokio::task::spawn_blocking(move || {
            ev.with_conn(|conn| remind::listed(conn, since, now, &z))
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
        let reminders = match open {
            Ok(open) => open,
            Err(e) => return self.log_morning("read the reminders", &e),
        };
        let part = AwaitedPart {
            reminders: &reminders,
            list: &list,
            days,
            zone,
            replies: &replies,
            unread: &unread,
            unjudged,
        };
        // Not connected is no failed read: the list is the mail's alone, and with nothing to list
        // the slot is dealt with (kureha#360).
        let view = if !self.has_makiba() {
            None
        } else {
            match self.read_screen(source).await {
                Ok(view) => Some(view),
                // The other sections are still listed (alone); with none, the slot stays open.
                Err(e) if !part.is_empty() || !today.events.is_empty() => {
                    self.log_morning("read makiba", &e.to_string());
                    None
                }
                Err(e) => return self.log_morning("read makiba", &e.to_string()),
            }
        };
        let mut left_out = HashSet::new();
        let mut marks = BTreeMap::new();
        if let Some(view) = &view {
            self.saw(view);
            let ev = events.clone();
            let known = tokio::task::spawn_blocking(move || {
                Ok::<_, Error>((ev.put_off_ids()?, ev.present_ids()?, ev.put_off_counts()?))
            })
            .await;
            let (put_off, present, counts) = match known {
                Ok(Ok(k)) => k,
                Ok(Err(e)) => return self.log_morning("read the put-off entries", &e.to_string()),
                Err(e) => return self.log_morning("read the put-off entries", &e.to_string()),
            };
            left_out = put_off;
            // An entry the announcer has not recorded yet is told at once as new, and is listed
            // from the next time on: the list's put-off buttons act on recorded observations
            // only.
            left_out.extend(
                view.entries
                    .iter()
                    .map(|e| e.id)
                    .filter(|id| !present.contains(id)),
            );
            marks = super::stalled::marks(view, &counts);
        }
        let listed = morning_message(view.as_ref(), &left_out, &marks, &part, &today, now);
        // The DM is opened before anything is written: when it cannot be, the slot stays open.
        if listed.is_some() && self.dm_channel().await.is_none() {
            return;
        }
        let cap = match day_cap(now, zone, *self.inner.non_urgent_cap.lock().unwrap()) {
            Ok(cap) => cap,
            Err(e) => return self.log_morning("compute the day", &e.to_string()),
        };
        let (body, ids, layout) = match listed {
            Some((body, ids, layout)) => (body, ids, layout.stored()),
            None => Default::default(),
        };
        let ev = events.clone();
        let s = slot.to_string();
        let mail = MailLines {
            awaited: list.len(),
            replies: replies.len(),
            unread: unread.len(),
            unjudged,
        };
        let (inner, z) = (self.inner.clone(), zone.clone());
        let queued = tokio::task::spawn_blocking(move || {
            let list = store::List {
                sources: &ids,
                mail,
                forgets: Some(forgets),
                body: &body,
                layout: layout.as_deref(),
                reminders: reminders.iter().map(|o| o.id).collect(),
                events: today.events.len(),
            };
            // Whether the same would be said of them now.
            let same =
                |conn: &Connection| Ok(remind::listed(conn, since, inner.now(), &z)? == reminders);
            ev.queue_list(&s, now, cap, &list, same)
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
        match queued {
            // The row is `queued`; `hand_lists` hands it to the sender.
            Ok(Morning::Queued { .. }) => {}
            Ok(Morning::Capped) => self
                .inner
                .log
                .line("the morning list is over the day's cap"),
            // The slot stays open: the next wake makes the list from what is left.
            Ok(Morning::Forgotten) => self.inner.log.line(
                "a mail or a reminder changed while the morning list was made; it is made again",
            ),
            Ok(Morning::Empty | Morning::Done) => {}
            Err(e) => self.log_morning("write the morning list", &e),
        }
    }

    /// Hands the queued morning lists not yet handed in this run to the outbox. Morning lists
    /// are sent by this loop alone, never by `resend_queued`, so none is sent twice.
    async fn hand_lists(&self, events: &Arc<crate::store::EventLog>, handed: &mut HashSet<i64>) {
        let ev = events.clone();
        let rows = match tokio::task::spawn_blocking(move || ev.queued_morning()).await {
            Ok(Ok(rows)) => rows,
            Ok(Err(e)) => return self.log_morning("read the queued lists", &e.to_string()),
            Err(e) => return self.log_morning("read the queued lists", &e.to_string()),
        };
        let rows: Vec<_> = rows
            .into_iter()
            .filter(|r| !handed.contains(&r.id))
            .collect();
        if rows.is_empty() {
            return;
        }
        let Some(channel) = self.dm_channel().await else {
            return;
        };
        for row in rows {
            let notice = Notice {
                kind: NoticeKind::MorningList,
                id: Some(row.id),
                reference: row.reference,
            };
            // A list of awaited replies alone names no entry, so it has no put-off buttons.
            let id = row.id;
            let has_entries = events
                .with_conn(|c| crate::store::notice_has_entries(c, id))
                .unwrap_or(true);
            let msg = if has_entries {
                later::with_buttons(row.body, row.id)
            } else {
                super::Outgoing::composed(row.body)
            };
            let which = Reminder::List {
                makiba: self.has_makiba(),
            };
            let msg = from_row(msg, row.layout.as_deref(), which);
            // A gate closed since the check refuses it; the row is dropped.
            if !self.enqueue_or_drop(channel, msg, notice).await {
                return;
            }
            handed.insert(row.id);
        }
    }

    fn log_morning(&self, what: &str, why: &str) {
        self.inner
            .log
            .line(&format!("morning list: could not {what}: {why}"));
    }
}
