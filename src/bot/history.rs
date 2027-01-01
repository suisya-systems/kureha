//! The DM conversation as the program records and hands it on: what the person and kureha say
//! is written to the `utterance` table by the program, and the prompt of a DM is built here from
//! the last turns, then the new message. The model child never sees the database.

use super::decision_answer::{self, For, Given, Search};
use super::stop::Question;
use crate::store::{EventLog, Utterance, Who, utterance_add};
use jiff::Timestamp;
use std::sync::Arc;
use tokio::sync::oneshot;

/// How many turns a prompt may carry, and how many characters of them.
pub const DEFAULT_TURNS: usize = 10;
pub const DEFAULT_CHARS: usize = 4000;

/// The settings of a prompt's history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub turns: usize,
    pub chars: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            turns: DEFAULT_TURNS,
            chars: DEFAULT_CHARS,
        }
    }
}

/// The prompt: the earlier turns (oldest first), then the new message. With no earlier turn the
/// prompt is the message itself.
pub fn prompt(earlier: &[Utterance], message: &str) -> String {
    if earlier.is_empty() {
        return message.to_string();
    }
    let mut out = String::from("The conversation so far, oldest turn first:\n");
    for u in earlier {
        let who = match u.who {
            Who::Person => "person",
            Who::Kureha => "kureha",
        };
        if u.stopped {
            out.push_str(&format!("{who}: (stopped before it answered)\n"));
        } else {
            out.push_str(&format!("{who}: {}\n", u.body));
        }
    }
    out.push_str("\nThe person's new message:\n");
    out.push_str(message);
    out
}

/// The row of the person's message that an answer is for. An id is used again after a delete,
/// so the row's time names it too.
#[derive(Debug, Clone, Copy)]
pub struct Asked {
    id: i64,
    at: Timestamp,
}

/// What [`record_person`] made of a message.
pub struct Recorded {
    pub prompt: String,
    /// The row it was recorded as; `None` when it could not be written.
    pub asked: Option<Asked>,
    /// The rows of the turns whose words the prompt carries, the message's own last.
    pub turns: Vec<Asked>,
    /// The decisions handed with it (kureha#453); `None` when that could not be recorded, and then none
    /// may be.
    pub decisions: Option<Given>,
}

impl Asked {
    /// The time of the row.
    pub fn at(&self) -> Timestamp {
        self.at
    }
}

/// Whether every one of `turns` is still in the record.
pub fn all_there(conn: &rusqlite::Connection, turns: &[Asked]) -> Result<bool, crate::Error> {
    for turn in turns {
        let there: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM utterance WHERE id = ?1 AND at = ?2)",
            rusqlite::params![turn.id, turn.at.to_string()],
            |r| r.get(0),
        )?;
        if !there {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Records the person's message, at the time `clock` says, and returns the prompt for it, with the
/// latest turns before it within `limits`. A record that cannot be written or read is a log line, and
/// the prompt is the message alone: the record never stops an answer.
///
/// kureha#181: one `handover` row (`source_table` `utterance`) is written per turn the prompt
/// carries, the new message included, in one transaction before the prompt is used (a stopped
/// answer carries no text, so it has none). When they cannot be written the earlier turns are
/// left out and only the new message's own row is tried again, so no turn goes unrecorded unless
/// that fails too (a log line).
///
/// The decisions that `search` finds for the message are recorded as handed over with the turns.
pub fn record_person(
    events: &EventLog,
    limits: Limits,
    search: &Search,
    handover: Option<&str>,
    message: &str,
    clock: &dyn Fn() -> Timestamp,
    log: &dyn super::Log,
) -> Option<Recorded> {
    let at = clock();
    let said = events.with_conn(|c| utterance_add(c, at, Who::Person, message, false));
    let id = match said {
        Ok(id) => id,
        Err(e) => {
            log.line(&format!("could not record the person's message: {e}"));
            return Some(Recorded {
                prompt: message.to_string(),
                asked: None,
                turns: Vec::new(),
                decisions: None,
            });
        }
    };
    let asked = Asked { id, at };
    // Taken after the utterance was made, so a handover is never dated before the turn it names
    // (forget lists a turn's handovers by that order; both are read from the one clock).
    let now = clock();
    let model = handover;
    // The turns are read and their handovers written in one transaction: a `forget --before`
    // that runs meanwhile either deleted a turn first (it is not carried) or finds its row.
    let carried = events.with_conn(|c| hand_over(c, limits, search, model, now, id, message));
    match carried {
        Ok(Some(carried)) => {
            let earlier = carried.turns;
            let with_words = earlier.iter().filter(|u| !u.stopped);
            let mut turns: Vec<Asked> = with_words.map(|u| Asked { id: u.id, at: u.at }).collect();
            turns.push(asked);
            Some(Recorded {
                prompt: prompt(&earlier, message),
                asked: Some(asked),
                turns,
                decisions: Some(carried.decisions),
            })
        }
        // A `forget --before` deleted the message between its record and now: nothing of it is
        // handed over, no row is written and no model is asked.
        Ok(None) => {
            log.line("the person's message was forgotten before it was handed over; not asked");
            None
        }
        Err(e) => {
            log.line(&format!("could not record the turns handed over: {e}"));
            // The message's own row alone, with the same check that it is still there.
            match events.with_conn(|c| write_row(c, model, now, id, message)) {
                Ok(true) => {}
                Ok(false) => {
                    log.line(
                        "the person's message was forgotten before it was handed over; not asked",
                    );
                    return None;
                }
                Err(e) => log.line(&format!("could not record the message handed over: {e}")),
            }
            Some(Recorded {
                prompt: message.to_string(),
                asked: Some(asked),
                turns: vec![asked],
                decisions: None,
            })
        }
    }
}

/// As [`record_person`], for a message whose answer is kept with its sources (kureha#355): nothing
/// may be asked unless the message and every turn handed with it are on record. All of it is one
/// transaction: a failure is an error, there is no second try, and the message is no part of the talk.
/// Returns the turns handed over, the message last, and the decisions in force that `search` found for
/// it (kureha#455).
pub fn record_all_handed(
    conn: &rusqlite::Connection,
    limits: Limits,
    search: &Search,
    model: Option<&str>,
    message: &str,
) -> Result<(Vec<Utterance>, Given), crate::Error> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let at = Timestamp::now();
    let id = utterance_add(&tx, at, Who::Person, message, false)?;
    let now = Timestamp::now();
    let mut turns = turns_handed(&tx, limits, model, now, id)?;
    let what = For::Draft;
    let given = decision_answer::hand_over(&tx, search, what, model, now, &turns, message)?;
    tx.commit()?;
    turns.push(Utterance {
        id,
        at,
        who: Who::Person,
        body: message.to_string(),
        stopped: false,
    });
    Ok((turns, given))
}

/// What a prompt carries besides the new message.
#[derive(Debug, PartialEq, Eq)]
struct Carried {
    turns: Vec<Utterance>,
    decisions: Given,
}

/// [`turns_handed`] and the decisions for the message, in one transaction of its own. `None`, with nothing
/// written, when the person's message `id` (with this `message`) is no longer in the record.
fn hand_over(
    conn: &rusqlite::Connection,
    limits: Limits,
    search: &Search,
    model: Option<&str>,
    now: Timestamp,
    id: i64,
    message: &str,
) -> Result<Option<Carried>, crate::Error> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if !message_present(&tx, id, message)? {
        return Ok(None);
    }
    let turns = turns_handed(&tx, limits, model, now, id)?;
    let what = For::Answer;
    let decisions = decision_answer::hand_over(&tx, search, what, model, now, &turns, message)?;
    tx.commit()?;
    Ok(Some(Carried { turns, decisions }))
}

/// Reads the turns before `id` for the prompt and writes one `handover` row for each of them and
/// for `id`, in the caller's transaction; returns the turns.
fn turns_handed(
    tx: &rusqlite::Connection,
    limits: Limits,
    model: Option<&str>,
    now: Timestamp,
    id: i64,
) -> Result<Vec<Utterance>, crate::Error> {
    let earlier = crate::store::utterances_before(tx, id, limits.turns, limits.chars)?;
    let mut ids: Vec<i64> = earlier
        .iter()
        .filter(|u| !u.stopped)
        .map(|u| u.id)
        .collect();
    ids.push(id);
    insert_rows(tx, model, now, &ids)?;
    Ok(earlier)
}

/// Whether the person's message `id` with this `message` is still in the record.
fn message_present(
    conn: &rusqlite::Connection,
    id: i64,
    message: &str,
) -> Result<bool, crate::Error> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM utterance WHERE id = ?1 AND who = 'person' AND body = ?2)",
        rusqlite::params![id, message],
        |r| r.get(0),
    )?)
}

/// The `handover` row of the message `id` alone, in a transaction of its own; false, with nothing
/// written, when the message is no longer in the record.
fn write_row(
    conn: &rusqlite::Connection,
    model: Option<&str>,
    now: Timestamp,
    id: i64,
    message: &str,
) -> Result<bool, crate::Error> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if !message_present(&tx, id, message)? {
        return Ok(false);
    }
    insert_rows(&tx, model, now, &[id])?;
    tx.commit()?;
    Ok(true)
}

/// One `handover` row for each of the utterances `ids`.
fn insert_rows(
    tx: &rusqlite::Connection,
    model: Option<&str>,
    now: Timestamp,
    ids: &[i64],
) -> Result<(), crate::Error> {
    for id in ids {
        tx.execute(
            "INSERT INTO handover (account, at, provider, model, source_table, source_id)
             VALUES (1, ?1, ?2, ?3, 'utterance', ?4)",
            rusqlite::params![now.to_string(), super::needs_reply::PROVIDER, model, id],
        )?;
    }
    Ok(())
}

/// Records kureha's answer, or that it was stopped, only while the message it answers is still
/// in the record: a forget meanwhile must not have its words brought back. The look and the write
/// are one transaction, so no forget fits between them. False, with nothing written, when the
/// message is gone, or the text of one of `decisions`, whose words may be in the answer.
fn record_answer(
    conn: &rusqlite::Connection,
    asked: Asked,
    decisions: &[i64],
    body: &str,
    stopped: bool,
) -> Result<bool, crate::Error> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let there: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM utterance WHERE id = ?1 AND who = 'person' AND at = ?2)",
        rusqlite::params![asked.id, asked.at.to_string()],
        |r| r.get(0),
    )?;
    // A stopped answer has no words.
    if !there || !(stopped || decision_answer::all_kept(&tx, decisions)?) {
        return Ok(false);
    }
    let at = Timestamp::now();
    let id = utterance_add(&tx, at, Who::Kureha, body, stopped)?;
    if !stopped {
        decision_answer::record(&tx, id, at, decisions)?;
    }
    tx.commit()?;
    Ok(true)
}

const NOT_RECORDED: &str = "the answer was not recorded: the message it answers, or a decision whose \
     words may be in it, is no longer in the record";

/// The answer to one DM, until it is given or given up. Dropped without either (a stop aborted
/// the work, or the model call ended `Stopped`) it records the answer as stopped.
pub struct Pending {
    /// Where the answer is recorded, and for which message; `None` records nothing.
    to: Option<(Arc<EventLog>, Asked)>,
    /// The decisions whose words may be in the answer (kureha#453).
    decisions: Vec<i64>,
    log: Arc<dyn super::Log>,
    open: bool,
}

impl Pending {
    pub fn new(
        to: Option<(Arc<EventLog>, Asked)>,
        decisions: Vec<i64>,
        log: Arc<dyn super::Log>,
    ) -> Self {
        Pending {
            to,
            decisions,
            log,
            open: true,
        }
    }

    /// Kureha answered with `body`.
    pub fn given(mut self, body: &str, log: &dyn super::Log) {
        self.open = false;
        if let Some((events, asked)) = &self.to {
            match events.with_conn(|c| record_answer(c, *asked, &self.decisions, body, false)) {
                Ok(true) => {}
                Ok(false) => log.line(NOT_RECORDED),
                Err(e) => log.line(&format!("could not record the answer: {e}")),
            }
        }
    }

    /// No answer was given and none was stopped (a failure, the cap, a closed gate): nothing is
    /// recorded for kureha.
    pub fn none(mut self) {
        self.open = false;
    }
}

/// The answer while it waits in the outbox, shared by all its parts. The kureha row is written
/// by the outbox's sender once Discord accepted every part ([`Delivery::part_sent`]). Dropped
/// before that (a stop cancelled a queued part, the gate was closed) the answer is recorded as
/// stopped; a part Discord refused ([`Delivery::part_failed`]) leaves no kureha row, as a failed
/// model call does: the person got no answer.
pub struct Delivery {
    pending: std::sync::Mutex<Option<Pending>>,
    body: String,
    left: std::sync::atomic::AtomicUsize,
    failed: std::sync::atomic::AtomicBool,
    /// Told once Discord accepted or refused it; dropped untold when a stop cancelled it.
    over: std::sync::Mutex<Option<oneshot::Sender<()>>>,
    /// The question it answers, until Discord accepted or refused the first part (kureha#488).
    question: std::sync::Mutex<Option<Question>>,
    /// Goes with it, and so with the last part: see [`Delivery::ending_with`].
    _ending: Option<oneshot::Sender<()>>,
}

impl Delivery {
    pub(super) fn new(pending: Pending, body: &str, parts: usize, question: Question) -> Self {
        Delivery {
            pending: std::sync::Mutex::new(Some(pending)),
            body: body.to_string(),
            left: std::sync::atomic::AtomicUsize::new(parts),
            ..Self::one(Some(question))
        }
    }

    /// One message that no record keeps.
    fn one(question: Option<Question>) -> Self {
        Delivery {
            pending: std::sync::Mutex::new(None),
            body: String::new(),
            left: std::sync::atomic::AtomicUsize::new(1),
            failed: Default::default(),
            over: std::sync::Mutex::new(None),
            question: std::sync::Mutex::new(question),
            _ending: None,
        }
    }

    /// Drops `ending`, with nothing sent, once no part of it is on its way any more: each was taken,
    /// refused or dropped. A part that fails does not end it while others may still go (kureha#377).
    pub(super) fn ending_with(self, ending: oneshot::Sender<()>) -> Self {
        Delivery {
            _ending: Some(ending),
            ..self
        }
    }

    /// The program's own words in place of an answer.
    pub(super) fn reply(question: Question) -> Self {
        Self::one(Some(question))
    }

    /// One line of the program's own behind an answer, which no record keeps: `over` is told when it
    /// was sent, and dropped when a stop cancelled it (kureha#373).
    pub fn line(over: oneshot::Sender<()>) -> Self {
        Delivery {
            over: std::sync::Mutex::new(Some(over)),
            ..Self::one(None)
        }
    }

    /// With the `question` that it is all the answer to, if any.
    pub(super) fn to(self, question: Option<Question>) -> Self {
        Delivery {
            question: std::sync::Mutex::new(question),
            ..self
        }
    }

    /// The person has something of it, or Discord took none: a stop is not why.
    fn question_settled(&self) {
        if let Some(question) = self.question.lock().unwrap().take() {
            question.settled();
        }
    }

    fn settled(&self) {
        if let Some(over) = self.over.lock().unwrap().take() {
            let _ = over.send(());
        }
    }

    /// Discord accepted one part; the last one accepted records the answer, unless a part was
    /// refused (which already settled it).
    pub fn part_sent(&self, log: &dyn super::Log) {
        self.question_settled();
        if self.left.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            let pending = self.pending.lock().unwrap().take();
            if let Some(pending) = pending {
                pending.given(&self.body, log);
            }
            self.settled();
        }
    }

    /// Discord refused one part: the answer leaves no row at once, whatever becomes of the other
    /// parts (a later cancel of them must not record it as stopped).
    pub fn part_failed(&self) {
        self.question_settled();
        self.failed.store(true, std::sync::atomic::Ordering::SeqCst);
        let pending = self.pending.lock().unwrap().take();
        if let Some(pending) = pending {
            pending.none();
        }
        self.settled();
    }

    /// Whether a part failed.
    pub fn failed(&self) -> bool {
        self.failed.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if self.open
            && let Some((events, asked)) = &self.to
        {
            match events.with_conn(|c| record_answer(c, *asked, &[], "", true)) {
                Ok(true) => {}
                Ok(false) => self.log.line(NOT_RECORDED),
                Err(e) => self
                    .log
                    .line(&format!("could not record the stopped answer: {e}")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store;
    use jiff::Timestamp;

    fn mem() -> rusqlite::Connection {
        let dir = std::env::temp_dir().join(format!("kureha-hist-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path =
            dir.join(format!("{:?}.db", std::thread::current().id()).replace(['(', ')'], ""));
        let _ = std::fs::remove_file(&path);
        store::open(&path).unwrap()
    }

    fn say(conn: &rusqlite::Connection, who: Who, body: &str) -> i64 {
        store::utterance_add(conn, Timestamp::now(), who, body, false).unwrap()
    }

    #[test]
    fn a_message_forgotten_before_its_handover_writes_no_row_and_is_not_carried() {
        let conn = mem();
        let now = Timestamp::now();
        let earlier = say(&conn, Who::Person, "earlier");
        let new = say(&conn, Who::Person, "new");
        let rows = |c: &rusqlite::Connection| -> i64 {
            c.query_row("SELECT count(*) FROM handover", [], |r| r.get(0))
                .unwrap()
        };
        // Present: the earlier turn and the message are carried, one row each.
        let search = Search::default();
        let carried = hand_over(&conn, Limits::default(), &search, None, now, new, "new").unwrap();
        assert_eq!(carried.unwrap().turns.len(), 1);
        assert_eq!(rows(&conn), 2);
        // A `forget --before` that ran in the gap: the message is gone, so nothing is written.
        let mut conn = conn;
        let later = now + std::time::Duration::from_secs(60);
        store::forget_before(&mut conn, later, later).unwrap();
        assert_eq!(
            hand_over(&conn, Limits::default(), &search, None, now, new, "new").unwrap(),
            None
        );
        assert_eq!(rows(&conn), 2);
        let _ = earlier;
    }

    #[test]
    fn the_fallback_row_is_written_only_while_the_message_is_in_the_record() {
        let mut conn = mem();
        let now = Timestamp::now();
        let id = say(&conn, Who::Person, "msg");
        let rows = |c: &rusqlite::Connection| -> i64 {
            c.query_row("SELECT count(*) FROM handover", [], |r| r.get(0))
                .unwrap()
        };
        assert!(write_row(&conn, None, now, id, "msg").unwrap());
        assert_eq!(rows(&conn), 1);
        let later = now + std::time::Duration::from_secs(60);
        store::forget_before(&mut conn, later, later).unwrap();
        assert!(!write_row(&conn, None, now, id, "msg").unwrap());
        assert_eq!(rows(&conn), 1);
    }

    #[test]
    fn an_answer_is_not_recorded_for_another_message_that_took_the_forgotten_ones_id() {
        let mut conn = mem();
        let at = Timestamp::now();
        let id = store::utterance_add(&conn, at, Who::Person, "msg", false).unwrap();
        let later = at + std::time::Duration::from_secs(60);
        store::forget_before(&mut conn, later, later).unwrap();
        // The same words again, under the id the forgotten row had.
        assert_eq!(say(&conn, Who::Person, "msg"), id);
        assert!(!record_answer(&conn, Asked { id, at }, &[], "answer", false).unwrap());
        let kureha: i64 = conn
            .query_row(
                "SELECT count(*) FROM utterance WHERE who = 'kureha'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(kureha, 0);
    }

    #[test]
    fn no_earlier_turn_leaves_the_message_alone() {
        assert_eq!(prompt(&[], "hello"), "hello");
    }

    #[test]
    fn the_turns_kept_are_the_latest_within_the_count_and_the_characters() {
        let conn = mem();
        for i in 0..6 {
            say(&conn, Who::Person, &format!("turn{i}"));
        }
        let new = say(&conn, Who::Person, "new");
        let by_count = store::utterances_before(&conn, new, 3, 1000).unwrap();
        let bodies: Vec<_> = by_count.iter().map(|u| u.body.as_str()).collect();
        assert_eq!(bodies, ["turn3", "turn4", "turn5"]);
        // Each body is 5 characters: 12 fit two turns, never a gap in the middle.
        let by_chars = store::utterances_before(&conn, new, 10, 12).unwrap();
        let bodies: Vec<_> = by_chars.iter().map(|u| u.body.as_str()).collect();
        assert_eq!(bodies, ["turn4", "turn5"]);
    }

    #[test]
    fn an_oversized_turn_ends_the_walk_back_and_older_short_turns_are_not_skipped_to() {
        let conn = mem();
        say(&conn, Who::Person, "old");
        say(
            &conn,
            Who::Person,
            "a much longer turn than the budget allows",
        );
        say(&conn, Who::Person, "new");
        let next = say(&conn, Who::Person, "now");
        let kept = store::utterances_before(&conn, next, 10, 10).unwrap();
        let bodies: Vec<_> = kept.iter().map(|u| u.body.as_str()).collect();
        assert_eq!(bodies, ["new"]);
    }

    #[test]
    fn a_stopped_answer_reads_as_stopped_in_the_prompt() {
        let conn = mem();
        let a = say(&conn, Who::Person, "question");
        store::utterance_add(&conn, Timestamp::now(), Who::Kureha, "", true).unwrap();
        let earlier = store::utterances_before(&conn, a + 2, 10, 100).unwrap();
        let p = prompt(&earlier, "again");
        assert!(p.contains("kureha: (stopped before it answered)"), "{p}");
        assert!(p.ends_with("again"), "{p}");
    }
}
