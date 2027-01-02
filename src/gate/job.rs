//! The record of each text handed to the outside program (`docs/outside-job.md`, kureha#390): one row
//! of the table `job` for each card, from the moment it is made until its real cost is known.
//!
//! This file alone writes that table, and alone asks [`desk::Caller`] for a job.
//!
//! - **A text goes out once at most.** [`Jobs::begin`] writes `calling` before the command starts; from
//!   that commit on the text counts as gone out. What is not clear is asked for with `show` and closed
//!   by `cancel`, never by another `ask`.
//! - **One question at a time for a row, held in the record.** A question first raises the row's
//!   `asked_no`. Its answer is written only while the row still has that number, else it is dropped
//!   whole, so an older answer never overwrites a newer one, also with two kurehas on one record.
//! - **A mark wins.** The write of an answer reads `cancel_asked_at` and `forgotten_at` in its own
//!   transaction. With one of them set no answer opens a row or stores a page.
//! - **An end is told once** (kureha#320, `job_page.rs`). [`DUE`] alone says which rows are still to be
//!   told, and [`Jobs::told`] alone writes `told_at`, by that same condition. It is never taken back.
//! - **The person's `中止` is one write** (kureha#322, [`Jobs::cancel`]): the mark on a job under way, or
//!   `withheld_at` on one that is done and not told, whose page it empties. Neither is ever taken back.
//! - **A stop ends every job under way** (kureha#324): [`stop_all`] marks them in the transaction that
//!   closes the gate. A mark that the record refuses is owed: every later write here makes it first, and
//!   until then the desk is asked from memory ([`Known`]). No gate opens over an owed one.
//! - The lock of [`Jobs`]' connection is taken before the one of its memory and that of the
//!   [`store::EventLog`], never after.
//! - No lock and no transaction is held while a command runs.
//! - Events and the log hold numbers, states and reasons: no text, key, desk or folder.

use super::desk::{
    self, Asked, Asking, Caller, Limits, Most, Order, Refusal, Settings, State, Verb, Who,
};
use super::stdin_run::NotStarted;
use super::{Children, Log, money};
use crate::{Error, store};
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

/// The one account there is (see `docs/design-concept.md`: every row carries its account).
const ACCOUNT: i64 = 1;
/// What the `handover` row says the text went to.
const PROVIDER: &str = "desk";

/// The event of a row's change of state, and of its cost.
pub const STATE: &str = "job_state";
pub const COST: &str = "job_cost";
/// The event of a job under way that a stop ends.
pub const STOPPED: &str = "job_stop";

/// From here on a call has ended in whichever process it ran, and a job the desk does not know is
/// closed.
const WAIT: SignedDuration = SignedDuration::from_secs(60);
/// How long a question keeps its row: longer than its two commands may take.
const CLAIM: SignedDuration = SignedDuration::from_secs(90);
/// How often a job is asked about, and an ended one from an hour after its end on.
const OFTEN: SignedDuration = SignedDuration::from_secs(30);
const RARELY: SignedDuration = SignedDuration::from_secs(3600);
/// How many ended rows are asked about at once. The job under way always is.
const ENDED_AT_ONCE: usize = 8;
/// How long the thread of [`Jobs::spawn`] sleeps between two passes.
const EVERY: Duration = Duration::from_secs(1);

/// The rows of which the desk is still to be asked something, now or later.
const ASKED: &str = "state IN ('calling', 'unknown', 'open')
    OR (state IN ('done', 'failed', 'cancelled') AND cost_final = 0)";

/// The rows whose end the person is still to be told: a page, or that there is none. A cancel that kureha
/// or the person asked for is on the card alone, and a page held back is told no more.
const DUE: &str =
    "(state IN ('done', 'failed') OR (state = 'cancelled' AND cancel_asked_at IS NULL))
    AND told_at IS NULL AND withheld_at IS NULL AND forgotten_at IS NULL
    AND EXISTS (SELECT 1 FROM job_card WHERE job_card.job_id = job.id)";

/// The state of a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Offered,
    Dismissed,
    Calling,
    Unknown,
    Open,
    Done,
    Failed,
    Cancelled,
    Refused,
    NotTaken,
}

impl Stage {
    pub(super) const ALL: [Stage; 10] = [
        Stage::Offered,
        Stage::Dismissed,
        Stage::Calling,
        Stage::Unknown,
        Stage::Open,
        Stage::Done,
        Stage::Failed,
        Stage::Cancelled,
        Stage::Refused,
        Stage::NotTaken,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Stage::Offered => "offered",
            Stage::Dismissed => "dismissed",
            Stage::Calling => "calling",
            Stage::Unknown => "unknown",
            Stage::Open => "open",
            Stage::Done => "done",
            Stage::Failed => "failed",
            Stage::Cancelled => "cancelled",
            Stage::Refused => "refused",
            Stage::NotTaken => "not_taken",
        }
    }

    fn of(name: &str) -> Result<Stage, Error> {
        let found = Stage::ALL.into_iter().find(|s| s.name() == name);
        found.ok_or_else(|| Error::Command(format!("stored job state {name:?}")))
    }

    /// It has the one place, and counts with its limit.
    fn under_way(self) -> bool {
        matches!(self, Stage::Calling | Stage::Unknown | Stage::Open)
    }

    /// It was taken and has ended: it is asked about until its cost is final.
    fn ended(self) -> bool {
        matches!(self, Stage::Done | Stage::Failed | Stage::Cancelled)
    }
}

/// Why nothing was handed over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held {
    /// Look-ups are off, or not set.
    Off,
    /// This run has no model, so nothing goes outside either.
    NoModel,
    /// The gate is closed.
    Closed,
    /// A stop came since the press, or before the command started.
    Stopped,
    /// `who` did not answer.
    NoAnswer,
    /// It is another desk than the card's, or it has moved.
    OtherDesk,
    OtherFolder,
    /// The desk's folder is not among those the model is refused.
    FolderNotKept,
    /// The row's limit is above the desk's ceiling, or in another currency than the desk's.
    CeilingMinutes,
    CeilingCost,
    CeilingWaitHours,
    CeilingCurrency,
    /// The row is not there, or is no card that waits for a press.
    NotOffered,
    Cancelled,
    Forgotten,
    /// Another job is under way.
    Busy,
    /// The currency set now is not the row's.
    OtherCurrency,
    /// It does not fit in what is left of the month.
    Month,
    /// The command did not start.
    NotStarted,
    /// The record could not be read or written.
    Record(String),
}

impl From<Error> for Held {
    fn from(e: Error) -> Held {
        Held::Record(e.to_string())
    }
}

impl From<rusqlite::Error> for Held {
    fn from(e: rusqlite::Error) -> Held {
        Error::from(e).into()
    }
}

/// `cancel_why` of a cancel that the person asked for, of a stop's, and of kureha's own for a job the desk
/// did not know.
const PERSON: &str = "person";
const STOP: &str = "stop";
const MISSING: &str = "missing";

/// Marks every job under way as ended by a stop that came `at`, and gives those it marked. One that the
/// person or a stop ended before stays as it is. No row is read as a whole, so that one that does not read
/// keeps no gate from being written.
pub(crate) fn stop_all(tx: &Connection, at: Timestamp) -> Result<Vec<i64>, Error> {
    let mut stmt = tx.prepare(
        "UPDATE job SET cancel_asked_at = COALESCE(cancel_asked_at, ?2), cancel_why = ?3
         WHERE account = ?1 AND state IN ('calling', 'unknown', 'open')
           AND COALESCE(cancel_why, '') NOT IN (?3, ?4)
         RETURNING id",
    )?;
    let marked = stmt.query_map(params![ACCOUNT, at.to_string(), STOP, PERSON], |r| r.get(0))?;
    let marked: Vec<i64> = marked.collect::<Result<_, _>>()?;
    for id in &marked {
        store::append(tx, at, STOPPED, &format!("job@{id}"), "")?;
    }
    Ok(marked)
}

/// A job that a stop ended, for the reply to the resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stopped {
    pub(crate) id: i64,
    /// `None` when it does not read.
    pub(crate) stage: Option<Stage>,
    /// The desk said that it has ended, and the row does not say so.
    pub(crate) unwritten: bool,
}

/// The jobs that stops ended since the last resume, the oldest first.
pub(crate) fn stopped_since_resume(conn: &Connection) -> Result<Vec<Stopped>, Error> {
    // The events since then are read once, and each names its row.
    let mut stmt = conn.prepare(
        "SELECT DISTINCT job.id, job.state FROM event
             CROSS JOIN job ON job.id = CAST(substr(event.\"ref\", 5) AS INTEGER)
         WHERE event.kind = ?2 AND job.account = ?1 AND event.id >
             COALESCE((SELECT max(id) FROM event WHERE kind = ?3), 0)
         ORDER BY job.id",
    )?;
    let all = stmt.query_map(params![ACCOUNT, STOPPED, store::kind::RESUME], |r| {
        let state: Result<String, _> = r.get(1);
        Ok(Stopped {
            id: r.get(0)?,
            stage: state.ok().and_then(|s| Stage::of(&s).ok()),
            unwritten: false,
        })
    })?;
    Ok(all.collect::<Result<_, _>>()?)
}

/// What a stop wrote, or could not.
pub(crate) struct Closed {
    /// How many waiting sends were cancelled with the gate; an error when it could not be written closed.
    pub(crate) gate: Result<usize, Error>,
    /// How many jobs under way it ends.
    pub(crate) jobs: usize,
    /// Whether that is written.
    pub(crate) written: bool,
}

/// What became of [`Jobs::cancel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cancel {
    /// It is written: the card says what it came to.
    Written,
    /// The person had cancelled it before.
    Already,
    /// The card had been dismissed.
    Dismissed,
    /// It has ended, and there is nothing to hold back.
    Over,
    /// It is not there, or is forgotten.
    Gone,
}

/// What became of [`Jobs::forget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Forgot {
    /// The desk said that it has forgotten the job.
    Done,
    /// To be asked again.
    NotYet,
}

/// A text on its way: its command runs. For [`Jobs::finish`].
pub struct HandOver {
    id: i64,
    no: i64,
    began: Timestamp,
    command: Vec<String>,
    asking: Asking,
    running: Running,
}

/// A question that has its row, and what it needs to be asked.
struct Question {
    id: i64,
    no: i64,
    began: Timestamp,
    verb: Verb,
    desk: String,
    key: String,
    command: Vec<String>,
    /// Its place among the questions of this process.
    seq: u64,
    /// Held until the answer is written.
    _running: Running,
}

/// What came back.
enum Word<'a> {
    Refused(Refusal),
    /// The text may have arrived.
    Unclear,
    Job(&'a desk::Job, &'a [String]),
}

/// A row, without its texts.
struct Row {
    id: i64,
    key: String,
    state: Stage,
    minutes: i64,
    limit: i64,
    currency: String,
    wait_hours: i64,
    desk: String,
    folder: String,
    command: Vec<String>,
    called_at: Option<Timestamp>,
    /// Where the waits of 60 s begin: `called_at`, or later when the clock was set back.
    wait_from: Option<Timestamp>,
    taken: bool,
    worked_seconds: i64,
    cost: i64,
    cost_final: bool,
    reason: Option<String>,
    ended_at: Option<Timestamp>,
    cancel_asked_at: Option<Timestamp>,
    cancel_why: Option<String>,
    forgotten_at: Option<Timestamp>,
    asked_no: i64,
    asked_at: Option<Timestamp>,
    /// The desk's last word on the job while it was under way and unmarked, once a `show` brought one.
    progress: Option<String>,
    told_at: Option<Timestamp>,
    /// The month's sum and its amount as the real cost came to be known, where it had passed it.
    passed: Option<(i64, i64)>,
    /// The person's cancel came when the page was there and not told.
    withheld_at: Option<Timestamp>,
}

/// The id of a row, and the row where it reads.
type Numbered = (i64, Result<Row, Error>);

const COLUMNS: &str =
    "id, key, state, minutes, cost_limit_micros, currency, wait_hours, desk, folder,
    command, called_at, wait_from, taken, worked_seconds, cost_micros, cost_final, reason, ended_at,
    cancel_asked_at, cancel_why, forgotten_at, asked_no, asked_at, progress, told_at,
    passed_sum, passed_month, withheld_at";

impl Row {
    /// The rows of which `which`, a condition, is true, each with its id.
    fn each(conn: &Connection, which: &str) -> Result<Vec<Numbered>, Error> {
        let text =
            format!("SELECT {COLUMNS} FROM job WHERE account = ?1 AND ({which}) ORDER BY id");
        let mut stmt = conn.prepare(&text)?;
        let mut rows = stmt.query([ACCOUNT])?;
        let mut each = Vec::new();
        while let Some(r) = rows.next()? {
            each.push((r.get(0)?, Row::read(r)));
        }
        Ok(each)
    }

    /// The same, when every one of them reads.
    fn all(conn: &Connection, which: &str) -> Result<Vec<Row>, Error> {
        let each = Row::each(conn, which)?;
        each.into_iter().map(|(_, row)| row).collect()
    }

    fn read(r: &rusqlite::Row) -> Result<Row, Error> {
        let time = |at: usize| -> Result<Option<Timestamp>, Error> {
            let text: Option<String> = r.get(at)?;
            text.map(|t| store::parse_time(&t)).transpose()
        };
        let stored: String = r.get(9)?;
        Ok(Row {
            id: r.get(0)?,
            key: r.get(1)?,
            state: Stage::of(&r.get::<_, String>(2)?)?,
            minutes: r.get(3)?,
            limit: r.get(4)?,
            currency: r.get(5)?,
            wait_hours: r.get(6)?,
            desk: r.get(7)?,
            folder: r.get(8)?,
            command: command(&stored)
                .ok_or_else(|| Error::Command("a stored job command does not read".into()))?,
            called_at: time(10)?,
            wait_from: time(11)?,
            taken: r.get(12)?,
            worked_seconds: r.get(13)?,
            cost: r.get(14)?,
            cost_final: r.get(15)?,
            reason: r.get(16)?,
            ended_at: time(17)?,
            cancel_asked_at: time(18)?,
            cancel_why: r.get(19)?,
            forgotten_at: time(20)?,
            asked_no: r.get(21)?,
            asked_at: time(22)?,
            progress: r.get(23)?,
            told_at: time(24)?,
            passed: r.get::<_, Option<i64>>(25)?.zip(r.get(26)?),
            withheld_at: time(27)?,
        })
    }

    fn one(conn: &Connection, id: i64) -> Result<Option<Row>, Error> {
        Ok(Row::all(conn, &format!("id = {id}"))?.pop())
    }

    /// Writes what may change after the row was made, but for `forgotten_at`, `told_at`, `withheld_at` and
    /// `passed`, which have writers of their own. `page` is written with `done` alone.
    fn save(&self, tx: &Transaction, page: Option<&str>) -> Result<(), Error> {
        let time = |at: Option<Timestamp>| at.map(|t| t.to_string());
        tx.execute(
            "UPDATE job SET state = ?2, command = ?3, called_at = ?4, wait_from = ?5, taken = ?6,
                 worked_seconds = ?7, cost_micros = ?8, cost_final = ?9, reason = ?10, ended_at = ?11,
                 cancel_asked_at = ?12, cancel_why = ?13, asked_no = ?14, asked_at = ?15,
                 page = COALESCE(?16, page), progress = ?17
             WHERE id = ?1",
            params![
                self.id,
                self.state.name(),
                words(&self.command),
                time(self.called_at),
                time(self.wait_from),
                self.taken,
                self.worked_seconds,
                self.cost,
                self.cost_final,
                self.reason,
                time(self.ended_at),
                time(self.cancel_asked_at),
                self.cancel_why,
                self.asked_no,
                time(self.asked_at),
                page,
                self.progress,
            ],
        )?;
        Ok(())
    }

    fn marked(&self) -> bool {
        self.cancel_asked_at.is_some() || self.forgotten_at.is_some()
    }

    /// Whether the person asked for its end, by `中止` or by a stop.
    fn by_person(&self) -> bool {
        let theirs = matches!(self.cancel_why.as_deref(), Some(PERSON | STOP));
        self.cancel_asked_at.is_some() && theirs
    }

    /// Whether another question has the row at `now`.
    fn claimed(&self, now: Timestamp, left: Option<&i64>) -> bool {
        let stands = |at: Timestamp| at <= now && now.duration_since(at) < CLAIM;
        self.asked_at.is_some_and(stands) && left != Some(&self.asked_no)
    }

    /// Gives the row to a question that begins now, and its number.
    fn claim(&mut self, now: Timestamp) -> i64 {
        self.asked_no += 1;
        self.asked_at = Some(now);
        self.asked_no
    }

    /// Goes to `to` and writes the event of it.
    fn go(&mut self, tx: &Transaction, now: Timestamp, to: Stage, why: &str) -> Result<(), Error> {
        let from = std::mem::replace(&mut self.state, to);
        if to != Stage::Offered && !to.under_way() {
            self.ended_at = Some(now);
        }
        let detail = format!("from={} to={} reason={why}", from.name(), to.name());
        store::append(tx, now, STATE, &format!("job@{}", self.id), &detail)
    }

    /// Takes the numbers of `job`, unless the desk does not know it, or no longer knows that it took
    /// it: one that lost its record must not lower the month.
    fn count(&mut self, tx: &Transaction, now: Timestamp, job: &desk::Job) -> Result<(), Error> {
        if job.state == State::None || (self.taken && !job.taken) || self.cost_final {
            return Ok(());
        }
        self.taken = job.taken;
        self.worked_seconds = job.worked_seconds;
        if (self.cost, self.cost_final) == (job.cost_micros, job.cost_final) {
            return Ok(());
        }
        (self.cost, self.cost_final) = (job.cost_micros, job.cost_final);
        let detail = format!(
            "micros={} currency={} final={}",
            self.cost, self.currency, self.cost_final
        );
        store::append(tx, now, COST, &format!("job@{}", self.id), &detail)
    }

    /// Takes the answer to a question that began at `began`, and gives the page to keep.
    fn answered<'a>(
        &mut self,
        tx: &Transaction,
        (began, now): (Timestamp, Timestamp),
        job: &'a desk::Job,
        command: &[String],
    ) -> Result<Option<&'a str>, Error> {
        if job.state != State::None {
            self.command = command.to_vec();
        }
        if !self.state.under_way() {
            if self.state.ended() {
                self.count(tx, now, job)?;
            }
            return Ok(None);
        }
        self.count(tx, now, job)?;
        let marked = self.marked();
        match job.state {
            State::None if marked => {}
            State::None if self.state == Stage::Open => {
                self.reason = Some("gone".to_string());
                self.go(tx, now, Stage::Failed, "gone")?;
            }
            State::None => {
                let waited = self.wait_from.map(|from| began.duration_since(from));
                if waited.is_some_and(|w| w >= WAIT) {
                    self.cancel_asked_at = Some(now);
                    self.cancel_why = Some(MISSING.to_string());
                }
            }
            State::Waiting | State::Working | State::Question => {
                // In `calling` this is the answer to the `ask`, not yet a look at the job.
                if !marked && self.state != Stage::Calling {
                    self.progress = progress(job.state).map(String::from);
                }
                if !marked && self.state != Stage::Open {
                    self.go(tx, now, Stage::Open, "")?;
                } else if marked && self.state == Stage::Calling {
                    self.go(tx, now, Stage::Unknown, "")?;
                }
            }
            State::Done | State::Failed if !marked => {
                if self.state != Stage::Open {
                    self.go(tx, now, Stage::Open, "")?;
                }
                if job.state == State::Done {
                    self.go(tx, now, Stage::Done, "")?;
                    return Ok(job.page.as_deref());
                }
                let why = job.reason.map_or("error", reason);
                self.reason = Some(why.to_string());
                self.go(tx, now, Stage::Failed, why)?;
            }
            State::Done | State::Failed | State::Cancelled | State::Forgotten => {
                let to = if self.taken {
                    Stage::Cancelled
                } else {
                    Stage::NotTaken
                };
                let why = self.cancel_why.clone().unwrap_or_default();
                self.go(tx, now, to, &why)?;
            }
        }
        Ok(None)
    }
}

/// What a `cancel` needs of a row under way when the row does not read or takes no write. Each column is read
/// by itself: one that does not read is `None`.
#[derive(Clone)]
struct Known {
    key: Option<String>,
    desk: Option<String>,
    command: Option<Vec<String>>,
    calling: bool,
    wait_from: Option<Timestamp>,
    asked_no: Option<i64>,
    asked_at: Option<Timestamp>,
    /// Its end was asked for, by whomever.
    marked: bool,
    /// The person or a stop asked for it.
    by_person: bool,
}

/// A row that was written, and what is known of it while it is under way.
type Note = (i64, Option<Known>);

impl Known {
    fn of(row: &Row) -> Note {
        let known = row.state.under_way().then(|| Known {
            key: Some(row.key.clone()),
            desk: Some(row.desk.clone()),
            command: Some(row.command.clone()),
            calling: row.state == Stage::Calling,
            wait_from: row.wait_from,
            asked_no: Some(row.asked_no),
            asked_at: row.asked_at,
            marked: row.marked(),
            by_person: row.by_person(),
        });
        (row.id, known)
    }

    /// Every row under way.
    fn all(conn: &Connection) -> Result<BTreeMap<i64, Known>, Error> {
        let mut stmt = conn.prepare(
            "SELECT id, key, desk, command, state = 'calling', wait_from, asked_no, asked_at,
                 cancel_asked_at IS NOT NULL OR forgotten_at IS NOT NULL,
                 COALESCE(cancel_why, '') IN (?2, ?3)
             FROM job WHERE account = ?1 AND state IN ('calling', 'unknown', 'open')",
        )?;
        let all = stmt.query_map(params![ACCOUNT, PERSON, STOP], |r| {
            let text = |at: usize| r.get::<_, String>(at).ok();
            let time = |at: usize| text(at).and_then(|t| store::parse_time(&t).ok());
            let known = Known {
                key: text(1),
                desk: text(2),
                command: text(3).and_then(|c| command(&c)),
                calling: r.get(4)?,
                wait_from: time(5),
                asked_no: r.get(6).ok(),
                asked_at: time(7),
                marked: r.get(8)?,
                by_person: r.get(9)?,
            };
            Ok((r.get(0)?, known))
        })?;
        Ok(all.collect::<Result<_, _>>()?)
    }

    /// Whether a command that began in an earlier run may still be at it at `now`. `left` as in
    /// [`Row::claimed`].
    fn waits(&self, now: Timestamp, left: Option<&i64>) -> bool {
        let (from, long) = if self.calling {
            (self.wait_from, WAIT)
        } else {
            (self.asked_at, CLAIM)
        };
        let over = left.is_some() && left == self.asked_no.as_ref();
        !over && from.is_some_and(|from| from <= now && now.duration_since(from) < long)
    }
}

fn words(command: &[String]) -> String {
    serde_json::to_string(command).expect("words are JSON")
}

/// A stored command, where it can name a program: what the setting has to hold too (`desk.rs`).
fn command(stored: &str) -> Option<Vec<String>> {
    let words: Vec<String> = serde_json::from_str(stored).ok()?;
    let runs = words.first().is_some_and(|w| !w.is_empty());
    (runs && !words.iter().any(|w| w.contains('\0'))).then_some(words)
}

fn progress(state: State) -> Option<&'static str> {
    match state {
        State::Waiting => Some("waiting"),
        State::Working => Some("working"),
        State::Question => Some("question"),
        _ => None,
    }
}

fn reason(why: desk::Reason) -> &'static str {
    match why {
        desk::Reason::Time => "time",
        desk::Reason::Cost => "cost",
        desk::Reason::ProviderLimit => "provider_limit",
        desk::Reason::Interrupted => "interrupted",
        desk::Reason::NoAnswer => "no_answer",
        desk::Reason::Error => "error",
    }
}

fn refusal(why: Refusal) -> &'static str {
    match why {
        Refusal::Limit => "limit",
        Refusal::Busy => "busy",
        Refusal::Key => "key",
        Refusal::Question => "question",
        Refusal::Desk => "desk",
    }
}

/// A key: 128 random bits in lower-case hexadecimal.
fn new_key() -> Result<String, Error> {
    let mut bytes = [0; 16];
    std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// What the jobs of a month count with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Counted {
    /// `None` when it is too large to reckon with.
    sum: Option<i64>,
    /// The real cost of one of them is not known yet.
    open: bool,
}

/// What the rows of `currency` handed over at or after `since` count with (section 7). There is no
/// upper end: a row whose time lies in the future, since the clock was set back, counts as well.
fn counted(conn: &Connection, currency: &str, since: Timestamp) -> Result<Counted, Error> {
    let (mut sum, mut open) = (Some(0_i64), false);
    for row in Row::all(
        conn,
        "state IN ('calling', 'unknown', 'open', 'done', 'failed', 'cancelled')",
    )? {
        if row.currency == currency && row.called_at.is_some_and(|at| at >= since) {
            let counts = if row.cost_final {
                row.cost
            } else {
                row.limit.max(row.cost)
            };
            sum = sum.and_then(|s| s.checked_add(counts));
            open |= !row.cost_final;
        }
    }
    Ok(Counted { sum, open })
}

/// Whether a job with the limit `cost` fits in the month's amount beside `sum`.
fn fits(sum: Option<i64>, cost: i64, limits: &Limits) -> bool {
    sum.and_then(|sum| sum.checked_add(cost))
        .is_some_and(|sum| sum <= limits.month_cost_micros)
}

/// Which limits of a job a desk with the ceilings `most` does not allow. Another currency comes
/// first: with it the cost says nothing.
fn above(most: &Most, minutes: i64, cost: i64, currency: &str, wait_hours: i64) -> Vec<Held> {
    let other = most.currency != currency;
    [
        (other, Held::CeilingCurrency),
        (minutes > most.minutes, Held::CeilingMinutes),
        (!other && cost > most.cost_micros, Held::CeilingCost),
        (wait_hours > most.wait_hours, Held::CeilingWaitHours),
    ]
    .into_iter()
    .filter_map(|(is, why)| is.then_some(why))
    .collect()
}

/// Whether the desk's `folder` is among those the model is refused.
fn kept(conn: &Connection, folder: &str) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM desk_folder WHERE account = ?1 AND path = ?2)",
        params![ACCOUNT, folder],
        |r| r.get(0),
    )?)
}

/// The desk of `settings` as it is now, when a text could go to it at all: every setting reads, it
/// answers, its currency is the one set and its folder is kept from the model. For the permission to
/// talk (`talk_permission.rs`). Slow, and to be called with no transaction.
pub(super) fn ready_desk(
    conn: &Connection,
    settings: &Settings,
    caller: &Caller,
) -> Result<Who, Held> {
    let Settings::On { command, limits } = settings else {
        return Err(Held::Off);
    };
    let who = caller.who(command).map_err(|_| Held::NoAnswer)?;
    if who.most.currency != limits.currency {
        return Err(Held::CeilingCurrency);
    }
    if !kept(conn, &who.folder)? {
        return Err(Held::FolderNotKept);
    }
    Ok(who)
}

/// What a card shows of a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub id: i64,
    /// What is handed over, byte for byte.
    pub text: String,
    pub stage: Stage,
    pub minutes: i64,
    pub cost_micros: i64,
    pub currency: String,
    pub wait_hours: i64,
    pub reason: Option<String>,
    /// It was cancelled since the desk did not know it at first.
    pub missing: bool,
    /// Its end was asked for, by whomever.
    pub cancelled: bool,
    /// The person asked for it, by `中止` or by a stop.
    pub by_person: bool,
    /// The person held its page back.
    pub withheld: bool,
    pub forgotten: bool,
    /// While it is under way: waiting, working or question, once the desk said so.
    pub progress: Option<String>,
    /// What it cost so far, and whether that is its real cost.
    pub spent_micros: i64,
    pub cost_final: bool,
    /// The person was told of its end.
    pub told: bool,
    /// The month's sum and its amount as this job's real cost came to be known, where it had passed it.
    pub passed: Option<(i64, i64)>,
}

impl Shown {
    /// Whether the card waits for a press.
    pub fn waits(&self) -> bool {
        self.stage == Stage::Offered && !self.cancelled && !self.forgotten
    }

    /// Whether the person can still end it or hold its page back.
    pub fn may_cancel(&self) -> bool {
        !self.forgotten
            && match self.stage {
                Stage::Done => !self.told && !self.withheld,
                stage => stage.under_way() && !self.by_person,
            }
    }

    /// Whether nothing on the card can change any more. An end that is told in a message of its own is
    /// not over before that.
    pub fn over(&self) -> bool {
        let told = self.told || self.withheld || (self.stage == Stage::Cancelled && self.cancelled);
        match self.stage {
            _ if self.waits() => false,
            stage if stage.ended() => told && self.cost_final,
            stage => !stage.under_way(),
        }
    }
}

/// The end of a job that the person is still to be told ([`DUE`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ending {
    pub id: i64,
    /// The channel of its card.
    pub channel: u64,
    pub stage: Stage,
    pub reason: Option<String>,
    pub currency: String,
    pub spent_micros: i64,
    pub cost_final: bool,
    /// Text from outside; for a job that is done.
    pub page: Option<String>,
}

/// What the look-ups of this month came to, in the currency of one job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Used {
    /// `None` when it is too large to reckon with.
    pub sum: Option<i64>,
    /// The real cost of one of them is not known yet.
    pub open: bool,
    /// The month's amount, where it can be read and is in that currency.
    pub month: Option<i64>,
}

impl Used {
    /// The sum and the amount, where the one is above the other.
    pub fn passed(&self) -> Option<(i64, i64)> {
        self.sum.zip(self.month).filter(|(sum, month)| sum > month)
    }
}

/// How the limit of a card stands to the month.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Room {
    Fits,
    /// It does not fit beside `sum` in the amount `month`.
    Full {
        sum: i64,
        month: i64,
    },
    /// The sum is too large to reckon with.
    TooLarge,
    /// Look-ups are off, or the card is in another currency than the one set now.
    NotAsked,
}

/// What this process remembers of its questions.
#[derive(Default)]
struct Memory {
    /// When the last question about a row began.
    last: HashMap<i64, Timestamp>,
    /// The number of a question of this process that ended and could not be written: it no longer
    /// has its row.
    left: HashMap<i64, i64>,
    /// How many ended rows are being asked about.
    ended: usize,
    /// The rows that do not read, of which the log was told.
    unread: HashSet<i64>,
    /// When the stop came whose mark the record did not take yet.
    owed: Option<Timestamp>,
    /// The rows under way, as they were read last.
    known: BTreeMap<i64, Known>,
    /// The commands of this process that run about a row.
    running: HashMap<i64, Vec<Kind>>,
    /// The rows of which the desk said to such a `cancel` that the job has ended.
    ended_there: HashSet<i64>,
    /// How many questions this process has begun. Each takes the count as its number.
    questions: u64,
    /// For each desk, the number of the newest question whose outcome was passed on.
    newest: HashMap<String, u64>,
    /// Who is told what the questions came to (kureha#321).
    watch: Option<Watching>,
    /// What came before anyone watched.
    unheard: Vec<Seen>,
}

impl Memory {
    fn tell(&mut self, seen: Seen) {
        match &mut self.watch {
            Some(watch) => watch(seen),
            None if self.unheard.len() < UNHEARD => self.unheard.push(seen),
            None => {}
        }
    }
}

type Watching = Box<dyn FnMut(Seen) + Send>;

/// The most outcomes kept until someone watches.
const UNHEARD: usize = 64;

/// What the questions about the jobs show of a desk.
pub(super) enum Seen {
    /// The desk of this name answered a question that began at `began`.
    Answered {
        desk: String,
        began: Timestamp,
        runner_seen_at: Option<i64>,
    },
    /// A question about a job at this desk got no answer that reads.
    Failed { desk: String, began: Timestamp },
    /// The desks about whose jobs anything is still to be asked; about no other one is.
    Asking(BTreeSet<String>),
}

/// What a command about a row is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    HandOver,
    /// It took the row, as [`Jobs::claim`] does.
    Question,
    /// A `cancel` from memory: nothing of the usual way is started beside it.
    FromMemory,
}

/// One command about a row, until it is dropped.
struct Running {
    memory: Arc<Mutex<Memory>>,
    id: i64,
    kind: Kind,
}

impl Running {
    /// For a command of the usual way; none while a `cancel` from memory runs.
    fn usual(memory: &Arc<Mutex<Memory>>, id: i64, kind: Kind) -> Option<Running> {
        let mut all = lock(memory);
        let now = all.running.entry(id).or_default();
        if now.contains(&Kind::FromMemory) {
            return None;
        }
        now.push(kind);
        let memory = memory.clone();
        Some(Running { memory, id, kind })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut all = lock(&self.memory);
        if let Some(now) = all.running.get_mut(&self.id) {
            if let Some(at) = now.iter().position(|kind| *kind == self.kind) {
                now.swap_remove(at);
            }
            if now.is_empty() {
                all.running.remove(&self.id);
            }
        }
    }
}

type Clock = Box<dyn Fn() -> Timestamp + Send + Sync>;

/// The jobs of the record at one path.
pub struct Jobs {
    conn: Mutex<Connection>,
    settings: Settings,
    /// The month's amount to be shown while look-ups are off.
    month: Option<desk::Month>,
    zone: TimeZone,
    caller: Caller,
    log: Arc<dyn Log>,
    clock: Clock,
    memory: Arc<Mutex<Memory>>,
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    // A transaction that was not committed is rolled back when it is dropped.
    of.lock().unwrap_or_else(|p| p.into_inner())
}

impl Jobs {
    pub fn new(
        db: &Path,
        settings: Settings,
        zone: TimeZone,
        caller: Caller,
        log: Arc<dyn Log>,
    ) -> Result<Jobs, Error> {
        let conn = store::open(db)?;
        // Before the first stop can come: one that the record refuses ends them from here.
        let known = Known::all(&conn)?;
        let memory = Memory {
            known,
            ..Memory::default()
        };
        Ok(Jobs {
            conn: Mutex::new(conn),
            settings,
            month: None,
            zone,
            caller,
            log,
            clock: Box::new(Timestamp::now),
            memory: Arc::new(Mutex::new(memory)),
        })
    }

    /// The same with the month's amount as [`desk::month`] reads it: what the person is told of the month
    /// while look-ups are off. It turns nothing on.
    pub fn with_month(self, month: Option<desk::Month>) -> Jobs {
        Jobs { month, ..self }
    }

    /// The same with another clock, for the tests.
    pub fn with_clock(self, clock: impl Fn() -> Timestamp + Send + Sync + 'static) -> Jobs {
        Jobs {
            clock: Box::new(clock),
            ..self
        }
    }

    fn now(&self) -> Timestamp {
        (self.clock)()
    }

    fn on(&self) -> Result<(&[String], &Limits), Held> {
        match &self.settings {
            Settings::On { command, limits } => Ok((command, limits)),
            Settings::Unset | Settings::Off { .. } => Err(Held::Off),
        }
    }

    /// The command set now, where that setting reads.
    fn set(&self) -> Option<&[String]> {
        match &self.settings {
            Settings::On { command, .. } => Some(command),
            Settings::Off { command, .. } => command.as_deref(),
            Settings::Unset => None,
        }
    }

    /// Runs `f` in one immediate transaction and commits what it wrote, unless it fails. The mark of a
    /// stop that is owed comes first, so that `f` writes nothing past it.
    fn write<T, E: From<rusqlite::Error> + From<Error>>(
        &self,
        f: impl FnOnce(&Transaction) -> Result<T, E>,
    ) -> Result<T, E> {
        self.write_noting(|tx, _| f(tx))
    }

    /// The same for a write of a row whose state or mark changes: what `f` leaves as the [`Note`] goes into
    /// memory with the commit, since the record may not be readable when the next pass looks.
    fn write_noting<T, E: From<rusqlite::Error> + From<Error>>(
        &self,
        f: impl FnOnce(&Transaction, &mut Option<Note>) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut conn = lock(&self.conn);
        let owed = lock(&self.memory).owed;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let marked = owed.map(|at| stop_all(&tx, at)).transpose()?;
        let mut note = None;
        let out = f(&tx, &mut note)?;
        tx.commit()?;
        // With the connection still held, so that no stop comes between.
        if let Some(marked) = marked {
            self.stop_written(&marked);
        }
        if let Some((id, known)) = note {
            let all = &mut lock(&self.memory).known;
            match known {
                Some(known) => all.insert(id, known),
                None => all.remove(&id),
            };
        }
        Ok(out)
    }

    // ---- the stop ----

    /// The mark of the last stop is written, on the rows `marked`. To be called with the connection held.
    fn stop_written(&self, marked: &[i64]) {
        let mut memory = lock(&self.memory);
        memory.owed = None;
        for id in marked {
            // Noted at once: the record may not be readable when the next pass looks.
            if let Some(known) = memory.known.get_mut(id) {
                (known.marked, known.by_person) = (true, true);
            }
            // No rest since the last question: the `cancel` follows at once.
            memory.last.remove(id);
        }
    }

    /// Reads anew which rows are under way; what was known stays when that fails.
    fn learn(&self, conn: &Connection) {
        if let Ok(mut known) = Known::all(conn) {
            let mut memory = lock(&self.memory);
            // Nor is it lost with a column that no longer reads.
            for (id, now) in &mut known {
                if let Some(before) = memory.known.get(id) {
                    now.key = now.key.take().or(before.key.clone());
                    now.desk = now.desk.take().or(before.desk.clone());
                    now.command = now.command.take().or(before.command.clone());
                }
            }
            memory.ended_there.retain(|id| known.contains_key(id));
            memory.known = known;
        }
    }

    /// Ends every job under way for a stop (kureha#324). `write` writes the gate closed and, given a time,
    /// marks the jobs in the same transaction; it gives the cancelled sends and the marked jobs. When
    /// that fails, the gate alone is tried once more, and the mark is owed. An answer of the desk is
    /// written wholly before all of this or finds the mark or the owed one. It waits for no command.
    pub(crate) fn stop(
        &self,
        write: impl Fn(Option<Timestamp>) -> Result<(usize, Vec<i64>), Error>,
    ) -> Closed {
        let conn = lock(&self.conn);
        let at = lock(&self.memory).owed.unwrap_or_else(|| self.now());
        match write(Some(at)) {
            Ok((sends, marked)) => {
                self.stop_written(&marked);
                Closed {
                    gate: Ok(sends),
                    jobs: marked.len(),
                    written: true,
                }
            }
            Err(e) => {
                self.log.line(&format!(
                    "停止で終える調べものを、まだ記録できません：{}",
                    fault(&e)
                ));
                self.learn(&conn);
                let jobs = {
                    let mut memory = lock(&self.memory);
                    memory.owed = Some(at);
                    let ends: Vec<i64> = memory
                        .known
                        .iter()
                        .filter_map(|(id, known)| (!known.by_person).then_some(*id))
                        .collect();
                    for id in &ends {
                        memory.last.remove(id);
                    }
                    ends.len()
                };
                Closed {
                    gate: write(None).map(|(sends, _)| sends),
                    jobs,
                    written: false,
                }
            }
        }
    }

    /// Writes the gate open by `write`, which marks the jobs of an owed stop first, in the same
    /// transaction, so that the gate never opens without it. It gives the jobs it marked and all that
    /// stops ended since the last resume; of those comes here what the desk has said since.
    pub(crate) fn resume<T>(
        &self,
        write: impl FnOnce(Option<Timestamp>) -> Result<(T, Vec<i64>, Vec<Stopped>), Error>,
    ) -> Result<(T, Vec<Stopped>), Error> {
        let _conn = lock(&self.conn);
        let owed = lock(&self.memory).owed;
        let (out, marked, mut stopped) = write(owed)?;
        self.stop_written(&marked);
        let memory = lock(&self.memory);
        for job in &mut stopped {
            let open = job.stage.is_none_or(Stage::under_way);
            job.unwritten = open && memory.ended_there.contains(&job.id);
        }
        Ok((out, stopped))
    }

    // ---- the hand-over ----

    /// The desk as it is now: the first step of a hand-over. Slow, and to be called with no lock.
    pub fn who(&self) -> Result<Who, Held> {
        let (command, _) = self.on()?;
        self.caller.who(command).map_err(|_| Held::NoAnswer)
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Which of the limits set now `who` does not allow; the currency first.
    pub fn above(&self, who: &Who) -> Result<Vec<Held>, Held> {
        let (_, l) = self.on()?;
        let (minutes, cost) = (l.job_minutes, l.job_cost_micros);
        Ok(above(&who.most, minutes, cost, &l.currency, l.wait_hours))
    }

    /// Makes the row of a new card for `text`, with the limits set now and the desk `who`.
    pub fn make(&self, text: &str, who: &Who) -> Result<i64, Held> {
        self.make_with(text, who, |_, _| Ok(()))
    }

    /// The same, with `step` as the last thing of the transaction: what it is given is the new row's
    /// id. When it fails, there is no row.
    pub fn make_with(
        &self,
        text: &str,
        who: &Who,
        step: impl FnOnce(&Transaction, i64) -> Result<(), Held>,
    ) -> Result<i64, Held> {
        let (command, limits) = self.on()?;
        let key = new_key()?;
        self.write(|tx| {
            tx.execute(
                "INSERT INTO job (account, key, request, state, made_at, minutes, cost_limit_micros,
                     currency, wait_hours, stop_work_minutes, stop_hours, desk, folder, command, taken,
                     worked_seconds, cost_micros, cost_final, asked_no)
                 VALUES (?1, ?2, ?3, 'offered', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                     0, 0, 0, 0, 0)",
                params![
                    ACCOUNT,
                    key,
                    text,
                    self.now().to_string(),
                    limits.job_minutes,
                    limits.job_cost_micros,
                    limits.currency,
                    limits.wait_hours,
                    limits.stop_work_minutes,
                    limits.stop_hours,
                    who.desk,
                    who.folder,
                    words(command),
                ],
            )?;
            let id = tx.last_insert_rowid();
            step(tx, id)?;
            Ok(id)
        })
    }

    /// Ends the card `id` that waits for a press, with nothing handed over; whether it waited.
    pub fn dismiss(&self, id: i64) -> Result<bool, Error> {
        self.write(|tx| {
            let row = Row::one(tx, id)?;
            let Some(mut row) = row.filter(|r| r.state == Stage::Offered) else {
                return Ok(false);
            };
            row.go(tx, self.now(), Stage::Dismissed, PERSON)?;
            row.save(tx, None)?;
            Ok(true)
        })
    }

    /// Ends the job `id` for the person, by the state it is in at this moment (kureha#322). It asks for no
    /// setting and no desk: the next pass calls `cancel` for a job under way, until the desk has
    /// answered.
    pub fn cancel(&self, id: i64) -> Result<Cancel, Error> {
        let done = self.write_noting(|tx, note| {
            let now = self.now();
            let Some(mut row) = Row::one(tx, id)?.filter(|r| r.forgotten_at.is_none()) else {
                return Ok::<_, Error>(Cancel::Gone);
            };
            Ok(match row.state {
                _ if row.by_person() || row.withheld_at.is_some() => Cancel::Already,
                stage if stage.under_way() => {
                    // A mark of kureha's own keeps its time: it was never taken back.
                    row.cancel_asked_at.get_or_insert(now);
                    row.cancel_why = Some(PERSON.to_string());
                    row.save(tx, None)?;
                    *note = Some(Known::of(&row));
                    Cancel::Written
                }
                Stage::Done if row.told_at.is_none() => {
                    tx.execute(
                        "UPDATE job SET withheld_at = ?2, page = NULL WHERE id = ?1",
                        params![id, now.to_string()],
                    )?;
                    Cancel::Written
                }
                // Its command did not start, so the card waits for a press again.
                Stage::Offered if !row.marked() => {
                    row.go(tx, now, Stage::Dismissed, PERSON)?;
                    row.save(tx, None)?;
                    Cancel::Written
                }
                Stage::Offered | Stage::Dismissed => Cancel::Dismissed,
                _ => Cancel::Over,
            })
        })?;
        if done == Cancel::Written {
            // No rest since the last question: the `cancel` follows at once.
            lock(&self.memory).last.remove(&id);
        }
        Ok(done)
    }

    /// What a card shows of the row `id`.
    pub fn shown(&self, id: i64) -> Result<Option<Shown>, Error> {
        let conn = lock(&self.conn);
        let Some(row) = Row::one(&conn, id)? else {
            return Ok(None);
        };
        let text = conn.query_row("SELECT request FROM job WHERE id = ?1", [id], |r| r.get(0))?;
        Ok(Some(Shown {
            id,
            text,
            by_person: row.by_person(),
            withheld: row.withheld_at.is_some(),
            stage: row.state,
            minutes: row.minutes,
            cost_micros: row.limit,
            currency: row.currency,
            wait_hours: row.wait_hours,
            reason: row.reason,
            missing: row.cancel_why.as_deref() == Some(MISSING),
            cancelled: row.cancel_asked_at.is_some(),
            forgotten: row.forgotten_at.is_some(),
            progress: row.progress,
            spent_micros: row.cost,
            cost_final: row.cost_final,
            told: row.told_at.is_some(),
            passed: row.passed,
        }))
    }

    /// Whether the limit of `card` fits in what is left of the month.
    pub fn room(&self, card: &Shown) -> Result<Room, Error> {
        let Settings::On { limits, .. } = &self.settings else {
            return Ok(Room::NotAsked);
        };
        if limits.currency != card.currency {
            return Ok(Room::NotAsked);
        }
        let (since, _) = money::month_of(&self.zone, self.now())?;
        let month = limits.month_cost_micros;
        let counted = counted(&lock(&self.conn), &limits.currency, since)?;
        Ok(match counted.sum {
            None => Room::TooLarge,
            Some(sum) if fits(Some(sum), card.cost_micros, limits) => Room::Fits,
            Some(sum) => Room::Full { sum, month },
        })
    }

    /// Hands the text of the card `id` over: the second step. `who` is what [`Jobs::who`] just
    /// said, and `stopped` tells whether a stop came since the press; it is asked here and again
    /// immediately before each attempt to start the command. An error means that nothing went out.
    pub fn begin(
        &self,
        children: &Children,
        id: i64,
        who: &Who,
        stopped: &mut dyn FnMut() -> bool,
    ) -> Result<HandOver, Held> {
        let (command, limits) = self.on()?;
        if children.no_model().is_some() {
            return Err(Held::NoModel);
        }
        if !children.is_open() {
            return Err(Held::Closed);
        }
        if stopped() {
            return Err(Held::Stopped);
        }
        // A row that waits for a press has no `cancel` from memory.
        let running = Running::usual(&self.memory, id, Kind::HandOver).ok_or(Held::Busy)?;
        let (no, began, order, text) = self.write_noting(|tx, note| {
            let now = self.now();
            let mut row = Row::one(tx, id)?.ok_or(Held::NotOffered)?;
            self.may_go(tx, now, &row, who, limits)?;
            let text: String =
                tx.query_row("SELECT request FROM job WHERE id = ?1", [id], |r| r.get(0))?;
            row.command = command.to_vec();
            row.called_at = Some(now);
            row.wait_from = Some(now);
            let no = row.claim(now);
            row.go(tx, now, Stage::Calling, "")?;
            row.save(tx, None)?;
            tx.execute(
                "INSERT INTO handover (account, at, provider, model, source_table, source_id)
                 VALUES (?1, ?2, ?3, NULL, 'job', ?4)",
                params![ACCOUNT, now.to_string(), PROVIDER, id],
            )?;
            *note = Some(Known::of(&row));
            let order = Order {
                desk: row.desk,
                folder: row.folder,
                key: row.key,
                minutes: row.minutes,
                cost_micros: row.limit,
                currency: row.currency,
                wait_hours: row.wait_hours,
            };
            Ok::<_, Held>((no, now, order, text.into_bytes()))
        })?;
        // From here on the text counts as gone out, unless the command did not start.
        lock(&self.memory).last.insert(id, began);
        let mut may = || !stopped() && children.is_open() && children.no_model().is_none();
        match self.caller.ask(command, &order, text, &mut may) {
            Ok(asking) => Ok(HandOver {
                id,
                no,
                began,
                command: command.to_vec(),
                asking,
                running,
            }),
            Err(not) => {
                let (held, why) = match not {
                    NotStarted::Held => (Held::Stopped, "held"),
                    NotStarted::Failed(_) => (Held::NotStarted, "not_started"),
                };
                if let Err(e) = self.back(id, no, why) {
                    self.failed(id, &e);
                }
                Err(held)
            }
        }
    }

    /// Whether the card `row` may go to `who` now.
    fn may_go(
        &self,
        tx: &Transaction,
        now: Timestamp,
        row: &Row,
        who: &Who,
        limits: &Limits,
    ) -> Result<(), Held> {
        let kept = kept(tx, &who.folder)?;
        let busy: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM job
                 WHERE account = ?1 AND state IN ('calling', 'unknown', 'open'))",
            [ACCOUNT],
            |r| r.get(0),
        )?;
        let (month, _) = money::month_of(&self.zone, now)?;
        let fits = fits(counted(tx, &limits.currency, month)?.sum, row.limit, limits);
        let (cost, wait) = (row.limit, row.wait_hours);
        let above = above(&who.most, row.minutes, cost, &row.currency, wait);
        let first = [
            (row.forgotten_at.is_some(), Held::Forgotten),
            (row.cancel_asked_at.is_some(), Held::Cancelled),
            (row.state != Stage::Offered, Held::NotOffered),
            (who.desk != row.desk, Held::OtherDesk),
            (who.folder != row.folder, Held::OtherFolder),
            (!kept, Held::FolderNotKept),
        ];
        let last = [
            (busy, Held::Busy),
            (limits.currency != row.currency, Held::OtherCurrency),
            (!fits, Held::Month),
        ];
        let wrong =
            |all: Vec<(bool, Held)>| all.into_iter().find(|(is, _)| *is).map(|(_, why)| why);
        match wrong(first.into())
            .or(above.into_iter().next())
            .or(wrong(last.into()))
        {
            Some(why) => Err(why),
            None => Ok(()),
        }
    }

    /// Takes a row back whose command did not start.
    fn back(&self, id: i64, no: i64, why: &str) -> Result<(), Error> {
        self.write_noting(|tx, note| {
            let now = self.now();
            let Some(mut row) = Row::one(tx, id)?.filter(|r| r.asked_no == no) else {
                return Ok(());
            };
            if row.marked() {
                row.go(tx, now, Stage::NotTaken, why)?;
            } else {
                row.go(tx, now, Stage::Offered, why)?;
                (row.called_at, row.wait_from) = (None, None);
            }
            row.asked_at = None;
            *note = Some(Known::of(&row));
            row.save(tx, None)
        })
    }

    /// Waits for the end of the hand-over, up to 30 s, and writes what came of it: the third step, to
    /// be called with no lock. Gives the state the row is in then.
    pub fn finish(&self, over: HandOver) -> Result<Stage, Error> {
        let HandOver {
            id,
            no,
            began,
            command,
            asking,
            running: _running,
        } = over;
        let asked = asking.finish();
        let word = match &asked {
            Asked::Refused(why) => Word::Refused(*why),
            Asked::Taken(job) => Word::Job(job, &command),
            Asked::Unknown => Word::Unclear,
        };
        self.settle(id, no, began, word, true)?;
        let row = Row::one(&lock(&self.conn), id)?;
        row.map(|r| r.state)
            .ok_or_else(|| Error::Command(format!("job {id} is not in the record")))
    }

    // ---- the answers ----

    /// Writes `word`, the answer to question `no`, and ends its claim. False, with nothing written,
    /// when the row has gone on to another question. `opens` is for a question that did not yet
    /// know of a mark: when there is one, the `cancel` follows at once.
    fn settle(
        &self,
        id: i64,
        no: i64,
        began: Timestamp,
        word: Word,
        opens: bool,
    ) -> Result<bool, Error> {
        let wrote = self.write_noting(|tx, note| {
            let now = self.now();
            let Some(mut row) = Row::one(tx, id)?.filter(|r| r.asked_no == no) else {
                return Ok(None);
            };
            row.asked_at = None;
            let was_known = row.state.ended() && row.cost_final;
            let mut page = None;
            match word {
                Word::Refused(why) => {
                    row.reason = Some(refusal(why).to_string());
                    row.go(tx, now, Stage::Refused, refusal(why))?;
                }
                Word::Unclear if row.state == Stage::Calling => {
                    row.go(tx, now, Stage::Unknown, "unclear")?;
                }
                Word::Unclear => {}
                Word::Job(job, command) => {
                    page = row.answered(tx, (began, now), job, command)?;
                }
            }
            row.save(tx, page)?;
            if !was_known && row.state.ended() && row.cost_final {
                self.keep_passed(tx, &row, now)?;
            }
            *note = Some(Known::of(&row));
            Ok::<_, Error>(Some(opens && row.marked() && row.state.under_way()))
        });
        match wrote {
            Ok(Some(cancel)) => {
                if cancel {
                    lock(&self.memory).last.remove(&id);
                }
                Ok(true)
            }
            Ok(None) => Ok(false),
            Err(e) => {
                lock(&self.memory).left.insert(id, no);
                Err(e)
            }
        }
    }

    /// Writes whether the month is passed now that the real cost of `row`, which is saved, is known. Kept,
    /// since its card may be drawn later, after other jobs or with other settings.
    fn keep_passed(&self, tx: &Transaction, row: &Row, now: Timestamp) -> Result<(), Error> {
        let (since, _) = money::month_of(&self.zone, now)?;
        if row.called_at.is_none_or(|at| at < since) {
            return Ok(());
        }
        // Of a month whose rows do not all read nothing is said; the answer is kept all the same.
        let used = self.used_since(tx, &row.currency, since).ok();
        if let Some((sum, month)) = used.and_then(|u| u.passed()) {
            tx.execute(
                "UPDATE job SET passed_sum = ?2, passed_month = ?3 WHERE id = ?1",
                params![row.id, sum, month],
            )?;
        }
        Ok(())
    }

    fn failed(&self, id: i64, e: &Error) {
        let why = fault(e);
        self.log
            .line(&format!("調べもの {id} を記録できません：{why}"));
    }

    /// Puts `q` to the desk and writes the answer. Gives the state the desk named, where that was
    /// written.
    fn put(&self, q: &Question) -> Option<State> {
        let reached = self
            .caller
            .reach(self.set(), &q.command, &q.desk, &q.key, q.verb);
        self.saw(&q.desk, q.seq, q.began, &reached);
        let word = match &reached {
            Ok(r) => Word::Job(&r.job, &r.command),
            Err(_) => Word::Unclear,
        };
        let settled = self.settle(q.id, q.no, q.began, word, q.verb == Verb::Show);
        self.recorded();
        match settled {
            Ok(true) => reached.ok().map(|r| r.job.state),
            Ok(false) => None,
            Err(e) => {
                self.failed(q.id, &e);
                None
            }
        }
    }

    /// Tells the watch what is still asked about, once an answer is recorded: after the last one a
    /// warning must not wait for the watch's next look. What does not read is left to that look.
    fn recorded(&self) {
        if lock(&self.memory).watch.is_none() {
            return;
        }
        if let Ok(asked) = self.asked() {
            lock(&self.memory).tell(Seen::Asking(asked));
        }
    }

    /// Passes on what the question numbered `seq` came to, unless a later one about this desk
    /// has been passed on: an older outcome says nothing any more.
    fn saw(
        &self,
        desk: &str,
        seq: u64,
        began: Timestamp,
        reached: &Result<desk::Reached, desk::Unread>,
    ) {
        let mut memory = lock(&self.memory);
        if memory.newest.get(desk).is_some_and(|newest| *newest > seq) {
            return;
        }
        memory.newest.insert(desk.to_string(), seq);
        let desk = desk.to_string();
        memory.tell(match reached {
            Ok(r) => Seen::Answered {
                desk,
                began,
                runner_seen_at: r.job.runner_seen_at,
            },
            Err(_) => Seen::Failed { desk, began },
        });
    }

    /// Has `watch` told of every outcome from now on, and first of those that came before. It is
    /// called with the memory held, so it must ask nothing of [`Jobs`].
    pub(super) fn watch(&self, mut watch: impl FnMut(Seen) + Send + 'static) {
        let mut memory = lock(&self.memory);
        for seen in std::mem::take(&mut memory.unheard) {
            watch(seen);
        }
        memory.watch = Some(Box::new(watch));
    }

    /// Gives the row `id` to a new question, unless another has it or `verb` has none for it.
    fn claim(
        &self,
        id: i64,
        verb: impl FnOnce(&Row) -> Option<Verb>,
    ) -> Result<Option<Question>, Error> {
        let Some(running) = Running::usual(&self.memory, id, Kind::Question) else {
            return Ok(None);
        };
        let left = lock(&self.memory).left.get(&id).copied();
        let mut question = self.write(|tx| {
            let now = self.now();
            let Some(mut row) = Row::one(tx, id)?.filter(|r| !r.claimed(now, left.as_ref())) else {
                return Ok::<_, Error>(None);
            };
            let Some(verb) = verb(&row) else {
                return Ok(None);
            };
            // A clock that was set back frees the row of a question that still runs. The `cancel` waits for
            // its end, which its deadline brings. An `ask` has had its 60 s before any `cancel`.
            let questions = lock(&self.memory).running.get(&id).map_or(0, |now| {
                now.iter().filter(|kind| **kind == Kind::Question).count()
            });
            // This one is counted too.
            if verb == Verb::Cancel && questions > 1 {
                return Ok(None);
            }
            let no = row.claim(now);
            row.save(tx, None)?;
            Ok(Some(Question {
                id,
                no,
                began: now,
                verb,
                desk: row.desk,
                key: row.key,
                command: row.command,
                seq: 0,
                _running: running,
            }))
        })?;
        if let Some(question) = &mut question {
            let mut memory = lock(&self.memory);
            memory.left.remove(&id);
            memory.questions += 1;
            question.seq = memory.questions;
        }
        Ok(question)
    }

    /// Asks the desk to forget the job of the row `id`, which was handed over and has its
    /// `forgotten_at`. To be called again until it says [`Forgot::Done`]. The one error is a row that
    /// is not such a one; a record that cannot be read or written now is "not yet".
    pub fn forget(&self, id: i64) -> Result<Forgot, Error> {
        let row = Row::one(&lock(&self.conn), id);
        // In `calling` its `ask` is the question under way.
        let verb = |row: &Row| (row.state != Stage::Calling).then_some(Verb::Forget);
        let question = match row {
            Ok(Some(r)) if r.called_at.is_some() && r.forgotten_at.is_some() => {
                self.claim(id, verb)
            }
            Ok(_) => {
                return Err(Error::Command(format!(
                    "job {id} was not handed over, or is not forgotten here"
                )));
            }
            Err(e) => Err(e),
        };
        let said = match question {
            Ok(question) => question.and_then(|q| self.put(&q)),
            Err(e) => {
                self.failed(id, &e);
                None
            }
        };
        Ok(if said == Some(State::Forgotten) {
            Forgot::Done
        } else {
            Forgot::NotYet
        })
    }

    // ---- the pass ----

    /// Looks each second for the rows to ask about, on a thread of its own, also at a closed gate,
    /// with look-ups off and with no command set. It carries no text. Gives the jobs it follows, for
    /// the bot.
    pub fn spawn(self) -> Arc<Jobs> {
        let all = Arc::new(self);
        let jobs = all.clone();
        std::thread::spawn(move || {
            let mut told = None;
            loop {
                // The same fault is one line, not one each second.
                let why = jobs.pass().err().map(|e| fault(&e));
                if let Some(e) = why.as_ref().filter(|_| why != told) {
                    jobs.log.line(&format!("調べものの記録を読めません：{e}"));
                }
                told = why;
                std::thread::sleep(EVERY);
            }
        });
        all
    }

    /// The desks of which something is still asked, now or later. A row under way that does not read
    /// is asked about from memory.
    pub(super) fn asked(&self) -> Result<BTreeSet<String>, Error> {
        let read = Row::each(&lock(&self.conn), ASKED)?;
        let rows = read.into_iter().filter_map(|(_, row)| row.ok());
        let mut desks: BTreeSet<String> = rows.map(|row| row.desk).collect();
        let memory = lock(&self.memory);
        let known = memory.known.values();
        desks.extend(known.filter_map(|known| known.desk.clone()));
        Ok(desks)
    }

    /// One look: gives each row that is due a short-lived thread that asks about it, and gives
    /// those threads.
    pub fn pass(self: &Arc<Self>) -> Result<Vec<JoinHandle<()>>, Error> {
        // While the mark of a stop is refused, so is every claim. The log was told of it at the stop.
        let owed = lock(&self.memory).owed;
        let refused = owed.is_some() && self.write(|_| Ok::<_, Error>(())).is_err();
        let read = {
            let conn = lock(&self.conn);
            self.learn(&conn);
            Row::each(&conn, ASKED)
        };
        let all = || lock(&self.memory).known.keys().copied().collect();
        let read = match read {
            Ok(read) => read,
            Err(e) => {
                self.cancel_known(all());
                return Err(e);
            }
        };
        // The rows under way for which the usual way fails.
        let mut failing = BTreeSet::new();
        // A row that does not read holds up no other; the log is told of it once.
        let mut rows = Vec::new();
        for (id, row) in read {
            match row {
                Ok(row) => rows.push(row),
                Err(e) => {
                    failing.insert(id);
                    if lock(&self.memory).unread.insert(id) {
                        self.failed(id, &e);
                    }
                }
            }
        }
        if refused {
            return Ok(self.cancel_known(all()));
        }
        let now = self.now();
        for row in rows.iter_mut().filter(|r| r.state.under_way()) {
            let future = row.wait_from.is_none_or(|from| from > now);
            let over = |from: Timestamp| now.duration_since(from) >= WAIT;
            if future || (row.state == Stage::Calling && row.wait_from.is_some_and(over)) {
                match self.waited(row.id) {
                    Ok(Some(new)) => *row = new,
                    Ok(None) => {}
                    Err(e) => {
                        failing.insert(row.id);
                        self.failed(row.id, &e);
                    }
                }
            }
        }
        let mut due: Vec<(bool, Option<Timestamp>, i64)> = {
            let mut memory = lock(&self.memory);
            let mut ids: HashSet<i64> = rows.iter().map(|r| r.id).collect();
            ids.extend(memory.known.keys());
            memory.last.retain(|id, _| ids.contains(id));
            memory.left.retain(|id, _| ids.contains(id));
            let due = rows.iter().filter_map(|row| {
                let last = memory.last.get(&row.id).copied();
                let long = |at: Timestamp| at <= now && now.duration_since(at) >= RARELY;
                let every = if row.ended_at.is_some_and(long) {
                    RARELY
                } else {
                    OFTEN
                };
                let rests = |at: Timestamp| at <= now && now.duration_since(at) < every;
                let not = row.state == Stage::Calling
                    || last.is_some_and(rests)
                    || row.claimed(now, memory.left.get(&row.id));
                (!not).then_some((row.state.ended(), last, row.id))
            });
            due.collect()
        };
        // The job under way first, then the ended ones, the one not asked about for longest first.
        due.sort_unstable();
        let mut threads = Vec::new();
        for (ended, _, id) in due {
            let slot = if ended { self.slot() } else { None };
            if ended && slot.is_none() {
                break;
            }
            match self.claim_due(id, ended) {
                Ok(Some(q)) => threads.extend(self.ask_aside(q, slot)),
                Ok(None) => {}
                Err(e) => {
                    failing.insert(id);
                    self.failed(id, &e);
                }
            }
        }
        threads.extend(self.cancel_known(failing));
        Ok(threads)
    }

    /// Calls `cancel` for those of `ids` that are to be ended, by what memory knows of them and with no
    /// claim in the record, each on a thread of its own. One that a command runs about waits for it, and
    /// one that may have a command of an earlier run waits as long as the record would make it.
    fn cancel_known(self: &Arc<Self>, ids: BTreeSet<i64>) -> Vec<JoinHandle<()>> {
        let now = self.now();
        let mut threads = Vec::new();
        for id in ids {
            let (known, running, seq) = {
                let mut memory = lock(&self.memory);
                let Some(known) = memory.known.get(&id).cloned() else {
                    continue;
                };
                let rests = |at: &Timestamp| *at <= now && now.duration_since(*at) < OFTEN;
                if !(known.marked || memory.owed.is_some())
                    || memory.running.contains_key(&id)
                    || memory.last.get(&id).is_some_and(rests)
                    || known.waits(now, memory.left.get(&id))
                {
                    continue;
                }
                memory.last.insert(id, now);
                if memory.ended_there.contains(&id) {
                    continue;
                }
                let kind = Kind::FromMemory;
                memory.running.insert(id, vec![kind]);
                memory.questions += 1;
                let seq = memory.questions;
                let memory = self.memory.clone();
                (known, Running { memory, id, kind }, seq)
            };
            let jobs = self.clone();
            let thread = std::thread::Builder::new().spawn(move || {
                let _running = running;
                jobs.cancel_from_memory(id, &known, seq);
            });
            match thread {
                Ok(thread) => threads.push(thread),
                Err(e) => self.failed(id, &e.into()),
            }
        }
        threads
    }

    fn cancel_from_memory(&self, id: i64, known: &Known, seq: u64) {
        // A row whose own command does not read is tried by the one that is set.
        let command = known.command.as_deref().or(self.set());
        let (Some(key), Some(desk), Some(command)) = (&known.key, &known.desk, command) else {
            // The pass told the log that the row does not read.
            return;
        };
        let began = self.now();
        let reached = self
            .caller
            .reach(self.set(), command, desk, key, Verb::Cancel);
        self.saw(desk, seq, began, &reached);
        let ended = |state| {
            use State::{Cancelled, Done, Failed, Forgotten};
            matches!(state, Done | Failed | Cancelled | Forgotten)
        };
        if reached.is_ok_and(|r| ended(r.job.state)) {
            lock(&self.memory).ended_there.insert(id);
        }
    }

    /// Takes a row under way whose 60 s are over from `calling` to `unknown`, and starts them anew
    /// where the clock was set back behind them. Gives the row when it changed.
    fn waited(&self, id: i64) -> Result<Option<Row>, Error> {
        self.write(|tx| {
            let now = self.now();
            let Some(mut row) = Row::one(tx, id)?.filter(|r| r.state.under_way()) else {
                return Ok(None);
            };
            match row.wait_from {
                Some(from) if from <= now => {
                    if row.state != Stage::Calling || now.duration_since(from) < WAIT {
                        return Ok(None);
                    }
                    // A result of the `ask` that still comes belongs to an older question now.
                    row.asked_no += 1;
                    row.asked_at = None;
                    row.go(tx, now, Stage::Unknown, "no_word")?;
                }
                _ => {
                    row.wait_from = Some(now);
                    // A question from before began by the other time, so its `none` would seem to
                    // come after the 60 s. Only what an `ask` brings is still wanted.
                    if row.state != Stage::Calling {
                        row.asked_no += 1;
                        row.asked_at = None;
                    }
                }
            }
            row.save(tx, None)?;
            Ok(Some(row))
        })
    }

    /// Takes the row `id` for what a pass asks about it. One that has ended since the pass looked has no
    /// place among the ended ones, so it waits for the next pass.
    fn claim_due(&self, id: i64, ended: bool) -> Result<Option<Question>, Error> {
        self.claim(id, |row| asks(row).filter(|_| row.state.ended() == ended))
    }

    /// A place among the [`ENDED_AT_ONCE`] questions of this process about ended rows, if one is free.
    /// The look and the count are one step, so two passes at once do not take the same place.
    fn slot(self: &Arc<Self>) -> Option<Slot> {
        let mut memory = lock(&self.memory);
        if memory.ended >= ENDED_AT_ONCE {
            return None;
        }
        memory.ended += 1;
        Some(Slot(self.clone()))
    }

    /// Asks `q` on a thread of its own, which keeps `slot` until it ends.
    fn ask_aside(self: &Arc<Self>, q: Question, slot: Option<Slot>) -> Option<JoinHandle<()>> {
        let (id, no) = (q.id, q.no);
        lock(&self.memory).last.insert(id, q.began);
        let jobs = self.clone();
        let thread = std::thread::Builder::new().spawn(move || {
            let _slot = slot;
            jobs.put(&q);
        });
        match thread {
            Ok(thread) => Some(thread),
            Err(e) => {
                lock(&self.memory).left.insert(id, no);
                self.failed(id, &e.into());
                None
            }
        }
    }

    // ---- the month ----

    /// What the jobs of this local month count with, in the currency set now.
    pub fn month(&self) -> Result<i64, Held> {
        let (_, limits) = self.on()?;
        let (month, _) = money::month_of(&self.zone, self.now())?;
        let counted = counted(&lock(&self.conn), &limits.currency, month)?;
        counted.sum.ok_or(Held::Month)
    }

    /// What the jobs of this local month came to in `currency`, with look-ups off as well.
    pub fn used(&self, currency: &str) -> Result<Used, Error> {
        let (since, _) = money::month_of(&self.zone, self.now())?;
        self.used_since(&lock(&self.conn), currency, since)
    }

    fn used_since(
        &self,
        conn: &Connection,
        currency: &str,
        since: Timestamp,
    ) -> Result<Used, Error> {
        let month = match &self.settings {
            Settings::On { limits, .. } => Some((limits.month_cost_micros, &limits.currency)),
            _ => self.month.as_ref().map(|m| (m.cost_micros, &m.currency)),
        };
        let Counted { sum, open } = counted(conn, currency, since)?;
        Ok(Used {
            sum,
            open,
            month: month.filter(|(_, c)| *c == currency).map(|(n, _)| n),
        })
    }

    // ---- what the person is told of an end ----

    /// The jobs whose end is still to be told, the oldest first.
    pub fn to_tell(&self) -> Result<Vec<i64>, Error> {
        let conn = lock(&self.conn);
        let text = format!("SELECT id FROM job WHERE account = ?1 AND {DUE} ORDER BY id");
        let mut stmt = conn.prepare(&text)?;
        let ids = stmt.query_map([ACCOUNT], |r| r.get(0))?;
        Ok(ids.collect::<Result<_, _>>()?)
    }

    /// The end of the job `id`, while it is still to be told.
    pub fn ending(&self, id: i64) -> Result<Option<Ending>, Error> {
        let conn = lock(&self.conn);
        let Some(row) = Row::all(&conn, &format!("id = {id} AND {DUE}"))?.pop() else {
            return Ok(None);
        };
        let (page, channel) = conn.query_row(
            "SELECT job.page, job_card.channel FROM job JOIN job_card ON job_card.job_id = job.id
             WHERE job.id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)),
        )?;
        Ok(Some(Ending {
            id,
            channel,
            stage: row.state,
            reason: row.reason,
            currency: row.currency,
            spent_micros: row.cost,
            cost_final: row.cost_final,
            page,
        }))
    }

    /// Writes that Discord has taken all that the person is told of the end of `id`. One that was told,
    /// held back or forgotten meanwhile stays as it is.
    pub fn told(&self, id: i64) -> Result<(), Error> {
        self.write(|tx| {
            tx.execute(
                &format!("UPDATE job SET told_at = ?2 WHERE id = ?1 AND {DUE}"),
                params![id, self.now().to_string()],
            )?;
            Ok(())
        })
    }
}

/// Counts one ended row that is being asked about, until it is dropped.
struct Slot(Arc<Jobs>);

impl Drop for Slot {
    fn drop(&mut self) {
        lock(&self.0.memory).ended -= 1;
    }
}

/// What the log is told of `e`: its kind alone, since its own words may repeat what is stored.
fn fault(e: &Error) -> String {
    match e {
        Error::Sql(e) => match e.sqlite_error_code() {
            Some(code) => format!("データベースのエラー（{code:?}）"),
            None => "データベースのエラー".to_string(),
        },
        Error::Io(e) => format!("入出力のエラー（{:?}）", e.kind()),
        _ => "記録の値が読めません".to_string(),
    }
}

/// What a pass asks about `row`.
fn asks(row: &Row) -> Option<Verb> {
    if row.state.ended() {
        return (!row.cost_final).then_some(Verb::Show);
    }
    match row.state {
        Stage::Unknown | Stage::Open if row.marked() => Some(Verb::Cancel),
        Stage::Unknown | Stage::Open => Some(Verb::Show),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Lines(Mutex<Vec<String>>);
    impl Log for Lines {
        fn line(&self, line: &str) {
            lock(&self.0).push(line.to_string());
        }
    }

    /// Jobs on a record of its own, with one row that was handed over and is forgotten. Its command
    /// is not there.
    fn jobs(name: &str) -> (Arc<Jobs>, Arc<Lines>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("kureha-job-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lines = Arc::new(Lines::default());
        let caller = Caller::within(lines.clone(), Duration::from_secs(30));
        let db = dir.join("kureha.db");
        let jobs = Jobs::new(&db, Settings::Unset, TimeZone::UTC, caller, lines.clone()).unwrap();
        let at = "2026-03-15T12:00:00Z";
        lock(&jobs.conn)
            .execute(
                "INSERT INTO job (account, key, request, state, made_at, minutes, cost_limit_micros,
                     currency, wait_hours, stop_work_minutes, stop_hours, desk, folder, command,
                     called_at, wait_from, taken, worked_seconds, cost_micros, cost_final,
                     forgotten_at, asked_no)
                 VALUES (1, 'k', 'r', 'open', ?1, 1, 1, 'USD', 1, 2, 3, 'd', '/f', '[\"/nowhere\"]',
                     ?1, ?1, 1, 0, 0, 0, ?1, 0)",
                [at],
            )
            .unwrap();
        (Arc::new(jobs), lines, dir)
    }

    fn sql(jobs: &Jobs, text: &str) {
        lock(&jobs.conn).execute_batch(text).unwrap();
    }

    #[test]
    fn a_forget_whose_question_cannot_be_written_or_read_is_not_yet() {
        let (jobs, lines, dir) = jobs("forget");
        sql(
            &jobs,
            "CREATE TRIGGER refused BEFORE UPDATE ON job WHEN NEW.asked_at IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'a stored text'); END;",
        );
        assert_eq!(jobs.forget(1).unwrap(), Forgot::NotYet);
        sql(&jobs, "DROP TRIGGER refused;");
        sql(&jobs, "UPDATE job SET wait_from = 'a stored text';");
        assert_eq!(jobs.forget(1).unwrap(), Forgot::NotYet);
        assert!(jobs.forget(2).is_err(), "no such row");
        // The log names the kind of each fault and none of its words.
        let said = lock(&lines.0).clone();
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(!said.iter().any(|l| l.contains("stored text")), "{said:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_row_that_does_not_read_holds_up_no_other() {
        let (jobs, lines, dir) = jobs("unread");
        sql(
            &jobs,
            "CREATE TEMP TABLE other AS SELECT * FROM job;
             UPDATE other SET id = 2, key = 'k2', state = 'done', ended_at = 'a stored text';
             INSERT INTO job SELECT * FROM other;",
        );
        for _ in 0..2 {
            for thread in jobs.pass().unwrap() {
                thread.join().unwrap();
            }
        }
        let asked = "SELECT asked_no FROM job ORDER BY id";
        let asked: Vec<i64> = lock(&jobs.conn)
            .prepare(asked)
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(asked, [1, 0]);
        let said = lock(&lines.0).clone();
        let of_it = said.iter().filter(|l| l.contains("調べもの 2 "));
        assert_eq!(of_it.count(), 1, "{said:?}");
        // The month is not reckoned without it.
        assert!(counted(&lock(&jobs.conn), "USD", Timestamp::UNIX_EPOCH).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn with_look_ups_off_the_months_amount_needs_its_own_two_settings_alone() {
        // `KUREHA_DESK`, the hours of the wait, the month's amount and its currency.
        let of = |set: [Option<&'static str>; 4]| {
            let names = [
                desk::COMMAND,
                desk::WAIT_HOURS,
                desk::MONTH_COST,
                desk::CURRENCY,
            ];
            let get = move |name: &str| {
                let at = names.iter().position(|n| *n == name)?;
                set[at].map(std::ffi::OsString::from)
            };
            let settings = desk::read(&get, "2026-03-15T12:00:00Z".parse().unwrap());
            assert!(!matches!(settings, Settings::On { .. }));
            (settings, desk::month(&get))
        };
        let (good, bad) = (Some(r#"["/desk"]"#), Some("desk who"));
        let (hours, month, usd) = (Some("24"), Some(" 7.50 "), Some("USD"));
        for (set, amount) in [
            ([good, Some("0"), month, usd], Some(7_500_000)),
            ([bad, hours, month, usd], Some(7_500_000)),
            ([None, None, month, usd], Some(7_500_000)),
            ([None, hours, None, usd], None),
            ([None, hours, Some("7.5 USD"), usd], None),
            ([None, hours, month, None], None),
            ([None, hours, month, Some("usd")], None),
            // In order, and not the currency of the job.
            ([None, hours, month, Some("EUR")], None),
        ] {
            let (made, _, dir) = jobs("month");
            let (settings, read) = of(set);
            let mut made = Arc::try_unwrap(made).ok().unwrap().with_month(read);
            made.settings = settings;
            assert_eq!(made.used("USD").unwrap().month, amount, "{set:?}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_card_says_how_the_month_stood_as_the_real_cost_came() {
        for (month, passed) in [(1_000_000, Some((1_500_000, 1_000_000))), (1_500_000, None)] {
            let (made, _, dir) = jobs("passed");
            let amount = |cost_micros| desk::Month {
                cost_micros,
                currency: "USD".to_string(),
            };
            let now = || store::parse_time("2026-03-15T12:01:00Z").unwrap();
            let made = Arc::try_unwrap(made).ok().unwrap().with_clock(now);
            let mut jobs = made.with_month(Some(amount(month)));
            sql(&jobs, "UPDATE job SET state = 'done', forgotten_at = NULL;");
            assert_eq!(jobs.shown(1).unwrap().unwrap().passed, None);
            let known = desk::Job {
                state: State::Done,
                taken: true,
                answered: None,
                worked_seconds: 7,
                cost_micros: 1_500_000,
                cost_final: true,
                runner_seen_at: None,
                question: None,
                page: Some("a page".to_string()),
                reason: None,
            };
            let question = jobs.claim_due(1, true).unwrap().unwrap();
            let word = Word::Job(&known, &question.command);
            jobs.settle(1, question.no, question.began, word, true)
                .unwrap();
            assert_eq!(jobs.shown(1).unwrap().unwrap().passed, passed, "{month}");
            // Neither another job nor another amount changes what was so then.
            sql(
                &jobs,
                "CREATE TEMP TABLE other AS SELECT * FROM job;
                 UPDATE other SET id = 2, key = 'k2', cost_micros = 5000000;
                 INSERT INTO job SELECT * FROM other;",
            );
            jobs.month = Some(amount(1));
            assert_eq!(jobs.shown(1).unwrap().unwrap().passed, passed, "{month}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_job_that_ended_since_the_look_waits_for_a_place() {
        let (jobs, _, dir) = jobs("ended-since");
        sql(&jobs, "UPDATE job SET state = 'done';");
        assert!(jobs.claim_due(1, false).unwrap().is_none());
        let question = jobs.claim_due(1, true).unwrap().unwrap();
        assert_eq!(question.verb, Verb::Show);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// kureha#324. Between a gate that could not be written closed and the mark that is owed then, no
    /// answer gets in.
    #[test]
    fn an_answer_that_meets_a_failing_stop_keeps_no_page() {
        let (jobs, _, dir) = jobs("meets-a-stop");
        sql(&jobs, "UPDATE job SET forgotten_at = NULL;");
        let question = jobs.claim_due(1, false).unwrap().unwrap();
        let done = desk::Job {
            state: State::Done,
            taken: true,
            answered: None,
            worked_seconds: 7,
            cost_micros: 1,
            cost_final: true,
            runner_seen_at: None,
            question: None,
            page: Some("a page".to_string()),
            reason: None,
        };
        let (go, gone) = std::sync::mpsc::channel();
        let answered = std::sync::atomic::AtomicBool::new(false);
        let closed = std::thread::scope(|s| {
            let (jobs, done, question, answered) = (&jobs, &done, &question, &answered);
            s.spawn(move || {
                gone.recv().unwrap();
                let word = Word::Job(done, &question.command);
                jobs.settle(1, question.no, question.began, word, true)
                    .unwrap();
                answered.store(true, std::sync::atomic::Ordering::SeqCst);
            });
            jobs.stop(|_| {
                // Given time to be written, had it a way past the stop.
                let _ = go.send(());
                std::thread::sleep(Duration::from_millis(200));
                assert!(!answered.load(std::sync::atomic::Ordering::SeqCst));
                Err(Error::Command("the disk is full".to_string()))
            })
        });
        assert!(closed.gate.is_err() && !closed.written);
        assert_eq!(closed.jobs, 1);
        let row = Row::one(&lock(&jobs.conn), 1).unwrap().unwrap();
        assert_eq!(row.state, Stage::Cancelled);
        let page: Option<String> = lock(&jobs.conn)
            .query_row("SELECT page FROM job", [], |r| r.get(0))
            .unwrap();
        assert_eq!(page, None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// kureha#324. The record can no longer be read from the write of the hand-over on: the stop ends the
    /// job all the same.
    #[test]
    fn a_job_handed_over_just_before_the_record_fails_is_ended_by_a_stop() {
        let (made, _, dir) = jobs("handed-then-gone");
        let (jobs, who) = offered(made, &["/bin/sh", "-c", "exit 1"]);
        // `job` is a view that fails once the row was written.
        sql(
            &jobs,
            "ALTER TABLE job RENAME TO kept;
             CREATE TABLE gone (x INTEGER);
             CREATE VIEW job AS SELECT * FROM kept WHERE (SELECT abs(x) FROM gone) IS NOT 0;
             CREATE TRIGGER wrote INSTEAD OF UPDATE ON job BEGIN
                 UPDATE kept SET state = NEW.state, command = NEW.command,
                     called_at = NEW.called_at, wait_from = NEW.wait_from,
                     asked_no = NEW.asked_no, asked_at = NEW.asked_at WHERE id = NEW.id;
                 INSERT INTO gone VALUES (-9223372036854775808);
             END;",
        );
        let over = jobs.begin(&Children::new(), 1, &who, &mut || false);
        let over = over.unwrap_or_else(|held| panic!("{held:?}"));
        assert!(Known::all(&lock(&jobs.conn)).is_err());
        // A second press takes nothing of it back.
        let again = jobs.begin(&Children::new(), 1, &who, &mut || false);
        assert!(again.is_err());
        let closed = jobs.stop(|_| Err(Error::Command("the disk is full".to_string())));
        assert_eq!(closed.jobs, 1);
        assert!(jobs.finish(over).is_err());
        // The end of its `ask` could not be written, so that no longer holds the `cancel` back.
        assert!(jobs.pass().is_err());
        assert!(lock(&jobs.memory).last.contains_key(&1));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// kureha#324. What was known of a job is not lost with a column that no longer reads, and the
    /// `cancel` goes out by it, with look-ups unset.
    #[test]
    fn a_column_that_stops_reading_leaves_what_was_known_of_it() {
        for command in ["no list", "[]", "[\"\"]", "[\"/nowhere\", \"a\\u0000b\"]"] {
            let (jobs, _, dir) = jobs("known-before");
            jobs.learn(&lock(&jobs.conn));
            lock(&jobs.conn)
                .execute(
                    "UPDATE job SET forgotten_at = NULL, command = ?1, desk = x'00', key = x'00'",
                    [command],
                )
                .unwrap();
            assert!(Row::one(&lock(&jobs.conn), 1).is_err(), "{command}");
            jobs.learn(&lock(&jobs.conn));
            let known = lock(&jobs.memory).known[&1].clone();
            assert_eq!(known.command, Some(vec!["/nowhere".to_string()]));
            assert_eq!(known.desk.as_deref(), Some("d"));
            assert_eq!(known.key.as_deref(), Some("k"));
            std::fs::remove_dir_all(dir).unwrap();
        }
        // The command alone, and the whole way of a stop.
        let (jobs, lines, dir) = jobs("no-command");
        jobs.learn(&lock(&jobs.conn));
        sql(
            &jobs,
            "UPDATE job SET forgotten_at = NULL, cancel_asked_at = '2026-03-15T12:00:00Z',
                 cancel_why = 'stop', command = '[]';",
        );
        for thread in jobs.pass().unwrap() {
            thread.join().unwrap();
        }
        assert!(lock(&jobs.memory).last.contains_key(&1));
        let said = lock(&lines.0).join("\n");
        assert!(said.contains("cancel"), "the known command was run: {said}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// kureha#324. A hand-over whose command did not start leaves nothing to be ended: the card can be
    /// pressed again, and its key stays open at the desk.
    #[test]
    fn a_job_that_did_not_start_is_not_ended_by_a_stop() {
        let (made, _, dir) = jobs("not-started");
        let (jobs, who) = offered(made, &["/nowhere"]);
        let over = jobs.begin(&Children::new(), 1, &who, &mut || false);
        assert!(over.is_err());
        let row = Row::one(&lock(&jobs.conn), 1).unwrap().unwrap();
        assert_eq!(row.state, Stage::Offered);
        sql(&jobs, "ALTER TABLE job RENAME TO gone;");
        let closed = jobs.stop(|_| Err(Error::Command("the disk is full".to_string())));
        assert_eq!(closed.jobs, 0);
        assert!(jobs.pass().is_err());
        assert!(!lock(&jobs.memory).running.contains_key(&1));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// kureha#324. The resume's words go by the events after the last resume, each job once.
    #[test]
    fn the_jobs_of_the_stops_since_the_last_resume_are_found_once_each() {
        let (jobs, _, dir) = jobs("since-resume");
        sql(
            &jobs,
            "CREATE TEMP TABLE other AS SELECT * FROM job;
             UPDATE other SET id = 11, key = 'k11'; INSERT INTO job SELECT * FROM other;
             UPDATE other SET id = 2, key = 'k2'; INSERT INTO job SELECT * FROM other;",
        );
        let conn = lock(&jobs.conn);
        let all = [
            (STOPPED, "job@1"),
            (store::kind::RESUME, "bot"),
            (STOPPED, "job@11"),
            (STATE, "job@1"),
            (STOPPED, "job@2"),
            (STOPPED, "job@2"),
            (STOPPED, "job@9"),
        ];
        for (kind, of) in all {
            store::append(&conn, Timestamp::UNIX_EPOCH, kind, of, "").unwrap();
        }
        let found = stopped_since_resume(&conn).unwrap();
        let ids: Vec<i64> = found.iter().map(|s| s.id).collect();
        assert_eq!(ids, [2, 11]);
        drop(conn);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// kureha#324. A `cancel` from memory outlives its kureha, and the next run asks beside it: the row
    /// ends once, and the end of the older command changes nothing.
    #[test]
    fn a_cancel_that_outlives_a_crash_does_no_harm_beside_that_of_the_next_run() {
        let (old, lines, dir) = jobs("outlives");
        // Each `cancel` is noted. The first waits for `go`, and then finds the job ended.
        let answer = include_str!("../../tests/fixtures/desk/cancel-working.json");
        std::fs::write(dir.join("answer"), answer).unwrap();
        let script = format!(
            "cd '{}' || exit 9; echo \"$0\" >> runs; if mkdir first 2>/dev/null; then
                 while [ ! -f go ]; do sleep 0.02; done; [ -f ended ] || exit 1; fi
             : > ended; cat answer",
            dir.display()
        );
        let command = words(&["/bin/sh", "-c", &script].map(String::from));
        lock(&old.conn)
            .execute(
                "UPDATE job SET forgotten_at = NULL, command = ?1,
                     desk = '0123456789abcdef0123456789abcdef'",
                [command],
            )
            .unwrap();
        let fails = || Err(Error::Command("the disk is full".to_string()));
        let refuse = "CREATE TRIGGER refused BEFORE UPDATE ON job
                      BEGIN SELECT RAISE(ABORT, 'full'); END;";
        sql(&old, refuse);
        assert!(!old.stop(|_| fails()).written);
        let orphan = old.pass().unwrap();
        assert_eq!(orphan.len(), 1);
        let started = std::time::Instant::now();
        while !dir.join("first").exists() {
            assert!(started.elapsed() < Duration::from_secs(20), "it hangs");
            std::thread::sleep(Duration::from_millis(5));
        }

        let caller = Caller::within(lines.clone(), Duration::from_secs(30));
        let db = dir.join("kureha.db");
        let next = Jobs::new(&db, Settings::Unset, TimeZone::UTC, caller, lines).unwrap();
        let next = Arc::new(next);
        sql(&next, "DROP TRIGGER refused;");
        assert_eq!(next.cancel(1).unwrap(), Cancel::Written);
        for thread in next.pass().unwrap() {
            thread.join().unwrap();
        }
        let row = || {
            let conn = lock(&next.conn);
            let what = "SELECT state || ' ' || cost_micros || ' ' || cost_final || ' ' || taken
                 || ' ' || asked_no || ' ' || (page IS NULL) || ' ' || ended_at FROM job";
            conn.query_row(what, [], |r| r.get::<_, String>(0)).unwrap()
        };
        let ended = row();
        assert!(ended.starts_with("cancelled 250000 0 1 1 1 "), "{ended}");

        std::fs::write(dir.join("go"), "").unwrap();
        for thread in orphan {
            thread.join().unwrap();
        }
        assert_eq!(row(), ended);
        let runs = std::fs::read_to_string(dir.join("runs")).unwrap();
        assert_eq!(runs.lines().count(), 2, "{runs}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// kureha#324. Whoever wrote the mark, the record can fail right after it: no row was read since.
    #[test]
    fn a_mark_written_just_before_the_record_fails_still_has_the_desk_asked() {
        for by in ["stop", "person", "missing"] {
            let (jobs, _, dir) = jobs(&format!("marked-then-gone-{by}"));
            sql(&jobs, "UPDATE job SET forgotten_at = NULL;");
            if by == "missing" {
                sql(&jobs, "UPDATE job SET state = 'unknown', taken = 0;");
            }
            jobs.learn(&lock(&jobs.conn));
            match by {
                "stop" => {
                    let other = Mutex::new(store::open(&dir.join("kureha.db")).unwrap());
                    let closed = jobs.stop(|at| {
                        let mut conn = lock(&other);
                        let tx = conn.transaction()?;
                        let marked = stop_all(&tx, at.unwrap())?;
                        tx.commit()?;
                        Ok((0, marked))
                    });
                    assert!(closed.written);
                    assert_eq!(closed.jobs, 1);
                }
                "person" => assert_eq!(jobs.cancel(1).unwrap(), Cancel::Written),
                _ => {
                    let question = jobs.claim_due(1, false).unwrap().unwrap();
                    let none = job(State::None);
                    let word = Word::Job(&none, &question.command);
                    jobs.settle(1, question.no, question.began, word, true)
                        .unwrap();
                }
            }
            sql(&jobs, "ALTER TABLE job RENAME TO gone;");
            assert!(jobs.pass().is_err(), "{by}");
            let asked = lock(&jobs.memory).last.contains_key(&1);
            assert!(asked, "{by}: a `cancel` went out from memory");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// kureha#324. A clock that is set back frees the row of a `show` that still runs; the `cancel` waits
    /// for that command all the same.
    #[test]
    fn a_cancel_waits_for_a_command_whose_row_a_clock_set_back_freed() {
        let (made, _, dir) = jobs("set-back-cancel");
        let clock = Arc::new(Mutex::new(
            store::parse_time("2026-03-15T12:00:10Z").unwrap(),
        ));
        let its = clock.clone();
        let made = Arc::try_unwrap(made).ok().unwrap();
        let jobs = Arc::new(made.with_clock(move || *lock(&its)));
        sql(&jobs, "UPDATE job SET forgotten_at = NULL;");
        let show = jobs.claim_due(1, false).unwrap().unwrap();
        *lock(&clock) = store::parse_time("2026-03-15T11:00:00Z").unwrap();
        assert!(jobs.waited(1).unwrap().is_some());
        assert_eq!(jobs.cancel(1).unwrap(), Cancel::Written);
        assert!(jobs.claim_due(1, false).unwrap().is_none());
        drop(show);
        let cancel = jobs.claim_due(1, false).unwrap().unwrap();
        assert_eq!(cancel.verb, Verb::Cancel);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// kureha#324. While a stop is owed as well, the log still names a row that does not read, once.
    #[test]
    fn a_row_that_does_not_read_is_named_while_a_stop_is_owed() {
        let (jobs, lines, dir) = jobs("unread-owed");
        sql(
            &jobs,
            "UPDATE job SET forgotten_at = NULL, ended_at = 'a stored text';
             CREATE TRIGGER refused BEFORE UPDATE ON job
             BEGIN SELECT RAISE(ABORT, 'a stored text'); END;",
        );
        let closed = jobs.stop(|_| Err(Error::Command("the disk is full".to_string())));
        assert!(!closed.written);
        for _ in 0..2 {
            for thread in jobs.pass().unwrap() {
                thread.join().unwrap();
            }
        }
        let said = lock(&lines.0).clone();
        let of_it = said.iter().filter(|l| l.contains("調べもの 1 "));
        assert_eq!(of_it.count(), 1, "{said:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The row of `made` waits for a press, which `command` takes and the desk allows.
    fn offered(made: Arc<Jobs>, command: &[&str]) -> (Arc<Jobs>, Who) {
        let limits = Limits {
            job_minutes: 1,
            job_cost_micros: 1,
            wait_hours: 1,
            month_cost_micros: 9,
            currency: "USD".to_string(),
            stop_work_minutes: 2,
            stop_hours: 3,
        };
        let command = command.iter().map(|w| w.to_string()).collect();
        let jobs = Jobs {
            settings: Settings::On { command, limits },
            ..Arc::try_unwrap(made).ok().unwrap()
        };
        sql(
            &jobs,
            "INSERT INTO desk_folder (account, path, at) VALUES (1, '/f', '2026-01-01T00:00:00Z');
             UPDATE job SET state = 'offered', called_at = NULL, wait_from = NULL, taken = 0,
                 forgotten_at = NULL;",
        );
        let who = Who {
            desk: "d".to_string(),
            folder: "/f".to_string(),
            most: Most {
                minutes: 1,
                cost_micros: 1,
                currency: "USD".to_string(),
                wait_hours: 1,
            },
        };
        (Arc::new(jobs), who)
    }

    /// What the desk says of a job in `state`, with nothing spent.
    fn job(state: State) -> desk::Job {
        desk::Job {
            state,
            taken: false,
            answered: None,
            worked_seconds: 0,
            cost_micros: 0,
            cost_final: false,
            runner_seen_at: None,
            question: None,
            page: None,
            reason: None,
        }
    }

    #[test]
    fn a_question_from_before_the_clock_was_set_back_does_not_end_the_wait() {
        let (made, _, dir) = jobs("set-back");
        let clock = Arc::new(Mutex::new(
            store::parse_time("2026-03-15T12:00:10Z").unwrap(),
        ));
        let its = clock.clone();
        let made = Arc::try_unwrap(made).ok().unwrap();
        let jobs = Arc::new(made.with_clock(move || *lock(&its)));
        sql(
            &jobs,
            "UPDATE job SET state = 'unknown', taken = 0, forgotten_at = NULL;",
        );
        // Ten seconds after the hand-over a `show` begins, and the clock goes back an hour under it.
        let question = jobs.claim_due(1, false).unwrap().unwrap();
        *lock(&clock) = store::parse_time("2026-03-15T11:00:00Z").unwrap();
        assert!(jobs.waited(1).unwrap().is_some());
        let none = desk::Job {
            state: State::None,
            taken: false,
            answered: None,
            worked_seconds: 0,
            cost_micros: 0,
            cost_final: false,
            runner_seen_at: None,
            question: None,
            page: None,
            reason: None,
        };
        let word = Word::Job(&none, &question.command);
        jobs.settle(1, question.no, question.began, word, true)
            .unwrap();
        let row = Row::one(&lock(&jobs.conn), 1).unwrap().unwrap();
        assert_eq!(row.cancel_asked_at, None);
        // The row is free for the next question at once.
        assert!(jobs.claim_due(1, false).unwrap().is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn many_passes_at_once_take_no_more_than_the_places_there_are() {
        let (jobs, _, dir) = jobs("slots");
        let start = std::sync::Barrier::new(32);
        let taken: Vec<Option<Slot>> = std::thread::scope(|s| {
            let threads: Vec<_> = (0..32)
                .map(|_| {
                    s.spawn(|| {
                        start.wait();
                        jobs.slot()
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(taken.iter().flatten().count(), ENDED_AT_ONCE);
        assert!(jobs.slot().is_none());
        drop(taken);
        assert!(jobs.slot().is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
