//! New work the person asks for in the DM (kureha#353): a card shows the exact text, and only the
//! person's press hands that text over, once.
//!
//! A message with the receiver's word at its start makes the card with no model in between. For any other
//! the model says whether there is to be one, by a mark with no fields ([`offered`], [`read`],
//! kureha#377): the card's text is the person's message all the same, and nothing of the model's.
//!
//! Who takes it is handed in as a [`Receiver`]; nothing here names one, and with none set the word is
//! ordinary talk. This file alone writes the table `request`. Three rules:
//!
//! - **A card takes one press, ever.** Whatever the press comes to is the card's end; the only way to
//!   `offered` is the person's message. What the receiver does with the text afterwards, and the one
//!   further press when it is not known whether the text arrived, are in `request_news.rs` (kureha#381).
//! - **A stop ends every card that still waits.** The transaction that closes the gate does it, and
//!   the one that opens it once more, for a stop that could not be written ([`end_offered`]). A
//!   message and a press are held to the stops counted as they arrived ([`at_arrival`]), compared
//!   under `gate_op` in the same hold as the write and the start.
//! - **One loop makes Discord show what the row says** ([`Bot::request_loop`]): a row whose message
//!   shows something older is edited, one with no message known is sent as it is now. So a restart, a
//!   lost answer and a failed write need no case of their own. A card can come twice; only the newest
//!   one's button works, as its name is new for each send.
//!
//! The text is in `request.text` alone: in no event, log line, `utterance` or prompt. That of a message
//! without the word is a part of the talk too, as any message. A forget and the expiry empty it ([`forget_before`], [`expire`]; kureha#374), and an empty text is the one sign of
//! that. The row stays. A card that waits ends in the same transaction; one that is being handed over
//! is left, so an erasure is wholly before a press or after it.

use super::answer::{self, StopCount};
use super::approval::random_hex;
use super::card::{
    Made, WAKE, Waits, acknowledged, after_word, begin, blocking, put, say, thousands,
};
use super::history::{self, Asked};
use super::layout::request::{self as drawn, View};
use super::layout::{LaidError, Place, hidden_in};
use super::mark::{Taken, Word};
use super::stop::{Origin, Question};
use super::text::laid;
use super::{
    Bot, Button, Discord, Incoming, Inner, InteractionRef, Model, Outgoing, pin, put_back, remind,
    request_news,
};
use crate::Error;
use crate::store::{self, EventLog, parse_time};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// The event of every step of a request; its ref is `request@<id>`, its detail the new state and
/// why, never the text or the key.
pub const REQUEST: &str = "request";
/// The event of a text that was emptied, with the same ref; its detail is `forget` or `expiry`. It is
/// no step of the request, so it has a kind of its own.
pub const EMPTIED: &str = "request_emptied";

/// The one account there is.
const ACCOUNT: i64 = 1;

pub(super) const TAKE_PREFIX: &str = "kureha:request:take:";
const NO_PREFIX: &str = "kureha:request:no:";

/// How long a hand-over may take from its start; after it, its end is not known.
pub const LONGEST: Duration = Duration::from_secs(60);

// ---- who takes a request

/// What the card says of a receiver: kureha's own words, not escaped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Words {
    /// What a message begins with, before a colon, in any letter case.
    pub word: String,
    pub name: String,
    /// What becomes of the text, a sentence.
    pub then: String,
    /// What to look for in the text before the press, a sentence.
    pub care: String,
}

/// Who takes a request.
pub trait Receiver: Send + Sync + 'static {
    fn words(&self) -> Words;
    /// What work it takes, in English, for the model of a talk; with `None` a request is made with the
    /// word alone, and no model hears of it.
    fn takes(&self) -> Option<String> {
        None
    }
    /// How many requests a day may be started; `None` is no limit.
    fn a_day(&self) -> Option<u32> {
        None
    }
    /// Where the person looks when it is not known whether a text arrived, a sentence.
    fn look(&self) -> String {
        format!("{} の画面で確かめてください。", self.words().name)
    }
    /// Starts to hand `text` over under `key`, and does not wait for its end: a stop waits for this
    /// call. `may` is asked immediately before the start. An error means that nothing started.
    fn start(
        &self,
        key: &str,
        text: &str,
        may: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted>;
    /// Whether it takes a text once, however often that is handed over under one key. Only then can one
    /// go once more when it is not known whether it arrived.
    fn takes_once(&self) -> bool {
        false
    }
    /// As [`Receiver::start`], with the key and the text of an earlier hand-over whose end is not known.
    fn start_again(
        &self,
        _key: &str,
        _text: &str,
        _may: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted> {
        Err(NotStarted::Failed("it takes no text twice".to_string()))
    }
}

/// A hand-over that started.
pub trait Waiting: Send {
    /// Waits for its end, within [`LONGEST`] of the start: by then it has ended what it started, gives
    /// [`Outcome::Unknown`] and returns, as `answer::Running` does. It runs on a thread of the
    /// blocking pool that nothing can take back; the press waits no longer either way. A kureha that
    /// ends does not wait for it: what was started then ends by itself, and the row is not known.
    fn finish(self: Box<Self>) -> Outcome;
}

/// How a hand-over ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The receiver has the text.
    Held,
    /// It refused, and wrote nothing.
    Refused,
    /// It refused this further hand-over, which says nothing of the earlier one
    /// ([`Receiver::start_again`] alone).
    Silent,
    /// Anything else.
    Unknown,
}

/// Why nothing started.
#[derive(Debug)]
pub enum NotStarted {
    /// `may` said no.
    Stopped,
    /// The reason is for the log; it holds nothing of the text.
    Failed(String),
}

/// What the bot keeps for requests.
pub(super) struct Requests {
    receiver: Mutex<Option<Arc<dyn Receiver>>>,
    /// The word of a receiver the person asked for that cannot be used in this run.
    off: Mutex<Option<String>>,
    /// The name of this run: a row that is `calling` for another one was left on its way.
    pub(super) run: String,
    /// The cards pressed in this run, by number and name. It holds back a second press when the first
    /// could not be written down.
    pressed: Mutex<HashSet<(i64, String)>>,
    pub(super) wake: tokio::sync::Notify,
    /// What the receiver says became of the requests.
    pub(super) news: request_news::News,
    pub(super) repeats: request_news::Repeats,
}

impl Default for Requests {
    fn default() -> Self {
        Requests {
            receiver: Mutex::new(None),
            off: Mutex::new(None),
            run: random_hex(),
            pressed: Mutex::default(),
            wake: tokio::sync::Notify::new(),
            news: request_news::News::default(),
            repeats: request_news::Repeats::default(),
        }
    }
}

impl Requests {
    pub(super) fn receiver(&self) -> Option<Arc<dyn Receiver>> {
        self.receiver.lock().unwrap().clone()
    }

    /// Whether this run knows of a press of request `id`, to which the button named `name` belongs.
    fn was_pressed(&self, id: i64, name: &str) -> bool {
        let pressed = self.pressed.lock().unwrap();
        let mut pressed = pressed.iter();
        pressed.any(|(at, card)| *at == id && of_same_request(card, name))
    }

    /// The word a message for the receiver begins with, also when it is off.
    fn word(&self) -> Option<String> {
        let set = self.receiver().map(|r| r.words().word);
        set.or_else(|| self.off.lock().unwrap().clone())
    }

    /// Where to look when it is not known whether a text arrived: what the receiver says, when it is
    /// set and is the one named `who`, where that is known.
    pub(super) fn look(&self, who: Option<&str>) -> String {
        self.receiver()
            .filter(|r| who.is_none_or(|who| r.words().name == who))
            .map_or_else(|| laid("request_look_card", &[]), |r| r.look())
    }
}

/// A new part of a card's name. A name is `<of the request>.<of the send>`: the first part is made with
/// the row and stays, the second is new for each send, and for each hand-over that ends not known: the
/// button that repeats it belongs to that one end.
fn name_part() -> String {
    random_hex()[..16].to_string()
}

/// Whether a button named `button` belongs to the request whose card is named `card`, and not to
/// another one that had the same number before an older copy of the record was put back.
pub(super) fn of_same_request(card: &str, button: &str) -> bool {
    match (card.split_once('.'), button.split_once('.')) {
        (Some((card, _)), Some((button, _))) => card == button,
        _ => true,
    }
}

// ---- the record

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Offered,
    Calling,
    Held(Step),
    Refused,
    Unknown,
    Dismissed(Why),
}

/// How far a request that the receiver holds has come, as far as its screen was read. It only goes
/// forward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// The receiver has it, and nothing more is known.
    There,
    /// It is still not handed on, past the limit.
    Late,
    /// Handed on to who answers it.
    Taken,
    /// Answered.
    Ended,
}

/// Why a card ended with nothing handed over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Why {
    Person,
    Stop,
    NotStarted,
    /// Discord refused the card's layout, so the text could not be shown whole.
    Layout,
    /// No receiver is set any more, or another one.
    Off,
    /// A forget or the expiry emptied the text.
    Erased,
}

/// The column `state` of a request that the receiver holds, in every [`Step`].
const HELD: &str = "held";
/// The detail of the event when a further hand-over did not start: the row is `unknown` as before.
const AGAIN_NOT_STARTED: &str = "unknown not_started";

impl State {
    /// Every state a card can come to.
    pub(super) const ALL: [State; 14] = [
        State::Offered,
        State::Calling,
        State::Held(Step::There),
        State::Held(Step::Late),
        State::Held(Step::Taken),
        State::Held(Step::Ended),
        State::Refused,
        State::Unknown,
        State::Dismissed(Why::Person),
        State::Dismissed(Why::Stop),
        State::Dismissed(Why::NotStarted),
        State::Dismissed(Why::Layout),
        State::Dismissed(Why::Off),
        State::Dismissed(Why::Erased),
    ];

    /// As the columns `state` and `why` hold it.
    pub(super) fn names(self) -> (&'static str, &'static str) {
        match self {
            State::Offered => ("offered", ""),
            State::Calling => ("calling", ""),
            State::Held(step) => (
                HELD,
                match step {
                    Step::There => "",
                    Step::Late => "late",
                    Step::Taken => "taken",
                    Step::Ended => "ended",
                },
            ),
            State::Refused => ("refused", ""),
            State::Unknown => ("unknown", ""),
            State::Dismissed(why) => (
                "dismissed",
                match why {
                    Why::Person => "person",
                    Why::Stop => "stop",
                    Why::NotStarted => "not_started",
                    Why::Layout => "layout",
                    Why::Off => "off",
                    Why::Erased => "erased",
                },
            ),
        }
    }

    fn read(state: &str, why: &str) -> Result<State, Error> {
        let mut all = State::ALL.into_iter();
        all.find(|s| s.names() == (state, why))
            .ok_or_else(|| Error::Command(format!("stored state of a request {state:?} {why:?}")))
    }
}

pub(super) struct Row {
    pub(super) id: i64,
    pub(super) receiver: String,
    pub(super) key: String,
    pub(super) text: String,
    taken_out: usize,
    pub(super) state: State,
    pub(super) state_at: Timestamp,
    /// A press was written down: its run is in the row.
    pressed: bool,
    pub(super) name: String,
    pub(super) channel: u64,
    message: Option<u64>,
    /// How its message is made: `laid`, `least` (the short sentence, laid out) or `plain`.
    form: String,
}

impl Row {
    /// What a message drawn from this row shows, as the column `drawn` holds it.
    fn shows(&self) -> String {
        let (state, why) = self.state.names();
        let text = if self.text.is_empty() { "" } else { "text" };
        format!("{state}:{why}:{text}")
    }
}

const COLUMNS: &str = "id, receiver, key, text, taken_out, state, why, state_at, name, channel, \
                       message_id, form, run <> ''";

pub(super) fn row(conn: &Connection, id: i64) -> Result<Option<Row>, Error> {
    let read = conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM request WHERE id = ?1"),
            [id],
            |r| {
                let row = Row {
                    id: r.get(0)?,
                    receiver: r.get(1)?,
                    key: r.get(2)?,
                    text: r.get(3)?,
                    taken_out: r.get::<_, i64>(4)?.max(0) as usize,
                    state: State::Offered,
                    state_at: Timestamp::UNIX_EPOCH,
                    name: r.get(8)?,
                    channel: r.get::<_, i64>(9)? as u64,
                    message: r.get::<_, Option<i64>>(10)?.map(|m| m as u64),
                    form: r.get(11)?,
                    pressed: r.get(12)?,
                };
                let state: (String, String, String) = (r.get(5)?, r.get(6)?, r.get(7)?);
                Ok((row, state))
            },
        )
        .optional()?;
    let Some((mut row, (state, why, at))) = read else {
        return Ok(None);
    };
    row.state = State::read(&state, &why)?;
    row.state_at = parse_time(&at)?;
    Ok(Some(row))
}

fn note(conn: &Connection, id: i64, state: State, now: Timestamp) -> Result<(), Error> {
    let (state, why) = state.names();
    let detail = format!("{state} {why}");
    note_as(conn, id, detail.trim_end(), now)
}

fn note_as(conn: &Connection, id: i64, detail: &str, now: Timestamp) -> Result<(), Error> {
    store::append(conn, now, REQUEST, &format!("request@{id}"), detail)
}

/// Moves request `id` to `to`, when its state is one of `from`; whether it did. It reads nothing else
/// of the row, so that a damaged one holds up neither a stop nor the other cards; only of a held one the
/// step too.
///
/// The DM of the state it comes to has not gone yet (`told_at`). Only a further hand-over leaves the mark
/// of the end before it, which stands again when nothing starts ([`back`]).
pub(super) fn go(
    conn: &Connection,
    id: i64,
    from: &[State],
    to: State,
    now: Timestamp,
) -> Result<bool, Error> {
    let (state, why) = to.names();
    let mut moved = 0;
    for from in from {
        let (was, step) = from.names();
        moved += conn.execute(
            "UPDATE request SET state = ?2, why = ?3, state_at = ?4,
                 told_at = CASE WHEN state = 'unknown' AND ?2 = 'calling' THEN told_at END
             WHERE id = ?1 AND state = ?5 AND (state <> 'held' OR why = ?6)",
            params![id, state, why, now.to_string(), was, step],
        )?;
    }
    if moved > 0 {
        if to == State::Unknown {
            rename(conn, id)?;
        }
        note(conn, id, to, now)?;
    }
    Ok(moved > 0)
}

/// Gives the buttons of request `id` a new name, whose first part stays that of the request.
fn rename(conn: &Connection, id: i64) -> Result<(), Error> {
    conn.execute(
        "UPDATE request SET name = substr(name, 1, instr(name, '.')) || ?2 WHERE id = ?1",
        params![id, name_part()],
    )?;
    Ok(())
}

/// Takes the further hand-over of request `id` back, of which nothing started: the earlier end is not
/// known as before, with its name and the mark of its DM.
fn back(conn: &Connection, id: i64, now: Timestamp) -> Result<(), Error> {
    let moved = conn.execute(
        "UPDATE request SET state = 'unknown', why = '', state_at = ?2
         WHERE id = ?1 AND state = 'calling'",
        params![id, now.to_string()],
    )?;
    if moved > 0 {
        note_as(conn, id, AGAIN_NOT_STARTED, now)?;
    }
    Ok(())
}

/// Writes down that request `id` is handed over in `run`.
pub(super) fn in_run(conn: &Connection, id: i64, run: &str) -> Result<(), Error> {
    conn.execute(
        "UPDATE request SET run = ?2 WHERE id = ?1",
        params![id, run],
    )?;
    Ok(())
}

/// Writes down that the DM made from `row` went, while the request has not come to another end since. A
/// further hand-over may be under way: the mark is of the end before it.
pub(super) fn told(conn: &Connection, row: &Row, now: Timestamp) -> Result<(), Error> {
    let (state, why) = row.state.names();
    conn.execute(
        "UPDATE request SET told_at = ?2 WHERE id = ?1 AND name = ?3
             AND ((state = ?4 AND why = ?5) OR (state = 'calling' AND ?4 = 'unknown'))",
        params![row.id, now.to_string(), row.name, state, why],
    )?;
    Ok(())
}

pub(super) fn ids(
    conn: &Connection,
    which: &str,
    values: impl rusqlite::Params,
) -> Result<Vec<i64>, Error> {
    let mut stmt = conn.prepare(&format!("SELECT id FROM request WHERE {which} ORDER BY id"))?;
    let ids = stmt.query_map(values, |r| r.get(0))?;
    Ok(ids.collect::<Result<_, _>>()?)
}

/// Ends every card that waits, in the transaction with which the gate closes or opens.
pub(crate) fn end_offered(conn: &Connection, now: Timestamp) -> Result<(), Error> {
    for id in ids(conn, "state = 'offered'", [])? {
        let to = State::Dismissed(Why::Stop);
        go(conn, id, &[State::Offered], to, now)?;
    }
    Ok(())
}

/// What [`forget_before`] did with the requests made before its time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Erased {
    /// How many texts it emptied.
    pub emptied: usize,
    /// How many of these still waited for a press, and ended.
    pub ended: usize,
    /// Those of them that were handed over, or may have been.
    pub handed: Vec<HandedOver>,
    /// How many had their text emptied before, by a forget or the expiry.
    pub emptied_before: usize,
    /// How many of these were handed over, or may have been.
    pub handed_before: usize,
    /// Those that are being handed over: left as they are.
    pub calling: Vec<i64>,
    /// How many of those without a text, by this forget or before, the receiver has answered.
    pub answered: usize,
}

/// A request whose text the receiver has, or may have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandedOver {
    pub id: i64,
    pub receiver: String,
    /// When the receiver took it, or when its end was not known, as the record holds it.
    pub at: String,
    /// The receiver said that it has the text; else that is not known.
    pub held: bool,
}

/// Empties the text of request `id`, which is not being handed over, in the caller's transaction, and
/// ends its card when it still waited; whether it did. `by` is `forget` or `expiry`.
fn empty(conn: &Connection, id: i64, by: &str, now: Timestamp) -> Result<bool, Error> {
    let to = State::Dismissed(Why::Erased);
    let ended = go(conn, id, &[State::Offered], to, now)?;
    conn.execute("UPDATE request SET text = '' WHERE id = ?1", [id])?;
    store::append(conn, now, EMPTIED, &format!("request@{id}"), by)?;
    Ok(ended)
}

/// When the receiver took request `id`, which has come further since; the newest such event, as a number
/// is used again once an older copy of the record was put back.
pub(super) fn held_at(conn: &Connection, id: i64) -> Result<Option<String>, Error> {
    Ok(conn
        .query_row(
            "SELECT at FROM event WHERE kind = ?1 AND \"ref\" = ?2 AND detail = ?3
             ORDER BY id DESC LIMIT 1",
            params![REQUEST, format!("request@{id}"), HELD],
            |r| r.get(0),
        )
        .optional()?)
}

/// Empties the text of every request made before `before`, in one transaction, except those that are
/// being handed over.
pub fn forget_before(
    conn: &Connection,
    before: Timestamp,
    now: Timestamp,
) -> Result<Erased, Error> {
    let tx = begin(conn)?;
    let made: Vec<(HandedOver, (String, String), String, bool)> = tx
        .prepare(
            "SELECT id, receiver, state_at, state, why, made_at, text = '' FROM request ORDER BY id",
        )?
        .query_map([], |r| {
            let state: (String, String) = (r.get(3)?, r.get(4)?);
            let request = HandedOver {
                id: r.get(0)?,
                receiver: r.get(1)?,
                at: r.get(2)?,
                held: state.0 == HELD,
            };
            Ok((request, state, r.get(5)?, r.get(6)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut erased = Erased::default();
    for (mut request, (state, step), made_at, empty_already) in made {
        if parse_time(&made_at)? >= before {
            continue;
        }
        if request.held && !step.is_empty() {
            request.at = held_at(&tx, request.id)?.unwrap_or(request.at);
        }
        let ended = State::Held(Step::Ended).names();
        erased.answered += usize::from((state.as_str(), step.as_str()) == ended);
        if state == State::Calling.names().0 {
            erased.calling.push(request.id);
            continue;
        }
        let there = request.held || state == State::Unknown.names().0;
        if empty_already {
            erased.emptied_before += 1;
            erased.handed_before += usize::from(there);
            continue;
        }
        erased.emptied += 1;
        erased.ended += usize::from(empty(&tx, request.id, "forget", now)?);
        if there {
            erased.handed.push(request);
        }
    }
    tx.commit()?;
    Ok(erased)
}

/// Empties the text of every request that came to its state at `cutoff` or before, in one transaction,
/// except those that are being handed over; returns how many.
pub(super) fn expire(conn: &Connection, cutoff: Timestamp, now: Timestamp) -> Result<usize, Error> {
    let tx = begin(conn)?;
    let kept: Vec<(i64, String)> = tx
        .prepare(
            "SELECT id, state_at FROM request WHERE text <> '' AND state <> 'calling' ORDER BY id",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut emptied = 0;
    for (id, at) in kept {
        // A time that does not read is never judged old.
        if parse_time(&at).is_ok_and(|at| at <= cutoff) {
            empty(&tx, id, "expiry", now)?;
            emptied += 1;
        }
    }
    tx.commit()?;
    Ok(emptied)
}

/// Ends what cannot go on: a hand-over of an earlier run, whose end nobody waits for, and a card whose
/// receiver is not `receiver`.
fn retire(
    conn: &Connection,
    requests: &Requests,
    receiver: Option<&str>,
    limit: Duration,
    now: Timestamp,
) -> Result<(), Error> {
    let left = |c: &Connection| ids(c, "state = 'calling' AND run <> ?1", [&requests.run]);
    let off = |c: &Connection| ids(c, "state = 'offered' AND receiver IS NOT ?1", [receiver]);
    if left(conn)?.is_empty() && off(conn)?.is_empty() {
        return Ok(());
    }
    let tx = begin(conn)?;
    for id in left(&tx)? {
        go(&tx, id, &[State::Calling], State::Unknown, now)?;
        request_news::seen_already(&tx, requests, id, limit, now)?;
    }
    for id in off(&tx)? {
        let to = State::Dismissed(Why::Off);
        go(&tx, id, &[State::Offered], to, now)?;
    }
    tx.commit()?;
    Ok(())
}

// ---- the event as it arrives

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Press {
    Take,
    No,
}

/// A message that asks for work, a press on a card, or one that hands a text over once more.
pub(super) enum Arrived {
    Message {
        channel: u64,
        /// What follows the word.
        body: String,
        stops: Option<StopCount>,
    },
    Press {
        channel: u64,
        interaction: InteractionRef,
        press: Press,
        id: i64,
        name: String,
        stops: Option<StopCount>,
    },
    Again {
        channel: u64,
        interaction: InteractionRef,
        id: i64,
        name: String,
        stops: Option<StopCount>,
    },
}

fn parse(custom_id: &str) -> Option<(Press, i64, &str)> {
    let (press, rest) = match custom_id.strip_prefix(TAKE_PREFIX) {
        Some(rest) => (Press::Take, rest),
        None => (Press::No, custom_id.strip_prefix(NO_PREFIX)?),
    };
    let (id, name) = rest.split_once(':')?;
    Some((press, id.parse().ok()?, name))
}

/// What of a request's `ev` is; `None` for any other event. `stops` are a message's, counted as it
/// arrived (kureha#373), before the receiver is asked for its word, which can wait; a press's are read
/// here, before anything that can.
pub(super) fn at_arrival<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    ev: &Incoming,
    stops: Option<StopCount>,
) -> Option<Arrived> {
    match ev {
        Incoming::Message { channel, text, .. } => {
            let body = after_word(text, &inner.requests.word()?)?;
            Some(Arrived::Message {
                channel: *channel,
                body: body.to_string(),
                stops,
            })
        }
        Incoming::Button {
            channel,
            interaction,
            custom_id,
            ..
        } => {
            if let Some((id, name)) = request_news::parse(custom_id) {
                // A stop ends a card that waits for its press, but not this button.
                let (sent, stops) = (Some(interaction.id), answer::stops_on_arrival(inner));
                return Some(Arrived::Again {
                    channel: *channel,
                    interaction: interaction.clone(),
                    id,
                    name: name.to_string(),
                    stops: inner.stops.unless_late(sent, stops),
                });
            }
            let (press, id, name) = parse(custom_id)?;
            Some(Arrived::Press {
                channel: *channel,
                interaction: interaction.clone(),
                press,
                id,
                name: name.to_string(),
                stops: answer::stops_on_arrival(inner),
            })
        }
        Incoming::Form { .. } | Incoming::Words { .. } => None,
    }
}

/// The step of a message or a press. Its task is not in `inner.work`: a stop does not abort it, so the
/// hold of `gate_op` lasts as long as what is done under it.
pub(super) async fn run<D: Discord, M: Model>(inner: Arc<Inner<D, M>>, arrived: Arrived) {
    match arrived {
        Arrived::Message {
            channel,
            body,
            stops,
        } => message(inner, channel, body, stops).await,
        Arrived::Press {
            channel,
            interaction,
            press,
            id,
            name,
            stops,
        } => {
            if let Err(e) = acknowledged(&inner, &interaction).await {
                return inner.log.line(&format!("request {id}: no press: {e}"));
            }
            if let Some(words) = pressed(&inner, press, id, name, stops).await {
                reply(&inner, interaction, channel, words).await;
            }
        }
        Arrived::Again {
            channel,
            interaction,
            id,
            name,
            stops,
        } => {
            if let Err(e) = acknowledged(&inner, &interaction).await {
                return inner.log.line(&format!("request {id}: no press: {e}"));
            }
            if let Some(words) = request_news::pressed(&inner, id, name, stops).await {
                reply(&inner, interaction, channel, words).await;
            }
        }
    }
}

async fn reply<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    interaction: InteractionRef,
    channel: u64,
    words: String,
) {
    let to = Origin::Interaction(interaction, channel);
    let dm = Outgoing::composed(words).into();
    if let Err(e) = super::answer_past_stop(inner, &to, dm).await {
        inner.log.line(&format!("reply to the press failed: {e}"));
    }
}

// ---- the message

/// `body` as it is shown and handed over, with no character that shows nothing, and how many of these
/// were taken out.
fn cleaned(body: &str) -> (String, usize) {
    let mut text = body.replace("\r\n", "\n");
    let mut taken_out = 0;
    loop {
        // Taking one out can bring two others together, so it is looked at again.
        let hidden = hidden_in(&text, Place::Body);
        if hidden.is_empty() {
            return (text.trim().to_string(), taken_out);
        }
        taken_out += hidden.len();
        for (at, _) in hidden.into_iter().rev() {
            text.remove(at);
        }
    }
}

async fn message<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    channel: u64,
    body: String,
    stops: Option<StopCount>,
) {
    // As any message at a closed gate.
    if super::tell_closed(&inner, channel).await {
        return;
    }
    // Stopped as it arrived, and open again by now.
    let stopped = || laid("request_stopped", &[]);
    if answer::stopped_since(&inner, stops) {
        return say(&inner, channel, stopped()).await;
    }
    match card(&inner, channel, &body, stops, None).await {
        End::Written | End::Forgotten => {}
        End::Say(words) => say(&inner, channel, words).await,
        End::Stopped => say(&inner, channel, stopped()).await,
    }
}

/// What came of a message that is to bring a card.
enum End {
    Written,
    /// There is no card: what the person is told.
    Say(String),
    /// A stop came with or since the message. Nothing was written.
    Stopped,
    /// The message is no longer in the record. Nothing was written.
    Forgotten,
}

/// Brings the card of `body`, or says why there is none. `asked` is the message's row in the talk, when
/// it is part of one.
async fn card<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    channel: u64,
    body: &str,
    stops: Option<StopCount>,
    asked: Option<Asked>,
) -> End {
    let Some(words) = inner.requests.receiver().map(|r| r.words()) else {
        return End::Say(laid("request_no_receiver", &[]));
    };
    let (text, taken_out) = cleaned(body);
    if text.is_empty() {
        return End::Say(laid("request_empty", &[]));
    }
    // A text that may be the PIN gets no card.
    if pin::may_be_one(&text) && pin::may_be_set(inner).await {
        return End::Say(match asked {
            None => laid("request_pin", &[]),
            Some(_) => no_card(words.word),
        });
    }
    if text.contains("```") {
        return End::Say(laid("request_fence", &[]));
    }
    if !drawn::fits_whole(&words, &text, taken_out) {
        let n = thousands(text.chars().count());
        return End::Say(laid("request_too_long", &[("n", n)]));
    }
    match offer(inner, channel, words.name, text, taken_out, stops, asked).await {
        Ok(end) => {
            match end {
                End::Written => inner.requests.wake.notify_one(),
                End::Forgotten => inner
                    .log
                    .line("a request was dropped: the message that asks for it is forgotten"),
                End::Say(_) | End::Stopped => {}
            }
            end
        }
        Err(e) => {
            inner
                .log
                .line(&format!("a request could not be written down: {e}"));
            End::Say(laid("request_unwritten", &[]))
        }
    }
}

/// Writes a card down, unless a stop came with or since the message, or the message's row `asked` is
/// gone. With one, the card is made at its time, so a forget takes the texts of both or of none.
async fn offer<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    channel: u64,
    receiver: String,
    text: String,
    taken_out: usize,
    stops: Option<StopCount>,
    asked: Option<Asked>,
) -> Result<End, String> {
    // A stop is counted before it waits for this lock, so one that arrives meanwhile is seen.
    let _op = inner.gate_op.lock().await;
    let bot = inner.clone();
    blocking(inner, move |c| {
        let tx = begin(c)?;
        let now = bot.now();
        if answer::stopped_since(&bot, stops) {
            return Ok(End::Stopped);
        }
        if !history::all_there(&tx, asked.as_slice())? {
            return Ok(End::Forgotten);
        }
        let made = asked.map_or(now, |a| a.at());
        tx.execute(
            "INSERT INTO request
                 (account, receiver, key, text, taken_out, state, why, state_at, run, made_at,
                  name, channel, message_id, form, drawn, told_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'offered', '', ?6, '', ?7, ?8, ?9, NULL, 'laid', '', NULL)",
            params![
                ACCOUNT,
                receiver,
                random_hex(),
                text,
                taken_out as i64,
                now.to_string(),
                made.to_string(),
                format!("{}.{}", name_part(), name_part()),
                channel as i64
            ],
        )?;
        note(&tx, tx.last_insert_rowid(), State::Offered, now)?;
        tx.commit()?;
        Ok(End::Written)
    })
    .await
}

// ---- what the model marks (kureha#377)

/// The kind of the mark that asks for a card.
pub(super) const KIND: &str = "request";
/// How often a card looks whether the reminder's before it was taken.
const LOOK: Duration = Duration::from_secs(1);

/// What the note of a talk's prompt says of requests; `None` when no model is to hear of them. Only the
/// line of the form holds `word`, and not at its start, so that an answer that repeats the note hands in
/// nothing.
pub(super) fn offered(requests: &Requests, word: &Word) -> Option<String> {
    let receiver = requests.receiver()?;
    let (name, takes) = (receiver.words().name, receiver.takes()?);
    let word = word.as_str();
    Some(format!(
        "{name}, outside this talk, takes {takes}. It is handed one text and sees nothing else of this talk.\n\
         If the person's new message itself asks for such work to be done, and says by itself what is \
         wanted, end your answer with one line for the program, alone on its line and with nothing before \
         it on that line.\n\
         Its form: {word} {KIND} {{}}\n\
         It has no fields: the program shows the person's message as it was written, and nothing of yours.\n\
         When the message asks for such work and what is wanted is missing, or stands only in an earlier \
         message, write no such line: ask one short question, and say that the answer is to hold the whole \
         wish in one message. Write none either for a text that is quoted or pasted from somebody else, \
         for a thing that is only mentioned, or for what you can answer or write in this talk yourself.\n\
         Always answer the person in words too. Never say that it was handed over or that work has begun: \
         the program shows a card, and only the person's press on it hands the message over. Do not speak \
         of this note or of the line."
    ))
}

/// The mark has no fields.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fields {}

/// What an answer's lines say of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Read {
    Card,
    /// A line that was meant as a request, or may have been, and does not count.
    NotCounted,
}

/// Reads them; `None` when nothing was meant as a request. A second line of this kind, wherever it
/// stands, makes none count. One of an unknown kind may have been a request only when there is no other.
pub(super) fn read(taken: &Taken) -> Option<Read> {
    let ours = |kind: &Option<String>| kind.as_deref() == Some(KIND);
    let another = taken.dropped.iter().any(|d| ours(&d.kind)) || taken.strays.iter().any(ours);
    let unknown = taken.dropped.iter().any(|d| d.kind.is_none());
    match taken.marks.iter().find(|m| m.kind() == KIND) {
        Some(mark) if !another && mark.read::<Fields>().is_some() => Some(Read::Card),
        Some(_) => Some(Read::NotCounted),
        None => (another || unknown).then_some(Read::NotCounted),
    }
}

/// A message of the talk with whose answer the model said something of a request.
pub(super) struct Wanted {
    pub(super) channel: u64,
    /// The message as it arrived.
    pub(super) text: String,
    pub(super) asked: Asked,
    pub(super) stops: Option<StopCount>,
    pub(super) read: Read,
}

/// Brings its card, or says why there is none, in a task that a stop does not abort. `over` ends with
/// the answer's last part on its way; without one the answer had no words, and `question` is settled by
/// what comes here. The number of a reminder whose card the same message brings goes to the sender that
/// is returned, which is dropped when there is none: that card comes first.
pub(super) fn hear<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    wanted: Wanted,
    over: Option<oneshot::Receiver<()>>,
    question: Option<Question>,
) -> oneshot::Sender<i64> {
    let (reminder, beside) = oneshot::channel();
    tokio::spawn(async move {
        if let Some(over) = over {
            // Nothing is ever sent there: it ends.
            let _ = over.await;
        }
        let end = hear_out(&inner, &wanted, beside).await;
        let settled = match end {
            End::Written | End::Forgotten => true,
            End::Stopped => false,
            End::Say(words) => {
                // Compared as its place among the replies is taken.
                let holds = || (!answer::stopped_since(&inner, wanted.stops)).then_some(words);
                match inner.outbox.replies.turn_for(holds) {
                    Some((turn, words)) => {
                        let dm = Outgoing::composed(words).into();
                        super::send_direct(&inner, turn, wanted.channel, dm).await;
                        true
                    }
                    None => false,
                }
            }
        };
        // Dropped after a stop, it has the person told.
        if let Some(question) = question.filter(|_| settled) {
            question.settled();
        }
    });
    reminder
}

async fn hear_out<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    wanted: &Wanted,
    beside: oneshot::Receiver<i64>,
) -> End {
    if wanted.read == Read::NotCounted {
        inner
            .log
            .line("a request the model handed in does not count");
        return End::Say(no_card(inner.requests.word().unwrap_or_default()));
    }
    if let Ok(reminder) = beside.await {
        // No limit of its own: the reminder's card ends after a day at the latest.
        while !answer::stopped_since(inner, wanted.stops) {
            match blocking(inner, move |c| remind::card_owed(c, reminder)).await {
                Ok(true) => tokio::time::sleep(LOOK).await,
                Ok(false) => break,
                // Whether that card is out is not known, so this one may not go.
                Err(e) => {
                    inner.log.line(&format!(
                        "a request gets no card: the reminder's before it could not be read: {e}"
                    ));
                    return End::Say(no_card(inner.requests.word().unwrap_or_default()));
                }
            }
        }
    }
    let asked = Some(wanted.asked);
    card(inner, wanted.channel, &wanted.text, wanted.stops, asked).await
}

fn no_card(word: String) -> String {
    laid("request_no_card", &[("word", word)])
}

// ---- the press

/// What a press came to under the lock.
enum Begun {
    /// Nothing of it was done: what the person is told.
    Not(String),
    /// This is its end already; `Err` holds the reason the record could not be written.
    Ends(State, Result<(), String>),
    /// The hand-over started, and its end is waited for already, whatever becomes of the press's task.
    Started(JoinHandle<Outcome>),
}

/// Request `id` as `row` has it, when nobody pressed it as far as this run and the record know; else what
/// a press by `name` is told. "Not known" is said of a row that is not there, was not read (`None` too)
/// or is of another request.
fn unpressed(row: Option<Row>, requests: &Requests, id: i64, name: &str) -> Result<Row, String> {
    let unread = || {
        let holes = [("id", id.to_string()), ("look", requests.look(None))];
        laid("request_unread", &holes)
    };
    let is = |what: &dyn Fn(&Row) -> bool| row.as_ref().is_some_and(what);
    if is(&|r| !of_same_request(&r.name, name)) {
        return Err(unread());
    }
    if requests.was_pressed(id, name) || is(&|r| r.pressed) {
        return Err(laid("request_already", &[]));
    }
    row.ok_or_else(unread)
}

/// How many hand-overs were started since the day of `now` began in `zone`: how often a request came to
/// `calling`, but for the times that nothing started, which the step after it says.
pub(super) fn started_today(
    conn: &Connection,
    zone: &TimeZone,
    now: Timestamp,
) -> Result<usize, Error> {
    let start = zone
        .to_timestamp(zone.to_datetime(now).date().at(0, 0, 0, 0))
        .map_err(|e| Error::Command(format!("the start of the day: {e}")))?;
    let mut stmt =
        conn.prepare("SELECT at, \"ref\", detail FROM event WHERE kind = ?1 ORDER BY id")?;
    let mut steps = stmt.query([REQUEST])?;
    // Those of each request since then, and whether its last one is of the day.
    let mut started: HashMap<String, (usize, bool)> = HashMap::new();
    while let Some(step) = steps.next()? {
        let (at, request, detail): (String, String, String) =
            (step.get(0)?, step.get(1)?, step.get(2)?);
        if detail == State::Calling.names().0 {
            let today = parse_time(&at)? >= start;
            let of = started.entry(request).or_default();
            *of = (of.0 + usize::from(today), today);
        } else if (detail.starts_with("dismissed") || detail == AGAIN_NOT_STARTED)
            && let Some(of) = started.get_mut(&request)
        {
            *of = (of.0 - usize::from(of.1), false);
        }
    }
    Ok(started.values().map(|of| of.0).sum())
}

/// Whether a press by `name` may go on, read before anything is marked: else what to say.
fn may_press(
    conn: &Connection,
    requests: &Requests,
    receiver: Option<&str>,
    id: i64,
    name: &str,
) -> Result<Result<Row, String>, Error> {
    // Before the name: the newest card of a pressed request can still say that nothing was handed over.
    let row = match unpressed(row(conn, id)?, requests, id, name) {
        Ok(row) => row,
        Err(words) => return Ok(Err(words)),
    };
    Ok(match row.state {
        State::Offered if row.name == name && receiver == Some(&row.receiver) => Ok(row),
        // Ended with no press, or a newer card has the button.
        State::Offered | State::Dismissed(Why::Stop | Why::Layout | Why::Off | Why::Erased) => {
            Err(laid("request_old", &[("id", id.to_string())]))
        }
        _ => Err(laid("request_already", &[])),
    })
}

/// Everything of a press that is done under `gate_op`: the write, and the start as the last thing.
fn begun<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    events: &EventLog,
    press: Press,
    id: i64,
    name: &str,
    stops: Option<StopCount>,
) -> Begun {
    // "Nothing was handed over" is said only of a request that nobody pressed, by whatever name; when
    // the record cannot tell, the words claim nothing of it.
    let not_now = || {
        let row = events.with_conn(|c| row(c, id)).ok().flatten();
        Begun::Not(match unpressed(row, &inner.requests, id, name) {
            Ok(_) => laid("request_not_now", &[]),
            Err(words) => words,
        })
    };
    if answer::stopped_since(inner, stops) {
        return not_now();
    }
    let receiver = inner.requests.receiver();
    let set = receiver.as_ref().map(|r| r.words().name);
    let most = receiver
        .as_ref()
        .filter(|_| press == Press::Take)
        .and_then(|r| r.a_day());
    let (to, instead) = match press {
        Press::Take => (State::Calling, State::Dismissed(Why::NotStarted)),
        Press::No => (State::Dismissed(Why::Person), State::Dismissed(Why::Person)),
    };
    let mut marked = false;
    // One transaction reads, marks and writes: a card that got another name in between would be
    // marked for a press that did nothing, and its good button would be dead.
    let written = events.with_conn(|c| {
        let tx = begin(c)?;
        // The transaction can have waited for another process's write, so the time is read inside it: a
        // press that waited over midnight counts on the new day.
        let now = inner.now();
        let mut may = may_press(&tx, &inner.requests, set.as_deref(), id, name)?;
        if may.is_ok() && answer::stopped_since(inner, stops) {
            return Ok(None);
        }
        // The last thing that can refuse a press. The card stays as it is.
        if let (Ok(row), Some(most)) = (&may, most)
            && started_today(&tx, &inner.zone(), now)? >= most as usize
        {
            let holes = [("who", row.receiver.clone()), ("n", most.to_string())];
            may = Err(laid("request_day_full", &holes));
        }
        if may.is_ok() {
            let pressed = (id, name.to_string());
            inner.requests.pressed.lock().unwrap().insert(pressed);
            marked = true;
            go(&tx, id, &[State::Offered], to, now)?;
            in_run(&tx, id, &inner.requests.run)?;
            tx.commit()?;
        }
        Ok::<_, Error>(Some(may))
    });
    let row = match written {
        Ok(Some(Ok(row))) => row,
        Ok(Some(Err(words))) => return Begun::Not(words),
        Ok(None) => return not_now(),
        Err(e) if marked => return Begun::Ends(instead, Err(e.to_string())),
        Err(e) => {
            inner.log.line(&format!("request {id}: not read: {e}"));
            return not_now();
        }
    };
    let Some(receiver) = receiver.filter(|_| press == Press::Take) else {
        return Begun::Ends(to, Ok(()));
    };
    let mut may = || !answer::stopped_since(inner, stops);
    if !may() {
        return Begun::Ends(State::Dismissed(Why::Stop), Ok(()));
    }
    match receiver.start(&row.key, &row.text, &mut may) {
        Ok(waiting) => Begun::Started(tokio::task::spawn_blocking(move || waiting.finish())),
        Err(NotStarted::Stopped) => Begun::Ends(State::Dismissed(Why::Stop), Ok(())),
        Err(NotStarted::Failed(e)) => {
            inner.log.line(&format!("request {id}: not started: {e}"));
            Begun::Ends(State::Dismissed(Why::NotStarted), Ok(()))
        }
    }
}

/// Carries a press out. Returns what to reply; `None` when the card says what became of it.
async fn pressed<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    press: Press,
    id: i64,
    name: String,
    stops: Option<StopCount>,
) -> Option<String> {
    let not_now = || Some(laid("request_not_now", &[]));
    let events = inner.events.clone()?;
    let begun = {
        // A stop holds this lock while it closes the gate: it comes before the start, and ends the
        // press, or after it. The end of the hand-over is waited for outside.
        let _op = inner.gate_op.lock().await;
        let inner = inner.clone();
        tokio::task::spawn_blocking(move || begun(&inner, &events, press, id, &name, stops)).await
    };
    let (end, unwritten) = match begun {
        Ok(Begun::Not(words)) => {
            // The loop ends the card if its receiver is not the one that is set.
            inner.requests.wake.notify_one();
            return Some(words);
        }
        Ok(Begun::Ends(state, Ok(()))) => (state, false),
        Ok(Begun::Ends(state, Err(e))) => {
            inner.log.line(&format!(
                "request {id}: the press could not be written, nothing was handed over: {e}"
            ));
            (state, true)
        }
        Ok(Begun::Started(end)) => {
            inner.requests.wake.notify_one();
            let end = match tokio::time::timeout(LONGEST, end).await {
                Ok(Ok(Outcome::Held)) => State::Held(Step::There),
                Ok(Ok(Outcome::Refused)) => State::Refused,
                Ok(Ok(Outcome::Silent | Outcome::Unknown)) | Ok(Err(_)) | Err(_) => State::Unknown,
            };
            (end, false)
        }
        // It broke off somewhere under the lock.
        Err(e) => {
            inner.log.line(&format!("request {id}: broken off: {e}"));
            (State::Unknown, false)
        }
    };
    let settled = settle(inner.clone(), id, PressEnd::In(end));
    if unwritten {
        // The person is told now; the card follows when the record can be written.
        tokio::spawn(settled);
        return not_now();
    }
    settled.await;
    None
}

/// What a press ended in.
#[derive(Clone, Copy)]
pub(super) enum PressEnd {
    In(State),
    /// Nothing started of the further hand-over of that number ([`request_news::Repeats`]).
    NotStarted(u64),
}

/// Writes the end of a press until it is written. The receiver is not called again for it; after a
/// restart a row left `calling` is not known. One that is `calling` for another run is that run's to
/// end: this press was not written, and the other one was. So it is of a newer further hand-over. Returns
/// who has the request by its own list, when that shows it ([`request_news::seen_already`]).
pub(super) async fn settle<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    id: i64,
    end: PressEnd,
) -> Option<&'static str> {
    let mut wait = Duration::from_millis(100);
    loop {
        let (now, run) = (inner.now(), inner.requests.run.clone());
        let (bot, limit) = (inner.clone(), inner.health.lock().unwrap().limit());
        let written = blocking(&inner, move |c| {
            let tx = begin(c)?;
            let others = "id = ?1 AND state = 'calling' AND run <> ?2";
            if ids(&tx, others, params![id, run])?.is_empty() {
                match end {
                    PressEnd::In(end) => {
                        go(&tx, id, &[State::Offered, State::Calling], end, now).map(drop)
                    }
                    PressEnd::NotStarted(n) if bot.requests.repeats.newest(id) != n => Ok(()),
                    PressEnd::NotStarted(_) => back(&tx, id, now),
                }?;
                let seen = request_news::seen_already(&tx, &bot.requests, id, limit, now)?;
                tx.commit()?;
                return Ok(seen);
            }
            Ok(None)
        });
        let e = match written.await {
            Ok(seen) => {
                inner.requests.wake.notify_one();
                return seen;
            }
            Err(e) => e,
        };
        let name = match end {
            PressEnd::In(end) => end.names().0,
            PressEnd::NotStarted(_) => "not started",
        };
        inner.log.line(&format!(
            "request {id}: could not write that it ended as {name}, trying again: {e}"
        ));
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(Duration::from_secs(60));
    }
}

// ---- the loop

impl<D: Discord, M: Model> Inner<D, M> {
    pub(super) fn view<'a>(&self, row: &'a Row, words: Option<&'a Words>) -> View<'a> {
        View {
            id: row.id,
            who: &row.receiver,
            text: &row.text,
            taken_out: row.taken_out,
            state: row.state,
            at: self
                .zone()
                .to_datetime(row.state_at)
                .strftime("%H:%M")
                .to_string(),
            words: words.filter(|w| w.name == row.receiver),
            look: self.requests.look(Some(&row.receiver)),
        }
    }
}

fn buttons(row: &Row) -> Vec<Button> {
    if row.state != State::Offered {
        return Vec::new();
    }
    let button = |prefix: &str, label| Button {
        custom_id: format!("{prefix}{}:{}", row.id, row.name),
        label: laid(label, &[]),
    };
    vec![
        button(TAKE_PREFIX, "request_take_label"),
        button(NO_PREFIX, "request_no_label"),
    ]
}

impl<D: Discord, M: Model> Bot<D, M> {
    /// Sets who takes the person's requests; `None`, as at first, turns them off. To be set before
    /// [`Bot::request_loop`] runs, which ends the cards of any other receiver.
    pub fn set_receiver(&self, receiver: Option<Arc<dyn Receiver>>) {
        *self.inner.requests.receiver.lock().unwrap() = receiver;
    }

    /// Has a message that begins with `word` answered with "off", so that a text meant for a receiver
    /// that cannot be used is neither recorded nor given to the model.
    pub fn set_requests_off(&self, word: &str) {
        *self.inner.requests.off.lock().unwrap() = Some(word.to_string());
    }

    /// Keeps the cards as the record says; the only sender and editor of them.
    pub async fn request_loop(&self) {
        let mut waits = Waits::default();
        loop {
            self.show_requests(&mut waits).await;
            let _ = tokio::time::timeout(WAKE, self.inner.requests.wake.notified()).await;
        }
    }

    async fn show_requests(&self, waits: &mut Waits) {
        let inner = &self.inner;
        if inner.events.is_none() {
            return;
        }
        let words = inner.requests.receiver().map(|r| r.words());
        let (bot, set) = (inner.clone(), words.as_ref().map(|w| w.name.clone()));
        let (now, limit) = (inner.now(), inner.health.lock().unwrap().limit());
        let behind = blocking(inner, move |c| {
            retire(c, &bot.requests, set.as_deref(), limit, now)?;
            // With the state each has come to: what failed for an earlier one is no reason to wait.
            let mut stmt = c.prepare(&format!(
                "SELECT id, state || ':' || why FROM request
                 WHERE drawn <> state || ':' || why || ':' || CASE text WHEN '' THEN '' ELSE 'text' END
                    OR (told_at IS NULL AND {})
                 ORDER BY id",
                request_news::TOLD_OF
            ))?;
            let behind = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(behind.collect::<Result<Vec<(i64, String)>, _>>()?)
        });
        let behind = match behind.await {
            Ok(behind) => behind,
            Err(e) => {
                return inner
                    .log
                    .line(&format!("the requests could not be looked at: {e}"));
            }
        };
        waits.keep(&behind.iter().map(|(id, _)| *id).collect::<Vec<_>>());
        for (id, state) in behind {
            if waits.waits(id, &state) {
                continue;
            }
            match self.show(id, words.as_ref()).await {
                Ok(()) => waits.done(id),
                Err(e) => {
                    inner.log.line(&format!("request {id}: not shown yet: {e}"));
                    waits.failed(id, &state);
                }
            }
        }
    }

    /// Brings what the person sees of request `id` up to its row.
    async fn show(&self, id: i64, words: Option<&Words>) -> Result<(), String> {
        let inner = &self.inner;
        // Asked right before Discord. A message not known yet gets a name of its own, whose first part
        // stays that of the request.
        let fresh = blocking(inner, move |c| {
            let tx = begin(c)?;
            tx.execute(
                "UPDATE request SET name = substr(name, 1, instr(name, '.')) || ?2
                 WHERE id = ?1 AND state = 'offered' AND message_id IS NULL",
                params![id, name_part()],
            )?;
            let drawn: Option<String> = tx
                .query_row("SELECT drawn FROM request WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .optional()?;
            let row = row(&tx, id)?;
            let holds = put_back::holds(&tx)?;
            tx.commit()?;
            Ok(row.zip(drawn).map(|(row, drawn)| (row, drawn, holds)))
        });
        let Some((row, was, holds)) = fresh.await? else {
            return Ok(());
        };
        let held = holds && !row.text.is_empty();
        let drawn = match held || was == row.shows() {
            true => Ok(()),
            false => self.draw(&row, words).await,
        };
        // Also when the card cannot be edited, for one because the person deleted it. Not by a look that
        // began before the resume: a forget may come between its read and the DM.
        if !holds {
            self.tell_news(id).await?;
        }
        drawn
    }

    /// Sends or edits the message of `row`, and writes down what it shows.
    async fn draw(&self, row: &Row, words: Option<&Words>) -> Result<(), String> {
        let inner = &self.inner;
        let view = inner.view(row, words);
        if row.message.is_none() && !inner.may_send() {
            return Ok(());
        }
        let made = match row.form.as_str() {
            "plain" => Made::Plain(drawn::sentence(&view)),
            "laid" => Made::Laid(drawn::card(&view, buttons(row))),
            _ => Made::Laid(drawn::least(&view)),
        };
        match put(inner, row.channel, row.message, made).await {
            Ok(message) => {
                let (id, shows) = (row.id, row.shows());
                blocking(inner, move |c| {
                    c.execute(
                        "UPDATE request SET message_id = ?2, drawn = ?3 WHERE id = ?1",
                        params![id, message.map(|m| m as i64), shows],
                    )?;
                    Ok(())
                })
                .await
            }
            Err(LaidError::Failed(e)) => Err(e),
            Err(LaidError::Refused(e)) => self.refused(row, e).await,
        }
    }

    /// Discord took nothing of a layout and never will: the short sentence goes instead, at the next
    /// look. A card that could not be shown whole is over first.
    async fn refused(&self, row: &Row, e: String) -> Result<(), String> {
        let inner = &self.inner;
        let id = row.id;
        inner
            .log
            .line(&format!("the layout of request {id} was refused: {e}"));
        if row.form != "laid" {
            return Err("the short form was refused too".to_string());
        }
        // A message laid out once never becomes a plain one.
        let form = if row.message.is_some() {
            "least"
        } else {
            "plain"
        };
        let now = inner.now();
        blocking(inner, move |c| {
            let tx = begin(c)?;
            let to = State::Dismissed(Why::Layout);
            go(&tx, id, &[State::Offered], to, now)?;
            tx.execute(
                "UPDATE request SET form = ?2 WHERE id = ?1",
                params![id, form],
            )?;
            let reference = format!("request@{id}");
            store::append(&tx, now, store::kind::LAYOUT_REFUSED, &reference, "")?;
            tx.commit()?;
            Ok(())
        })
        .await?;
        inner.requests.wake.notify_one();
        Ok(())
    }
}
