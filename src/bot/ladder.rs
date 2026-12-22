//! The delegation ladder (kureha#108): the step of each kind of send, computed by the program
//! from the kind's track record (`track_record`, written by the approval act, kureha#106).
//!
//! Every kind starts at "show only" (a kind with no `kind_stage` row is there). The only thing
//! that raises a kind is [`RISE_AFTER`] samples in a row, shown to the person at the kind's
//! current step, that came back with no edit. Under "show only" and "delayed send" an edit is
//! the evaluation record and demotes nothing; it only ends the run. Under "delegated" every
//! [`PULL_BACK_EVERY`] sends one is pulled back to "show only" ([`pull_back_due`]); the approval
//! of such a sample is a track row whose stage is `delegated`, and an edit on it drops the kind
//! one step. A change of the model command ([`model_changed`]) drops every delegated kind one
//! step, and a change of the approved methods of a kind ([`methods_changed`]) drops that kind.
//!
//! This file is the only writer of `kind_stage` (`tests/ladder.rs` holds it). What it reads is
//! the program's own record: no model output, executor answer or proposal reaches a step. What
//! it remembers of the last model command and method set is `ladder_*` events, which only this
//! file writes. It shows the person nothing: the step is not part of any text.
//!
//! Nothing sends by a step yet (kureha#187), so the program's start puts a hold ([`on_start`],
//! kureha#230): while it stands every kind acts at "show only" ([`shown_only`]), and the earned
//! step is still computed and kept. Only the change that sends by a step lifts it.

use crate::Error;
use crate::store;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeSet;

/// The one account there is (`account` table).
const ACCOUNT: i64 = 1;

/// How many samples in a row, unedited, raise a kind one step. A first value: neither the Issue
/// nor the design concept fixes it and the person has not decided it.
pub const RISE_AFTER: usize = 5;

/// Under "delegated", one send in this many is pulled back to "show only". A first value, as
/// [`RISE_AFTER`] is.
pub const PULL_BACK_EVERY: usize = 5;

/// The event kind that holds the model command last seen (its ref is the command's fingerprint).
const MODEL_SEEN: &str = "ladder_model_seen";
/// The event kind that holds the approved methods last seen for a kind (ref: the kind; detail:
/// the fingerprint).
const METHODS_SEEN: &str = "ladder_methods_seen";
/// The event kind that holds the first methods seen for a kind: a baseline, not a change.
const METHODS_BASE: &str = "ladder_methods_base";
/// The event kind that says a kind was dropped; its detail names the cause.
const DROPPED: &str = "ladder_dropped";
/// The event kind that says every kind is held at "show only" (kureha#230). Written once, at the
/// first start; nothing withdraws it before kureha#187.
const HELD: &str = "ladder_held";

/// A step of the ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    ShowOnly,
    Delayed,
    Delegated,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Stage::ShowOnly => "show_only",
            Stage::Delayed => "delayed",
            Stage::Delegated => "delegated",
        }
    }

    /// An unknown name reads as the lowest step.
    fn parse(s: &str) -> Stage {
        match s {
            "delayed" => Stage::Delayed,
            "delegated" => Stage::Delegated,
            _ => Stage::ShowOnly,
        }
    }

    fn up(self) -> Stage {
        match self {
            Stage::ShowOnly => Stage::Delayed,
            _ => Stage::Delegated,
        }
    }

    fn down(self) -> Stage {
        match self {
            Stage::Delegated => Stage::Delayed,
            _ => Stage::ShowOnly,
        }
    }
}

/// Whether a kind is an irreversible act (here: a deletion), which is never on the ladder: it is
/// approved on the screen every time, by no DM button. A kind's key is
/// `connector/operation/account/audience/attachment/link` (`gate::kind::Kind::key`). Payment and
/// signature are not operations the program has yet; when it has them they are named here.
pub fn is_irreversible(kind: &str) -> bool {
    kind.split('/').nth(1) == Some("Delete")
}

/// The step a kind has earned, from its row; "show only" where it has none, and always for an
/// irreversible kind. Absence is not looked at here: see [`effective_stage`].
pub fn stage_of(conn: &Connection, kind: &str) -> Result<Stage, Error> {
    if is_irreversible(kind) {
        return Ok(Stage::ShowOnly);
    }
    Ok(row(conn, kind)?.map_or(Stage::ShowOnly, |(s, _)| s))
}

/// Whether an absence row is current at `now`: it has started and has not ended.
pub fn absent(conn: &Connection, now: Timestamp) -> Result<bool, Error> {
    // Compared as instants, not as text: the stored times have no fixed width.
    let rows: Vec<(String, Option<String>)> = conn
        .prepare("SELECT starts_at, ends_at FROM absence WHERE account = ?1")?
        .query_map(params![ACCOUNT], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(rows.iter().any(|(starts, ends)| {
        // An unreadable start never counts; an unreadable end reads as no end, the safer side.
        let started = starts.parse::<Timestamp>().is_ok_and(|s| s <= now);
        let ended = ends
            .as_ref()
            .and_then(|e| e.parse::<Timestamp>().ok())
            .is_some_and(|e| e <= now);
        started && !ended
    }))
}

/// Whether the program's start has put the hold.
fn held(conn: &Connection) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM event WHERE kind = ?1)",
        params![HELD],
        |r| r.get(0),
    )?)
}

/// Whether every kind acts at "show only" at `now`, whatever its record: under the hold, or
/// while an absence is current.
pub fn shown_only(conn: &Connection, now: Timestamp) -> Result<bool, Error> {
    Ok(held(conn)? || absent(conn, now)?)
}

/// The step a kind acts at now: "show only" while [`shown_only`] says so, whatever its record;
/// otherwise the step its record gives. The earned step is kept, so it returns when the
/// absence ends or the hold is lifted.
pub fn effective_stage(conn: &Connection, kind: &str, now: Timestamp) -> Result<Stage, Error> {
    if shown_only(conn, now)? {
        return Ok(Stage::ShowOnly);
    }
    stage_of(conn, kind)
}

/// [`pull_back_due`] at `now`: nothing is due while [`shown_only`] says so, since every kind is
/// shown then anyway.
pub fn pull_back_due_at(conn: &Connection, kind: &str, now: Timestamp) -> Result<bool, Error> {
    if shown_only(conn, now)? {
        return Ok(false);
    }
    pull_back_due(conn, kind)
}

/// The step and the time it began.
fn row(conn: &Connection, kind: &str) -> Result<Option<(Stage, String)>, Error> {
    Ok(conn
        .query_row(
            "SELECT stage, since FROM kind_stage WHERE account = ?1 AND kind = ?2",
            params![ACCOUNT, kind],
            |r| Ok((Stage::parse(&r.get::<_, String>(0)?), r.get(1)?)),
        )
        .optional()?)
}

fn set(conn: &Connection, kind: &str, stage: Stage, now: Timestamp) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO kind_stage (account, kind, stage, since) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (account, kind) DO UPDATE SET stage = ?3, since = ?4",
        params![ACCOUNT, kind, stage.as_str(), now.to_string()],
    )?;
    Ok(())
}

fn drop_one(conn: &Connection, kind: &str, why: &str, now: Timestamp) -> Result<(), Error> {
    let from = stage_of(conn, kind)?;
    set(conn, kind, from.down(), now)?;
    store::append(conn, now, DROPPED, kind, why)
}

/// Moves a kind by its track record: called by the approval act right after it wrote a track
/// row, in the same transaction. Only the rows written at the kind's current step since it began
/// count.
pub fn settle(conn: &Connection, kind: &str, now: Timestamp) -> Result<(), Error> {
    if is_irreversible(kind) {
        return Ok(());
    }
    baseline(conn, kind, now)?;
    let (stage, since) = row(conn, kind)?.unwrap_or((Stage::ShowOnly, String::new()));
    // A kind with no row yet has no start of its own to restart: the latest change of the model
    // or of its methods is.
    let changed_at: Option<String> = conn.query_row(
        "SELECT MAX(at) FROM event
         WHERE (kind = ?1 AND \"ref\" = 'model') OR (kind = ?2 AND \"ref\" = ?3)",
        params![MODEL_SEEN, METHODS_SEEN, kind],
        |r| r.get(0),
    )?;
    let since = changed_at.map_or(since.clone(), |c| c.max(since));
    // Newest first: (edited) of the samples shown at this step since the kind came to it.
    let edits: Vec<bool> = conn
        .prepare(
            // A sample counts toward a rise only when its draft was written at or after the
            // kind came to this step, or after a change of model or methods restarted the run:
            // an old draft approved later shows nothing of what writes drafts now. An edit on
            // a pulled-back sample drops the kind whatever the draft's age.
            "SELECT t.edited FROM track_record t
             LEFT JOIN draft d ON d.id = t.draft_id AND d.account = t.account
             WHERE t.account = ?1 AND t.kind = ?2 AND t.stage = ?3 AND t.at >= ?4
               AND (d.id IS NULL OR ?5 OR d.written_at >= ?4)
             ORDER BY t.id DESC",
        )?
        .query_map(
            params![
                ACCOUNT,
                kind,
                stage.as_str(),
                since,
                stage == Stage::Delegated
            ],
            |r| Ok(r.get::<_, i64>(0)? != 0),
        )?
        .collect::<Result<_, _>>()?;
    match stage {
        Stage::Delegated => {
            // Every row at this step is a sample pulled back from it; an edit drops the kind.
            if edits.first() == Some(&true) {
                drop_one(conn, kind, "edit on a pulled-back sample", now)?;
            }
        }
        _ => {
            let run = edits.iter().take_while(|e| !**e).count();
            if run >= RISE_AFTER {
                set(conn, kind, stage.up(), now)?;
            }
        }
    }
    Ok(())
}

/// Whether the next send of a delegated kind is to be pulled back to "show only": at least
/// [`PULL_BACK_EVERY`] sends since the last pulled-back sample (or since the kind came to
/// "delegated"). A kind at another step has none due.
pub fn pull_back_due(conn: &Connection, kind: &str) -> Result<bool, Error> {
    let Some((Stage::Delegated, since)) = row(conn, kind)? else {
        return Ok(false);
    };
    if is_irreversible(kind) {
        return Ok(false);
    }
    let last: Option<String> = conn.query_row(
        "SELECT MAX(at) FROM track_record
         WHERE account = ?1 AND kind = ?2 AND stage = 'delegated' AND at >= ?3",
        params![ACCOUNT, kind, since],
        |r| r.get(0),
    )?;
    let from = last.unwrap_or(since);
    let sends: i64 = conn.query_row(
        "SELECT COUNT(*) FROM send
         WHERE account = ?1 AND kind = ?2 AND state IN ('waiting', 'sent') AND queued_at >= ?3",
        params![ACCOUNT, kind, from],
        |r| r.get(0),
    )?;
    Ok(sends as usize >= PULL_BACK_EVERY)
}

/// The last value an event of `kind` and `reference` carries, newest first.
fn last_seen(conn: &Connection, kind: &str, reference: &str) -> Result<Option<String>, Error> {
    Ok(conn
        .query_row(
            "SELECT detail FROM event WHERE kind = ?1 AND \"ref\" = ?2 ORDER BY id DESC LIMIT 1",
            params![kind, reference],
            |r| r.get(0),
        )
        .optional()?)
}

fn delegated(conn: &Connection) -> Result<Vec<String>, Error> {
    Ok(conn
        .prepare("SELECT kind FROM kind_stage WHERE account = ?1 AND stage = 'delegated'")?
        .query_map(params![ACCOUNT], |r| r.get(0))?
        .collect::<Result<_, _>>()?)
}

/// Sets the model command in use (`argv` as the program started it). When it differs from the
/// one last seen, every delegated kind drops one step; the first command seen only is kept.
/// Returns how many kinds dropped.
pub fn model_changed(conn: &Connection, argv: &[String], now: Timestamp) -> Result<usize, Error> {
    let print = serde_json::to_string(argv)?;
    let before = last_seen(conn, MODEL_SEEN, "model")?;
    if before.as_deref() == Some(print.as_str()) {
        return Ok(0);
    }
    let mut dropped = 0;
    if before.is_some() {
        let mut kinds: BTreeSet<String> = conn
            .prepare("SELECT kind FROM kind_stage WHERE account = ?1 UNION SELECT kind FROM track_record WHERE account = ?1")?
            .query_map(params![ACCOUNT], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        kinds.extend(delegated(conn)?);
        for kind in kinds {
            changed(conn, &kind, "model changed", now, &mut dropped)?;
        }
    }
    store::append(conn, now, MODEL_SEEN, "model", &print)?;
    Ok(dropped)
}

/// What a change of what writes the drafts does to one kind: a delegated kind drops one step;
/// any other kind keeps its step but its run of unedited samples starts again, since samples
/// made under the old model or methods do not show what the new one writes.
fn changed(
    conn: &Connection,
    kind: &str,
    why: &str,
    now: Timestamp,
    dropped: &mut usize,
) -> Result<(), Error> {
    let stage = stage_of(conn, kind)?;
    if stage == Stage::Delegated {
        drop_one(conn, kind, why, now)?;
        *dropped += 1;
        Ok(())
    } else {
        set(conn, kind, stage, now)
    }
}

/// Compares each kind's approved methods (name and version) with those last seen; a kind whose
/// set changed drops one step if it is delegated. Returns how many kinds dropped.
pub fn methods_changed(conn: &Connection, now: Timestamp) -> Result<usize, Error> {
    let rows: Vec<(String, String, i64)> = conn
        .prepare(
            "SELECT kind, name, version FROM method WHERE account = ?1 AND state = 'approved'",
        )?
        .query_map(params![ACCOUNT], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut kinds: BTreeSet<String> = rows.iter().map(|r| r.0.clone()).collect();
    // A kind whose methods all went away changed too: so are examined the kinds the ladder
    // knows and those whose methods were seen before, with an empty set as their baseline.
    let known: Vec<String> = conn
        .prepare(
            "SELECT kind FROM kind_stage WHERE account = ?1
             UNION SELECT kind FROM track_record WHERE account = ?1
             UNION SELECT \"ref\" FROM event WHERE kind IN (?2, ?3)",
        )?
        .query_map(params![ACCOUNT, METHODS_SEEN, METHODS_BASE], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    kinds.extend(known);
    let mut dropped = 0;
    for kind in kinds {
        let set: BTreeSet<String> = rows
            .iter()
            .filter(|r| r.0 == kind)
            .map(|r| format!("{}@{}", r.1, r.2))
            .collect();
        let print = serde_json::to_string(&set)?;
        match last_methods(conn, &kind)? {
            Some(b) if b == print => {}
            // The first set seen of a kind (empty or not) is a baseline, not a change. Once a
            // kind's empty set has been seen, its first method is a change.
            None => store::append(conn, now, METHODS_BASE, &kind, &print)?,
            Some(_) => {
                changed(conn, &kind, "method changed", now, &mut dropped)?;
                store::append(conn, now, METHODS_SEEN, &kind, &print)?;
            }
        }
    }
    Ok(dropped)
}

/// The set of approved methods last seen for a kind, as a baseline or as a change.
fn last_methods(conn: &Connection, kind: &str) -> Result<Option<String>, Error> {
    Ok(conn
        .query_row(
            "SELECT detail FROM event WHERE kind IN (?1, ?2) AND \"ref\" = ?3
             ORDER BY id DESC LIMIT 1",
            params![METHODS_SEEN, METHODS_BASE, kind],
            |r| r.get(0),
        )
        .optional()?)
}

/// A kind that comes to the ladder takes the methods it has then as its baseline, so that its
/// first method after that is a change. Called by [`settle`].
fn baseline(conn: &Connection, kind: &str, now: Timestamp) -> Result<(), Error> {
    if last_methods(conn, kind)?.is_some() {
        return Ok(());
    }
    let set: BTreeSet<String> = conn
        .prepare(
            "SELECT name, version FROM method
             WHERE account = ?1 AND kind = ?2 AND state = 'approved'",
        )?
        .query_map(params![ACCOUNT, kind], |r| {
            Ok(format!(
                "{}@{}",
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?
            ))
        })?
        .collect::<Result<_, _>>()?;
    store::append(conn, now, METHODS_BASE, kind, &serde_json::to_string(&set)?)
}

/// What the program does at its start: holds every kind at "show only", and takes the model
/// command and the methods in.
pub fn on_start(conn: &Connection, argv: &[String], now: Timestamp) -> Result<(), Error> {
    if !held(conn)? {
        store::append(conn, now, HELD, "all", "nothing sends by a step yet")?;
    }
    model_changed(conn, argv, now)?;
    methods_changed(conn, now)?;
    Ok(())
}
