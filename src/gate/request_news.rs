//! What becomes of a request once it was handed over (kureha#381): the receiver's list moves its row
//! forward, each end brings one DM, and a hand-over whose end is not known can be repeated by a press.
//!
//! Nothing here names a receiver. Who reads its screen gives a [`Listed`], with the words of the DMs; a
//! row moves only through `request.rs`, which alone writes the table.
//!
//! - **The reads are taken in the order they began** ([`News::number`]), and a step only goes forward. One
//!   that began before the kept one is dropped whole. Rows and kept list change in one hold of the record.
//! - **An answer is in memory alone**: in no column, event, log line or prompt, and no type that holds it
//!   can be printed. Each read brings it again; after a restart its DM waits for the first.
//! - **A repeat is the person's press, never kureha's**: the same bytes under the same key, for a receiver
//!   that says it takes these once ([`super::request::Receiver::takes_once`]). Its button belongs to one end that is not
//!   known, so of two presses one starts. A press is held to the stops counted as it arrived, compared
//!   under `gate_op` in the same hold as the write and the start, and counts toward the day's number.

use super::answer::{self, StopCount};
use super::card::{begin, blocking, in_time};
use super::layout::LaidError;
use super::layout::request::{self as drawn, Told};
use super::request::{
    self, LONGEST, NotStarted, Outcome, PressEnd as End, Requests, Row, State, Step, go, held_at,
    ids, in_run, of_same_request, row, settle, started_today,
};
use super::text::laid;
use super::{Bot, Button, Discord, Inner, Model};
use crate::Error;
use crate::store::{EventLog, parse_time};
use jiff::Timestamp;
use rusqlite::Connection;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

pub(super) const AGAIN_PREFIX: &str = "kureha:request:again:";

/// Which requests get a DM of the state they are in, in SQL.
pub(super) const TOLD_OF: &str =
    "(state = 'unknown' OR (state = 'held' AND why IN ('late', 'ended')))";

// ---- the receiver's list

/// One good read of the receiver's list, in kureha's own types.
pub(crate) struct Listed {
    /// The receiver's name, as its requests have it.
    pub(crate) who: &'static str,
    /// What it says of each request, by key.
    pub(crate) seen: HashMap<String, Seen>,
    /// Every row's key was read: one that is not in `seen` is not in the list.
    pub(crate) whole: bool,
    /// What the DM says of a request that waited that many minutes and longer.
    pub(crate) late: fn(u64) -> String,
    /// What it says of an answer that left the list before it could be told.
    pub(crate) gone: &'static str,
}

pub(crate) enum Seen {
    /// Not handed on yet; since when the receiver has it, where that was read.
    Waiting(Option<Timestamp>),
    Taken,
    Ended(Answer),
    /// The row did not read: it is neither there nor gone.
    Unread,
}

/// What a request came to. The named things and the reason are words from outside.
#[derive(Clone)]
pub(crate) enum Answer {
    Named {
        head: &'static str,
        named: Vec<Named>,
        /// What stands for that many more.
        more: fn(usize) -> String,
        foot: &'static str,
    },
    Reason {
        head: &'static str,
        reason: Option<String>,
        /// What is said of a reason that was cut.
        cut: &'static str,
        /// What is said when none is stated.
        none: &'static str,
    },
}

#[derive(Clone)]
pub(crate) struct Named {
    pub(crate) name: String,
    /// Its address, made by kureha from a name of plain characters.
    pub(crate) at: Option<String>,
}

/// The last good read, and the number of the newest one that began.
#[derive(Default)]
pub(super) struct News {
    begun: AtomicU64,
    /// Locked only inside a hold of the record.
    kept: Mutex<Option<(u64, Listed)>>,
}

impl News {
    /// The number of a read, to be taken before it starts.
    pub(super) fn number(&self) -> u64 {
        self.begun.fetch_add(1, Ordering::SeqCst)
    }

    /// Whether no read began since the one of that number: one that fails or has no list keeps the list
    /// of before, which then says nothing of now.
    fn is_newest(&self, number: u64) -> bool {
        self.begun.load(Ordering::SeqCst) == number + 1
    }
}

/// Takes the good read `number` in: moves the rows it speaks of, and keeps it. `limit` is how long a
/// request may wait before the person is told.
pub(super) fn take(
    events: &EventLog,
    requests: &Requests,
    number: u64,
    listed: Listed,
    limit: Duration,
    now: Timestamp,
) -> Result<(), Error> {
    events.with_conn(|c| {
        let mut kept = requests.news.kept.lock().unwrap();
        if kept.as_ref().is_some_and(|(newest, _)| *newest > number) {
            return Ok(());
        }
        if !open(c, &listed)?.is_empty() {
            let tx = begin(c)?;
            for (id, key) in open(&tx, &listed)? {
                if let Some(seen) = listed.seen.get(&key) {
                    follow(&tx, id, seen, limit, now)?;
                }
            }
            tx.commit()?;
        }
        *kept = Some((number, listed));
        Ok::<_, Error>(())
    })?;
    requests.wake.notify_one();
    Ok(())
}

/// Moves request `id`, whose hand-over just ended, by what the kept list says of it: that can have been read
/// while the hand-over was still under way, when a read moves nothing. So it is called wherever a row
/// leaves `calling`. Returns whose list shows the request.
pub(super) fn seen_already(
    conn: &Connection,
    requests: &Requests,
    id: i64,
    limit: Duration,
    now: Timestamp,
) -> Result<Option<&'static str>, Error> {
    let kept = requests.news.kept.lock().unwrap();
    let Some((_, listed)) = kept.as_ref() else {
        return Ok(None);
    };
    let open = open(conn, listed)?;
    let this = open.iter().find(|(open, _)| *open == id);
    match this.and_then(|(_, key)| listed.seen.get(key)) {
        None | Some(Seen::Unread) => Ok(None),
        Some(seen) => follow(conn, id, seen, limit, now).map(|()| Some(listed.who)),
    }
}

/// The requests that a read can move and that `listed` names, with their keys.
fn open(conn: &Connection, listed: &Listed) -> Result<Vec<(i64, String)>, Error> {
    let mut stmt = conn.prepare(
        "SELECT id, key FROM request
         WHERE receiver = ?1 AND (state = 'unknown' OR (state = 'held' AND why <> 'ended'))
         ORDER BY id",
    )?;
    let open = stmt.query_map([listed.who], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let mut open: Vec<(i64, String)> = open.collect::<Result<_, _>>()?;
    open.retain(|(_, key)| listed.seen.contains_key(key));
    Ok(open)
}

fn follow(
    conn: &Connection,
    id: i64,
    seen: &Seen,
    limit: Duration,
    now: Timestamp,
) -> Result<(), Error> {
    use Step::{Ended, Late, Taken, There};
    if matches!(seen, Seen::Unread) {
        return Ok(());
    }
    // It is there, so it arrived.
    go(conn, id, &[State::Unknown], State::Held(There), now)?;
    let from = |steps: &[Step]| steps.iter().copied().map(State::Held).collect::<Vec<_>>();
    match seen {
        Seen::Waiting(since) => {
            if waits_past(conn, id, *since, limit, now)? {
                go(conn, id, &from(&[There]), State::Held(Late), now)?;
            }
        }
        Seen::Taken => {
            go(conn, id, &from(&[There, Late]), State::Held(Taken), now)?;
        }
        Seen::Ended(_) => {
            let from = from(&[There, Late, Taken]);
            go(conn, id, &from, State::Held(Ended), now)?;
        }
        Seen::Unread => {}
    }
    Ok(())
}

/// Whether request `id`, which the receiver holds, has waited for `limit`: since the receiver says it has
/// it, or since kureha knows that, whichever is earlier. A time that does not read says nothing.
fn waits_past(
    conn: &Connection,
    id: i64,
    since: Option<Timestamp>,
    limit: Duration,
    now: Timestamp,
) -> Result<bool, Error> {
    let held = held_at(conn, id)?.and_then(|at| parse_time(&at).ok());
    let since = [held, since].into_iter().flatten().min();
    let waited = since.and_then(|since| Duration::try_from(now.duration_since(since)).ok());
    Ok(waited.is_some_and(|waited| waited >= limit))
}

// ---- the DM of the state a request is in

impl<D: Discord, M: Model> Bot<D, M> {
    /// Request `id` as it is now and what the person is to be told of it; `None` when that was told,
    /// when there is nothing to tell, and while the answer waits for a read.
    async fn untold(&self, id: i64) -> Result<Option<(Row, Told)>, String> {
        // How long a request may wait before the person is told.
        let limit = self.inner.health.lock().unwrap().limit();
        let (bot, now) = (self.inner.clone(), self.inner.now());
        blocking(&self.inner, move |c| {
            let untold = format!("id = ?1 AND told_at IS NULL AND {TOLD_OF}");
            if ids(c, &untold, [id])?.is_empty() {
                return Ok(None);
            }
            let Some(row) = row(c, id)? else {
                return Ok(None);
            };
            let kept = bot.requests.news.kept.lock().unwrap();
            let newest = |number: u64| bot.requests.news.is_newest(number);
            let of_now = kept.as_ref().is_some_and(|(number, _)| newest(*number));
            let listed = kept.as_ref().map(|(_, listed)| listed);
            let listed = listed.filter(|l| l.who == row.receiver);
            let told = match (row.state, listed) {
                (State::Unknown, _) => Some(Told::Unknown(button(&bot.requests, &row))),
                // Only while the newest read says so, as it may have been taken since, and by the limit of
                // now, which the words name: the one it was found late by can have been a shorter one.
                (State::Held(Step::Late), Some(l)) if of_now => match l.seen.get(&row.key) {
                    Some(Seen::Waiting(since)) if waits_past(c, id, *since, limit, now)? => {
                        Some(Told::Fixed((l.late)(limit.as_secs() / 60)))
                    }
                    _ => None,
                },
                (State::Held(Step::Ended), Some(l)) => match l.seen.get(&row.key) {
                    Some(Seen::Ended(answer)) => Some(Told::Answer(answer.clone())),
                    None if l.whole => Some(Told::Fixed(l.gone.to_string())),
                    _ => None,
                },
                _ => None,
            };
            Ok(told.map(|told| (row, told)))
        })
        .await
    }

    /// The one DM of the state request `id` is in, if it has one. It is never edited, and that of an
    /// unknown end shows the text's beginning, so the row is read right before each send: a text erased
    /// while the one before was under way does not go out again.
    pub(super) async fn tell_news(&self, id: i64) -> Result<(), String> {
        let inner = &self.inner;
        let Some((mut row, told)) = self.untold(id).await? else {
            return Ok(());
        };
        if !inner.may_send() {
            return Ok(());
        }
        let dm = drawn::told(&inner.view(&row, None), told);
        match in_time(inner.discord.send_laid(row.channel, dm)).await {
            Ok(()) => {}
            Err(LaidError::Failed(e)) => return Err(e),
            Err(LaidError::Refused(e)) => {
                inner
                    .log
                    .line(&format!("a layout was refused, sent as plain text: {e}"));
                let Some((now, told)) = self.untold(id).await? else {
                    return Ok(());
                };
                row = now;
                if !inner.may_send() {
                    return Ok(());
                }
                let plain = drawn::told(&inner.view(&row, None), told).plain;
                let sent = inner.discord.send(row.channel, plain);
                in_time(async { sent.await.map_err(LaidError::Failed) })
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
        let now = inner.now();
        blocking(inner, move |c| request::told(c, &row, now)).await
    }
}

/// The button that hands the text of `row`, whose end is not known, over once more; none when its
/// receiver is not the one that is set or takes none twice, or when the text was erased.
fn button(requests: &Requests, row: &Row) -> Option<Button> {
    let receiver = requests.receiver()?;
    let can = receiver.words().name == row.receiver && receiver.takes_once();
    (can && !row.text.is_empty()).then(|| Button {
        custom_id: format!("{AGAIN_PREFIX}{}:{}", row.id, row.name),
        label: laid("request_again_label", &[]),
    })
}

// ---- the press on it

/// The number of the newest repeat of each request that came to its write, in this run. A write that
/// failed may be there all the same and is taken back later, when a further press can have started: what
/// that one wrote is not the earlier one's to take back.
#[derive(Default)]
pub(super) struct Repeats(Mutex<HashMap<i64, u64>>);

impl Repeats {
    /// Called inside the hold of the record that writes the repeat.
    fn next(&self, id: i64) -> u64 {
        let mut newest = self.0.lock().unwrap();
        let newest = newest.entry(id).or_default();
        *newest += 1;
        *newest
    }

    pub(super) fn newest(&self, id: i64) -> u64 {
        self.0.lock().unwrap().get(&id).copied().unwrap_or_default()
    }
}

pub(super) fn parse(custom_id: &str) -> Option<(i64, &str)> {
    let (id, name) = custom_id.strip_prefix(AGAIN_PREFIX)?.split_once(':')?;
    Some((id.parse().ok()?, name))
}

/// What a press came to under the lock.
enum Begun {
    /// Nothing started and the record is as before: what the person is told.
    Not(String),
    /// Nothing started, and the row is to be taken back to where it was before the repeat of that number.
    Back(String, u64),
    /// The hand-over started, and its end is waited for already. Whose it is, for the words.
    Started(JoinHandle<Outcome>, String),
}

/// Whether the button named `name` may hand `row` over once more; else what its press is told.
fn may_press(
    requests: &Requests,
    row: Option<Row>,
    id: i64,
    name: &str,
    set: Option<&str>,
) -> Result<Row, String> {
    let Some(row) = row.filter(|r| of_same_request(&r.name, name)) else {
        return Err(unread(requests, id));
    };
    let of = |entry: &str| Err(said(entry, &row));
    match row.state {
        State::Held(_) => of("request_short_held"),
        State::Calling => of("request_short_calling"),
        State::Refused => of("request_short_refused"),
        // No such button was ever shown for it.
        State::Offered | State::Dismissed(_) => Err(unread(requests, id)),
        State::Unknown if row.name != name => Err(laid("request_again_old", &[])),
        State::Unknown if row.text.is_empty() => {
            Err(with_look("request_again_erased", requests, &row))
        }
        State::Unknown if set != Some(&row.receiver) => Err(not_now(requests, &row)),
        State::Unknown => Ok(row),
    }
}

fn said(entry: &str, row: &Row) -> String {
    let holes = [("id", row.id.to_string()), ("who", row.receiver.clone())];
    laid(entry, &holes)
}

fn with_look(entry: &str, requests: &Requests, row: &Row) -> String {
    laid(entry, &[("look", requests.look(Some(&row.receiver)))])
}

/// Nothing started, and the earlier end is as unknown as before.
fn not_now(requests: &Requests, row: &Row) -> String {
    with_look("request_again_not", requests, row)
}

fn unread(requests: &Requests, id: i64) -> String {
    let holes = [("id", id.to_string()), ("look", requests.look(None))];
    laid("request_unread", &holes)
}

/// Everything of a press that is done under `gate_op`: the write, and the start as the last thing.
fn begun<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    events: &EventLog,
    id: i64,
    name: &str,
    stops: Option<StopCount>,
) -> Begun {
    let requests = &inner.requests;
    let receiver = requests.receiver();
    let receiver = receiver.filter(|r| r.takes_once());
    let set = receiver.as_ref().map(|r| r.words().name);
    let most = receiver.as_ref().and_then(|r| r.a_day());
    let mut marked = None;
    let written = events.with_conn(|c| {
        let tx = begin(c)?;
        // Read inside the transaction, which can have waited over midnight.
        let now = inner.now();
        let row = match may_press(requests, row(&tx, id)?, id, name, set.as_deref()) {
            Ok(row) => row,
            Err(words) => return Ok(Err(words)),
        };
        if answer::stopped_since(inner, stops) {
            return Ok(Err(not_now(requests, &row)));
        }
        if let Some(most) = most
            && started_today(&tx, &inner.zone(), now)? >= most as usize
        {
            let holes = [("who", row.receiver.clone()), ("n", most.to_string())];
            return Ok(Err(laid("request_again_full", &holes)));
        }
        marked = Some((not_now(requests, &row), requests.repeats.next(id)));
        go(&tx, id, &[State::Unknown], State::Calling, now)?;
        in_run(&tx, id, &requests.run)?;
        tx.commit()?;
        Ok::<_, Error>(Ok(row))
    });
    let (row, repeat) = match written {
        Ok(Ok(row)) => (row, requests.repeats.newest(id)),
        Ok(Err(words)) => return Begun::Not(words),
        Err(e) => {
            inner
                .log
                .line(&format!("request {id}: not handed over again: {e}"));
            // A write that failed may be there all the same.
            return match marked {
                Some((words, repeat)) => Begun::Back(words, repeat),
                None => Begun::Not(unread(requests, id)),
            };
        }
    };
    let not = || Begun::Back(not_now(requests, &row), repeat);
    let mut may = || !answer::stopped_since(inner, stops);
    let Some(receiver) = receiver.filter(|_| may()) else {
        return not();
    };
    match receiver.start_again(&row.key, &row.text, &mut may) {
        Ok(waiting) => Begun::Started(
            tokio::task::spawn_blocking(move || waiting.finish()),
            row.receiver,
        ),
        Err(NotStarted::Stopped) => not(),
        Err(NotStarted::Failed(e)) => {
            inner.log.line(&format!("request {id}: not started: {e}"));
            not()
        }
    }
}

/// Carries a press on the button of an unknown end out. Returns what to reply; `None` when a DM says what
/// became of it.
pub(super) async fn pressed<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    id: i64,
    name: String,
    stops: Option<StopCount>,
) -> Option<String> {
    let events = inner.events.clone()?;
    let of = |entry: &str, who: &str| {
        let holes = [("id", id.to_string()), ("who", who.to_string())];
        Some(laid(entry, &holes))
    };
    // The receiver's list shows the request by now, whatever became of this press.
    let there = |who: &'static str| of("request_short_held", who);
    let begun = {
        // As of a press on the card: a stop comes before the start or after it.
        let _op = inner.gate_op.lock().await;
        let inner = inner.clone();
        tokio::task::spawn_blocking(move || begun(&inner, &events, id, &name, stops)).await
    };
    let (end, words) = match begun {
        Ok(Begun::Not(words)) => return Some(words),
        Ok(Begun::Back(words, repeat)) => {
            // The person is told soon, also while the record cannot be written.
            let back = tokio::spawn(settle(inner.clone(), id, End::NotStarted(repeat)));
            return match tokio::time::timeout(Duration::from_secs(1), back).await {
                Ok(Ok(Some(who))) => there(who),
                _ => Some(words),
            };
        }
        Ok(Begun::Started(end, who)) => {
            inner.requests.wake.notify_one();
            match tokio::time::timeout(LONGEST, end).await {
                Ok(Ok(Outcome::Held)) => (State::Held(Step::There), of("request_short_held", &who)),
                Ok(Ok(Outcome::Refused)) => (State::Refused, of("request_short_refused", &who)),
                Ok(Ok(Outcome::Silent)) => (State::Unknown, of("request_again_refused", &who)),
                Ok(Ok(Outcome::Unknown)) | Ok(Err(_)) | Err(_) => (State::Unknown, None),
            }
        }
        // It broke off somewhere under the lock.
        Err(e) => {
            inner.log.line(&format!("request {id}: broken off: {e}"));
            (State::Unknown, None)
        }
    };
    let seen = settle(inner.clone(), id, End::In(end)).await;
    seen.map_or(words, there)
}
