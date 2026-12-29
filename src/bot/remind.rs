//! What the person asks in the DM to be told of, and when (kureha#359). The program reads the request
//! itself (`remind_read.rs`), with no model call: a plain one is remembered at once, any other gets a
//! card, and only a press on one of its times remembers it.
//!
//! - **What the program does not read, the model may** (kureha#373), in the one call that answers the
//!   message: it ends its answer with a mark ([`KIND`]), which becomes a card. The talk's task, which a
//!   stop aborts, hands the mark to [`hear`]; that alone writes the card and says what came of it.
//! - **A request, and a press on a card's time**, is held to the stops counted as it arrived
//!   ([`at_arrival`]). It is written under `gate_op`, and compared with them as the last thing before
//!   the write: a stop that arrived by then leaves nothing remembered, also when a resume followed.
//!   Every answer to it that has no row goes past the outbox, so that a stop drops none.
//! - **The DMs.** `asked` owes a card, `waiting` a receipt, `told` the DM of its time. At each wake
//!   with the gate open the promise loop ([`Bot::remind`]) fires what is due and looks at every
//!   reminder: one whose DM of that kind and time is `sent` is owed nothing; one whose DM the outbox
//!   holds is waited for, whatever the state of the row; for any other a new row is written and
//!   handed over. So a restart, a stop or a lost hand-over needs no case of its own.
//! - **Told is not done** (kureha#375). A told reminder is open until the person presses "done", also
//!   while it is put off (`later`); an open one stands in the morning list ([`listed`]).
//! - The person's words are in `reminder.body`, in the rows of the DMs and in those of the morning
//!   lists that name it. They are emptied when a card is declined or lapses and when a reminder is
//!   cancelled, and no event holds them. Those of a done one stay until a forget.

use super::answer::{self, StopCount};
use super::approval::random_hex;
use super::awaited::escape_cut;
use super::config::TimeWords;
use super::decision_answer;
use super::history::{self, Asked};
use super::layout::{Dm, said};
use super::mark::{Dropped, Mark, Taken, Word};
use super::outbox::{Made, Notice, NoticeKind};
use super::remind_read::{self, Due, Missing, Proposal, Read};
use super::stop::{self, Ack, Origin};
use super::text::{Text, laid};
use super::{Began, Bot, Button, Discord, Incoming, Inner, InteractionRef, Model};
use crate::Error;
use crate::store::{self, Sent, parse_time};
use jiff::civil::{DateTime, Time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ToSpan};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::oneshot;

/// The event of every step of a reminder; its ref is `reminder@<id>`, its detail the new state and
/// the time, never the words.
pub const REMINDER: &str = "reminder";

/// The one account there is.
const ACCOUNT: i64 = 1;

const TAKE_PREFIX: &str = "kureha:remind:take:";
const NO_PREFIX: &str = "kureha:remind:no:";
const CANCEL_PREFIX: &str = "kureha:remind:cancel:";
const DONE_PREFIX: &str = "kureha:remind:done:";
/// Before `<when>:<name>`, where when is `1h`, `t1700` (today) or `n0900` (the next day): the clock
/// time that the button shows, whatever the settings are by the press.
const LATER_PREFIX: &str = "kureha:remind:+";

/// How long a card waits for a press.
const CARD_AGE: SignedDuration = SignedDuration::from_hours(24);
/// How much later than its time a DM is told as a late one.
const LATE: SignedDuration = SignedDuration::from_mins(5);

/// The most characters of its words in the plain morning list.
const LISTED: usize = 60;

/// The kind of the mark that proposes a reminder.
pub(super) const KIND: &str = "remind";
/// The most times one may name, and the most characters of its words.
const MOST_TIMES: usize = 4;
const LONGEST_WORDS: usize = 300;

/// Behind the prompt of a message whose request the program has answered itself.
pub(super) const PROMPT_NOTE: &str = "\n\n(A note of the program, not the person's words: reminders \
are handled by the program itself, and it has answered that part. Do not say that you will remind \
the person or that you remembered it.)";

// ---- the event as it arrives

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Press {
    /// The time of that number on a card.
    Take(usize),
    No,
    Cancel,
    Done,
    Later(Later),
}

/// When one that was told is told again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Later {
    Hour,
    /// At that time on the day of the press.
    Today(Time),
    /// At that time on the day after.
    Tomorrow(Time),
}

impl Later {
    fn key(self) -> String {
        let clock = |t: Time| t.strftime("%H%M").to_string();
        match self {
            Later::Hour => "1h".to_string(),
            Later::Today(t) => format!("t{}", clock(t)),
            Later::Tomorrow(t) => format!("n{}", clock(t)),
        }
    }

    fn of(key: &str) -> Option<Later> {
        if key == "1h" {
            return Some(Later::Hour);
        }
        let day = key.get(..1)?;
        let clock = Time::strptime("%H%M", key.get(1..)?).ok()?;
        let later = match day {
            "t" => Later::Today(clock),
            "n" => Later::Tomorrow(clock),
            _ => return None,
        };
        (later.key() == key).then_some(later)
    }

    /// The time it means for a press at `now`. The clock time is that of the instant, so that one
    /// daylight saving skips is shown as it is told.
    fn at(self, now: Timestamp, zone: &TimeZone) -> Result<At, jiff::Error> {
        let today = zone.to_datetime(now).date();
        let local = match self {
            Later::Hour => return Ok((now.checked_add(SignedDuration::from_hours(1))?, None)),
            Later::Today(t) => today.to_datetime(t),
            Later::Tomorrow(t) => today.tomorrow()?.to_datetime(t),
        };
        let at = zone.to_timestamp(local)?;
        Ok((at, Some(zone.to_datetime(at))))
    }
}

/// A clock time as the person reads it.
fn clock(t: Time) -> String {
    format!("{}:{:02}", t.hour(), t.minute())
}

/// The buttons of the DM that tells the reminder called `name`, made at `now`.
fn told_buttons(name: &str, now: Timestamp, zone: &TimeZone, words: &TimeWords) -> Vec<Button> {
    let later = |later: Later, label: &str, at: Option<Time>| {
        let holes: Vec<_> = at.map(|t| ("at", clock(t))).into_iter().collect();
        button(
            format!("{LATER_PREFIX}{}:{name}", later.key()),
            laid(label, &holes),
        )
    };
    let mut out = vec![
        button(
            format!("{DONE_PREFIX}{name}"),
            laid("remind_done_label", &[]),
        ),
        later(Later::Hour, "remind_later_hour_label", None),
    ];
    let (evening, morning) = (words.evening, words.morning);
    if zone.to_datetime(now).time() < evening {
        let label = "remind_later_evening_label";
        out.push(later(Later::Today(evening), label, Some(evening)));
    }
    let label = "remind_later_morning_label";
    out.push(later(Later::Tomorrow(morning), label, Some(morning)));
    out
}

fn parse(custom_id: &str) -> Option<(Press, &str)> {
    if let Some(rest) = custom_id.strip_prefix(LATER_PREFIX) {
        let (when, name) = rest.split_once(':')?;
        return Some((Press::Later(Later::of(when)?), name));
    }
    if let Some(name) = custom_id.strip_prefix(DONE_PREFIX) {
        return Some((Press::Done, name));
    }
    if let Some(rest) = custom_id.strip_prefix(TAKE_PREFIX) {
        let (n, name) = rest.split_once(':')?;
        return Some((Press::Take(n.parse().ok()?), name));
    }
    let no = custom_id.strip_prefix(NO_PREFIX).map(|n| (Press::No, n));
    no.or_else(|| Some((Press::Cancel, custom_id.strip_prefix(CANCEL_PREFIX)?)))
}

/// A message that asks to be reminded, or a press on a reminder's button.
pub(super) enum Arrived {
    Message {
        channel: u64,
        text: String,
        read: Read,
        stops: Option<StopCount>,
    },
    Press {
        channel: u64,
        interaction: InteractionRef,
        press: Press,
        name: String,
        /// Of a press on a card's time; the others write whatever the gate is.
        stops: Option<StopCount>,
    },
}

/// What of a reminder's `ev` is; `None` for any other event. `stops` are those of a message, counted
/// as it arrived; those of a press are read here, before the clock or anything else that can wait.
pub(super) fn at_arrival<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    ev: &Incoming,
    stops: Option<StopCount>,
) -> Option<Arrived> {
    match ev {
        Incoming::Message { channel, text, .. } => {
            if !remind_read::may_be(text) {
                return None;
            }
            let words = *inner.time_words.lock().unwrap();
            match remind_read::read(text, inner.now(), &inner.zone(), &words) {
                Read::Talk => None,
                read => Some(Arrived::Message {
                    channel: *channel,
                    text: text.clone(),
                    read,
                    stops,
                }),
            }
        }
        Incoming::Button {
            channel,
            interaction,
            custom_id,
            ..
        } => {
            let (press, name) = parse(custom_id)?;
            let stops = match press {
                Press::Take(_) => answer::stops_on_arrival(inner),
                Press::No | Press::Cancel | Press::Done | Press::Later(_) => None,
            };
            Some(Arrived::Press {
                channel: *channel,
                interaction: interaction.clone(),
                press,
                name: name.to_string(),
                stops,
            })
        }
        Incoming::Form { .. } => None,
    }
}

/// The step of a request or a press. Its task is not in `inner.work`: a stop does not abort it, it
/// ends by itself.
pub(super) async fn run<D: Discord, M: Model>(inner: Arc<Inner<D, M>>, arrived: Arrived) {
    match arrived {
        Arrived::Message {
            channel,
            text,
            read,
            stops,
        } => message(inner, channel, text, read, stops).await,
        Arrived::Press {
            channel,
            interaction,
            press,
            name,
            stops,
        } => pressed(inner, channel, interaction, press, name, stops).await,
    }
}

/// Past the outbox, as every answer without a row.
async fn say<D: Discord, M: Model>(inner: &Inner<D, M>, channel: u64, dm: Dm) {
    let turn = inner.outbox.replies.turn();
    super::send_direct(inner, turn, channel, dm).await;
}

async fn message<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    channel: u64,
    text: String,
    read: Read,
    stops: Option<StopCount>,
) {
    // As any message at a closed gate. No request is digits alone, so none can be the PIN.
    if super::tell_closed(&inner, channel).await {
        return;
    }
    let stopped = || said::reminder_line("remind_stopped", None);
    if answer::stopped_since(&inner, stops) {
        return say(&inner, channel, stopped()).await;
    }
    // With a record the model may read it, and `hear` says what came of that.
    let seen = matches!(read, Read::NotTaken) && inner.events.is_some();
    let talk = matches!(read, Read::Both(_) | Read::NotTaken);
    let written = match read {
        Read::NotTaken if seen => Ok(Some(None)),
        Read::Clear(body, due) => {
            let zone = inner.zone();
            let act = move |c: &Connection, now| remember_once(c, &body, due, &zone, now);
            write(&inner, stops, act).await
        }
        Read::Card(p) => write(&inner, stops, move |c, now| propose(c, &p, false, now)).await,
        Read::Both(p) => write(&inner, stops, move |c, now| propose(c, &p, true, now)).await,
        Read::Ask(missing) => {
            let lacks = said::reminder_lacks(missing == Missing::Date);
            return say(&inner, channel, lacks).await;
        }
        Read::NotTaken => {
            say(&inner, channel, said::reminder_unread()).await;
            Ok(Some(None))
        }
        Read::Talk => Ok(Some(None)),
    };
    match written {
        Ok(None) => return say(&inner, channel, stopped()).await,
        // One that waits already, at that time.
        Ok(Some(Some(at))) => {
            let at = shown_at(&at, &inner);
            say(&inner, channel, said::reminder_there(&at)).await;
        }
        Ok(Some(None)) => inner.promise_wake.notify_one(),
        Err(e) => {
            inner
                .log
                .line(&format!("a reminder could not be written down: {e}"));
            say(&inner, channel, said::reminder_unwritten()).await;
        }
    }
    if !talk {
        return;
    }
    let (told, heard) = oneshot::channel();
    let offer = if seen {
        Offer::Mark(told)
    } else {
        Offer::Answered
    };
    let work = {
        // Compared under the lock that a stop aborts the work under, after it was counted.
        let mut work = inner.work.lock().unwrap();
        if answer::stopped_since(&inner, stops) {
            None
        } else {
            work.retain(|h| !h.is_finished());
            let began = stops.map(Began::from);
            let task = super::run_work(inner.clone(), channel, text, offer, began);
            let task = tokio::spawn(task);
            work.push(task.abort_handle());
            Some(task)
        }
    };
    let Some(work) = work else {
        if seen {
            say(&inner, channel, stopped()).await;
        }
        return;
    };
    if seen {
        hear(inner, channel, true, stops, heard).await;
    }
    let _ = work.await;
}

// ---- what the model reads (kureha#373)

/// What a talk's call is told of reminders.
pub(super) enum Offer {
    /// Nothing: there is no record to remember in.
    Nothing,
    /// The program has answered that part.
    Answered,
    /// How to hand a reminder in, and where what comes of it goes.
    Mark(oneshot::Sender<Heard>),
}

/// How a talk ended. One that a stop ended sends nothing.
pub(super) enum Heard {
    /// The answer, whose parts are all queued by now, the turns the model was handed (none when the
    /// message could not be recorded), and the decisions whose words may be in it.
    Answer(Taken, Vec<Asked>, Vec<i64>),
    /// The model gave no answer, and the person was told so.
    NoAnswer,
    /// It was not asked, and there is nothing to say of a reminder.
    NotAsked,
}

/// What the note of a talk's prompt says of reminders. Only the line of the form holds `word`, and not
/// at its start, so that an answer that repeats the note hands in nothing.
pub(super) fn offered(word: &Word, now: Timestamp, zone: &TimeZone, words: &TimeWords) -> String {
    let here = zone.to_datetime(now);
    let days = (1..=14).filter_map(|n| here.date().checked_add(n.days()).ok());
    let days: Vec<String> = days
        .map(|d| d.strftime("%a %Y-%m-%d").to_string())
        .collect();
    let clock = |t: jiff::civil::Time| t.strftime("%H:%M").to_string();
    format!(
        "Where the person is it is now {now}. The next days: {days}.\n\
         朝 means {morning}, 昼 {noon}, 夕方 {evening}, 夜 {night}.\n\
         If the person's new message itself asks to be told of something later, or answers a question \
         you asked about such a request in your last turn, end your answer with one line for the \
         program, alone on its line and with nothing before it on that line.\n\
         Its form: {word} {KIND} {{\"at\":[\"YYYY-MM-DDTHH:MM\"],\"what\":\"the matter\"}}\n\
         \"at\" is the date and clock time to tell it at, later than now. When several times can be \
         meant, give each, {MOST_TIMES} at most, and the person chooses. \"what\" is the matter alone, in \
         the person's words, on one line, {LONGEST_WORDS} characters at most.\n\
         Write no such line for a text that is quoted or pasted from somebody else, or for a thing that \
         is only mentioned. Write none either when the time or the matter is not clear, for something \
         that repeats, or for more than one matter: say so, or ask.\n\
         Always answer the person in words too. Never say that it is remembered: the program shows a \
         card, and only the person's press on it remembers. Do not speak of this note or of the line.",
        now = here.strftime("%a %Y-%m-%d %H:%M"),
        days = days.join(", "),
        morning = clock(words.morning),
        noon = clock(words.noon),
        evening = clock(words.evening),
        night = clock(words.night),
        word = word.as_str(),
    )
}

/// The fields of a mark as they are written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fields {
    at: Vec<String>,
    what: String,
}

/// The words and the clock times of a mark; `None` unless every part of it reads.
fn read_mark(mark: &Mark) -> Option<(String, Vec<DateTime>)> {
    let fields: Fields = mark.read()?;
    if !(1..=MOST_TIMES).contains(&fields.at.len()) {
        return None;
    }
    let time = |s: &String| {
        let at: DateTime = s.parse().ok()?;
        // The one form, not every one that a date can be written in.
        (at.strftime("%Y-%m-%dT%H:%M").to_string() == *s).then_some(at)
    };
    let times = fields.at.iter().map(time).collect::<Option<Vec<_>>>()?;
    let what = said::reminder_words(&fields.what)?;
    let fits = what.chars().count() <= LONGEST_WORDS && what.chars().any(char::is_alphanumeric);
    (fits && !mark.word_is_in(&what)).then_some((what, times))
}

/// What came of writing a card for a mark.
enum Card {
    Written,
    /// Every time is over, or skipped by the clock.
    Over,
    /// A turn or a decision that the model was handed is no longer in the record.
    Forgotten,
}

/// The log's line for a line of an answer that did not count.
pub(super) fn dropped_line(dropped: &Dropped) -> String {
    format!("a line the model handed in was dropped: {}", dropped.why)
}

/// Waits for the end of a talk, writes the card of what the model read, and says what the person must
/// know. `seen`: the program itself saw a request in the message, so the person hears of it whatever
/// comes. Its task is not in `inner.work`, so a stop does not abort it.
pub(super) async fn hear<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    channel: u64,
    seen: bool,
    stops: Option<StopCount>,
    heard: oneshot::Receiver<Heard>,
) {
    let stopped = || said::reminder_line("remind_stopped", None);
    let (taken, turns, decisions) = match heard.await {
        Ok(Heard::Answer(taken, turns, decisions)) => (taken, turns, decisions),
        Ok(Heard::NoAnswer) if seen => return say(&inner, channel, said::reminder_unread()).await,
        Ok(Heard::NoAnswer | Heard::NotAsked) => return,
        Err(_) if seen => return say(&inner, channel, stopped()).await,
        Err(_) => return,
    };
    for dropped in &taken.dropped {
        inner.log.line(&dropped_line(dropped));
    }
    // One of an unknown kind may have been a reminder.
    let other = |d: &Dropped| d.kind.as_deref() == Some(decision_answer::KIND);
    let dropped = !taken.dropped.iter().all(other);
    let mark = taken.marks.iter().find(|m| m.kind() == KIND);
    let read = mark.and_then(read_mark);
    if mark.is_some() && read.is_none() {
        inner
            .log
            .line("a reminder the model handed in does not read");
    }
    // Behind the answer, in the outbox. A stop can drop it there: whoever's request was seen is then
    // told past the outbox.
    let not_yet = async || {
        let (told, over) = oneshot::channel();
        let line = said::reminder_line("remind_not_yet", None);
        let delivery = Arc::new(history::Delivery::line(told));
        inner
            .outbox
            .enqueue_answer(channel, vec![line], Vec::new(), delivery);
        if seen && over.await.is_err() {
            say(&inner, channel, stopped()).await;
        }
    };
    let Some((what, times)) = read else {
        if seen || mark.is_some() || dropped {
            not_yet().await;
        }
        return;
    };
    let written = if turns.is_empty() {
        Err("the message it came with is not in the record".to_string())
    } else {
        let zone = inner.zone();
        let card = move |c: &Connection, now| match decision_answer::all_kept(c, &decisions)? {
            true => propose_read(c, what, &times, &turns, &zone, now),
            false => Ok(Card::Forgotten),
        };
        write(&inner, stops, card).await
    };
    match written {
        Ok(Some(Card::Written)) => inner.promise_wake.notify_one(),
        Ok(Some(Card::Over)) => {
            inner
                .log
                .line("a reminder the model handed in was for a time that is over or never comes");
            not_yet().await;
        }
        Ok(Some(Card::Forgotten)) => inner
            .log
            .line("a reminder the model handed in was dropped: what it was read from is forgotten"),
        Ok(None) if seen => say(&inner, channel, stopped()).await,
        Ok(None) => {}
        Err(e) => {
            inner
                .log
                .line(&format!("a reminder could not be written down: {e}"));
            say(&inner, channel, said::reminder_unwritten()).await;
        }
    }
}

/// Writes the card of what the model read out of `turns`, the last of which is the message that asked.
/// It is made at that message's time, so a forget takes both or none.
fn propose_read(
    conn: &Connection,
    what: String,
    times: &[DateTime],
    turns: &[Asked],
    zone: &TimeZone,
    now: Timestamp,
) -> Result<Card, Error> {
    let Some(asked) = turns.last() else {
        return Ok(Card::Forgotten);
    };
    if !history::all_there(conn, turns)? {
        return Ok(Card::Forgotten);
    }
    let mut due: Vec<Due> = times
        .iter()
        .filter_map(|local| {
            let at = zone.to_timestamp(*local).ok().filter(|at| *at > now)?;
            // A time that daylight saving skips is on no clock: the card would show another one than
            // it is told at.
            if zone.to_datetime(at) != *local {
                return None;
            }
            Some(Due {
                at,
                local: Some(*local),
            })
        })
        .collect();
    due.sort_by_key(|d| d.at);
    due.dedup_by_key(|d| d.at);
    if due.is_empty() {
        return Ok(Card::Over);
    }
    let choices = Choices {
        times: due.iter().map(Choice::of).collect(),
        past: None,
        both: false,
        ai: true,
    };
    let choices = serde_json::to_string(&choices)?;
    insert(conn, &what, "asked", &choices, None, asked.at(), now)?;
    Ok(Card::Written)
}

/// Writes with `f` in one transaction, unless a stop came with or since the arrival whose count is
/// `stops`: then `None`, with nothing written. The comparison is the last thing before the write.
async fn write<D: Discord, M: Model, T: Send + 'static>(
    inner: &Arc<Inner<D, M>>,
    stops: Option<StopCount>,
    f: impl FnOnce(&Connection, Timestamp) -> Result<T, Error> + Send + 'static,
) -> Result<Option<T>, String> {
    // A stop is counted before it waits for this lock, so one that arrives meanwhile is seen.
    let _op = inner.gate_op.lock().await;
    let asked = inner.clone();
    blocking(inner, move |c| {
        let tx = begin(c)?;
        let now = asked.now();
        if answer::stopped_since(&asked, stops) {
            return Ok(None);
        }
        let done = f(&tx, now)?;
        tx.commit()?;
        Ok(Some(done))
    })
    .await
}

/// Runs `f` on the record, off the runtime.
async fn blocking<D: Discord, M: Model, T: Send + 'static>(
    inner: &Inner<D, M>,
    f: impl FnOnce(&Connection) -> Result<T, Error> + Send + 'static,
) -> Result<T, String> {
    let Some(events) = inner.events.clone() else {
        return Err("this bot keeps no database".to_string());
    };
    tokio::task::spawn_blocking(move || events.with_conn(f))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

fn begin(conn: &Connection) -> Result<Transaction<'_>, Error> {
    Ok(Transaction::new_unchecked(
        conn,
        TransactionBehavior::Immediate,
    )?)
}

// ---- what the person reads

/// `at` as the person reads it, with the year when it is not this one.
fn shown(at: DateTime, now: Timestamp, zone: &TimeZone) -> String {
    format!("{}{}", day(at, now, zone), clock(at.time()))
}

fn day(at: DateTime, now: Timestamp, zone: &TimeZone) -> String {
    let names = ["月", "火", "水", "木", "金", "土", "日"];
    let name = names[at.weekday().to_monday_zero_offset() as usize];
    let year = if at.year() == zone.to_datetime(now).year() {
        String::new()
    } else {
        format!("{}年", at.year())
    };
    format!("{year}{}月{}日（{name}）", at.month(), at.day())
}

/// A time of a reminder: the instant, and the clock time it holds to, if it was asked by one.
type At = (Timestamp, Option<DateTime>);

fn local((at, local): At, zone: &TimeZone) -> DateTime {
    local.unwrap_or_else(|| zone.to_datetime(at))
}

fn shown_at<D: Discord, M: Model>(at: &At, inner: &Inner<D, M>) -> String {
    let zone = inner.zone();
    shown(local(*at, &zone), inner.now(), &zone)
}

/// The instant of a time in `zone`: the clock time the person read holds, a distance its instant.
fn instant((at, local): At, zone: &TimeZone) -> Result<Timestamp, Error> {
    match local {
        Some(local) => zone
            .to_timestamp(local)
            .map_err(|e| Error::Command(format!("no such time {local}: {e}"))),
        None => Ok(at),
    }
}

fn button(custom_id: String, label: String) -> Button {
    Button { custom_id, label }
}

/// The card's own part of `reminder.choices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Choices {
    times: Vec<Choice>,
    /// The time the person named, when it was over.
    past: Option<String>,
    /// It can also have been a question.
    both: bool,
    /// The model read it (kureha#373); a row of before has no such field.
    #[serde(default)]
    ai: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Choice {
    at: String,
    local: Option<String>,
}

fn parse_local(s: &str) -> Result<DateTime, Error> {
    s.parse()
        .map_err(|e: jiff::Error| Error::Command(format!("stored clock time {s:?}: {e}")))
}

impl Choice {
    fn of(due: &Due) -> Choice {
        Choice {
            at: due.at.to_string(),
            local: due.local.map(|l| l.to_string()),
        }
    }

    fn at(&self) -> Result<At, Error> {
        let local = self.local.as_deref().map(parse_local).transpose()?;
        Ok((parse_time(&self.at)?, local))
    }
}

// ---- the record

struct Row {
    id: i64,
    name: String,
    body: String,
    state: String,
    choices: String,
    at: Option<At>,
    late: bool,
    made_at: Timestamp,
}

impl Row {
    fn time(&self) -> Result<At, Error> {
        self.at
            .ok_or_else(|| Error::Command(format!("reminder {} has no time", self.id)))
    }

    /// The kind of the DM it is owed, and the time that DM speaks of.
    fn owed(&self) -> (&'static str, String) {
        let what = match self.state.as_str() {
            "asked" => return ("card", String::new()),
            "waiting" => "receipt",
            _ => "due",
        };
        (what, self.at.map(|a| a.0.to_string()).unwrap_or_default())
    }

    fn old(&self, now: Timestamp) -> bool {
        now.duration_since(self.made_at) >= CARD_AGE
    }

    /// Its DM, as its state is now.
    fn dm(&self, now: Timestamp, zone: &TimeZone, words: &TimeWords) -> Result<Dm, Error> {
        if self.state != "asked" {
            let at = shown(local(self.time()?, zone), now, zone);
            if self.state == "waiting" {
                let label = laid("remind_cancel_label", &[]);
                let cancel = button(format!("{CANCEL_PREFIX}{}", self.name), label);
                return Ok(said::remembered(&at, &self.body, vec![cancel]));
            }
            let asked = day(zone.to_datetime(self.made_at), now, zone);
            let mut dm = said::reminder_due(&self.body, &asked, &at, self.late);
            dm.plain.buttons = told_buttons(&self.name, now, zone, words);
            return Ok(dm);
        }
        let choices: Choices = serde_json::from_str(&self.choices)?;
        let mut buttons = Vec::new();
        for (n, choice) in choices.times.iter().enumerate() {
            let at = shown(local(choice.at()?, zone), now, zone);
            let label = laid("remind_time_label", &[("at", at)]);
            buttons.push(button(format!("{TAKE_PREFIX}{n}:{}", self.name), label));
        }
        let past = choices.past.as_deref().map(parse_local).transpose()?;
        let past = past.map(|past| shown(past, now, zone));
        let asks = match &past {
            _ if choices.ai => said::Asks::Ai {
                many: buttons.len() > 1,
            },
            _ if choices.both => said::Asks::Maybe,
            Some(past) => said::Asks::Past(past),
            None if buttons.len() > 1 => said::Asks::Many,
            None => said::Asks::One,
        };
        let no = laid("remind_no_label", &[]);
        buttons.push(button(format!("{NO_PREFIX}{}", self.name), no));
        Ok(said::reminder_card(asks, &self.body, buttons))
    }
}

/// The reminders `r` for which `which` holds, by id.
fn rows(conn: &Connection, which: &str, values: impl rusqlite::Params) -> Result<Vec<Row>, Error> {
    let mut stmt = conn.prepare(&format!(
        "SELECT r.id, r.name, r.body, r.state, r.choices, r.due_at, r.due_local, r.late, r.made_at
         FROM reminder r WHERE {which} ORDER BY r.id"
    ))?;
    let read = stmt.query_map(values, |r| {
        let times: (Option<String>, Option<String>, String) = (r.get(5)?, r.get(6)?, r.get(8)?);
        let row = Row {
            id: r.get(0)?,
            name: r.get(1)?,
            body: r.get(2)?,
            state: r.get(3)?,
            choices: r.get(4)?,
            at: None,
            late: r.get(7)?,
            made_at: Timestamp::UNIX_EPOCH,
        };
        Ok((row, times))
    })?;
    let mut out = Vec::new();
    for row in read {
        let (mut row, (at, local, made_at)) = row?;
        row.made_at = parse_time(&made_at)?;
        if let Some(at) = at {
            let local = local.as_deref().map(parse_local).transpose()?;
            row.at = Some((parse_time(&at)?, local));
        }
        out.push(row);
    }
    Ok(out)
}

/// The states that owe a DM, without one of that kind and time that Discord took.
const OWED: &str = "r.state IN ('asked', 'waiting', 'told') AND NOT EXISTS (
    SELECT 1 FROM reminder_notice k JOIN notice n ON n.id = k.notice_id
    WHERE k.reminder_id = r.id AND n.state = 'sent'
      AND k.what = CASE r.state WHEN 'asked' THEN 'card' WHEN 'waiting' THEN 'receipt' ELSE 'due' END
      AND k.due_at = CASE r.state WHEN 'asked' THEN '' ELSE r.due_at END)";

/// Writes down that reminder `id` is `state` now, and why or until when.
fn note(conn: &Connection, now: Timestamp, id: i64, state: &str, more: &str) -> Result<(), Error> {
    let detail = format!("{state} {more}");
    let reference = format!("reminder@{id}");
    store::append(conn, now, REMINDER, &reference, detail.trim_end())
}

/// `made` is the time of the person's message, by which a forget and a card's age go.
fn insert(
    conn: &Connection,
    body: &str,
    state: &str,
    choices: &str,
    at: Option<At>,
    made: Timestamp,
    now: Timestamp,
) -> Result<(), Error> {
    let due = at.map(|a| a.0.to_string());
    conn.execute(
        "INSERT INTO reminder
             (account, name, body, state, choices, due_at, due_local, late, made_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8)",
        params![
            ACCOUNT,
            random_hex(),
            body,
            state,
            choices,
            due,
            at.and_then(|a| a.1).map(|l| l.to_string()),
            made.to_string()
        ],
    )?;
    let until = due.map(|d| format!("due={d}")).unwrap_or_default();
    note(conn, now, conn.last_insert_rowid(), state, &until)
}

/// Whether a reminder of the same words waits for the same time, one that was put off too. Of two
/// that hold to a clock time it is that time which counts, else the instants in `zone`: after a change
/// of the zone the stored one is put right only at the next wake.
fn waits(conn: &Connection, body: &str, at: At, zone: &TimeZone) -> Result<bool, Error> {
    let which = "r.state IN ('waiting', 'later') AND r.body = ?1";
    for row in rows(conn, which, [body])? {
        let there = row.time()?;
        let same = match (there.1, at.1) {
            (Some(a), Some(b)) => a == b,
            _ => instant(there, zone)? == at.0,
        };
        if same {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Remembers a plain request; the time, with nothing written, when an equal one waits in `zone`.
fn remember_once(
    conn: &Connection,
    body: &str,
    due: Due,
    zone: &TimeZone,
    now: Timestamp,
) -> Result<Option<At>, Error> {
    let at = (due.at, due.local);
    match waits(conn, body, at, zone)? {
        true => Ok(Some(at)),
        false => remember(conn, body, due, now),
    }
}

/// Writes a plain request down, whatever else waits.
fn remember(conn: &Connection, body: &str, due: Due, now: Timestamp) -> Result<Option<At>, Error> {
    let at = (due.at, due.local);
    insert(conn, body, "waiting", "", Some(at), now, now)?;
    Ok(None)
}

/// Writes a card down.
fn propose(
    conn: &Connection,
    p: &Proposal,
    both: bool,
    now: Timestamp,
) -> Result<Option<At>, Error> {
    let choices = Choices {
        times: p.times.iter().map(Choice::of).collect(),
        past: p.past.map(|p| p.to_string()),
        both,
        ai: false,
    };
    let choices = serde_json::to_string(&choices)?;
    insert(conn, &p.body, "asked", &choices, None, now, now)?;
    Ok(None)
}

/// The DMs of reminder `id` still `queued`, those of a kind only or all: none is to go any more.
fn drop_queued(conn: &Connection, id: i64, what: &str, now: Timestamp) -> Result<(), Error> {
    let queued: Vec<i64> = conn
        .prepare(
            "SELECT n.id FROM notice n JOIN reminder_notice k ON k.notice_id = n.id
             WHERE k.reminder_id = ?1 AND n.state = 'queued' AND (?2 = '' OR k.what = ?2)
             ORDER BY n.id",
        )?
        .query_map(params![id, what], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for notice in queued {
        conn.execute(
            "UPDATE notice SET state = 'dropped' WHERE id = ?1",
            params![notice],
        )?;
        store::append(
            conn,
            now,
            store::kind::NOTICE_DROPPED,
            &format!("reminder-dm@{id}#{notice}"),
            "not on its way any more",
        )?;
    }
    Ok(())
}

/// Takes the DMs of the reminders and cards that wait, and of the told ones that are open, as not
/// sent, at a start that found an older record (kureha#460): their buttons are refused from now on,
/// and nothing else would bring new ones. The loop then owes each its DM, and sends it once more.
pub(super) fn renew(conn: &Connection, now: Timestamp) -> Result<(), Error> {
    for row in rows(conn, "r.state IN ('asked', 'waiting', 'told')", [])? {
        drop_queued(conn, row.id, "", now)?;
        // `due_before` still says when it was told ([`listed`], [`TOLD_BEFORE`]).
        conn.execute(
            "UPDATE reminder_notice SET what = iif(what = 'due', 'due_before', 'before')
             WHERE reminder_id = ?1 AND what IN ('card', 'receipt', 'due')",
            params![row.id],
        )?;
    }
    Ok(())
}

/// Whether the DM of the time `r.due_at` of reminder `r` was taken before an older record was put
/// back: the one sent once more was not missed, and so is not a late one for going now.
const TOLD_BEFORE: &str = "EXISTS (SELECT 1 FROM reminder_notice b JOIN notice m ON m.id = b.notice_id
    WHERE b.reminder_id = r.id AND b.what = 'due_before' AND b.due_at = r.due_at AND m.state = 'sent')";

/// Takes the words of reminder `id` out of the rows of its DMs.
fn empty_notices(conn: &Connection, id: i64, now: Timestamp) -> Result<(), Error> {
    drop_queued(conn, id, "", now)?;
    conn.execute(
        "UPDATE notice SET body = '', layout = NULL
         WHERE id IN (SELECT notice_id FROM reminder_notice WHERE reminder_id = ?1)",
        params![id],
    )?;
    conn.execute(
        "UPDATE notice_message SET shown = NULL
         WHERE notice_id IN (SELECT notice_id FROM reminder_notice WHERE reminder_id = ?1)",
        params![id],
    )?;
    Ok(())
}

/// Ends reminder `id` untold, and empties its words. A card that gave way to an equal reminder keeps
/// the time `at` that one waits for.
fn end(
    conn: &Connection,
    id: i64,
    state: &str,
    at: Option<At>,
    now: Timestamp,
) -> Result<(), Error> {
    empty_notices(conn, id, now)?;
    conn.execute(
        "UPDATE reminder SET state = ?2, body = '', choices = '',
             due_at = coalesce(?3, due_at), due_local = coalesce(?4, due_local) WHERE id = ?1",
        params![
            id,
            state,
            at.map(|a| a.0.to_string()),
            at.and_then(|a| a.1).map(|l| l.to_string())
        ],
    )?;
    note(conn, now, id, state, "")
}

/// Empties every morning list that names reminder `id`, as the forget of a mail does. One still
/// `queued` is dropped, and its slot is open again, so that the list is made anew. Returns how many
/// of these there were.
fn empty_lists(conn: &Connection, id: i64, now: Timestamp) -> Result<usize, Error> {
    let lists: Vec<i64> = conn
        .prepare("SELECT DISTINCT notice_id FROM reminder_listed WHERE reminder_id = ?1")?
        .query_map([id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut back = 0;
    for list in lists {
        let dropped = conn.execute(
            "UPDATE notice SET state = 'dropped' WHERE id = ?1 AND state = 'queued'",
            [list],
        )?;
        if dropped == 1 {
            back += 1;
            conn.execute("DELETE FROM list_slot WHERE notice_id = ?1", [list])?;
            store::append(
                conn,
                now,
                store::kind::NOTICE_DROPPED,
                &format!("notice@{list}"),
                "withdrawn by forget",
            )?;
        }
        conn.execute(
            "UPDATE notice SET body = '', layout = NULL WHERE id = ?1",
            [list],
        )?;
        conn.execute(
            "UPDATE notice_message SET shown = NULL WHERE notice_id = ?1",
            [list],
        )?;
    }
    Ok(back)
}

/// What a forget took.
#[derive(Default)]
pub(crate) struct Forgotten {
    /// The reminders that waited for their time, or were told or done.
    pub count: usize,
    /// Those of them whose time had not come.
    pub to_come: usize,
    /// The morning lists that named one and were still to be sent.
    pub lists: usize,
}

/// Deletes every reminder made before `before`, in any state, with the words in the rows of its DMs
/// and of the morning lists that name it.
pub(crate) fn forget_before(
    conn: &Connection,
    before: Timestamp,
    now: Timestamp,
) -> Result<Forgotten, Error> {
    let mut out = Forgotten::default();
    let made: Vec<(i64, String, Option<String>, String)> = conn
        .prepare("SELECT id, state, due_at, made_at FROM reminder ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    for (id, state, due_at, made_at) in made {
        if parse_time(&made_at)? >= before {
            continue;
        }
        let waiting = matches!(state.as_str(), "waiting" | "later");
        out.count += usize::from(waiting || matches!(state.as_str(), "told" | "done"));
        if waiting && due_at.as_deref().map(parse_time).transpose()? > Some(now) {
            out.to_come += 1;
        }
        empty_notices(conn, id, now)?;
        out.lists += empty_lists(conn, id, now)?;
        conn.execute(
            "DELETE FROM reminder_notice WHERE reminder_id = ?1",
            params![id],
        )?;
        conn.execute(
            "DELETE FROM reminder_press WHERE reminder_id = ?1",
            params![id],
        )?;
        conn.execute("DELETE FROM reminder WHERE id = ?1", params![id])?;
        note(conn, now, id, "forgotten", "")?;
    }
    Ok(out)
}

// ---- the morning list

/// An open reminder as the morning list names it, in the words shown. Two are equal when a list would
/// say the same of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Open {
    pub id: i64,
    pub body: String,
    /// When it was told, or is told again.
    pub when: String,
}

/// The reminders that the morning list of the time `slot` names at `now`: those put off to a time to
/// come, and those told by a DM made before `slot`. Any other open one is told by its own DM at this
/// very moment, whichever of the two loops comes first, and stands in the next list. (`sent_at` is of
/// the system's clock, `created_at` of the bot's, as `slot` is. So a DM made just before `slot` that
/// Discord takes after it can be in this list too.)
pub(super) fn listed(
    conn: &Connection,
    slot: Timestamp,
    now: Timestamp,
    zone: &TimeZone,
) -> Result<Vec<Open>, Error> {
    let mut told_at = conn.prepare(
        "SELECT n.created_at FROM reminder_notice k JOIN notice n ON n.id = k.notice_id
         WHERE k.reminder_id = ?1 AND k.what IN ('due', 'due_before') AND k.due_at = ?2
           AND n.state = 'sent'",
    )?;
    let mut out = Vec::new();
    for row in rows(conn, "r.state IN ('told', 'later')", [])? {
        let at = row.time()?;
        let again = row.state == "later";
        let named = if again {
            instant(at, zone)? > now
        } else {
            let made: Vec<String> = told_at
                .query_map(params![row.id, at.0.to_string()], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            let made = made.iter().map(|m| parse_time(m));
            made.collect::<Result<Vec<_>, _>>()?
                .iter()
                .any(|m| *m < slot)
        };
        if !named {
            continue;
        }
        let name = match again {
            true => "laid_open_again",
            false => "laid_open_told",
        };
        let at = shown(local(at, zone), now, zone);
        out.push(Open {
            id: row.id,
            body: row.body,
            when: laid(name, &[("at", at)]),
        });
    }
    Ok(out)
}

/// The part of the plain morning list for `open`, within `budget` characters; its heading and one
/// line are always there.
pub(super) fn section(open: &[Open], budget: usize) -> String {
    let count = |n: usize| [("n", n.to_string())];
    let mut text = laid("laid_open", &count(open.len()));
    for (n, o) in open.iter().enumerate() {
        let line = format!("\n・{} — {}", escape_cut(&o.body, LISTED), o.when);
        let more = |n: usize| match n {
            0 => String::new(),
            n => format!("\n{}", laid("laid_mail_more", &count(n))),
        };
        let left = open.len() - n;
        let chars = |s: &str| s.chars().count();
        if n > 0 && chars(&text) + chars(&line) + chars(&more(left - 1)) > budget {
            text.push_str(&more(left));
            break;
        }
        text.push_str(&line);
    }
    text
}

// ---- the presses

/// What holds after a press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    Took(At),
    Before(At),
    Past,
    Old,
    Declined,
    Cancelled(At),
    CancelledBefore,
    TooLate,
    Unknown,
    Done,
    DoneBefore,
    /// It is told again then.
    Later(At),
    /// That time of the day of the press is over: nothing changed.
    Over(Time),
    /// A press that is not newer than the last one, of one that is told and not done.
    TakenBefore,
}

/// The press `id` on "done" (`later` is `None`) or on a time, on the DM that told the reminder called
/// `name`; in its transaction.
///
/// The last press holds. Discord's ids grow with time, so one that is not newer than the newest of
/// this reminder came before it, or is the same one delivered again: it changes nothing.
fn settle(
    conn: &Connection,
    later: Option<Later>,
    name: &str,
    id: u64,
    zone: &TimeZone,
    now: Timestamp,
) -> Result<Held, Error> {
    let Some(row) = rows(conn, "r.name = ?1", [name])?.into_iter().next() else {
        return Ok(Held::Unknown);
    };
    if !matches!(row.state.as_str(), "told" | "later" | "done") {
        return Ok(Held::Unknown);
    }
    let newest = conn.execute(
        "INSERT INTO reminder_press (reminder_id, account, newest) VALUES (?1, ?2, ?3)
         ON CONFLICT (reminder_id) DO UPDATE SET newest = excluded.newest
             WHERE excluded.newest > newest",
        params![row.id, ACCOUNT, id as i64],
    )?;
    if newest == 0 {
        return Ok(match row.state.as_str() {
            "done" => Held::DoneBefore,
            "later" => Held::Later(row.time()?),
            _ => Held::TakenBefore,
        });
    }
    let Some(later) = later else {
        if row.state == "done" {
            return Ok(Held::DoneBefore);
        }
        drop_queued(conn, row.id, "due", now)?;
        conn.execute("UPDATE reminder SET state = 'done' WHERE id = ?1", [row.id])?;
        note(conn, now, row.id, "done", "")?;
        return Ok(Held::Done);
    };
    let at = later
        .at(now, zone)
        .map_err(|e| Error::Command(format!("no such time: {e}")))?;
    if let Later::Today(clock) = later
        && at.0 <= now
    {
        return Ok(Held::Over(clock));
    }
    drop_queued(conn, row.id, "due", now)?;
    // What told it so far is never taken for the DM of the new time, whatever instant that is.
    conn.execute(
        "UPDATE reminder_notice SET what = 'past'
         WHERE reminder_id = ?1 AND what IN ('due', 'due_before')",
        [row.id],
    )?;
    conn.execute(
        "UPDATE reminder SET state = 'later', due_at = ?2, due_local = ?3, late = 0 WHERE id = ?1",
        params![row.id, at.0.to_string(), at.1.map(|l| l.to_string())],
    )?;
    note(conn, now, row.id, "later", &format!("due={}", at.0))?;
    Ok(Held::Later(at))
}

/// The press `press` on a card or a receipt of the reminder called `name`, in its transaction.
fn act(
    conn: &Connection,
    press: Press,
    name: &str,
    zone: &TimeZone,
    now: Timestamp,
) -> Result<Held, Error> {
    let Some(row) = rows(conn, "r.name = ?1", [name])?.into_iter().next() else {
        return Ok(Held::Unknown);
    };
    let still = |at: At| {
        if at.0 > now {
            Held::Before(at)
        } else {
            Held::Past
        }
    };
    Ok(match (press, row.state.as_str()) {
        (Press::Take(_), "asked") if row.old(now) => {
            end(conn, row.id, "lapsed", None, now)?;
            Held::Old
        }
        (Press::Take(n), "asked") => {
            let choices: Choices = serde_json::from_str(&row.choices)?;
            let Some(choice) = choices.times.get(n) else {
                return Ok(Held::Unknown);
            };
            let chosen = choice.at()?;
            let at = (instant(chosen, zone)?, chosen.1);
            if at.0 <= now {
                return Ok(Held::Past);
            }
            if waits(conn, &row.body, at, zone)? {
                end(conn, row.id, "lapsed", Some(at), now)?;
                return Ok(Held::Before(at));
            }
            conn.execute(
                "UPDATE reminder SET state = 'waiting', choices = '', due_at = ?2, due_local = ?3
                 WHERE id = ?1",
                params![row.id, at.0.to_string(), at.1.map(|l| l.to_string())],
            )?;
            drop_queued(conn, row.id, "card", now)?;
            note(conn, now, row.id, "waiting", &format!("due={}", at.0))?;
            Held::Took(at)
        }
        (Press::No, "asked") => {
            end(conn, row.id, "declined", None, now)?;
            Held::Declined
        }
        (Press::Cancel, "waiting") => {
            let at = row.time()?;
            if instant(at, zone)? <= now {
                return Ok(Held::TooLate);
            }
            end(conn, row.id, "cancelled", None, now)?;
            Held::Cancelled(at)
        }
        (Press::Cancel, "told" | "later" | "done") => Held::TooLate,
        (_, "cancelled") => Held::CancelledBefore,
        (_, "declined") => Held::Declined,
        // One that is done is told no more, also when it was put off to a time to come.
        (_, "done") => Held::DoneBefore,
        (_, "told") => Held::Past,
        // A card whose time is remembered, by itself or by an equal one; the instant in the zone of
        // now, which the row gets only at the next wake.
        (_, "waiting" | "later" | "lapsed") if row.at.is_some() => {
            let at = row.time()?;
            still((instant(at, zone)?, at.1))
        }
        (_, "lapsed") => Held::Old,
        _ => Held::Unknown,
    })
}

impl Held {
    fn said<D: Discord, M: Model>(self, inner: &Inner<D, M>) -> Dm {
        let (name, at) = match self {
            Held::Took(at) => ("remind_took", Some(at)),
            Held::Before(at) => ("remind_took_before", Some(at)),
            Held::Past => ("remind_past", None),
            Held::Old => ("remind_old", None),
            Held::Declined => ("remind_declined", None),
            Held::Cancelled(at) => ("remind_cancelled", Some(at)),
            Held::CancelledBefore => ("remind_cancelled_before", None),
            Held::TooLate => ("remind_too_late", None),
            Held::Unknown => ("remind_unknown", None),
            Held::Done => ("remind_done", None),
            Held::DoneBefore => ("remind_done_before", None),
            Held::Later(at) => ("remind_later", Some(at)),
            Held::Over(at) => {
                return said::reminder_line("remind_evening_over", Some(&clock(at)));
            }
            Held::TakenBefore => ("remind_taken_before", None),
        };
        let at = at.map(|at| shown_at(&at, inner));
        said::reminder_line(name, at.as_deref())
    }
}

async fn pressed<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    channel: u64,
    interaction: InteractionRef,
    press: Press,
    name: String,
    stops: Option<StopCount>,
) {
    // Beside the write, which waits for nothing of Discord.
    let ack = {
        let (inner, interaction) = (inner.clone(), interaction.clone());
        tokio::spawn(async move { stop::acknowledge(&inner, &interaction).await })
    };
    let zone = inner.zone();
    let id = interaction.id;
    let act = move |c: &Connection, now| match press {
        Press::Done => settle(c, None, &name, id, &zone, now),
        Press::Later(later) => settle(c, Some(later), &name, id, &zone, now),
        Press::Take(_) | Press::No | Press::Cancel => act(c, press, &name, &zone, now),
    };
    let done = match press {
        Press::Take(_) => write(&inner, stops, act).await,
        // These work at a closed gate, as a put-off does.
        Press::No | Press::Cancel | Press::Done | Press::Later(_) => {
            let now = inner.now();
            let done = blocking(&inner, move |c| {
                let tx = begin(c)?;
                let done = act(&tx, now)?;
                tx.commit()?;
                Ok(done)
            });
            done.await.map(Some)
        }
    };
    let dm = match done {
        Ok(Some(held)) => held.said(&inner),
        Ok(None) => said::reminder_line("remind_stopped", None),
        Err(e) => {
            inner.log.line(&format!(
                "a reminder's press could not be written down: {e}"
            ));
            said::reminder_line("remind_press_unwritten", None)
        }
    };
    let ack = ack.await.unwrap_or(Ack::Refused);
    // In the place of the acknowledgement when Discord took it, else in the DM.
    let to = match ack {
        Ack::Taken => Origin::Interaction(interaction.clone(), channel),
        Ack::Refused | Ack::TimedOut => Origin::Channel(channel),
    };
    if let Err(e) = super::answer_past_stop(&inner, &to, dm.clone()).await {
        inner.log.line(&format!("reply to the press failed: {e}"));
    }
    if ack == Ack::TimedOut {
        stop::answer_late(&inner, &interaction, dm).await;
    }
    // After the answer, which so comes before the receipt.
    inner.promise_wake.notify_one();
}

// ---- the loop

/// What one look at the record found.
#[derive(Default)]
struct Look {
    /// When the next one is due or a card gets old.
    next: Option<Timestamp>,
    /// Whether a DM is owed that the outbox does not hold.
    owed: bool,
    /// The DMs written down for it, to be handed over.
    dms: Vec<(Notice, Dm)>,
}

/// Marks what Discord took, fires what is due at `now` and lapses old cards; with `hand` it also
/// writes the row of each DM that is owed. `held` is what the outbox held before `unmarked` was read.
fn look(
    conn: &Connection,
    held: &HashSet<i64>,
    unmarked: &[Sent],
    zone: &TimeZone,
    words: &TimeWords,
    now: Timestamp,
    hand: bool,
) -> Result<Look, Error> {
    let mut look = Look::default();
    let any: bool = conn.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM reminder WHERE state IN ('asked', 'waiting', 'later'))
                 OR EXISTS (SELECT 1 FROM reminder r WHERE {OWED})"
        ),
        [],
        |r| r.get(0),
    )?;
    if !any && unmarked.is_empty() {
        return Ok(look);
    }
    let tx = begin(conn)?;
    for sent in unmarked {
        // Also over a stop, which marks what it finds `queued` as `dropped`.
        store::mark_sent(&tx, sent, "dropped", now)?;
    }
    let mut soonest = |at: Timestamp| look.next = Some(look.next.map_or(at, |n| n.min(at)));
    for row in rows(&tx, "r.state IN ('asked', 'waiting', 'later')", [])? {
        if row.state == "asked" {
            if row.old(now) {
                end(&tx, row.id, "lapsed", None, now)?;
            } else if let Ok(old_at) = row.made_at.checked_add(CARD_AGE) {
                soonest(old_at);
            }
            continue;
        }
        let was = row.time()?;
        let at = instant(was, zone)?;
        if at != was.0 {
            // The zone changed. The receipt goes with it, so that no second one is owed.
            let (at, was) = (at.to_string(), was.0.to_string());
            tx.execute(
                "UPDATE reminder SET due_at = ?2 WHERE id = ?1",
                params![row.id, at],
            )?;
            tx.execute(
                "UPDATE reminder_notice SET due_at = ?2 WHERE reminder_id = ?1 AND due_at = ?3",
                params![row.id, at, was],
            )?;
            note(&tx, now, row.id, &row.state, &format!("due={at} was={was}"))?;
        }
        if at > now {
            soonest(at);
            continue;
        }
        let late = at != was.0 || now.duration_since(at) > LATE;
        tx.execute(
            "UPDATE reminder SET state = 'told', late = ?2 WHERE id = ?1",
            params![row.id, late],
        )?;
        drop_queued(&tx, row.id, "receipt", now)?;
        note(&tx, now, row.id, "told", if late { "late" } else { "" })?;
    }
    for mut row in rows(&tx, OWED, [])? {
        let (what, at) = row.owed();
        let written: Vec<i64> = tx
            .prepare(
                "SELECT notice_id FROM reminder_notice
                 WHERE reminder_id = ?1 AND what = ?2 AND due_at = ?3",
            )?
            .query_map(params![row.id, what, at], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        if written.iter().any(|id| held.contains(id)) {
            continue;
        }
        look.owed = true;
        if !hand {
            continue;
        }
        drop_queued(&tx, row.id, what, now)?;
        let told_before = || {
            let sql = format!("SELECT {TOLD_BEFORE} FROM reminder r WHERE r.id = ?1");
            tx.query_row(&sql, [row.id], |r| r.get::<_, bool>(0))
        };
        if row.state == "told"
            && !row.late
            && now.duration_since(row.time()?.0) > LATE
            && !told_before()?
        {
            row.late = true;
            tx.execute(
                "UPDATE reminder SET late = 1 WHERE id = ?1",
                params![row.id],
            )?;
        }
        let dm = row.dm(now, zone, words)?;
        tx.execute(
            "INSERT INTO notice (state, body, created_at) VALUES ('queued', ?1, ?2)",
            params![dm.plain.text, now.to_string()],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO reminder_notice (notice_id, account, reminder_id, what, due_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, ACCOUNT, row.id, what, at],
        )?;
        let notice = Notice {
            kind: NoticeKind::Reminder,
            id: Some(id),
            reference: format!("reminder-dm@{}#{id}", row.id),
        };
        store::append(
            &tx,
            now,
            store::kind::NOTICE_QUEUED,
            &notice.reference,
            what,
        )?;
        look.dms.push((notice, dm));
    }
    tx.commit()?;
    Ok(look)
}

/// Whether the words of the reminders' DM `id` still hold at `now`: one that says it is time, and
/// waited for a retry until it is late, does not go. The sender asks right before Discord, and a
/// later wake writes the late one. `now` is read last, after all that can wait.
pub(super) fn in_time(
    conn: &Connection,
    id: i64,
    now: impl FnOnce() -> Timestamp,
) -> Result<bool, Error> {
    let due: Option<String> = conn
        .query_row(
            &format!(
                "SELECT r.due_at FROM reminder r JOIN reminder_notice k ON k.reminder_id = r.id
                 WHERE k.notice_id = ?1 AND k.what = 'due' AND r.late = 0 AND NOT {TOLD_BEFORE}"
            ),
            params![id],
            |r| r.get(0),
        )
        .optional()?;
    let due = due.as_deref().map(parse_time).transpose()?;
    Ok(due.is_none_or(|due| now().duration_since(due) <= LATE))
}

/// Whether anything of a reminder is still to be sent once the gate is open: a DM is owed, or a
/// time has come, in the zone of now.
fn to_send(conn: &Connection, now: Timestamp, zone: &TimeZone) -> Result<bool, Error> {
    let owed: Option<i64> = conn
        .query_row(
            &format!("SELECT r.id FROM reminder r WHERE {OWED} LIMIT 1"),
            [],
            |r| r.get(0),
        )
        .optional()?;
    if owed.is_some() {
        return Ok(true);
    }
    for row in rows(conn, "r.state IN ('waiting', 'later')", [])? {
        if instant(row.time()?, zone)? <= now {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The words of a resume: the reminders' DMs are sent although the stop cancelled them.
pub(super) async fn resumed<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    stored: store::Dropped,
) -> Text {
    let store::Dropped {
        sends,
        notices,
        calls,
    } = stored;
    let (now, zone) = (inner.now(), inner.zone());
    let to_send = match inner.events {
        Some(_) => blocking(inner, move |c| to_send(c, now, &zone)).await,
        None => Ok(false),
    };
    if to_send == Ok(false) {
        return Text::Resumed {
            sends,
            notices,
            calls,
        };
    }
    Text::ResumedReminders {
        sends,
        notices,
        calls,
    }
}

/// What the loop remembers of its wakes.
#[derive(Default)]
pub(super) struct Wakes {
    /// How many in a row could not read or write the record.
    failed: u32,
    /// The count of cancels as the person was told of it: a stop drops that DM too.
    told: Option<u64>,
}

impl<D: Discord, M: Model> Bot<D, M> {
    /// Sets what the words for a part of the day mean (default [`TimeWords::default`]). It changes
    /// no reminder and no card that is there.
    pub fn set_time_words(&self, words: TimeWords) {
        *self.inner.time_words.lock().unwrap() = words;
    }

    /// The reminders' part of a wake of the promise loop, with the gate open; returns when the next
    /// one is due.
    pub(super) async fn remind(&self, wakes: &mut Wakes) -> Option<Timestamp> {
        if !self.inner.children.is_open() {
            return None;
        }
        let e = match self.look_and_hand().await {
            Ok(next) => {
                *wakes = Wakes::default();
                return next;
            }
            Err(e) => e,
        };
        self.inner
            .log
            .line(&format!("could not look at the reminders: {e}"));
        wakes.failed += 1;
        let cancels = self.inner.outbox.cancels();
        if wakes.failed > 1 && wakes.told != Some(cancels) {
            let waits = self.dm_channel().await.is_none();
            // Without a row, since none can be written; the outbox tries it until Discord takes it.
            let notice = Notice {
                kind: NoticeKind::Reminder,
                id: None,
                reference: "reminder@unreadable".to_string(),
            };
            let dm = Made::dm(|| Some(said::reminder_line("remind_failing", None)));
            let person = self.inner.config.person;
            let outbox = &self.inner.outbox;
            if outbox.enqueue_made(cancels, waits, None, person, Some(notice), dm) {
                wakes.told = Some(cancels);
            }
        }
        None
    }

    /// Fires first, also while the DM channel cannot be opened; then hands over what is owed.
    async fn look_and_hand(&self) -> Result<Option<Timestamp>, String> {
        let first = self.look(false).await?;
        if !first.owed {
            return Ok(first.next);
        }
        let Some(channel) = self.dm_channel().await else {
            return Ok(first.next);
        };
        let look = self.look(true).await?;
        for (notice, dm) in look.dms {
            self.enqueue_or_drop(channel, dm, notice).await;
        }
        Ok(look.next)
    }

    async fn look(&self, hand: bool) -> Result<Look, String> {
        let outbox = &self.inner.outbox;
        let held = outbox.held();
        let unmarked = outbox.unmarked();
        let marks = unmarked.clone();
        let (zone, now) = (self.inner.zone(), self.inner.now());
        let words = *self.inner.time_words.lock().unwrap();
        let look = blocking(&self.inner, move |c| {
            look(c, &held, &marks, &zone, &words, now, hand)
        });
        let look = look.await?;
        outbox.marked(&unmarked);
        Ok(look)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::health::Health;
    use crate::bot::layout::Laying;
    use crate::bot::outbox::{DmChannel, Outbox, spawn_sender};
    use crate::bot::{Children, Clock, Log, Outgoing};
    use crate::store::EventLog;
    use jiff::tz;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    fn zone(hours: i8) -> TimeZone {
        TimeZone::fixed(tz::offset(hours))
    }

    fn at(s: &str) -> Timestamp {
        zone(9).to_timestamp(s.parse().unwrap()).unwrap()
    }

    fn path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("kureha-{name}-{}.db", std::process::id()))
    }

    fn db(name: &str) -> Connection {
        let path = path(name);
        let _ = std::fs::remove_file(&path);
        store::open(&path).unwrap()
    }

    fn ask(conn: &Connection, text: &str, now: Timestamp, words: &TimeWords) {
        // By another name: a test of the reader counts its callers.
        use crate::bot::remind_read as reader;
        match reader::read(text, now, &zone(9), words) {
            Read::Clear(body, due) => {
                remember(conn, &body, due, now).unwrap();
            }
            Read::Card(p) => {
                propose(conn, &p, false, now).unwrap();
            }
            other => panic!("{other:?}"),
        }
    }

    fn dues(conn: &Connection) -> Vec<String> {
        let all = rows(conn, "r.state = 'waiting'", []).unwrap();
        all.iter().map(|r| r.at.unwrap().0.to_string()).collect()
    }

    /// Other clock times count for what is asked from then on; what is there keeps its time.
    #[test]
    fn a_changed_clock_time_moves_nothing_that_is_there() {
        let conn = db("remind-words");
        let now = at("2026-12-26T10:00");
        let first = TimeWords::default();
        ask(&conn, "明日の夕方に、振込のこと言って", now, &first);
        ask(&conn, "明日、電話のこと言って", now, &first);
        let later = TimeWords {
            evening: jiff::civil::Time::constant(18, 30, 0, 0),
            ..first
        };
        ask(&conn, "明日の夕方に、振込のこと言って", now, &later);
        assert_eq!(
            dues(&conn),
            [
                at("2026-12-27T17:00").to_string(),
                at("2026-12-27T18:30").to_string()
            ]
        );
        // The card's second button is 17:00, as it was shown.
        let card = rows(&conn, "r.state = 'asked'", []).unwrap().remove(0);
        let held = act(&conn, Press::Take(1), &card.name, &zone(9), now).unwrap();
        assert!(matches!(held, Held::Took((t, _)) if t == at("2026-12-27T17:00")));
    }

    /// The DMs a look at `now` hands over: the reminder of each, and what it is.
    fn handed(conn: &Connection, now: Timestamp) -> Vec<(i64, String)> {
        let words = TimeWords::default();
        let look = look(conn, &HashSet::new(), &[], &zone(9), &words, now, true).unwrap();
        let of = |(notice, _): &(Notice, Dm)| {
            let sql = "SELECT reminder_id, what FROM reminder_notice WHERE notice_id = ?1";
            let row = conn.query_row(sql, [notice.id], |r| Ok((r.get(0)?, r.get(1)?)));
            row.unwrap()
        };
        look.dms.iter().map(of).collect()
    }

    fn sent(conn: &Connection) {
        conn.execute(
            "UPDATE notice SET state = 'sent', sent_at = created_at WHERE state = 'queued'",
            [],
        )
        .unwrap();
    }

    /// Reminders in each state they can be in when an older record is put back (kureha#460).
    #[test]
    fn a_renewal_brings_only_what_still_waits_and_drops_what_was_queued() {
        let conn = db("remind-renew");
        let words = TimeWords::default();
        let first = at("2026-12-25T09:00");
        ask(&conn, "夕方に、古い話のこと言って", first, &words); // 1: its card gets old
        let then = at("2026-12-26T08:00");
        ask(&conn, "09:30に、会議のこと言って", then, &words); // 2: due by the start
        ask(&conn, "19:00に、家賃のこと言って", then, &words); // 3: cancelled
        assert_eq!(handed(&conn, then).len(), 3);
        sent(&conn);
        let cancelled = rows(&conn, "r.id = 3", []).unwrap().remove(0);
        act(&conn, Press::Cancel, &cancelled.name, &zone(9), then).unwrap();
        ask(&conn, "18:00に、振込のこと言って", then, &words); // 4: its receipt is still queued
        ask(&conn, "夕方に、買い物のこと言って", then, &words); // 5: its card is still queued
        let queued = [(4, "receipt".to_string()), (5, "card".to_string())];
        assert_eq!(handed(&conn, then), queued);

        let now = at("2026-12-26T10:00");
        renew(&conn, now).unwrap();
        let still: i64 = conn
            .query_row(
                "SELECT count(*) FROM notice WHERE state = 'queued'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(still, 0, "what was queued goes out no more");
        let due = (2, "due".to_string());
        let [receipt, card] = queued;
        assert_eq!(handed(&conn, now), [due, receipt, card]);
        sent(&conn);
        assert_eq!(handed(&conn, now), []);
    }

    /// A kureha from before kureha#460, gone back to on the same record, marks nothing. So the start
    /// after it renews its reminders only with the mark deleted, as `docs/release.md` asks.
    #[test]
    fn a_deleted_mark_renews_the_reminders_of_a_kureha_gone_back_to() {
        let name = "remind-back";
        let conn = db(name);
        let db = path(name);
        let mark = PathBuf::from(format!("{}.mark", db.display()));
        let _ = std::fs::remove_file(&mark);
        let now = at("2026-12-26T10:00");
        let start = || super::super::life::settle(&conn, &db, now, renew).unwrap();
        let life = start();
        // The older kureha, which leaves the mark alone.
        let text = "18:00に、振込のこと言って";
        ask(&conn, text, now, &TimeWords::default());
        let receipt = [(1, "receipt".to_string())];
        assert_eq!(handed(&conn, now), receipt);
        sent(&conn);
        assert_eq!(start(), life, "the mark still fits");
        assert_eq!(handed(&conn, now), []);
        std::fs::remove_file(&mark).unwrap();
        assert_ne!(start(), life);
        assert_eq!(handed(&conn, now), receipt);
    }

    /// Takes nothing while `down`; counts the tries.
    #[derive(Default)]
    struct Flaky {
        down: AtomicBool,
        tries: AtomicUsize,
        taken: Mutex<Vec<String>>,
    }

    impl Discord for Flaky {
        async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
            self.tries.fetch_add(1, Ordering::SeqCst);
            if self.down.load(Ordering::SeqCst) {
                return Err("down".to_string());
            }
            self.taken.lock().unwrap().push(msg.text);
            Ok(())
        }
        async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
            Ok(())
        }
        async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
            Ok(())
        }
        async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
            Ok(())
        }
    }

    struct Quiet;
    impl Log for Quiet {
        fn line(&self, _: &str) {}
    }

    struct Wall(Mutex<Timestamp>);
    impl Clock for Wall {
        fn now(&self) -> Timestamp {
            *self.0.lock().unwrap()
        }
    }

    /// Through the sender itself: a DM whose retry comes more than five minutes after its time
    /// does not go, whatever the loop saw by then, and is made anew as a late one.
    #[tokio::test(start_paused = true)]
    async fn a_retry_that_is_late_does_not_say_that_it_is_time() {
        // In the last case the retry comes in time, and the record is free only later.
        for (retry_at, waits, late) in [
            ("18:04:59", false, false),
            ("18:05:20", false, true),
            ("18:04:59", true, true),
        ] {
            let name = format!("remind-late-{waits}-{late}");
            let conn = db(&name);
            let now = at("2026-12-26T10:00");
            ask(
                &conn,
                "18:00に、振込のこと言って",
                now,
                &TimeWords::default(),
            );
            let wall = Arc::new(Wall(Mutex::new(at("2026-12-26T18:00"))));
            let discord = Arc::new(Flaky::default());
            let events = Arc::new(EventLog::open(&path(&name)).unwrap());
            let outbox = Arc::new(Outbox::new(Arc::new(Children::new())));
            *outbox.clock.lock().unwrap() = wall.clone();
            spawn_sender(
                outbox.clone(),
                discord.clone(),
                Arc::new(Quiet),
                Some(events.clone()),
                Arc::new(Mutex::new(Health::new())),
                DmChannel::default(),
            );
            let wake = || {
                let look = look(
                    &conn,
                    &outbox.held(),
                    &[],
                    &zone(9),
                    &TimeWords::default(),
                    wall.now(),
                    true,
                )
                .unwrap();
                let count = look.dms.len();
                for (notice, dm) in look.dms {
                    assert!(outbox.enqueue_notice(1, dm, notice));
                }
                count
            };
            discord.down.store(true, Ordering::SeqCst);
            assert_eq!(wake(), 1);
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(discord.tries.load(Ordering::SeqCst), 1);
            assert_eq!(wake(), 0, "it waits for its retry");
            discord.down.store(false, Ordering::SeqCst);
            *wall.0.lock().unwrap() = at(&format!("2026-12-26T{retry_at}"));
            let holder = waits.then(|| {
                let (taken, is_taken) = std::sync::mpsc::channel();
                let (events, wall) = (events.clone(), wall.clone());
                let holder = std::thread::spawn(move || {
                    events.with_conn(|_| {
                        taken.send(()).unwrap();
                        // Real time, for the sender to come here and wait.
                        std::thread::sleep(Duration::from_millis(300));
                        *wall.0.lock().unwrap() = at("2026-12-26T18:05:20");
                    });
                });
                is_taken.recv().unwrap();
                holder
            });
            tokio::time::sleep(Duration::from_secs(60)).await;
            if let Some(holder) = holder {
                holder.join().unwrap();
            }
            let title = if late {
                assert_eq!(discord.tries.load(Ordering::SeqCst), 1, "it did not go");
                assert_eq!(wake(), 1);
                tokio::time::sleep(Duration::from_secs(1)).await;
                "遅れてのお知らせです"
            } else {
                "お知らせの時刻です"
            };
            assert_eq!(wake(), 0);
            let taken = discord.taken.lock().unwrap();
            assert_eq!(taken.len(), 1, "{taken:?}");
            assert!(taken[0].contains(title), "{taken:?}");
        }
    }

    /// The zone changed and no wake has put the stored instant right: 17:00 is an hour earlier than it
    /// says. A distance is the same as that clock time by the instant of now, not by the stored one.
    #[test]
    fn a_distance_and_a_clock_time_are_compared_in_the_zone_of_now() {
        let conn = db("remind-waits");
        let now = at("2026-12-26T10:00");
        let (told, elsewhere) = (at("2026-12-26T16:00"), zone(10));
        let local = "2026-12-26T17:00".parse().unwrap();
        let clock = (at("2026-12-26T17:00"), Some(local));
        insert(&conn, "clock", "waiting", "", Some(clock), now, now).unwrap();
        insert(&conn, "distance", "later", "", Some((told, None)), now, now).unwrap();
        let there = |body, at| waits(&conn, body, at, &elsewhere).unwrap();
        assert!(there("clock", (told, None)));
        assert!(!there("clock", (clock.0, None)), "the stored instant");
        assert!(there("clock", (told, Some(local))));
        assert!(there("distance", (told, Some(local))));
        assert!(!there("distance", (clock.0, None)));
        assert!(!there("other", (told, None)));
    }

    #[test]
    fn a_button_id_reads_back_and_others_do_not() {
        let id = format!("{TAKE_PREFIX}3:ab");
        assert_eq!(parse(&id), Some((Press::Take(3), "ab")));
        assert_eq!(parse(&format!("{NO_PREFIX}ab")), Some((Press::No, "ab")));
        let id = format!("{CANCEL_PREFIX}ab");
        assert_eq!(parse(&id), Some((Press::Cancel, "ab")));
        for other in ["kureha:remind:take:x:ab", "kureha:remind:", "kureha:stop"] {
            assert_eq!(parse(other), None, "{other}");
        }
    }

    /// The longest words the reader takes, each character escaped, fit every DM whole.
    #[test]
    fn the_longest_words_are_shown_whole() {
        let body = "*".repeat(300);
        let long = "2027年12月31日（金）23:59";
        let buttons = || vec![button("x".into(), "y".into())];
        for dm in [
            said::remembered(long, &body, buttons()),
            said::reminder_card(said::Asks::One, &body, buttons()),
            said::reminder_card(said::Asks::Many, &body, buttons()),
            said::reminder_card(said::Asks::Past(long), &body, buttons()),
            said::reminder_card(said::Asks::Maybe, &body, buttons()),
            said::reminder_card(said::Asks::Ai { many: false }, &body, buttons()),
            said::reminder_card(said::Asks::Ai { many: true }, &body, buttons()),
            said::reminder_due(&body, long, long, true),
        ] {
            assert!(dm.plain.text.contains(&"\\*".repeat(300)), "{dm:?}");
            assert!(dm.plain.text.encode_utf16().count() <= 2000);
            assert!(matches!(dm.laying, Laying::Said(_)));
        }
    }
}
