//! The yes and no buttons on a makiba entry's DM (kureha#9). A press answers the entry at makiba as
//! the person, for the one version the DM showed, and never twice.
//!
//! One press: it is acknowledged; written down as `pressed`; makiba's screen is read again, and a
//! changed or gone entry is not called about; under the lock a stop takes, the row becomes
//! `calling` and `makiba answer` is started; its exit decides the last state. The message shows
//! the state of the row alone, and an edit Discord did not take is made again after the next read.
//!
//! An entry that lets something through has buttons of their own, which open a form for the PIN
//! (kureha#277). The form is acknowledged, its PIN is tried (`pin.rs`), and only a right one goes on
//! as a press does. No other press goes on for such an entry.
//!
//! A third button asks makiba for more explanation of the entry (kureha#276). Its press goes the
//! same way, once for an entry and version, and answers nothing: yes and no stay as they are. The
//! explanation itself comes with a later read, on a DM of its own (`store::explained_notice`).
//!
//! This file alone writes `person_action` and builds the arguments of the answer command, from a
//! button or form event that passed the filter on the person's id. No model's words reach either.

use super::later;
use super::layout::{self, Asking, LaidError, Layout};
use super::outbox::EDIT_WAIT;
use super::pin::{self, Tried, Typed};
use super::text;
use super::{Bot, Discord, Form, Incoming, Inner, InteractionRef, Model, Outgoing};
use crate::Error;
use crate::screen::{self, Offer, View};
use crate::store::{self, EventLog};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

/// The prefix of an answer button's custom id: `kureha:answer:<yes|no>:<card name>`.
const PREFIX: &str = "kureha:answer:";
/// That of one which asks for the PIN: `kureha:answer-pin:<yes|no>:<card name>`.
const PIN_PREFIX: &str = "kureha:answer-pin:";
/// The prefix of the custom id of the form it opens: `kureha:answer-form:<ticket>`.
const FORM_PREFIX: &str = "kureha:answer-form:";
/// The prefix of the custom id of the button that asks for more explanation:
/// `kureha:explain:<card name>`.
const EXPLAIN_PREFIX: &str = "kureha:explain:";
/// How many opened forms are remembered: the newest.
const FORMS: usize = 32;

/// How long one `makiba answer` may take before it is killed and its result is unknown.
pub const ANSWER_DEADLINE: Duration = Duration::from_secs(60);

/// What makiba writes before its reason when the entry is no longer in the version shown. Its
/// exit alone (7) also stands for other reasons.
const NOT_OPEN: &str = "ANSWER_VERSION_NOT_OPEN: ";

fn word(yes: bool) -> &'static str {
    if yes { "yes" } else { "no" }
}

/// The custom id of the yes or no button of the card `name`.
pub(super) fn button_id(yes: bool, name: &str) -> String {
    format!("{PREFIX}{}:{name}", word(yes))
}

/// As [`button_id`], for the buttons that ask for the PIN.
pub(super) fn pin_button_id(yes: bool, name: &str) -> String {
    format!("{PIN_PREFIX}{}:{name}", word(yes))
}

/// As [`button_id`], for the button that asks for more explanation.
pub(super) fn explain_button_id(name: &str) -> String {
    format!("{EXPLAIN_PREFIX}{name}")
}

/// The card's name a custom id carries, if it is that button's.
pub(super) fn parse_explain(custom_id: &str) -> Option<&str> {
    custom_id.strip_prefix(EXPLAIN_PREFIX)
}

/// What a button asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wish {
    /// A yes (true) or a no.
    Answer(bool),
    Explain,
}

impl Wish {
    /// `person_action.answer`, which is also makiba's word for it.
    fn word(self) -> &'static str {
        match self {
            Wish::Answer(yes) => word(yes),
            Wish::Explain => "explain",
        }
    }
}

/// The answer and the card's name a custom id carries, if it is an answer button's.
pub(super) fn parse(custom_id: &str) -> Option<(bool, &str)> {
    parse_after(PREFIX, custom_id)
}

/// As [`parse`], for the buttons that ask for the PIN.
pub(super) fn parse_pin(custom_id: &str) -> Option<(bool, &str)> {
    parse_after(PIN_PREFIX, custom_id)
}

fn parse_after<'a>(prefix: &str, custom_id: &'a str) -> Option<(bool, &'a str)> {
    let (answer, name) = custom_id.strip_prefix(prefix)?.split_once(':')?;
    match answer {
        "yes" => Some((true, name)),
        "no" => Some((false, name)),
        _ => None,
    }
}

// ---- makiba

/// One answer, as makiba is asked to record it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub entry_id: i64,
    pub yes: bool,
    /// The version the person was shown.
    pub version: String,
    /// The number of the press, `person_action.id`.
    pub action: i64,
    /// makiba's person key, as this start protected it.
    pub person_key: PathBuf,
}

/// One request for more explanation of an entry, as makiba is asked to record it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplainCall {
    pub entry_id: i64,
    /// The version the person was shown.
    pub version: String,
    /// The number of the press, `person_action.id`.
    pub action: i64,
    /// makiba's person key, as this start protected it.
    pub person_key: PathBuf,
}

/// How an answer command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// `None` for a signal, or an end that came too late.
    pub exit: Option<i32>,
    /// What it wrote to its standard error.
    pub said: String,
}

/// A started answer command.
pub trait Running: Send {
    /// Waits for its end, within its deadline.
    fn finish(self: Box<Self>) -> Outcome;
}

/// makiba as a press uses it.
pub trait Makiba: Send + Sync + 'static {
    /// The output of `makiba screen model`.
    fn screen(&self) -> Result<String, Error>;
    /// Starts the answer command. An error means that it did not start at all.
    fn start(&self, call: &Call) -> std::io::Result<Box<dyn Running>>;
    /// The same for the command that asks for more explanation. A makiba without it is one whose
    /// command does not start.
    fn start_explain(&self, _: &ExplainCall) -> std::io::Result<Box<dyn Running>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// The `makiba` on this machine.
pub struct MakibaCommand {
    program: Vec<OsString>,
    deadline: Duration,
}

impl MakibaCommand {
    pub fn new() -> Self {
        Self::with(vec!["makiba".into()], ANSWER_DEADLINE)
    }

    /// The same for another program with its first arguments; for tests against a stand-in.
    pub fn with(program: Vec<OsString>, deadline: Duration) -> Self {
        MakibaCommand { program, deadline }
    }

    /// The one command a press may run.
    fn command(&self, entry_id: i64, wish: Wish, version: &str, key: &Path) -> Command {
        let mut command = Command::new(&self.program[0]);
        command
            .args(&self.program[1..])
            .arg("answer")
            .arg(entry_id.to_string())
            .arg(wish.word())
            .arg("--shown")
            .arg(version)
            // With an actor named, makiba would take the answer as someone else's.
            .env_remove("MAKIBA_ACTOR")
            .env("MAKIBA_PERSON_KEY", key);
        command
    }

    fn run(&self, mut command: Command) -> std::io::Result<Box<dyn Running>> {
        let end = Instant::now() + self.deadline;
        let run = screen::Run::start(&mut command, end)?;
        Ok(Box::new(Started(run)))
    }
}

impl Default for MakibaCommand {
    fn default() -> Self {
        Self::new()
    }
}

impl Makiba for MakibaCommand {
    fn screen(&self) -> Result<String, Error> {
        screen::read_from_makiba()
    }

    fn start(&self, call: &Call) -> std::io::Result<Box<dyn Running>> {
        let wish = Wish::Answer(call.yes);
        let mut command = self.command(call.entry_id, wish, &call.version, &call.person_key);
        command
            .arg("--control")
            .arg(format!("kureha DM button, action {}", call.action));
        self.run(command)
    }

    fn start_explain(&self, call: &ExplainCall) -> std::io::Result<Box<dyn Running>> {
        let wish = Wish::Explain;
        self.run(self.command(call.entry_id, wish, &call.version, &call.person_key))
    }
}

struct Started(screen::Run);

impl Running for Started {
    fn finish(self: Box<Self>) -> Outcome {
        match self.0.finish() {
            Ok(Some(ended)) => Outcome {
                exit: ended.status.code(),
                said: String::from_utf8_lossy(&ended.err).trim().to_string(),
            },
            Ok(None) => Outcome {
                exit: None,
                said: "no answer before the deadline".into(),
            },
            Err(e) => Outcome {
                exit: None,
                said: e.to_string(),
            },
        }
    }
}

// ---- the states

/// `person_action.state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Written down; makiba's command has not been started.
    Pressed,
    /// The command is being started, or runs.
    Calling,
    /// makiba said that it recorded the answer.
    Taken,
    RefusedChanged,
    RefusedGone,
    RefusedDenied,
    RefusedTooOld,
    /// makiba was not called: the buttons come back.
    NotSent,
    /// Called, and nobody knows whether makiba recorded it. It is never called again.
    Unknown,
}

impl State {
    pub const ALL: [State; 9] = [
        State::Pressed,
        State::Calling,
        State::Taken,
        State::RefusedChanged,
        State::RefusedGone,
        State::RefusedDenied,
        State::RefusedTooOld,
        State::NotSent,
        State::Unknown,
    ];

    pub fn name(self) -> &'static str {
        match self {
            State::Pressed => "pressed",
            State::Calling => "calling",
            State::Taken => "taken",
            State::RefusedChanged => "refused_changed",
            State::RefusedGone => "refused_gone",
            State::RefusedDenied => "refused_denied",
            State::RefusedTooOld => "refused_too_old",
            State::NotSent => "not_sent",
            State::Unknown => "unknown",
        }
    }

    /// A name this kureha does not know is a press of which it knows nothing.
    fn of(name: &str) -> State {
        let known = State::ALL.into_iter().find(|s| s.name() == name);
        known.unwrap_or(State::Unknown)
    }

    /// Whether the card may be pressed again: only makiba's not having been called allows it.
    pub(super) fn reopens(self) -> bool {
        self == State::NotSent
    }
}

/// The state an ended answer command leaves.
pub fn state_of(outcome: &Outcome) -> State {
    match outcome.exit {
        Some(0) => State::Taken,
        Some(7) if outcome.said.contains(NOT_OPEN) => State::RefusedChanged,
        Some(3 | 5 | 7) => State::RefusedGone,
        Some(4) => State::RefusedDenied,
        // makibad refuses an argument it does not know, and records nothing.
        Some(2) => State::RefusedTooOld,
        _ => State::Unknown,
    }
}

/// The latest press on a card, as its message shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Press {
    pub(super) state: State,
    pub(super) yes: bool,
    /// When it was pressed, as the person reads it.
    pub(super) at: String,
}

// ---- the rows

/// A press that was written down.
struct Action {
    id: i64,
    notice: i64,
    entry_id: i64,
    version: String,
}

enum Begun {
    Pressed(Action),
    Refused(Refused),
    /// The same interaction, delivered again.
    Repeated,
}

/// Why no answer may be given on a card.
enum Refused {
    GateClosed,
    /// The record's entries are old ones (`store::away`), also while this run has the buttons.
    Away,
    /// Wrong PINs turned every answer button off.
    Locked,
    /// No card has this name, or its DM was dropped or emptied.
    NoCard,
    /// The DM is not yet written down as sent: it was pressed at once, or Discord took it and
    /// reported a failure.
    NotYetSent,
    /// The card, or its entry in another DM, was answered or is being answered.
    Closed {
        notice: i64,
    },
    /// More explanation of the entry in this version was asked for already.
    Asked {
        notice: i64,
    },
    /// The explanation asked for came with a newer DM, which has the buttons now.
    Replaced {
        notice: i64,
    },
}

impl Refused {
    /// The text entry that says so.
    fn words(&self) -> &'static str {
        match self {
            Refused::GateClosed => "answer_gate_closed",
            Refused::Away => "answer_off",
            Refused::Locked => "answer_pin_locked",
            Refused::NoCard => "answer_no_card",
            Refused::NotYetSent => "answer_not_yet_sent",
            Refused::Closed { .. } => "answer_card_closed",
            Refused::Asked { .. } => "explain_already",
            Refused::Replaced { .. } => "explain_replaced",
        }
    }

    /// The notice whose message may be behind, since it still had the button.
    fn behind(&self) -> Option<i64> {
        match self {
            Refused::Closed { notice }
            | Refused::Asked { notice }
            | Refused::Replaced { notice } => Some(*notice),
            _ => None,
        }
    }
}

/// The text entry that says of a request for more explanation what `words` says of an answer.
fn of_explain(words: &'static str) -> &'static str {
    match words {
        "answer_off" => "explain_off",
        "answer_gate_closed" => "explain_gate_closed",
        "answer_pin_locked" => "explain_locked",
        "answer_no_card" => "explain_no_card",
        "answer_not_yet_sent" => "explain_not_yet_sent",
        "answer_card_closed" => "explain_closed",
        "answer_failed" => "explain_failed",
        other => other,
    }
}

/// A card an answer may be given on now.
struct OpenCard {
    id: i64,
    notice: i64,
    entry_id: i64,
    version: String,
}

/// Whether no press on this entry in this version, on any card, stands in the way of another.
pub fn may_press(conn: &Connection, entry_id: i64, version: &str) -> Result<bool, Error> {
    is_open(conn, entry_id, version, false)
}

/// Whether the latest yes or no, or the latest request for more explanation (`explain`), on this
/// entry in this version leaves room for another.
fn is_open(conn: &Connection, entry_id: i64, version: &str, explain: bool) -> Result<bool, Error> {
    let last: Option<String> = conn
        .query_row(
            "SELECT state FROM person_action WHERE entry_id = ?1 AND version = ?2
             AND (answer = 'explain') = ?3 ORDER BY id DESC LIMIT 1",
            params![entry_id, version, explain],
            |r| r.get(0),
        )
        .optional()?;
    Ok(last.is_none_or(|s| State::of(&s).reopens()))
}

/// The presses that asked for more explanation of entry `entry_id`, in any version, by the time of
/// makiba's newest request `at`, and got none yet: a notice of it that was dropped, as by a stop,
/// brought none. One of which nobody knows whether makiba took it counts too: with a request
/// written after the press, makiba has one. Times are compared in makiba's milliseconds.
pub fn asked_before(conn: &Connection, entry_id: i64, at: Timestamp) -> Result<Vec<i64>, Error> {
    let asked: Vec<(i64, String)> = conn
        .prepare(
            "SELECT a.id, a.pressed_at FROM person_action a
             WHERE a.entry_id = ?1 AND a.answer = 'explain'
               AND a.state IN ('calling', 'taken', 'unknown')
               AND NOT EXISTS (SELECT 1 FROM explained_notice x JOIN notice n ON n.id = x.notice_id
                               WHERE x.action_id = a.id AND n.state <> 'dropped')
             ORDER BY a.id",
        )?
        .query_map([entry_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let at = at.as_millisecond();
    let before = |t: &str| {
        t.parse::<Timestamp>()
            .is_ok_and(|t| t.as_millisecond() <= at)
    };
    let asked = asked.into_iter().filter(|(_, t)| before(t));
    Ok(asked.map(|(id, _)| id).collect())
}

/// Whether answer buttons are shown and acted on: the run has them (`on`), no wrong PINs turned them
/// off, and the entries of the record are not old ones (`store::away`). A record that cannot be read
/// counts as turned off.
fn usable(conn: &Connection, on: bool) -> bool {
    on && !pin::locked(conn).unwrap_or(true) && !store::away(conn).unwrap_or(true)
}

/// Makes the cards of the queued notice `notice` ready for one send of `layout`, and writes them
/// down. Each gets a new name: Discord may have taken an earlier send without kureha knowing, and
/// that copy is never edited, so its buttons are to find nothing.
///
/// Returns what this one send shows: `layout` with no buttons while they cannot be used (`on`: the
/// run has them), and none on a card that a press on another DM of the entry closed. `layout`
/// itself keeps them, for a send that is made again later. `None`: it is as `layout`.
pub(super) fn before_send(
    conn: &Connection,
    notice: i64,
    layout: &mut Layout,
    on: bool,
) -> Result<Option<Layout>, Error> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    // One that is not to be sent keeps its names: they are those of the message it has.
    if !store::notice_queued(&tx, notice)? {
        return Ok(None);
    }
    let cards: Vec<(i64, i64, String)> = tx
        .prepare("SELECT id, entry_id, version FROM answer_card WHERE notice_id = ?1")?
        .query_map([notice], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    if cards.is_empty() {
        return Ok(None);
    }
    let usable = usable(&tx, on);
    // As `drawn_now` writes it, so that the DM is drawn again once they can be used.
    let drawn = match usable {
        true => store::DRAWN_OPEN.to_string(),
        false => format!("{}{OFF}", store::DRAWN_OPEN),
    };
    let mut renamed = layout.clone();
    let (mut closed, mut asked) = (Vec::new(), Vec::new());
    for (id, entry_id, version) in cards {
        let name = super::approval::random_hex();
        tx.execute(
            "UPDATE answer_card SET name = ?2, drawn = ?3 WHERE id = ?1",
            params![id, name, drawn],
        )?;
        renamed.rename_buttons(entry_id, &name);
        if !may_press(&tx, entry_id, &version)? || replaced(&tx, id)? {
            closed.push(entry_id);
        }
        // How the request stands is drawn after the next read, where it is still to be said.
        if !is_open(&tx, entry_id, &version, true)? {
            asked.push(entry_id);
        }
    }
    // A forget that emptied the notice meanwhile is not undone.
    tx.execute(
        "UPDATE notice SET layout = ?2 WHERE id = ?1 AND state = 'queued' AND body <> ''",
        params![notice, renamed.stored()],
    )?;
    tx.commit()?;
    *layout = renamed;
    let mut shown = layout.clone();
    if !usable {
        shown.take_buttons_off();
    }
    for entry_id in closed {
        shown.take_buttons_of(entry_id);
    }
    for entry_id in asked {
        shown.take_explain_of(entry_id);
    }
    Ok(Some(shown))
}

/// Whether a newer DM, already sent, brought the explanation asked for of card `card`'s entry.
fn replaced(tx: &Connection, card: i64) -> Result<bool, Error> {
    let sql = format!("SELECT {REPLACED} FROM answer_card c WHERE c.id = ?1");
    Ok(tx.query_row(&sql, [card], |r| r.get(0))?)
}

/// The card `name`, when `wish` may be asked of it now.
fn open_card(tx: &Connection, name: &str, wish: Wish) -> Result<Result<OpenCard, Refused>, Error> {
    let open: bool = tx.query_row("SELECT open FROM gate WHERE id = 1", [], |r| r.get(0))?;
    if !open {
        return Ok(Err(Refused::GateClosed));
    }
    if store::away(tx)? {
        return Ok(Err(Refused::Away));
    }
    if pin::locked(tx)? {
        return Ok(Err(Refused::Locked));
    }
    // Only on a DM that `message` finds, so that the result can be shown: Discord can take one and
    // report it as failed, and a forget can empty one.
    let card: Option<OpenCard> = tx
        .query_row(
            "SELECT c.id, c.notice_id, c.entry_id, c.version FROM answer_card c
             JOIN notice n ON n.id = c.notice_id AND n.state = 'sent' AND n.body <> ''
             JOIN notice_message m ON m.notice_id = c.notice_id AND m.form = 'laid'
             WHERE c.name = ?1 AND (c.yes_no OR ?2)",
            params![name, wish == Wish::Explain],
            |r| {
                Ok(OpenCard {
                    id: r.get(0)?,
                    notice: r.get(1)?,
                    entry_id: r.get(2)?,
                    version: r.get(3)?,
                })
            },
        )
        .optional()?;
    let Some(card) = card else {
        let waits: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM answer_card c JOIN notice n ON n.id = c.notice_id
                            WHERE c.name = ?1 AND n.state = 'queued')",
            [name],
            |r| r.get(0),
        )?;
        return Ok(Err(match waits {
            true => Refused::NotYetSent,
            false => Refused::NoCard,
        }));
    };
    if !may_press(tx, card.entry_id, &card.version)? {
        return Ok(Err(Refused::Closed {
            notice: card.notice,
        }));
    }
    // By the record, since the edit that takes the buttons off comes later and can fail.
    if replaced(tx, card.id)? {
        return Ok(Err(Refused::Replaced {
            notice: card.notice,
        }));
    }
    if wish == Wish::Explain && !is_open(tx, card.entry_id, &card.version, true)? {
        return Ok(Err(Refused::Asked {
            notice: card.notice,
        }));
    }
    Ok(Ok(card))
}

/// Writes a press down, when the gate and its card are open.
fn begin(
    conn: &Connection,
    name: &str,
    interaction: u64,
    wish: Wish,
    now: Timestamp,
) -> Result<Begun, Error> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let repeated: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM person_action WHERE interaction = ?1)",
        [interaction as i64],
        |r| r.get(0),
    )?;
    if repeated {
        return Ok(Begun::Repeated);
    }
    let OpenCard {
        id: card,
        notice,
        entry_id,
        version,
    } = match open_card(&tx, name, wish)? {
        Ok(card) => card,
        Err(refused) => return Ok(Begun::Refused(refused)),
    };
    // The indexes refuse a second one for the entry and version, whichever card it is on.
    let written = tx.execute(
        "INSERT OR IGNORE INTO person_action
             (account, interaction, card_id, entry_id, version, answer, pressed_at, state)
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, 'pressed')",
        params![
            interaction as i64,
            card,
            entry_id,
            version,
            wish.word(),
            now.to_string()
        ],
    )?;
    if written == 0 {
        return Ok(Begun::Refused(match wish {
            Wish::Answer(_) => Refused::Closed { notice },
            Wish::Explain => Refused::Asked { notice },
        }));
    }
    let id = tx.last_insert_rowid();
    tx.commit()?;
    Ok(Begun::Pressed(Action {
        id,
        notice,
        entry_id,
        version,
    }))
}

/// Moves a press on to `calling`, while the stored gate is open and no stop has ended it.
fn calling(conn: &Connection, id: i64) -> Result<bool, Error> {
    let moved = conn.execute(
        "UPDATE person_action SET state = 'calling'
         WHERE id = ?1 AND state = 'pressed' AND (SELECT open FROM gate WHERE id = 1) = 1",
        [id],
    )?;
    Ok(moved == 1)
}

/// Writes the last state of a press; one that a stop ended keeps the state the stop gave it.
fn settle(
    conn: &Connection,
    id: i64,
    state: State,
    exit: Option<i32>,
    now: Timestamp,
) -> Result<(), Error> {
    conn.execute(
        "UPDATE person_action SET state = ?2, exit_code = ?3, result_at = ?4
         WHERE id = ?1 AND state IN ('pressed', 'calling')",
        params![id, state.name(), exit, now.to_string()],
    )?;
    Ok(())
}

/// Ends every press that has not reached makiba's command: a stop calls it in the transaction
/// that closes the gate. A command that runs is left to end.
pub fn end_pressed(conn: &Connection, now: Timestamp) -> Result<usize, Error> {
    Ok(conn.execute(
        "UPDATE person_action SET state = 'not_sent', result_at = ?1 WHERE state = 'pressed'",
        [now.to_string()],
    )?)
}

/// What an earlier run left on its way: a press not called about is not sent, and one that was
/// is unknown. Neither is called about again.
pub(super) fn on_start(conn: &Connection, now: Timestamp) -> Result<(), Error> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    end_pressed(&tx, now)?;
    tx.execute(
        "UPDATE person_action SET state = 'unknown', result_at = ?1 WHERE state = 'calling'",
        [now.to_string()],
    )?;
    Ok(tx.commit()?)
}

/// The state of a card as it is written in `answer_card.drawn`: the latest yes or no on its entry
/// in its version, also one on another card of them, or open.
const DRAWN: &str = "coalesce((SELECT a.id || ':' || a.state FROM person_action a
     WHERE a.entry_id = c.entry_id AND a.version = c.version AND a.answer <> 'explain'
     ORDER BY a.id DESC LIMIT 1), 'open')";

/// How the request for more explanation of card `c` stands: [`NEWER`], [`OVER`], or the latest one
/// on its entry in its version as [`DRAWN`] writes a press; empty with none.
fn asking_sql() -> String {
    format!(
        "CASE WHEN {REPLACED} THEN '{NEWER}'
         ELSE coalesce((SELECT CASE
                 WHEN EXISTS (SELECT 1 FROM explained_notice x JOIN notice y ON y.id = x.notice_id
                              WHERE x.action_id = a.id AND y.state = 'sent')
                 THEN '{OVER}' ELSE a.id || ':' || a.state END
             FROM person_action a
             WHERE a.entry_id = c.entry_id AND a.version = c.version AND a.answer = 'explain'
             ORDER BY a.id DESC LIMIT 1), '') END"
    )
}

/// Whether a DM newer than that of card `c`, already sent, brought the explanation asked for of
/// its entry, in whatever version.
const REPLACED: &str = "EXISTS (SELECT 1 FROM explained_notice x
     JOIN notice y ON y.id = x.notice_id JOIN person_action a ON a.id = x.action_id
     WHERE a.entry_id = c.entry_id AND y.state = 'sent' AND y.id > c.notice_id)";
/// The explanation came on a newer DM.
const NEWER: &str = "newer";
/// It came on this DM, or on an older one.
const OVER: &str = "over";

/// Whether notice `n` announced entries of which none is present any more.
const GONE: &str = "(EXISTS (SELECT 1 FROM notice_entry WHERE notice_id = n.id)
     AND NOT EXISTS (SELECT 1 FROM notice_entry ne
         JOIN observation o ON o.id = ne.observation_id
         JOIN present p ON p.source_id = o.source_id
         WHERE ne.notice_id = n.id))";

/// The end of `answer_card.drawn` for a card that may be pressed and is drawn without buttons.
const OFF: &str = ":off";

/// [`DRAWN`] of card `c` of notice `n` while the answer buttons are `usable` or not: a card that
/// may be pressed is drawn otherwise without them, so its message is behind once they are turned
/// off or on. Not that of a DM whose entries are gone, which has none. A card that may be pressed
/// also shows how a request for more explanation stands, while there is something to say of it.
fn drawn_now(usable: bool) -> String {
    let off = if usable { "" } else { OFF };
    let asking = asking_sql();
    format!(
        "{DRAWN} || CASE WHEN ({DRAWN} = 'open' OR {DRAWN} LIKE '%:not_sent') AND NOT {GONE}
         THEN '{off}' || CASE WHEN {asking} IN ('', '{OVER}') THEN '' ELSE '+' || {asking} END
         ELSE '' END"
    )
}

struct CardRow {
    name: String,
    drawn: String,
    now: String,
    /// The state, the answer and the time of its latest press.
    press: Option<(State, bool, Option<Timestamp>)>,
    /// [`asking_sql`] of it, and when the latest request was pressed.
    asking: (String, Option<Timestamp>),
}

impl CardRow {
    /// How the request for more explanation stands, times being words by `local`.
    fn asking(&self, local: impl Fn(Timestamp) -> String) -> Option<Asking> {
        let (asking, at) = &self.asking;
        match asking.as_str() {
            "" => None,
            NEWER => Some(Asking::Newer),
            OVER => Some(Asking::Over),
            press => {
                let state = press.split_once(':').map_or(press, |(_, state)| state);
                Some(Asking::Asked {
                    state: State::of(state),
                    at: at.map(local).unwrap_or_default(),
                })
            }
        }
    }
}

/// A laid-out DM with answer cards, as it is and as it was last drawn.
struct Message {
    channel: u64,
    id: u64,
    body: String,
    layout: Option<String>,
    gone: bool,
    buttons_off: bool,
    cards: Vec<CardRow>,
}

impl Message {
    fn is_behind(&self) -> bool {
        self.cards.iter().any(|c| c.drawn != c.now) || (self.gone && !self.buttons_off)
    }
}

/// Notice `notice`'s message; `None` when it has no answer card, is not known to be sent, went
/// out as plain text (which offers no answer), or was emptied by a forget.
fn message(conn: &Connection, notice: i64, usable: bool) -> Result<Option<Message>, Error> {
    let (now, asking) = (drawn_now(usable), asking_sql());
    let cards = conn
        .prepare(&format!(
            "SELECT c.name, c.drawn, {now}, l.state, l.answer, l.pressed_at, {asking}, e.pressed_at
             FROM answer_card c JOIN notice n ON n.id = c.notice_id LEFT JOIN person_action l ON l.id =
                 (SELECT max(id) FROM person_action
                  WHERE entry_id = c.entry_id AND version = c.version AND answer <> 'explain')
             LEFT JOIN person_action e ON e.id =
                 (SELECT max(id) FROM person_action
                  WHERE entry_id = c.entry_id AND version = c.version AND answer = 'explain')
             WHERE c.notice_id = ?1 ORDER BY c.id"
        ))?
        .query_map([notice], |r| {
            let state: Option<String> = r.get(3)?;
            let answer: Option<String> = r.get(4)?;
            let at: Option<String> = r.get(5)?;
            let asked_at: Option<String> = r.get(7)?;
            Ok(CardRow {
                asking: (r.get(6)?, asked_at.and_then(|t| t.parse().ok())),
                name: r.get(0)?,
                drawn: r.get(1)?,
                now: r.get(2)?,
                press: state.map(|s| {
                    let at = at.and_then(|t| t.parse().ok());
                    (State::of(&s), answer.as_deref() == Some("yes"), at)
                }),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if cards.is_empty() {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            &format!(
                "SELECT m.channel, m.message_id, n.body, n.layout, {GONE}, m.buttons_off
                 FROM notice_message m JOIN notice n ON n.id = m.notice_id
                 WHERE n.id = ?1 AND n.state = 'sent' AND n.body <> '' AND m.form = 'laid'"
            ),
            [notice],
            |r| {
                Ok(Message {
                    channel: r.get::<_, i64>(0)? as u64,
                    id: r.get::<_, i64>(1)? as u64,
                    body: r.get(2)?,
                    layout: r.get(3)?,
                    gone: r.get(4)?,
                    buttons_off: r.get(5)?,
                    cards,
                })
            },
        )
        .optional()?)
}

/// The notices with a card whose message does not show its state.
fn behind(conn: &Connection, usable: bool) -> Result<Vec<i64>, Error> {
    let now = drawn_now(usable);
    let rows = conn
        .prepare(&format!(
            "SELECT DISTINCT c.notice_id FROM answer_card c JOIN notice n ON n.id = c.notice_id
             JOIN notice_message m ON m.notice_id = c.notice_id AND m.form = 'laid'
             WHERE c.drawn <> {now} ORDER BY c.notice_id"
        ))?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

/// Writes down what the message of `notice` shows now.
fn drawn(conn: &Connection, notice: i64, message: &Message, shown: &str) -> Result<(), Error> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    for card in &message.cards {
        tx.execute(
            "UPDATE answer_card SET drawn = ?2 WHERE name = ?1",
            params![card.name, card.now],
        )?;
    }
    // A forget that emptied the words meanwhile is not undone.
    tx.execute(
        "UPDATE notice_message SET buttons_off = ?2, shown = ?3
         WHERE notice_id = ?1 AND (SELECT body FROM notice WHERE id = ?1) <> ''",
        params![notice, message.gone, shown],
    )?;
    Ok(tx.commit()?)
}

// ---- the press

/// Runs `f` on the event log's connection, off the runtime.
pub(super) async fn on_conn<T: Send + 'static>(
    events: &Arc<EventLog>,
    f: impl FnOnce(&Connection) -> Result<T, Error> + Send + 'static,
) -> Result<T, String> {
    let events = events.clone();
    match tokio::task::spawn_blocking(move || events.with_conn(f)).await {
        Ok(r) => r.map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    }
}

impl<D, M> Inner<D, M> {
    /// makiba and the key to answer with; `None` while no button may be offered or acted on.
    fn answering(&self) -> Option<(Arc<dyn Makiba>, PathBuf)> {
        let makiba = self.answers.lock().unwrap().clone()?;
        let key = self.person_key.lock().unwrap().clone()?;
        Some((makiba, key))
    }
}

/// How many times the gate was closed, how many stops were asked for and how many cancels were
/// made: a stop moves them, the second as it arrives and also when the process shuts down.
pub(super) type StopCount = (u64, u64, u64);

/// `None` while the gate is closed, or when a count moved during the look at it. Open and the
/// closings are read at once, so no resume brings back an earlier answer (kureha#330).
fn stops_now<D, M>(inner: &Inner<D, M>) -> Option<StopCount> {
    // The look at the gate can wait for its lock. The counts are read on both sides of it: the
    // ones before, so that a stop and a resume that overtake the wait read as a change to a later
    // comparison; the ones after, so that a stop that arrives during the wait of this look is seen.
    let counts = || (inner.stops.asked(), inner.outbox.cancels());
    let before = counts();
    let closings = inner.children.open_since()?;
    (counts() == before).then_some((closings, before.0, before.1))
}

/// Whether a stop came with or since the event whose [`stops_on_arrival`] was `arrived`, also when a
/// resume came after it.
pub(super) fn stopped_since<D, M>(inner: &Inner<D, M>, arrived: Option<StopCount>) -> bool {
    arrived.is_none() || stops_now(inner) != arrived
}

/// Takes a press on an answer button, or the form one opened; `None` for any other event.
/// `stops` is [`stops_at_press`] as the event arrived.
pub(super) fn press<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    ev: &Incoming,
    stops: Option<StopCount>,
) -> Option<JoinHandle<()>> {
    if let Incoming::Form {
        interaction,
        custom_id,
        typed,
        ..
    } = ev
    {
        // Taken out at once: however often Discord delivers the form, it is tried once.
        let opened = take_form(inner, custom_id.strip_prefix(FORM_PREFIX)?);
        let task = form(inner.clone(), interaction.clone(), opened, typed.clone());
        return Some(tokio::spawn(task));
    }
    let Incoming::Button {
        interaction,
        custom_id,
        ..
    } = ev
    else {
        return None;
    };
    let (inner, interaction) = (inner.clone(), interaction.clone());
    if let Some((yes, name)) = parse_pin(custom_id) {
        let task = ask(inner, interaction, yes, name.to_string(), stops);
        return Some(tokio::spawn(task));
    }
    let (wish, name) = match parse_explain(custom_id) {
        Some(name) => (Wish::Explain, name),
        None => parse(custom_id).map(|(yes, name)| (Wish::Answer(yes), name))?,
    };
    let task = run(inner, interaction, wish, name.to_string(), stops);
    Some(tokio::spawn(task))
}

/// The counts at the answer press `ev`, read before anything waits: a stop that comes after the
/// press ends it, and a resume does not let through one that came while the gate was closed or
/// closing (`None`). `None`, with nothing read, for any other event, so that no other button waits
/// here.
pub(super) fn stops_at_press<D, M>(inner: &Inner<D, M>, ev: &Incoming) -> Option<StopCount> {
    let Incoming::Button { custom_id, .. } = ev else {
        return None;
    };
    let answers = parse_pin(custom_id).is_some()
        || parse_explain(custom_id).is_some()
        || parse(custom_id).is_some();
    if !answers {
        return None;
    }
    stops_on_arrival(inner)
}

/// The counts as an event that a stop must end arrives, read before anything waits; `None` when a
/// stop is on its way or the gate is closed. It asks nothing about the event itself.
pub(super) fn stops_on_arrival<D, M>(inner: &Inner<D, M>) -> Option<StopCount> {
    // A stop on its way is asked about before the look that can wait, and after the count that
    // the later comparisons hold the press to.
    let asked = inner.stops.asked();
    if inner.stops.on_the_way() {
        return None;
    }
    stops_now(inner).filter(|now| now.1 == asked)
}

// ---- the form for the PIN

/// A form that a press opened, until it comes back. Kept in memory alone: one of an earlier run
/// finds nothing.
pub(super) struct Opened {
    ticket: String,
    name: String,
    yes: bool,
    stops: StopCount,
}

fn take_form<D, M>(inner: &Inner<D, M>, ticket: &str) -> Option<Opened> {
    let mut forms = inner.pin_forms.lock().unwrap();
    let at = forms.iter().position(|f| f.ticket == ticket)?;
    forms.remove(at)
}

/// Why card `name` cannot be answered now; else the number of its entry.
async fn refused<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    name: &str,
) -> Result<i64, &'static str> {
    let (Some(events), Some(_)) = (&inner.events, inner.answering()) else {
        return Err("answer_off");
    };
    if !inner.children.is_open() {
        return Err("answer_gate_closed");
    }
    let name = name.to_string();
    // Whichever of the two answers it is, the card is asked the same.
    match on_conn(events, move |c| open_card(c, &name, Wish::Answer(true))).await {
        Ok(Ok(card)) => Ok(card.entry_id),
        Ok(Err(refused)) => {
            if let Some(notice) = refused.behind() {
                let inner = inner.clone();
                tokio::spawn(async move { draw(&inner, notice).await });
            }
            Err(refused.words())
        }
        Err(e) => {
            let line = format!("could not read the card of an answer press: {e}");
            inner.log.line(&line);
            Err("answer_failed")
        }
    }
}

/// Answers a press on a button that asks for the PIN: with the form, or with why there is none.
/// Discord takes a form only as the first answer, so nothing is acknowledged before.
async fn ask<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    interaction: InteractionRef,
    yes: bool,
    name: String,
    stops: Option<StopCount>,
) {
    let may = refused(&inner, &name).await;
    let answered = match (may, stops) {
        (Ok(entry_id), Some(stops)) => {
            let ticket = super::approval::random_hex();
            let form = form_for(entry_id, yes, &ticket);
            {
                let mut forms = inner.pin_forms.lock().unwrap();
                if forms.len() == FORMS {
                    forms.pop_front();
                }
                forms.push_back(Opened {
                    ticket,
                    name,
                    yes,
                    stops,
                });
            }
            inner.discord.ask_pin(&interaction, form).await
        }
        (may, _) => {
            // With no counts the gate was closed at the press, whatever it is now.
            let words = may.err().unwrap_or("answer_gate_closed");
            let msg = Outgoing::composed(not_taken(&inner, words));
            inner.discord.respond(&interaction, msg).await
        }
    };
    if let Err(e) = answered {
        inner
            .log
            .line(&format!("a press for the PIN could not be answered: {e}"));
    }
}

fn form_for(entry_id: i64, yes: bool, ticket: &str) -> Form {
    let answer = text::laid(if yes { "laid_yes" } else { "laid_no" }, &[]);
    let holes = [("id", entry_id.to_string()), ("answer", answer)];
    Form {
        custom_id: format!("{FORM_PREFIX}{ticket}"),
        title: text::laid("answer_form_title", &holes),
        label: text::laid("answer_form_label", &[]),
        hint: text::laid("answer_form_hint", &[]),
        least: *pin::DIGITS.start() as u16,
        most: *pin::DIGITS.end() as u16,
    }
}

/// Tries the PIN of a form that came back, and carries the answer out when it is right.
async fn form<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    interaction: InteractionRef,
    opened: Option<Opened>,
    typed: Typed,
) {
    // Before anything waits: Discord gives 3 seconds, and tells the person when it fails.
    if let Err(e) = inner.discord.acknowledge(&interaction).await {
        let line = format!("a form was not acknowledged, its PIN was not tried: {e}");
        inner.log.line(&line);
        return;
    }
    let words = match opened {
        Some(opened) => try_form(&inner, interaction.id, opened, typed).await,
        None => Some(text::laid("answer_form_old", &[])),
    };
    if let Some(words) = words {
        reply(&inner, &interaction, words).await;
    }
}

/// Returns the words to reply with; `None` when the DM says what became of it.
async fn try_form<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    interaction: u64,
    opened: Opened,
    typed: Typed,
) -> Option<String> {
    let word = |name| Some(not_taken(inner, name));
    let Opened {
        name, yes, stops, ..
    } = opened;
    let right = {
        let _one = inner.pin_try.lock().await;
        // Asked now, after any wait for another form: one that may not go on uses no try.
        if let Err(why) = refused(inner, &name).await {
            return word(why);
        }
        if stops_now(inner) != Some(stops) {
            return word("answer_form_old");
        }
        let events = inner.events.clone()?;
        match pin::tried(&events, typed, inner.now()).await {
            Ok(Tried::Right(right)) => right,
            Ok(Tried::Wrong { left }) => {
                let holes = [("n", left.to_string())];
                return Some(text::laid("answer_pin_wrong", &holes));
            }
            Ok(Tried::Locked) => {
                // The DMs lose their buttons, and the person is told, beside this reply.
                inner.pin_wake.notify_one();
                return word("answer_pin_locked");
            }
            Ok(Tried::Changed) => return word("answer_pin_gone"),
            Err(e) => {
                // It may have been the fifth wrong one.
                inner.pin_left.store(true, Ordering::SeqCst);
                inner
                    .log
                    .line(&format!("a PIN could not be tried, nothing was sent: {e}"));
                return word("answer_failed");
            }
        }
    };
    let wish = Wish::Answer(yes);
    let why = answer(inner, interaction, wish, name, Some(stops), Some(right)).await?;
    word(why)
}

/// The words for why a press was not taken. With makiba not connected, none of them sends the
/// person to it (kureha#413).
fn not_taken<D: Discord, M: Model>(inner: &Inner<D, M>, why: &str) -> String {
    let why = match why {
        "answer_off" if !inner.health.lock().unwrap().makiba() => "answer_off_alone",
        "explain_off" if !inner.health.lock().unwrap().makiba() => "explain_off_alone",
        other => other,
    };
    text::laid(why, &[])
}

async fn reply<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    interaction: &InteractionRef,
    words: String,
) {
    let msg = Outgoing::composed(words);
    if let Err(e) = inner.discord.followup(interaction, msg).await {
        inner.log.line(&format!("answer reply failed: {e}"));
    }
}

// ---- what a press does

async fn run<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    interaction: InteractionRef,
    wish: Wish,
    name: String,
    stops: Option<StopCount>,
) {
    // Discord tells the person that a press it could not hand over failed. Were the press acted
    // on all the same, they would press again.
    if let Err(e) = inner.discord.acknowledge(&interaction).await {
        let line = format!("an answer press was not acknowledged, nothing was done: {e}");
        inner.log.line(&line);
        return;
    }
    if let Some(why) = answer(&inner, interaction.id, wish, name, stops, None).await {
        let why = match wish {
            Wish::Answer(_) => why,
            Wish::Explain => of_explain(why),
        };
        reply(&inner, &interaction, not_taken(&inner, why)).await;
    }
}

/// Carries a press out, with `pin` when the right one was typed for it; returns the text entry to
/// reply with when it was not even written down.
async fn answer<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    interaction: u64,
    wish: Wish,
    name: String,
    stops: Option<StopCount>,
    pin: Option<pin::Right>,
) -> Option<&'static str> {
    let (Some(events), Some((makiba, person_key))) = (inner.events.clone(), inner.answering())
    else {
        return Some("answer_off");
    };
    let Some(stops) = stops.filter(|_| inner.children.is_open()) else {
        return Some("answer_gate_closed");
    };
    if !end_left(inner).await {
        return Some("answer_failed");
    }
    let begun = {
        // Held until the press is written down: a PIN tried beside it has ended, with its lock or
        // with the mark that the lock is missing.
        let _one = inner.pin_try.lock().await;
        if !settle_pin(inner).await {
            return Some("answer_failed");
        }
        let now = inner.now();
        on_conn(&events, move |c| begin(c, &name, interaction, wish, now)).await
    };
    let action = match begun {
        Ok(Begun::Pressed(action)) => action,
        Ok(Begun::Refused(refused)) => {
            if let Some(notice) = refused.behind() {
                draw(inner, notice).await;
            }
            return Some(refused.words());
        }
        Ok(Begun::Repeated) => return None,
        Err(e) => {
            inner
                .log
                .line(&format!("could not write an answer press down: {e}"));
            return Some("answer_failed");
        }
    };
    // Beside the work: a slow edit delays no answer. The last one waits for it.
    let sending = {
        let (inner, notice) = (inner.clone(), action.notice);
        tokio::spawn(async move {
            draw(&inner, notice).await;
            draw_others(&inner, Some(notice));
        })
    };
    let (entry_id, version) = (action.entry_id, action.version.clone());
    let call = match wish {
        Wish::Answer(yes) => Asks::Answer(Call {
            entry_id,
            yes,
            version,
            action: action.id,
            person_key,
        }),
        Wish::Explain => Asks::Explain(ExplainCall {
            entry_id,
            version,
            action: action.id,
            person_key,
        }),
    };
    let (state, exit) = carry(inner, &events, makiba, call, stops, pin).await;
    let (id, now) = (action.id, inner.now());
    // Until it is written, the DM says that the answer is being sent and no other press is taken.
    // So it is tried until it is; after a restart `on_start` ends the press. makiba is not called
    // again by either.
    let mut wait = Duration::from_millis(100);
    while let Err(e) = on_conn(&events, move |c| settle(c, id, state, exit, now)).await {
        let state = state.name();
        inner.log.line(&format!(
            "could not write that press {id} ended as {state}, trying again: {e}"
        ));
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(Duration::from_secs(60));
    }
    let _ = sending.await;
    draw(inner, action.notice).await;
    draw_others(inner, Some(action.notice));
    None
}

/// Ends what an earlier run left on its way, when the start could not. Until it is done no press
/// is taken, so none of this run is ever ended by it. Returns whether it is done.
async fn end_left<D: Discord, M: Model>(inner: &Arc<Inner<D, M>>) -> bool {
    let mut ended = inner.answers_ended.lock().await;
    if let (false, Some(events)) = (*ended, &inner.events) {
        let now = inner.now();
        match on_conn(events, move |c| on_start(c, now)).await {
            Ok(()) => *ended = true,
            Err(e) => {
                let line = format!("could not end the answer presses of an earlier run: {e}");
                inner.log.line(&line);
            }
        }
    }
    *ended
}

/// Makes a fifth wrong PIN the lock whose lock could not be written, at the start or in this run.
/// Until it is done no press is taken. The caller holds `Inner::pin_try`. Returns whether nothing
/// is left to do.
async fn settle_pin<D: Discord, M: Model>(inner: &Arc<Inner<D, M>>) -> bool {
    if !inner.pin_left.load(Ordering::SeqCst) {
        return true;
    }
    let Some(events) = &inner.events else {
        return true;
    };
    let now = inner.now();
    match on_conn(events, move |c| pin::settle_left(c, now)).await {
        Ok(_) => {
            inner.pin_left.store(false, Ordering::SeqCst);
            true
        }
        Err(e) => {
            let line = format!("could not look for an unfinished PIN try: {e}");
            inner.log.line(&line);
            false
        }
    }
}

/// How long a read of makiba waits for the DMs that are behind to be drawn.
const REDRAW_WAIT: Duration = Duration::from_secs(5);

/// Draws every DM, but `notice`'s, that does not show the state of its cards: an entry that came
/// back after being put off is on two of them. In a task of its own, one at a time: when the
/// buttons are turned off or on many DMs are behind at once, and neither a read of makiba nor the
/// result of a press is to wait for all of them when Discord does not answer.
/// While that task is running, it is asked to do it once more.
pub(super) fn draw_others<D: Discord, M: Model>(inner: &Arc<Inner<D, M>>, notice: Option<i64>) {
    {
        let mut redrawing = inner.redrawing.lock().unwrap();
        if let Some(again) = redrawing.as_mut() {
            *again = true;
            return;
        }
        *redrawing = Some(false);
    }
    let (inner, mut but) = (inner.clone(), notice);
    tokio::spawn(async move {
        loop {
            draw_behind(&inner, but.take()).await;
            let mut redrawing = inner.redrawing.lock().unwrap();
            if *redrawing != Some(true) {
                *redrawing = None;
                return;
            }
            *redrawing = Some(false);
        }
    });
}

async fn draw_behind<D: Discord, M: Model>(inner: &Arc<Inner<D, M>>, notice: Option<i64>) {
    let Some(events) = inner.events.clone() else {
        return;
    };
    let on = inner.answering().is_some();
    match on_conn(&events, move |c| behind(c, usable(c, on))).await {
        Ok(notices) => {
            for other in notices.into_iter().filter(|n| Some(*n) != notice) {
                draw(inner, other).await;
            }
        }
        Err(e) => {
            let line = format!("could not read the cards to draw again: {e}");
            inner.log.line(&line);
        }
    }
}

/// The command of one press.
enum Asks {
    Answer(Call),
    Explain(ExplainCall),
}

impl Asks {
    fn action(&self) -> i64 {
        match self {
            Asks::Answer(call) => call.action,
            Asks::Explain(call) => call.action,
        }
    }

    /// Why makiba is not to be called, by its screen as it is now; `pin`: the right one was typed.
    fn refused(&self, view: &View, pin: bool) -> Option<State> {
        let (now, may, shown) = match self {
            Asks::Answer(call) => {
                let offer = view.offers.get(&call.entry_id);
                // What it is now decides, not the button: one that lets something through needs
                // the PIN.
                let may = offer.is_some_and(|o| o.by_button || (o.by_pin && pin));
                (offer.map(|o| o.version.as_deref()), may, &call.version)
            }
            Asks::Explain(call) => {
                let explain = view.explains.get(&call.entry_id);
                let may = explain.is_some_and(|e| e.asked_by_button);
                (explain.map(|e| Some(&*e.version)), may, &call.version)
            }
        };
        match now {
            None => Some(State::RefusedGone),
            Some(version) if version != Some(shown) => Some(State::RefusedChanged),
            Some(_) => (!may).then_some(State::RefusedGone),
        }
    }

    fn start(&self, makiba: &dyn Makiba) -> std::io::Result<Box<dyn Running>> {
        match self {
            Asks::Answer(call) => makiba.start(call),
            Asks::Explain(call) => makiba.start_explain(call),
        }
    }
}

/// Writes the press as being sent and starts makiba; `None` when a stop, or the shutdown of the
/// process, came first. This is the
/// one place after which a stop is too late: `stopped` is asked last, since a stop can arrive while
/// the write waits for another process's, and from the start of makiba on the answer has gone. The
/// DM then says what became of it, stopped or not.
fn start_unless_stopped(
    events: &EventLog,
    makiba: &dyn Makiba,
    call: &Asks,
    stopped: impl Fn() -> bool,
) -> Result<Option<std::io::Result<Box<dyn Running>>>, Error> {
    if !events.with_conn(|c| calling(c, call.action()))? || stopped() {
        return Ok(None);
    }
    Ok(Some(call.start(makiba)))
}

/// Reads the screen again and, when the entry is as it was shown, calls makiba, once.
async fn carry<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    events: &Arc<EventLog>,
    makiba: Arc<dyn Makiba>,
    call: Asks,
    stops: StopCount,
    pin: Option<pin::Right>,
) -> (State, Option<i32>) {
    let id = call.action();
    let log = |line: String| inner.log.line(&format!("answer press {id}: {line}"));
    let reader = makiba.clone();
    let read = tokio::task::spawn_blocking(move || reader.screen().and_then(|t| screen::read(&t)))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
    let view = match read {
        Ok(view) => view,
        Err(e) => {
            log(format!("makiba could not be read, not sent: {e}"));
            return (State::NotSent, None);
        }
    };
    if let Some(state) = call.refused(&view, pin.is_some()) {
        return (state, None);
    }

    // A stop holds this lock while it closes the gate, so it comes before the command starts, and
    // ends the press, or after. The live gate and the count of stops also hold back a press whose
    // stop could not write the gate, when a resume followed it.
    let op = inner.gate_op.lock().await;
    if stops_now(inner) != Some(stops) {
        return (State::NotSent, None);
    }
    let (events, asked) = (events.clone(), inner.clone());
    let started = tokio::task::spawn_blocking(move || {
        start_unless_stopped(&events, makiba.as_ref(), &call, || {
            stops_now(&asked) != Some(stops)
        })
    })
    .await;
    drop(op);
    let running = match started {
        Ok(Ok(Some(Ok(running)))) => running,
        Ok(Ok(Some(Err(e)))) => {
            log(format!("makiba did not start: {e}"));
            return (State::NotSent, None);
        }
        Ok(Ok(None)) => return (State::NotSent, None),
        Ok(Err(e)) => {
            log(format!("could not be written as being sent, not sent: {e}"));
            return (State::NotSent, None);
        }
        Err(e) => {
            log(format!("not known whether makiba was called: {e}"));
            return (State::Unknown, None);
        }
    };
    match tokio::task::spawn_blocking(move || running.finish()).await {
        Ok(outcome) => {
            let state = state_of(&outcome);
            if state != State::Taken {
                let Outcome { exit, said } = &outcome;
                log(format!("{} (exit {exit:?}): {said}", state.name()));
            }
            (state, outcome.exit)
        }
        Err(e) => {
            log(format!("makiba's result was lost: {e}"));
            (State::Unknown, None)
        }
    }
}

// ---- the message

/// Edits the DM of `notice` to show the state of its cards, when it does not. One at a time, and
/// each reads the rows itself, so an older state never replaces a newer one.
pub(super) async fn draw<D: Discord, M: Model>(inner: &Arc<Inner<D, M>>, notice: i64) {
    let Some(events) = inner.events.clone() else {
        return;
    };
    let _one = inner.drawing.lock().await;
    let on = inner.answering().is_some();
    let read = on_conn(&events, move |c| {
        let usable = usable(c, on);
        Ok((message(c, notice, usable)?, usable))
    });
    let (message, usable) = match read.await {
        Ok((Some(m), usable)) if m.is_behind() => (m, usable),
        Ok(_) => return,
        Err(e) => {
            inner
                .log
                .line(&format!("could not read the cards of notice {notice}: {e}"));
            return;
        }
    };
    let zone = inner.zone();
    let layout = message.layout.as_deref().and_then(Layout::read).map(|l| {
        let mut l = if message.gone {
            l.gone(later::local(inner.now(), &zone))
        } else {
            l
        };
        l.aged(inner.now());
        if !usable {
            l.take_buttons_off();
        }
        for card in &message.cards {
            if let Some(asking) = card.asking(|t| later::local(t, &zone)) {
                l.show_asking(&card.name, asking);
            }
            if let Some((state, yes, at)) = card.press {
                let at = at.map(|t| later::local(t, &zone)).unwrap_or_default();
                l.show(&card.name, Press { state, yes, at });
            }
        }
        l
    });
    // Put-off buttons stay while the DM has an entry that waits for the person.
    let plain = match &layout {
        Some(l) if l.still_waits() => later::with_buttons(message.body.clone(), notice),
        _ => Outgoing::composed(message.body.clone()),
    };
    let (channel, id) = (message.channel, message.id);
    let mut edited = None;
    if let Some(layout) = &layout {
        let msg = layout.laid(plain.clone());
        let shown = layout::readable(&msg.components);
        match edit(inner, channel, id, msg).await {
            Ok(()) => edited = Some(shown),
            Err(LaidError::Failed(e)) => {
                inner.log.line(&format!("could not edit a card: {e}"));
                return;
            }
            Err(LaidError::Refused(e)) => {
                inner
                    .log
                    .line(&format!("the layout of an edit was refused: {e}"));
                let reference = format!("notice@{notice}");
                let ev = events.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    ev.record(store::kind::LAYOUT_REFUSED, &reference, "")
                })
                .await;
            }
        }
    }
    let shown = match edited {
        Some(shown) => shown,
        // Whatever is wrong with its layout, no card goes on saying what is no longer so.
        None => {
            // The refused edit took its time: the age is that of this one.
            let layout = layout.map(|mut l| {
                l.aged(inner.now());
                l
            });
            let msg = layout::least(layout.as_ref(), message.gone, plain);
            let shown = layout::readable(&msg.components);
            if let Err(e) = edit(inner, channel, id, msg).await {
                inner.log.line(&format!("could not edit a card: {e}"));
                return;
            }
            shown
        }
    };
    let written = on_conn(&events, move |c| drawn(c, notice, &message, &shown)).await;
    if let Err(e) = written {
        inner
            .log
            .line(&format!("could not write what notice {notice} shows: {e}"));
    }
}

/// One edit; one that Discord does not answer for is given up, since every other DM waits for it,
/// and made again after the next read.
async fn edit<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    channel: u64,
    id: u64,
    msg: super::Laid,
) -> Result<(), LaidError> {
    tokio::time::timeout(EDIT_WAIT, inner.discord.edit_laid(channel, id, msg))
        .await
        .unwrap_or_else(|_| Err(LaidError::Failed("no answer in time".into())))
}

/// Whether notice `notice` has answer cards.
fn has_cards(conn: &Connection, notice: i64) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM answer_card WHERE notice_id = ?1)",
        [notice],
        |r| r.get(0),
    )?)
}

impl<D: Discord, M: Model> Bot<D, M> {
    /// Turns the answer buttons on, with the makiba they answer at (default off). To be set after
    /// the person key: without a protected one no entry gets buttons.
    pub fn set_answer_buttons(&self, makiba: Option<Arc<dyn Makiba>>) {
        if makiba.is_some() && self.protected_person_key().is_none() {
            self.inner.log.line(
                "the answer buttons are on, but makiba's person key was not protected at this \
                 start, so no DM gets them",
            );
        }
        *self.inner.answers.lock().unwrap() = makiba;
        self.tell_sender();
    }

    /// Tells the outbox's sender, which asks it at each send, whether this run has the buttons.
    pub(super) fn tell_sender(&self) {
        let on = self.inner.answering().is_some();
        self.inner.outbox.answers.store(on, Ordering::SeqCst);
    }

    /// What of `view` a DM may offer buttons on; nothing while they are off. Those that ask for
    /// the PIN need one that is set, and an entry that is drawn just as makiba wrote it. While
    /// wrong PINs hold the buttons back it is the same: they come once the lock is taken off.
    pub(super) fn offers(&self, view: &screen::View) -> BTreeMap<i64, Offer> {
        let (Some(events), Some(_)) = (&self.inner.events, self.inner.answering()) else {
            return BTreeMap::new();
        };
        let mut offers = view.offers.clone();
        if offers.values().any(|o| o.by_pin) {
            let set = events.with_conn(pin::is_set).unwrap_or_else(|e| {
                let line = format!("could not read whether a PIN is set: {e}");
                self.inner.log.line(&line);
                false
            });
            let exact = |id: &i64| {
                let mut same = view
                    .entries
                    .iter()
                    .filter(|p| p.part == "answer" && p.id == *id);
                same.next().is_some_and(layout::drawn_as_written)
            };
            for (id, offer) in &mut offers {
                offer.by_pin = offer.by_pin && set && exact(id);
            }
        }
        offers
    }

    /// The entries of `view` a DM may offer the button for more explanation on; none while the
    /// answer buttons are off. It asks for no PIN, since it answers nothing.
    pub(super) fn explains(&self, view: &View) -> BTreeMap<i64, screen::Explain> {
        match (&self.inner.events, self.inner.answering()) {
            (Some(_), Some(_)) => view.explains.clone(),
            _ => BTreeMap::new(),
        }
    }

    /// Edits those of `due`, the DMs whose entries are gone, that have answer buttons: only here is
    /// the state of their cards known. Returns the others.
    pub(super) async fn draw_gone(&self, due: Vec<store::GoneButtons>) -> Vec<store::GoneButtons> {
        let Some(events) = self.inner.events.clone() else {
            return due;
        };
        let mut others = Vec::new();
        for d in due {
            let id = d.notice_id;
            if d.laid != Some(true) {
                others.push(d);
                continue;
            }
            match on_conn(&events, move |c| has_cards(c, id)).await {
                Ok(true) => draw(&self.inner, id).await,
                Ok(false) => others.push(d),
                // Left for the next read: the other edit would take the result of a press away.
                Err(e) => {
                    let line = format!("could not read whether notice {id} has cards: {e}");
                    self.inner.log.line(&line);
                }
            }
        }
        others
    }

    /// Makes the edits again that Discord did not take, or that a killed run left. The read that
    /// asks for them waits [`REDRAW_WAIT`] at most; they go on without it.
    pub(super) async fn redraw_cards(&self) {
        end_left(&self.inner).await;
        draw_others(&self.inner, None);
        let drawn = async {
            while self.inner.redrawing.lock().unwrap().is_some() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let _ = tokio::time::timeout(REDRAW_WAIT, drawn).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_button_id_reads_back_and_others_do_not() {
        for yes in [true, false] {
            let id = button_id(yes, "5f0c");
            assert_eq!(parse(&id), Some((yes, "5f0c")));
            assert_eq!(parse_pin(&id), None);
            let id = pin_button_id(yes, "5f0c");
            assert_eq!(parse_pin(&id), Some((yes, "5f0c")));
            assert_eq!(parse(&id), None);
        }
        for other in [
            "kureha:stop",
            "kureha:answer:maybe:5f0c",
            "kureha:answer:yes",
        ] {
            assert_eq!(parse(other), None, "{other}");
        }
    }

    #[test]
    fn every_state_reads_back_and_an_unknown_name_never_reopens_a_card() {
        for state in State::ALL {
            assert_eq!(State::of(state.name()), state);
        }
        assert_eq!(State::of("later"), State::Unknown);
        assert!(DRAWN.contains(&format!("'{}'", store::DRAWN_OPEN)));
    }
}
