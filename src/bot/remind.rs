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
//! - **The list** (kureha#379): one word brings what waits, was told or was put off ([`page_of`]), with
//!   no model call and past the outbox, so it has no row. From there one is marked done, deleted
//!   ([`delete`], for 24 hours to be taken back by [`take_back`]) and corrected by a form
//!   ([`correct`]). Each writes in one transaction and drops what was still on its way with the old
//!   words ([`withdraw`]). A corrected time that is not settled becomes a card that `replaces` the
//!   reminder: its press corrects that one and makes none.
//! - **After an older record was put back** (kureha#460) the button that takes a deletion back is
//!   refused, so the list also names each deletion that can still be taken back then (kureha#493,
//!   [`renew`], [`cut_off`]), with a button of its own.
//! - **The last press holds**, by Discord's ids ([`newer`]): every press and form that changes a
//!   reminder asks it.
//! - The person's words are in `reminder.body`, in the rows of the DMs and in those of the morning
//!   lists that name it. They are emptied when a card is declined or lapses, when a reminder is
//!   cancelled and when a deletion can no longer be taken back, and no event holds them. Those of a
//!   done one stay until a forget.

use super::answer::{self, StopCount};
use super::approval::random_hex;
use super::awaited::escape_cut;
use super::config::TimeWords;
use super::decision_answer;
use super::history::{self, Asked};
use super::layout::{Dm, remembered, said};
use super::mark::{Dropped, Mark, Taken, Word};
use super::outbox::{Hold, Made, Notice, NoticeKind};
use super::pin;
use super::remind_read::{self, Due, Missing, Proposal, Read};
use super::request;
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
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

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
/// Before the name of a deletion, never of the reminder: the button of an earlier one takes back no
/// later one.
const BACK_PREFIX: &str = "kureha:remind:back:";
/// Before `<what>:<page>:<name>`: a button of the list (kureha#379).
const LIST_PREFIX: &str = "kureha:remind:list:";
/// Before the ticket of an open form.
const FORM_PREFIX: &str = "kureha:remind:form:";

/// How many reminders a page of the list has.
const PAGE: usize = 5;
/// How long a deletion can be taken back.
const BACK_FOR: SignedDuration = SignedDuration::from_hours(24);
/// How many opened forms are remembered: the newest.
const FORMS: usize = 32;
/// How long Discord has to take the first answer to a press on the list, or to its form.
const ACK_WAIT: Duration = Duration::from_secs(3);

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
    /// Takes a deletion back; the name is that of the deletion.
    Back,
}

/// What a button of the list does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OnList {
    /// Shows that page.
    Page,
    Fix,
    Do(Deed),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Deed {
    Done,
    Delete,
    /// Takes a deletion back; the name is that of the deletion.
    Back,
}

impl OnList {
    const ALL: [OnList; 5] = [
        OnList::Page,
        OnList::Fix,
        OnList::Do(Deed::Done),
        OnList::Do(Deed::Delete),
        OnList::Do(Deed::Back),
    ];

    fn key(self) -> &'static str {
        match self {
            OnList::Page => "page",
            OnList::Fix => "fix",
            OnList::Do(Deed::Done) => "done",
            OnList::Do(Deed::Delete) => "delete",
            OnList::Do(Deed::Back) => "back",
        }
    }

    /// The id of its button on the page `page`, for the reminder called `name`.
    fn id(self, page: usize, name: &str) -> String {
        format!("{LIST_PREFIX}{}:{page}:{name}", self.key())
    }

    fn parse(custom_id: &str) -> Option<(OnList, usize, &str)> {
        let mut parts = custom_id.strip_prefix(LIST_PREFIX)?.splitn(3, ':');
        let key = parts.next()?;
        let on = OnList::ALL.into_iter().find(|on| on.key() == key)?;
        Some((on, parts.next()?.parse().ok()?, parts.next()?))
    }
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
    if let Some(name) = custom_id.strip_prefix(BACK_PREFIX) {
        return Some((Press::Back, name));
    }
    if let Some(rest) = custom_id.strip_prefix(TAKE_PREFIX) {
        let (n, name) = rest.split_once(':')?;
        return Some((Press::Take(n.parse().ok()?), name));
    }
    let no = custom_id.strip_prefix(NO_PREFIX).map(|n| (Press::No, n));
    no.or_else(|| Some((Press::Cancel, custom_id.strip_prefix(CANCEL_PREFIX)?)))
}

/// A form that corrects a reminder, until it comes back. Kept in memory alone: one of an earlier run,
/// or from before an older record was put back, finds nothing.
pub(super) struct Opened {
    ticket: String,
    /// Of the reminder.
    name: String,
    page: usize,
    /// The time and the words as they were filled in: a field that comes back so was not touched, and
    /// changes nothing, whatever another form has changed meanwhile.
    when: String,
    what: String,
}

fn take_form<D, M>(inner: &Inner<D, M>, ticket: &str) -> Option<Opened> {
    let mut forms = inner.remind_forms.lock().unwrap();
    let at = forms.iter().position(|f| f.ticket == ticket)?;
    forms.remove(at)
}

/// The time in a form that came back.
enum NewTime {
    /// It stands as it was filled in.
    Kept,
    At(Due),
    /// To be asked about.
    Asks(Proposal),
    NoDate,
    Unread,
}

/// A form that came back, as it was read.
pub(super) struct Fix {
    opened: Opened,
    time: NewTime,
    what: String,
}

/// The matter that the time of a form is read with. A time that brings another one holds words of its own.
const THIS: &str = "これ";

/// The time `when` of a form that showed `before`, by the reader of the requests.
fn new_time(when: &str, before: &str, read: impl FnOnce(&str) -> Read) -> NewTime {
    let when = when.trim();
    if when == before {
        return NewTime::Kept;
    }
    let when = when.trim_end_matches(['に', '、', ' ', '\u{3000}']);
    match read(&format!("{when}に、{THIS}のこと言って")) {
        Read::Clear(body, due) if body == THIS => NewTime::At(due),
        Read::Card(p) if p.body == THIS => NewTime::Asks(p),
        Read::Ask(Missing::Date) => NewTime::NoDate,
        _ => NewTime::Unread,
    }
}

/// A message that asks to be reminded or for the list, a press on a reminder's button, or a form that
/// corrects one.
pub(super) enum Arrived {
    List {
        channel: u64,
    },
    /// A press on the list that opens a form.
    OpenForm {
        channel: u64,
        interaction: InteractionRef,
        page: usize,
        name: String,
        stops: Option<StopCount>,
    },
    /// Any other press on the list, which works whatever the gate is. With no `deed` it turns to `page`.
    OnList {
        channel: u64,
        interaction: InteractionRef,
        deed: Option<Deed>,
        page: usize,
        name: String,
    },
    Words {
        channel: u64,
        interaction: InteractionRef,
        /// `None`: no form that is open.
        fix: Option<Fix>,
        stops: Option<StopCount>,
    },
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

/// What of a reminder's `ev` is; `None` for any other event. `stops` are those of a message or a form,
/// counted as it arrived; those of a press are read here, before the clock or anything else that can
/// wait.
pub(super) fn at_arrival<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    ev: &Incoming,
    stops: Option<StopCount>,
) -> Option<Arrived> {
    let read = |text: &str| {
        let words = *inner.time_words.lock().unwrap();
        remind_read::read(text, inner.now(), &inner.zone(), &words)
    };
    match ev {
        Incoming::Message { channel, text, .. } => {
            if super::text::is_reminder_word(text) {
                return Some(Arrived::List { channel: *channel });
            }
            if !remind_read::may_be(text) {
                return None;
            }
            match read(text) {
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
            let counted = || {
                let sent = Some(interaction.id);
                (inner.stops).unless_late(sent, answer::stops_on_arrival(inner))
            };
            if let Some((on, page, name)) = OnList::parse(custom_id) {
                let (channel, interaction, name) =
                    (*channel, interaction.clone(), name.to_string());
                let deed = match on {
                    OnList::Fix => {
                        return Some(Arrived::OpenForm {
                            channel,
                            interaction,
                            page,
                            name,
                            stops: counted(),
                        });
                    }
                    OnList::Page => None,
                    OnList::Do(deed) => Some(deed),
                };
                return Some(Arrived::OnList {
                    channel,
                    interaction,
                    deed,
                    page,
                    name,
                });
            }
            let (press, name) = parse(custom_id)?;
            let stops = match press {
                Press::Take(_) => counted(),
                Press::No | Press::Cancel | Press::Done | Press::Later(_) | Press::Back => None,
            };
            Some(Arrived::Press {
                channel: *channel,
                interaction: interaction.clone(),
                press,
                name: name.to_string(),
                stops,
            })
        }
        Incoming::Words {
            channel,
            interaction,
            custom_id,
            when,
            what,
            ..
        } => {
            // Taken out at once: however often Discord delivers the form, it counts once.
            let opened = take_form(inner, custom_id.strip_prefix(FORM_PREFIX)?);
            Some(Arrived::Words {
                channel: *channel,
                interaction: interaction.clone(),
                fix: opened.map(|opened| Fix {
                    time: new_time(when, &opened.when, read),
                    opened,
                    what: what.trim().to_string(),
                }),
                stops,
            })
        }
        Incoming::Form { .. } => None,
    }
}

/// The step of a request, a press or a form. Its task is not in `inner.work`: a stop does not abort it,
/// it ends by itself.
pub(super) async fn run<D: Discord, M: Model>(inner: Arc<Inner<D, M>>, arrived: Arrived) {
    match arrived {
        Arrived::List { channel } => {
            let dm = list_page(&inner, 0).await.unwrap_or_else(|e| {
                inner
                    .log
                    .line(&format!("the reminders could not be read: {e}"));
                said::reminder_line("remind_list_unread", None)
            });
            say(&inner, channel, dm).await;
        }
        Arrived::OpenForm {
            channel,
            interaction,
            page,
            name,
            stops,
        } => open_form(inner, channel, interaction, page, name, stops).await,
        Arrived::OnList {
            channel,
            interaction,
            deed,
            page,
            name,
        } => on_list(inner, channel, interaction, deed, page, name).await,
        Arrived::Words {
            channel,
            interaction,
            fix,
            stops,
        } => corrected(inner, channel, interaction, fix, stops).await,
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
    // The card of a message that the model answers too.
    let mut beside = None;
    let written = match read {
        Read::NotTaken if seen => Ok(Some(None)),
        Read::Clear(body, due) => {
            let zone = inner.zone();
            let act = move |c: &Connection, now| remember_once(c, &body, due, &zone, now);
            write(&inner, stops, act).await
        }
        Read::Card(p) => {
            let card = write(&inner, stops, move |c, now| propose(c, &p, false, now)).await;
            card.map(|card| card.map(|_| None))
        }
        Read::Both(p) => {
            let card = write(&inner, stops, move |c, now| propose(c, &p, true, now)).await;
            beside = card.as_ref().ok().copied().flatten();
            card.map(|card| card.map(|_| None))
        }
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
        Offer::Answered(beside)
    };
    // Where a request was seen, `hear` says once what a stop left of it (kureha#488).
    let question = stop::Question::new(&inner, channel, &text, stops.map(Began::from));
    let (question, left) = if seen {
        let (question, left) = question.heard();
        (question, Some(left))
    } else {
        (question, None)
    };
    let work = {
        // Compared under the lock that a stop aborts the work under, after it was counted.
        let mut work = inner.work.lock().unwrap();
        if answer::stopped_since(&inner, stops) {
            // Given up here, it has the person told where no request was seen.
            drop(question);
            None
        } else {
            work.retain(|h| !h.is_finished());
            let task = super::run_work(inner.clone(), text, offer, question, stops);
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
    if left.is_some() {
        hear(inner, channel, left, stops, heard).await;
    }
    let _ = work.await;
}

// ---- what the model reads (kureha#373)

/// What a talk's call is told of reminders.
pub(super) enum Offer {
    /// Nothing: there is no record to remember in.
    Nothing,
    /// The program has answered that part, with the card of this reminder if it wrote one.
    Answered(Option<i64>),
    /// How to hand a reminder in, and where what comes of it goes.
    Mark(oneshot::Sender<Heard>),
}

/// How a talk ended. One that a stop ended sends nothing.
pub(super) enum Heard {
    /// The answer, whose parts are all queued by now, the turns the model was handed (none when the
    /// message could not be recorded), and the decisions whose words may be in it. With the question
    /// when the answer had no words: what comes of its lines is then all that is said to it. Last, who
    /// waits for the reminder's number, and for the drop when there is none (kureha#377).
    Answer(
        Taken,
        Vec<Asked>,
        Vec<i64>,
        Option<Box<stop::Question>>,
        Option<oneshot::Sender<i64>>,
    ),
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
    /// With the reminder's number.
    Written(i64),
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
/// know. `left` is there when the program itself saw a request in the message, so that the person hears
/// of it whatever comes: it tells when a stop left the message unanswered. Its task is not in
/// `inner.work`, so a stop does not abort it.
pub(super) async fn hear<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    channel: u64,
    left: Option<oneshot::Receiver<()>>,
    stops: Option<StopCount>,
    heard: oneshot::Receiver<Heard>,
) {
    let told = hear_out(&inner, channel, left.is_some(), stops, heard).await;
    // Once: the word on the reminder says already that kureha was stopped, and to ask again. In a task
    // of its own, as the answer may wait for Discord.
    if let Some(left) = left.filter(|_| !told) {
        tokio::spawn(async move {
            if left.await.is_ok() {
                // No request to be reminded is digits alone.
                inner.unanswered.tell(channel, false);
            }
        });
    }
}

/// [`hear`], up to what became of the message itself; whether it said that a stop came. `seen`: the
/// program saw a request.
async fn hear_out<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    channel: u64,
    seen: bool,
    stops: Option<StopCount>,
    heard: oneshot::Receiver<Heard>,
) -> bool {
    // To whoever's request was seen alone.
    let line = || said::reminder_line("remind_stopped", None);
    let stopped = async || {
        if seen {
            say(inner, channel, line()).await;
        }
        seen
    };
    // What went wrong, past the outbox; whether a stop came. The stops are compared as its place among
    // the replies is taken: once one came since the message, also with a resume since, whoever's request
    // was seen is told of the stop instead, and nobody else is told anything here (kureha#487).
    let unless_stopped = async |dm: Dm| {
        let mut stop = false;
        let decide = || {
            stop = answer::stopped_since(inner, stops);
            if stop { seen.then(line) } else { Some(dm) }
        };
        if let Some((turn, dm)) = inner.outbox.replies.turn_for(decide) {
            super::send_direct(inner, turn, channel, dm).await;
        }
        stop
    };
    let (taken, turns, decisions, question, beside) = match heard.await {
        Ok(Heard::Answer(taken, turns, decisions, question, beside)) => {
            (taken, turns, decisions, question, beside)
        }
        Ok(Heard::NoAnswer) => return seen && unless_stopped(said::reminder_unread()).await,
        Ok(Heard::NotAsked) => return false,
        Err(_) => return stopped().await,
    };
    for dropped in &taken.dropped {
        inner.log.line(&dropped_line(dropped));
    }
    // One of an unknown kind may have been a reminder.
    let others = [decision_answer::KIND, request::KIND];
    let other = |d: &Dropped| d.kind.as_deref().is_some_and(|k| others.contains(&k));
    let dropped = !taken.dropped.iter().all(other);
    let mark = taken.marks.iter().find(|m| m.kind() == KIND);
    let read = mark.and_then(read_mark);
    if mark.is_some() && read.is_none() {
        inner
            .log
            .line("a reminder the model handed in does not read");
    }
    // Behind the answer, in the outbox. A stop can refuse or drop it there: whoever's request was seen
    // is then told past the outbox.
    let hold = Hold::Work(stops.map(Began::from));
    let not_yet = async |question: Option<Box<stop::Question>>| {
        let (told, over) = oneshot::channel();
        let line = said::reminder_line("remind_not_yet", None);
        let delivery = Arc::new(history::Delivery::line(told).to(question.map(|q| *q)));
        inner
            .outbox
            .enqueue_answer_of(hold, channel, vec![line], Vec::new(), delivery);
        seen && over.await.is_err() && stopped().await
    };
    let Some((what, times)) = read else {
        drop(beside);
        return (seen || mark.is_some() || dropped) && not_yet(question).await;
    };
    let written = if turns.is_empty() {
        Err("the message it came with is not in the record".to_string())
    } else {
        let zone = inner.zone();
        let card = move |c: &Connection, now| match decision_answer::all_kept(c, &decisions)? {
            true => propose_read(c, what, &times, &turns, &zone, now),
            false => Ok(Card::Forgotten),
        };
        write(inner, stops, card).await
    };
    // Before anything is said, which can wait for Discord.
    match (beside, &written) {
        (Some(beside), Ok(Some(Card::Written(id)))) => drop(beside.send(*id)),
        (beside, _) => drop(beside),
    }
    match written {
        Ok(Some(Card::Over)) => {
            inner
                .log
                .line("a reminder the model handed in was for a time that is over or never comes");
            return not_yet(question).await;
        }
        // The question goes with it.
        Ok(None) => return stopped().await,
        Ok(Some(Card::Written(_))) => inner.promise_wake.notify_one(),
        Ok(Some(Card::Forgotten)) => inner
            .log
            .line("a reminder the model handed in was dropped: what it was read from is forgotten"),
        Err(e) => {
            inner
                .log
                .line(&format!("a reminder could not be written down: {e}"));
            if unless_stopped(said::reminder_unwritten()).await {
                // The question goes with it, as above.
                return seen;
            }
        }
    }
    // The card comes also after a stop, and the others are no matter of a stop's.
    if let Some(question) = question {
        question.settled();
    }
    false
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
        replaces: None,
    };
    let choices = serde_json::to_string(&choices)?;
    let id = insert(conn, &what, "asked", &choices, None, asked.at(), now)?;
    Ok(Card::Written(id))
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

/// Writes with `f` in one transaction, whatever the gate is.
async fn write_now<D: Discord, M: Model, T: Send + 'static>(
    inner: &Inner<D, M>,
    f: impl FnOnce(&Connection, Timestamp) -> Result<T, Error> + Send + 'static,
) -> Result<T, String> {
    let now = inner.now();
    blocking(inner, move |c| {
        let tx = begin(c)?;
        let done = f(&tx, now)?;
        tx.commit()?;
        Ok(done)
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
    /// The reminder that it corrects (kureha#379), kept when the card ends: a forget of that one takes
    /// the card too. Absent for any other card, and in a row of before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replaces: Option<i64>,
}

/// The reminder that a card with these `choices` corrects.
fn replaced(choices: &str) -> Result<Option<i64>, Error> {
    if choices.is_empty() {
        return Ok(None);
    }
    Ok(serde_json::from_str::<Choices>(choices)?.replaces)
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
    /// Its DM of this time was taken before an older record was put back ([`TOLD_BEFORE`]): the one
    /// made now is that DM sent once more. Read only where a DM is made.
    once_more: bool,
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

    /// What holds of one that is not waiting, told or put off, so that nothing is done to it.
    fn closed(&self) -> Option<Held> {
        match self.state.as_str() {
            "waiting" | "told" | "later" => None,
            "done" => Some(Held::DoneBefore),
            "deleted" => Some(Held::DeletedBefore),
            "cancelled" => Some(Held::CancelledBefore),
            _ => Some(Held::Unknown),
        }
    }

    /// What holds after a press that came too late to change it.
    fn holds(&self, zone: &TimeZone, now: Timestamp) -> Result<Held, Error> {
        if let Some(held) = self.closed() {
            return Ok(held);
        }
        let at = self.time()?;
        Ok(match self.state.as_str() {
            "later" => Held::Later(at),
            "waiting" if instant(at, zone)? > now => Held::Before(at),
            _ => Held::TakenBefore,
        })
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
            let due = match self.once_more {
                true => said::reminder_still_open,
                false => said::reminder_due,
            };
            let mut dm = due(&self.body, &asked, &at, self.late);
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
            _ if choices.replaces.is_some() => said::Asks::Fix {
                past: past.as_deref(),
                many: buttons.len() > 1,
            },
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
            once_more: false,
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

/// The reminder called `name`.
fn named(conn: &Connection, name: &str) -> Result<Option<Row>, Error> {
    Ok(rows(conn, "r.name = ?1", [name])?.into_iter().next())
}

/// The states that owe a DM, without one of that kind and time that Discord took.
const OWED: &str = "r.state IN ('asked', 'waiting', 'told') AND NOT EXISTS (
    SELECT 1 FROM reminder_notice k JOIN notice n ON n.id = k.notice_id
    WHERE k.reminder_id = r.id AND n.state = 'sent'
      AND k.what = CASE r.state WHEN 'asked' THEN 'card' WHEN 'waiting' THEN 'receipt' ELSE 'due' END
      AND k.due_at = CASE r.state WHEN 'asked' THEN '' ELSE r.due_at END)";

/// Whether reminder `id` is a card that still waits and that Discord has not taken yet.
pub(super) fn card_owed(conn: &Connection, id: i64) -> Result<bool, Error> {
    let owed = format!(
        "SELECT EXISTS (SELECT 1 FROM reminder r WHERE r.id = ?1 AND r.state = 'asked' AND {OWED})"
    );
    Ok(conn.query_row(&owed, [id], |r| r.get(0))?)
}

/// Writes down that reminder `id` is `state` now, and why or until when.
fn note(conn: &Connection, now: Timestamp, id: i64, state: &str, more: &str) -> Result<(), Error> {
    let detail = format!("{state} {more}");
    let reference = format!("reminder@{id}");
    store::append(conn, now, REMINDER, &reference, detail.trim_end())
}

/// `made` is the time of the person's message, by which a forget and a card's age go. Returns the number.
fn insert(
    conn: &Connection,
    body: &str,
    state: &str,
    choices: &str,
    at: Option<At>,
    made: Timestamp,
    now: Timestamp,
) -> Result<i64, Error> {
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
    let id = conn.last_insert_rowid();
    note(conn, now, id, state, &until)?;
    Ok(id)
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

/// Writes a card down; its number.
fn propose(conn: &Connection, p: &Proposal, both: bool, now: Timestamp) -> Result<i64, Error> {
    let choices = Choices {
        times: p.times.iter().map(Choice::of).collect(),
        past: p.past.map(|p| p.to_string()),
        both,
        ai: false,
        replaces: None,
    };
    let choices = serde_json::to_string(&choices)?;
    insert(conn, &p.body, "asked", &choices, None, now, now)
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

/// What the name of a deletion begins with once a put-back cut it off from its button (kureha#493).
const CUT_OFF: &str = "again-";

/// Takes the DMs of the reminders and cards that wait, and of the told ones that are open, as not
/// sent, at a start that found an older record (kureha#460): their buttons are refused from now on,
/// and nothing else would bring new ones. The loop then owes each its DM, and sends it once more.
/// A deleted one gets a new name of its deletion, by which the list offers to take it back
/// ([`cut_off`]), and its DMs are taken so too, so that one taken back is owed its DM again.
pub(super) fn renew(conn: &Connection, now: Timestamp) -> Result<(), Error> {
    for row in rows(
        conn,
        "r.state IN ('asked', 'waiting', 'told', 'deleted')",
        [],
    )? {
        drop_queued(conn, row.id, "", now)?;
        if row.state == "deleted" {
            conn.execute(
                "UPDATE reminder_deleted SET name = ?2 WHERE reminder_id = ?1",
                params![row.id, format!("{CUT_OFF}{}", random_hex())],
            )?;
        }
        // `due_before` still says when it was told ([`listed`], [`TOLD_BEFORE`]).
        conn.execute(
            "UPDATE reminder_notice SET what = iif(what = 'due', 'due_before', 'before')
             WHERE reminder_id = ?1 AND what IN ('card', 'receipt', 'due')",
            params![row.id],
        )?;
    }
    Ok(())
}

/// A deletion that a put-back cut off from its button and that can still be taken back.
pub(super) struct CutOff {
    row: Row,
    /// Of the deletion, in its button.
    deletion: String,
    until: Timestamp,
}

/// Those of them at `now`. The DM of the start names how many they are, the list each one.
pub(super) fn cut_off(conn: &Connection, now: Timestamp) -> Result<Vec<CutOff>, Error> {
    let found: Vec<(i64, String, String)> = conn
        .prepare("SELECT reminder_id, name, until FROM reminder_deleted WHERE name GLOB ?1")?
        .query_map([format!("{CUT_OFF}*")], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (id, deletion, until) in found {
        let until = parse_time(&until)?;
        let row = rows(conn, "r.id = ?1 AND r.state = 'deleted'", [id])?;
        if let Some(row) = row.into_iter().next()
            && until > now
        {
            out.push(CutOff {
                row,
                deletion,
                until,
            });
        }
    }
    Ok(out)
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

/// Takes back what of reminder `id` is on its way: its DMs, the morning lists that name it, and the
/// open cards that would correct it. For a change of its words: a DM of the same kind and time made
/// after this waits for none of the dropped ones.
fn withdraw(conn: &Connection, id: i64, now: Timestamp) -> Result<(), Error> {
    conn.execute(
        "UPDATE reminder_notice SET what = 'past' WHERE reminder_id = ?1
             AND notice_id IN (SELECT id FROM notice WHERE state = 'queued')",
        [id],
    )?;
    drop_queued(conn, id, "", now)?;
    drop_lists(conn, id, "the reminder changed", now)?;
    end_cards(conn, id, now)
}

/// Ends the open cards that would correct reminder `id`.
fn end_cards(conn: &Connection, id: i64, now: Timestamp) -> Result<(), Error> {
    for card in rows(conn, "r.state = 'asked'", [])? {
        if replaced(&card.choices)? == Some(id) {
            end(conn, card.id, "lapsed", None, now)?;
        }
    }
    Ok(())
}

/// Ends reminder `id` untold, and empties its words; of a card that corrects another one the link to
/// that stays. A card that gave way to an equal reminder keeps the time `at` that one waits for.
fn end(
    conn: &Connection,
    id: i64,
    state: &str,
    at: Option<At>,
    now: Timestamp,
) -> Result<(), Error> {
    empty_notices(conn, id, now)?;
    let choices: String =
        conn.query_row("SELECT choices FROM reminder WHERE id = ?1", [id], |r| {
            r.get(0)
        })?;
    let link = match replaced(&choices)? {
        Some(target) => serde_json::to_string(&Choices {
            times: Vec::new(),
            past: None,
            both: false,
            ai: false,
            replaces: Some(target),
        })?,
        None => String::new(),
    };
    conn.execute(
        "UPDATE reminder SET state = ?2, body = '', choices = ?5,
             due_at = coalesce(?3, due_at), due_local = coalesce(?4, due_local) WHERE id = ?1",
        params![
            id,
            state,
            at.map(|a| a.0.to_string()),
            at.and_then(|a| a.1).map(|l| l.to_string()),
            link
        ],
    )?;
    note(conn, now, id, state, "")
}

/// The morning lists that name reminder `id`.
fn lists_of(conn: &Connection, id: i64) -> Result<Vec<i64>, Error> {
    let lists = conn
        .prepare("SELECT DISTINCT notice_id FROM reminder_listed WHERE reminder_id = ?1")?
        .query_map([id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(lists)
}

/// Drops every morning list that names reminder `id` and is still `queued`. Its slot is open again, so
/// that the list is made anew. Returns how many there were.
fn drop_lists(conn: &Connection, id: i64, why: &str, now: Timestamp) -> Result<usize, Error> {
    let mut back = 0;
    for list in lists_of(conn, id)? {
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
                why,
            )?;
        }
    }
    Ok(back)
}

/// Empties every morning list that names reminder `id`, as the forget of a mail does, and drops those
/// still `queued` ([`drop_lists`]), whose count it returns.
fn empty_lists(conn: &Connection, id: i64, why: &str, now: Timestamp) -> Result<usize, Error> {
    let back = drop_lists(conn, id, why, now)?;
    for list in lists_of(conn, id)? {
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
    /// The reminders that waited for their time, or were told, done or deleted a short time ago.
    pub count: usize,
    /// Those of them whose time had not come.
    pub to_come: usize,
    /// The morning lists that named one and were still to be sent.
    pub lists: usize,
}

/// Deletes every reminder made before `before`, in any state, with the words in the rows of its DMs
/// and of the morning lists that name it, and with every card that corrects it, whenever that was
/// made.
pub(crate) fn forget_before(
    conn: &Connection,
    before: Timestamp,
    now: Timestamp,
) -> Result<Forgotten, Error> {
    let mut out = Forgotten::default();
    let mut gone = HashSet::new();
    // By id: a card is made after the reminder that it corrects.
    for row in rows(conn, "true", [])? {
        let target = replaced(&row.choices)?;
        if row.made_at >= before && !target.is_some_and(|t| gone.contains(&t)) {
            continue;
        }
        let id = row.id;
        gone.insert(id);
        let waiting = matches!(row.state.as_str(), "waiting" | "later");
        let kept = matches!(row.state.as_str(), "told" | "done" | "deleted");
        out.count += usize::from(waiting || kept);
        if waiting && row.at.map(|a| a.0) > Some(now) {
            out.to_come += 1;
        }
        empty_notices(conn, id, now)?;
        out.lists += empty_lists(conn, id, "withdrawn by forget", now)?;
        conn.execute("DELETE FROM reminder_deleted WHERE reminder_id = ?1", [id])?;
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

/// What holds after a press or a form.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Held {
    /// Of the reminder's time, with the name of the deletion.
    Deleted(At, String),
    DeletedBefore,
    /// Taken back.
    Back(At),
    /// Corrected; it is told at that time.
    Fixed(At),
    /// What this entry of the text table says.
    Line(&'static str),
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

/// Whether the press or form `id` is newer than every one that changed `reminder` so far, which it is
/// then written down as.
///
/// The last press holds. Discord's ids grow with time, so one that is not newer than the newest of
/// this reminder came before it, or is the same one delivered again: it changes nothing.
fn newer(conn: &Connection, reminder: i64, id: u64) -> Result<bool, Error> {
    let newest = conn.execute(
        "INSERT INTO reminder_press (reminder_id, account, newest) VALUES (?1, ?2, ?3)
         ON CONFLICT (reminder_id) DO UPDATE SET newest = excluded.newest
             WHERE excluded.newest > newest",
        params![reminder, ACCOUNT, id as i64],
    )?;
    Ok(newest > 0)
}

/// The press `id` on "done" (`later` is `None`) or on a time, on the DM that told the reminder called
/// `name` or on the list; in its transaction.
fn settle(
    conn: &Connection,
    later: Option<Later>,
    name: &str,
    id: u64,
    zone: &TimeZone,
    now: Timestamp,
) -> Result<Held, Error> {
    let Some(row) = named(conn, name)? else {
        return Ok(Held::Unknown);
    };
    if !matches!(row.state.as_str(), "told" | "later" | "done") {
        return Ok(row.closed().unwrap_or(Held::Unknown));
    }
    if !newer(conn, row.id, id)? {
        return row.holds(zone, now);
    }
    let Some(later) = later else {
        if row.state == "done" {
            return Ok(Held::DoneBefore);
        }
        drop_queued(conn, row.id, "due", now)?;
        drop_lists(conn, row.id, "the reminder changed", now)?;
        end_cards(conn, row.id, now)?;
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
    drop_lists(conn, row.id, "the reminder changed", now)?;
    again(conn, &row, at)?;
    note(conn, now, row.id, "later", &format!("due={}", at.0))?;
    Ok(Held::Later(at))
}

/// Writes that the reminder `row`, which was told, is told again at `at`.
fn again(conn: &Connection, row: &Row, at: At) -> Result<(), Error> {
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
    Ok(())
}

/// The press `id` that deletes the reminder called `name`, for 24 hours to be taken back.
fn delete(
    conn: &Connection,
    name: &str,
    id: u64,
    zone: &TimeZone,
    now: Timestamp,
) -> Result<Held, Error> {
    let Some(row) = named(conn, name)? else {
        return Ok(Held::Unknown);
    };
    if let Some(held) = row.closed() {
        return Ok(held);
    }
    if !newer(conn, row.id, id)? {
        return row.holds(zone, now);
    }
    withdraw(conn, row.id, now)?;
    let until = now
        .checked_add(BACK_FOR)
        .map_err(|e| Error::Command(format!("no such time: {e}")))?;
    let deletion = random_hex();
    conn.execute(
        "INSERT INTO reminder_deleted (reminder_id, account, name, was, until)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![row.id, ACCOUNT, deletion, row.state, until.to_string()],
    )?;
    conn.execute(
        "UPDATE reminder SET state = 'deleted' WHERE id = ?1",
        [row.id],
    )?;
    note(conn, now, row.id, "deleted", &format!("until={until}"))?;
    Ok(Held::Deleted(row.time()?, deletion))
}

/// The press `id` that takes back the deletion called `deletion`: the reminder is as it was, and the
/// loop finds what it is owed.
fn take_back(
    conn: &Connection,
    deletion: &str,
    id: u64,
    zone: &TimeZone,
    now: Timestamp,
) -> Result<Held, Error> {
    let found: Option<(i64, String, String)> = conn
        .query_row(
            "SELECT reminder_id, was, until FROM reminder_deleted WHERE name = ?1",
            [deletion],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((reminder, was, until)) = found else {
        return Ok(Held::Line("remind_back_used"));
    };
    let Some(row) = rows(conn, "r.id = ?1", [reminder])?.into_iter().next() else {
        return Ok(Held::Unknown);
    };
    if row.state != "deleted" || now >= parse_time(&until)? {
        return Ok(Held::Line("remind_back_over"));
    }
    if !newer(conn, row.id, id)? {
        return row.holds(zone, now);
    }
    conn.execute(
        "DELETE FROM reminder_deleted WHERE reminder_id = ?1",
        [row.id],
    )?;
    conn.execute(
        "UPDATE reminder SET state = ?2 WHERE id = ?1",
        params![row.id, was],
    )?;
    note(conn, now, row.id, &was, "taken back")?;
    Ok(Held::Back(row.time()?))
}

/// The words `raw` of a form that opened with `shown`, for a reminder whose words are `there` now; or
/// the line that says what is wrong with them. When they were not touched those there stay, whatever
/// they are.
fn new_words(raw: &str, shown: &str, there: &str) -> Result<String, &'static str> {
    if raw == shown.trim() {
        return Ok(there.to_string());
    }
    if raw.contains(['\n', '\r']) {
        return Err("remind_fix_lines");
    }
    let Some(words) = said::reminder_words(raw) else {
        return Err("remind_fix_hidden");
    };
    if !words.chars().any(char::is_alphanumeric) {
        return Err("remind_fix_no_words");
    }
    if words.chars().count() > LONGEST_WORDS {
        return Err("remind_fix_long");
    }
    if pin::may_be_one(&words) {
        return Err("remind_fix_digits");
    }
    Ok(words)
}

/// The form `id` that corrects a reminder. A time that is not settled writes a card, and changes
/// nothing yet; it is written only while the reminder is there and open, so that no word of a form that
/// came too late is kept.
fn correct(
    conn: &Connection,
    fix: &Fix,
    id: u64,
    zone: &TimeZone,
    now: Timestamp,
) -> Result<Held, Error> {
    let Some(row) = named(conn, &fix.opened.name)? else {
        return Ok(Held::Unknown);
    };
    if let Some(held) = row.closed() {
        return Ok(held);
    }
    let body = match new_words(&fix.what, &fix.opened.what, &row.body) {
        Ok(body) => body,
        Err(why) => return Ok(Held::Line(why)),
    };
    let (at, asks) = match &fix.time {
        NewTime::NoDate => return Ok(Held::Line("remind_fix_no_date")),
        NewTime::Unread => return Ok(Held::Line("remind_fix_unread")),
        NewTime::Kept if body == row.body => return Ok(Held::Line("remind_fix_same")),
        NewTime::Kept => (None, None),
        NewTime::At(due) => (Some((due.at, due.local)), None),
        NewTime::Asks(p) => (None, Some(p)),
    };
    if !newer(conn, row.id, id)? {
        return row.holds(zone, now);
    }
    let Some(p) = asks else {
        return replace(conn, &row, &body, at, now);
    };
    end_cards(conn, row.id, now)?;
    let choices = serde_json::to_string(&Choices {
        times: p.times.iter().map(Choice::of).collect(),
        past: p.past.map(|p| p.to_string()),
        both: false,
        ai: false,
        replaces: Some(row.id),
    })?;
    insert(conn, &body, "asked", &choices, None, now, now)?;
    Ok(Held::Line("remind_fix_asked"))
}

/// Gives the open reminder `row` the words `body` and, unless it is `None`, the time `at`. Its name and
/// the time it was asked at stay: the buttons of its older DMs work on it, and a forget reaches it as
/// before.
fn replace(
    conn: &Connection,
    row: &Row,
    body: &str,
    at: Option<At>,
    now: Timestamp,
) -> Result<Held, Error> {
    withdraw(conn, row.id, now)?;
    conn.execute(
        "UPDATE reminder SET body = ?2 WHERE id = ?1",
        params![row.id, body],
    )?;
    let Some(at) = at else {
        note(conn, now, row.id, &row.state, "corrected")?;
        return Ok(Held::Line("remind_fixed_words"));
    };
    let state = if row.state == "waiting" {
        let (due, was) = (at.0.to_string(), row.time()?.0.to_string());
        conn.execute(
            "UPDATE reminder SET due_at = ?2, due_local = ?3, late = 0 WHERE id = ?1",
            params![row.id, due, at.1.map(|l| l.to_string())],
        )?;
        // The receipt that went goes with it, so that no second one is owed.
        conn.execute(
            "UPDATE reminder_notice SET due_at = ?2
             WHERE reminder_id = ?1 AND what = 'receipt' AND due_at = ?3",
            params![row.id, due, was],
        )?;
        "waiting"
    } else {
        again(conn, row, at)?;
        "later"
    };
    note(conn, now, row.id, state, &format!("corrected due={}", at.0))?;
    Ok(Held::Fixed(at))
}

/// The press `id` on the receipt of the reminder called `name` that cancels it.
fn cancel(
    conn: &Connection,
    name: &str,
    id: u64,
    zone: &TimeZone,
    now: Timestamp,
) -> Result<Held, Error> {
    let row = named(conn, name)?.filter(|r| r.state == "waiting");
    if let Some(row) = &row
        && !newer(conn, row.id, id)?
    {
        return row.holds(zone, now);
    }
    let held = act(conn, Press::Cancel, name, zone, now)?;
    if let (Some(row), Held::Cancelled(_)) = (row, &held) {
        end_cards(conn, row.id, now)?;
    }
    Ok(held)
}

/// The press `press`, whose id is `id`, on the card called `name`: one that would correct a reminder
/// changes that one, and never becomes one itself.
fn on_card(
    conn: &Connection,
    press: Press,
    name: &str,
    id: u64,
    zone: &TimeZone,
    now: Timestamp,
) -> Result<Held, Error> {
    let Some(card) = named(conn, name)? else {
        return Ok(Held::Unknown);
    };
    let Some(target) = replaced(&card.choices)? else {
        return act(conn, press, name, zone, now);
    };
    let ended = Held::Line("remind_fix_ended");
    match (press, card.state.as_str()) {
        (Press::No, "asked") => {
            end(conn, card.id, "declined", None, now)?;
            Ok(Held::Line("remind_fix_declined"))
        }
        (Press::Take(n), "asked") => {
            let choices: Choices = serde_json::from_str(&card.choices)?;
            let Some(choice) = choices.times.get(n) else {
                return Ok(Held::Unknown);
            };
            let chosen = choice.at()?;
            let at = (instant(chosen, zone)?, chosen.1);
            let row = rows(conn, "r.id = ?1", [target])?.into_iter().next();
            let Some(row) = row else {
                end(conn, card.id, "lapsed", None, now)?;
                return Ok(Held::Unknown);
            };
            if let Some(held) = row.closed() {
                end(conn, card.id, "lapsed", None, now)?;
                return Ok(held);
            }
            if !newer(conn, row.id, id)? {
                return row.holds(zone, now);
            }
            // Refused only now: a refused press is the last one too.
            if card.old(now) {
                end(conn, card.id, "lapsed", None, now)?;
                return Ok(ended);
            }
            if at.0 <= now {
                return Ok(Held::Line("remind_fix_past"));
            }
            end(conn, card.id, "lapsed", Some(at), now)?;
            replace(conn, &row, &card.body, Some(at), now)
        }
        (_, "declined") => Ok(Held::Line("remind_fix_declined")),
        (_, "lapsed") if card.at.is_some() => Ok(Held::Line("remind_fixed_before")),
        _ => Ok(ended),
    }
}

/// The press `press` on a card or a receipt of the reminder called `name`, in its transaction.
fn act(
    conn: &Connection,
    press: Press,
    name: &str,
    zone: &TimeZone,
    now: Timestamp,
) -> Result<Held, Error> {
    let Some(row) = named(conn, name)? else {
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
        (_, "deleted") => Held::DeletedBefore,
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
            Held::Deleted(at, deletion) => {
                let label = laid("remind_back_label", &[]);
                let back = button(format!("{BACK_PREFIX}{deletion}"), label);
                let at = shown_at(&at, inner);
                return said::reminder_line_with("remind_deleted", Some(&at), vec![back]);
            }
            Held::DeletedBefore => ("remind_deleted_before", None),
            Held::Back(at) => ("remind_back", Some(at)),
            Held::Fixed(at) => ("remind_fixed", Some(at)),
            Held::Line(name) => (name, None),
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

/// What the person reads of a press or a form that was `done`; `stopped` when a stop held it back.
fn outcome<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    done: Result<Option<Held>, String>,
    stopped: &str,
) -> Dm {
    match done {
        Ok(Some(held)) => held.said(inner),
        Ok(None) => said::reminder_line(stopped, None),
        Err(e) => {
            inner.log.line(&format!(
                "a reminder's press could not be written down: {e}"
            ));
            said::reminder_line("remind_press_unwritten", None)
        }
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
        Press::Back => take_back(c, &name, id, &zone, now),
        Press::Cancel => cancel(c, &name, id, &zone, now),
        Press::Take(_) | Press::No => on_card(c, press, &name, id, &zone, now),
    };
    let done = match press {
        Press::Take(_) => write(&inner, stops, act).await,
        // These work at a closed gate, as a put-off does.
        Press::No | Press::Cancel | Press::Done | Press::Later(_) | Press::Back => {
            write_now(&inner, act).await.map(Some)
        }
    };
    let dm = outcome(&inner, done, "remind_stopped");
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

// ---- the list (kureha#379)

/// The page `page` of the list, or the last one when there are fewer: the reminders that wait, were
/// told or were put off, the earliest first; behind them the deletions that a put-back cut off from
/// their button (kureha#493), in the same order.
fn page_of(conn: &Connection, page: usize, zone: &TimeZone, now: Timestamp) -> Result<Dm, Error> {
    let mut open = Vec::new();
    for row in rows(conn, "r.state IN ('waiting', 'told', 'later')", [])? {
        open.push((instant(row.time()?, zone)?, row));
    }
    open.sort_by_key(|(at, row)| (*at, row.id));
    let mut gone = Vec::new();
    for c in cut_off(conn, now)? {
        gone.push((instant(c.row.time()?, zone)?, c));
    }
    gone.sort_by_key(|(at, c)| (*at, c.row.id));
    let (opens, gones) = (open.len(), gone.len());
    let total = opens + gones;
    let page = page.min(total.saturating_sub(1) / PAGE);
    let all = open.into_iter().map(|(_, row)| (row, None));
    let all = all.chain(
        gone.into_iter()
            .map(|(_, c)| (c.row, Some((c.deletion, c.until)))),
    );
    let mut entries = Vec::new();
    for (n, (row, deleted)) in all.enumerate().skip(page * PAGE).take(PAGE) {
        let number = n + 1;
        let at = shown(local(row.time()?, zone), now, zone);
        let one = |on: OnList, name: &str, label: &str| {
            let label = laid(label, &[("n", number.to_string())]);
            button(on.id(page, name), label)
        };
        let mut buttons = Vec::new();
        let when = if let Some((deletion, until)) = deleted {
            let back = OnList::Do(Deed::Back);
            buttons.push(one(back, &deletion, "remind_list_back_label"));
            let until = shown(zone.to_datetime(until), now, zone);
            laid("remind_list_deleted", &[("at", at), ("until", until)])
        } else {
            if row.state != "waiting" {
                let done = OnList::Do(Deed::Done);
                buttons.push(one(done, &row.name, "remind_list_done_label"));
            }
            buttons.push(one(OnList::Fix, &row.name, "remind_list_fix_label"));
            let delete = OnList::Do(Deed::Delete);
            buttons.push(one(delete, &row.name, "remind_list_delete_label"));
            let when = match row.state.as_str() {
                "waiting" => "remind_kept_at",
                "later" => "laid_open_again",
                _ => "remind_list_told",
            };
            laid(when, &[("at", at)])
        };
        entries.push(remembered::Entry {
            number,
            when,
            body: row.body,
            buttons,
        });
    }
    let turn = |to: usize, label: &str| button(OnList::Page.id(to, ""), laid(label, &[]));
    let mut pages = Vec::new();
    if page > 0 {
        pages.push(turn(page - 1, "remind_list_before_label"));
    }
    if (page + 1) * PAGE < total {
        pages.push(turn(page + 1, "remind_list_after_label"));
    }
    Ok(match gones {
        0 => remembered::list(opens, &entries, pages),
        _ => remembered::list_with(opens, gones, &entries, pages),
    })
}

async fn list_page<D: Discord, M: Model>(inner: &Inner<D, M>, page: usize) -> Result<Dm, String> {
    let (zone, now) = (inner.zone(), inner.now());
    blocking(inner, move |c| page_of(c, page, &zone, now)).await
}

/// Acknowledges a press on the list, or its form, whose list is then edited in its place; whether
/// Discord took it.
fn acknowledge<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    interaction: &InteractionRef,
) -> JoinHandle<bool> {
    let (inner, interaction) = (inner.clone(), interaction.clone());
    tokio::spawn(async move {
        let ack = inner.discord.acknowledge(&interaction);
        let why = match tokio::time::timeout(ACK_WAIT, ack).await {
            Ok(Ok(())) => return true,
            Ok(Err(e)) => e,
            Err(_) => "no answer in time".to_string(),
        };
        inner.log.line(&format!("acknowledge failed: {why}"));
        false
    })
}

/// Draws the list anew, as the record is now, in the place of the one that was pressed.
async fn redraw<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    interaction: &InteractionRef,
    page: usize,
) {
    // One at a time, each read within: so the last to be drawn is never the older one.
    let _drawing = inner.remind_drawing.lock().await;
    let dm = match list_page(inner, page).await {
        Ok(dm) => dm,
        Err(e) => {
            return inner
                .log
                .line(&format!("the reminders could not be read: {e}"));
        }
    };
    let Some(laid) = dm.laying.laid(dm.plain.clone()) else {
        return;
    };
    let edit = inner.discord.answer_deferred(interaction, laid);
    let why = match tokio::time::timeout(super::LAID_WAIT, edit).await {
        Ok(Ok(())) => return,
        Ok(Err(super::LaidError::Refused(e))) => {
            // It took nothing: the list comes as a new DM, in its plain form.
            let sent = inner.discord.followup(interaction, dm.plain).await;
            match sent {
                Ok(()) => format!("refused, sent as plain text: {e}"),
                Err(other) => format!("refused: {e}; as plain text: {other}"),
            }
        }
        Ok(Err(super::LaidError::Failed(e))) => e,
        Err(_) => "no answer in time".to_string(),
    };
    inner
        .log
        .line(&format!("the list of the reminders was not edited: {why}"));
}

/// Ends a press on the list or its form: once it is acknowledged (`ack`), draws the page `page` in its
/// place and says `line`. Where Discord did not take the acknowledgement the line goes to the DM.
async fn finish<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    channel: u64,
    interaction: &InteractionRef,
    ack: JoinHandle<bool>,
    page: Option<usize>,
    line: Option<Dm>,
) {
    let taken = ack.await.unwrap_or(false);
    if let Some(page) = page
        && taken
    {
        redraw(inner, interaction, page).await;
    }
    let Some(line) = line else {
        return;
    };
    let to = match taken {
        true => Origin::Interaction(interaction.clone(), channel),
        false => Origin::Channel(channel),
    };
    if let Err(e) = super::answer_past_stop(inner, &to, line).await {
        inner.log.line(&format!("reply to the press failed: {e}"));
    }
}

/// A press on the list: does `deed` to the reminder called `name`, and shows the page `page`.
async fn on_list<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    channel: u64,
    interaction: InteractionRef,
    deed: Option<Deed>,
    page: usize,
    name: String,
) {
    // Beside the write, which waits for nothing of Discord.
    let ack = acknowledge(&inner, &interaction);
    let (zone, id) = (inner.zone(), interaction.id);
    let line = match deed {
        None => None,
        Some(deed) => {
            let act = move |c: &Connection, now| match deed {
                Deed::Done => settle(c, None, &name, id, &zone, now),
                Deed::Delete => delete(c, &name, id, &zone, now),
                Deed::Back => take_back(c, &name, id, &zone, now),
            };
            let done = write_now(&inner, act).await.map(Some);
            Some(outcome(&inner, done, "remind_stopped"))
        }
    };
    finish(&inner, channel, &interaction, ack, Some(page), line).await;
    inner.promise_wake.notify_one();
}

/// The time of `row` as a form shows it, in words that the reader reads.
fn filled_in(row: &Row, zone: &TimeZone) -> Result<String, Error> {
    let at = local(row.time()?, zone);
    let (month, day) = (at.month(), at.day());
    Ok(format!("{month}月{day}日{}", clock(at.time())))
}

/// A press that opens the form of the reminder called `name`. The form is the first answer to it, so
/// nothing is acknowledged before.
async fn open_form<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    channel: u64,
    interaction: InteractionRef,
    page: usize,
    name: String,
    stops: Option<StopCount>,
) {
    let found = if answer::stopped_since(&inner, stops) {
        Ok(None)
    } else {
        let row = blocking(&inner, move |c| named(c, &name)).await;
        row.map(|row| Some(row.ok_or(Held::Unknown)))
    };
    let done = match found {
        Ok(Some(Ok(row))) => match (row.closed(), filled_in(&row, &inner.zone())) {
            (Some(held), _) => Ok(Some(held)),
            (None, Err(e)) => Err(e.to_string()),
            (None, Ok(when)) => return ask(&inner, channel, &interaction, page, row, when).await,
        },
        Ok(Some(Err(held))) => Ok(Some(held)),
        Ok(None) => Ok(None),
        Err(e) => Err(e),
    };
    let line = outcome(&inner, done, "remind_fix_stopped");
    let ack = acknowledge(&inner, &interaction);
    finish(&inner, channel, &interaction, ack, Some(page), Some(line)).await;
}

/// Opens the form for `row`, whose time it shows as `when`.
async fn ask<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    channel: u64,
    interaction: &InteractionRef,
    page: usize,
    row: Row,
    when: String,
) {
    let ticket = random_hex();
    let field = |label: &str, value: String, most: usize| super::Field {
        label: laid(label, &[]),
        value,
        most: most as u16,
    };
    let form = super::WordsForm {
        custom_id: format!("{FORM_PREFIX}{ticket}"),
        title: laid("remind_fix_title", &[]),
        when: field("remind_fix_when", when.clone(), 100),
        // Discord may count a character as two; the program itself says when there are too many.
        what: field("remind_fix_what", row.body.clone(), 2 * LONGEST_WORDS),
    };
    {
        let mut forms = inner.remind_forms.lock().unwrap();
        if forms.len() == FORMS {
            forms.pop_front();
        }
        forms.push_back(Opened {
            ticket,
            name: row.name,
            page,
            when,
            what: row.body,
        });
    }
    let asked = inner.discord.ask_words(interaction, form);
    match tokio::time::timeout(ACK_WAIT, asked).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            inner.log.line(&format!("a form was not opened: {e}"));
            say(
                inner,
                channel,
                said::reminder_line("remind_fix_unopened", None),
            )
            .await;
        }
        // It may be open, and then it works.
        Err(_) => inner.log.line("a form was not opened: no answer in time"),
    }
}

/// A form that came back. It is held to the stops counted as it arrived, as a request is.
async fn corrected<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    channel: u64,
    interaction: InteractionRef,
    fix: Option<Fix>,
    stops: Option<StopCount>,
) {
    let ack = acknowledge(&inner, &interaction);
    let (page, line) = match fix {
        None => (None, said::reminder_line("remind_fix_gone", None)),
        Some(fix) => {
            let (page, zone, id) = (fix.opened.page, inner.zone(), interaction.id);
            let act = move |c: &Connection, now| correct(c, &fix, id, &zone, now);
            let done = write(&inner, stops, act).await;
            (Some(page), outcome(&inner, done, "remind_fix_stopped"))
        }
    };
    finish(&inner, channel, &interaction, ack, page, Some(line)).await;
    // After the answer, which so comes before the card.
    inner.promise_wake.notify_one();
}

// ---- the loop

/// What one look at the record found.
#[derive(Default)]
struct Look {
    /// When the next one is due, a card gets old or a deletion can be taken back no more.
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
            "SELECT EXISTS (SELECT 1 FROM reminder
                            WHERE state IN ('asked', 'waiting', 'later', 'deleted'))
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
    let deleted: Vec<(i64, String)> = tx
        .prepare(
            "SELECT r.id, d.until FROM reminder r JOIN reminder_deleted d ON d.reminder_id = r.id
             WHERE r.state = 'deleted' ORDER BY r.id",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (id, until) in deleted {
        let until = parse_time(&until)?;
        if until > now {
            soonest(until);
            continue;
        }
        // It can be taken back no more, and its words go.
        end(&tx, id, "cancelled", None, now)?;
        empty_lists(&tx, id, "the reminder was deleted", now)?;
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
        if row.state == "told" {
            let sql = format!("SELECT {TOLD_BEFORE} FROM reminder r WHERE r.id = ?1");
            row.once_more = tx.query_row(&sql, [row.id], |r| r.get(0))?;
        }
        if row.state == "told"
            && !row.late
            && !row.once_more
            && now.duration_since(row.time()?.0) > LATE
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

    /// A form of reminder 1 that opened with `shown` as its words and came back with `what`.
    fn fix(conn: &Connection, shown: &str, what: &str, time: NewTime) -> Fix {
        let row = rows(conn, "r.id = 1", []).unwrap().remove(0);
        Fix {
            opened: Opened {
                ticket: String::new(),
                name: row.name,
                page: 0,
                when: String::new(),
                what: shown.to_string(),
            },
            time,
            what: what.to_string(),
        }
    }

    /// Two forms were open: the field that one leaves alone does not undo what the other changed.
    #[test]
    fn a_form_changes_only_the_field_that_was_touched() {
        let conn = db("remind-two-forms");
        let now = at("2026-12-26T10:00");
        let request = "15:00に、振込のこと言って";
        ask(&conn, request, now, &TimeWords::default());
        let words = fix(&conn, "振込", "家賃", NewTime::Kept);
        correct(&conn, &words, 1, &zone(9), now).unwrap();
        let five = (at("2026-12-26T17:00"), None);
        let due = Due {
            at: five.0,
            local: five.1,
        };
        let time = fix(&conn, "振込", "振込", NewTime::At(due));
        let held = correct(&conn, &time, 2, &zone(9), now).unwrap();
        assert_eq!(held, Held::Fixed(five));
        let row = rows(&conn, "r.id = 1", []).unwrap().remove(0);
        assert_eq!((&*row.body, row.at), ("家賃", Some(five)));
    }

    /// "Done" ends the open card that would correct the reminder, whose words go; the queued DM too.
    #[test]
    fn done_ends_the_card_of_a_correction() {
        let conn = db("remind-done-card");
        let words = TimeWords::default();
        let now = at("2026-12-26T10:00");
        ask(&conn, "10:01に、振込のこと言って", now, &words);
        let then = at("2026-12-26T10:01");
        assert_eq!(handed(&conn, then), [(1, "due".to_string())]);
        sent(&conn);
        ask(&conn, "夕方に、家賃のこと言って", then, &words);
        let link = r#"{"times":[],"past":null,"both":false,"replaces":1}"#;
        conn.execute("UPDATE reminder SET choices = ?1 WHERE id = 2", [link])
            .unwrap();
        let row = rows(&conn, "r.id = 1", []).unwrap().remove(0);
        let held = settle(&conn, None, &row.name, 1, &zone(9), then).unwrap();
        assert_eq!(held, Held::Done);
        let card = rows(&conn, "r.id = 2", []).unwrap().remove(0);
        assert_eq!((&*card.state, &*card.body), ("lapsed", ""));
        assert_eq!(handed(&conn, then), []);
    }

    /// The last press holds, a refused one too: after one on a time that is over, an older one of the
    /// same card that comes later changes nothing.
    #[test]
    fn a_refused_press_on_the_card_of_a_correction_is_the_last_one_too() {
        let conn = db("remind-card-order");
        let words = TimeWords::default();
        let asked = at("2026-12-26T10:00");
        ask(&conn, "15:00に、振込のこと言って", asked, &words);
        ask(&conn, "夕方に、家賃のこと言って", asked, &words);
        let (over, five) = (at("2026-12-26T10:30"), at("2026-12-26T17:00"));
        let time = |at: Timestamp| Choice {
            at: at.to_string(),
            local: None,
        };
        let choices = Choices {
            times: vec![time(over), time(five)],
            past: None,
            both: false,
            ai: false,
            replaces: Some(1),
        };
        let choices = serde_json::to_string(&choices).unwrap();
        conn.execute("UPDATE reminder SET choices = ?1 WHERE id = 2", [choices])
            .unwrap();
        let name = rows(&conn, "r.id = 2", []).unwrap().remove(0).name;
        let now = at("2026-12-26T11:00");
        let press = |n, id| on_card(&conn, Press::Take(n), &name, id, &zone(9), now).unwrap();
        assert_eq!(press(0, 5), Held::Line("remind_fix_past"));
        assert!(matches!(press(1, 4), Held::Before(_)));
        let row = rows(&conn, "r.id = 1", []).unwrap().remove(0);
        assert_eq!(row.at.unwrap().0, at("2026-12-26T15:00"));
        // A newer one is taken.
        assert_eq!(press(1, 6), Held::Fixed((five, None)));
    }

    /// A told one that comes once more after an older record was put back (kureha#480): new words do
    /// not make it a late one, and a new time leaves none of its earlier DMs to be taken for the new.
    #[test]
    fn a_correction_after_a_renewal_keeps_and_then_ends_what_told_it_before() {
        let conn = db("remind-renew-fix");
        let words = TimeWords::default();
        let now = at("2026-12-26T10:00");
        ask(&conn, "10:01に、振込のこと言って", now, &words);
        let due = [(1, "due".to_string())];
        assert_eq!(handed(&conn, at("2026-12-26T10:01")), due);
        sent(&conn);
        let now = at("2026-12-26T14:00");
        renew(&conn, now).unwrap();
        assert_eq!(handed(&conn, now), due);
        // Still queued as the words change.
        let form = fix(&conn, "振込", "家賃", NewTime::Kept);
        correct(&conn, &form, 1, &zone(9), now).unwrap();
        assert_eq!(handed(&conn, now), due);
        assert!(!rows(&conn, "r.id = 1", []).unwrap().remove(0).late);
        sent(&conn);
        let five = Due {
            at: at("2026-12-26T17:00"),
            local: None,
        };
        let form = fix(&conn, "家賃", "家賃", NewTime::At(five));
        correct(&conn, &form, 2, &zone(9), now).unwrap();
        let sql = "SELECT count(*) FROM reminder_notice WHERE what IN ('due', 'due_before')";
        let left: i64 = conn.query_row(sql, [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
        assert_eq!(handed(&conn, now), []);
        assert_eq!(handed(&conn, at("2026-12-26T17:00")), due);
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
