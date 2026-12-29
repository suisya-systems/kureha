//! What a start does that finds an older record put back (kureha#475): nothing goes out that the person
//! has not approved again.
//!
//! An older record does not know what was done after it was copied: a send that waited in it may have
//! been cancelled or sent since, an approval sent, the gate closed. So such a start ([`renew`], in the
//! transaction that writes [`super::life::PUT_BACK`]) cancels every waiting send, revokes every approval
//! that could still lead to one, closes the gate, and writes [`HELD`] with the two numbers. The person
//! opens the gate with the resume word; then the drafts are shown again (`approval::run`).
//!
//! The person is told with one DM ([`tell`]), which goes past the closed gate. [`TOLD`] is written once
//! Discord took it. Until then each run tries again, with the numbers of every such start not told yet.
//!
//! What cannot be told from an older record is held the same way; only a record that is plainly new
//! ([`is_new`]) starts open and brings no DM.

use super::layout::said;
use super::{Bot, Discord, Model, answer_past_stop, approval, gate, life, pin, remind, stop};
use crate::Error;
use crate::store::{self, EventLog};
use jiff::{SignedDuration, Timestamp};
use rusqlite::Connection;
use std::path::Path;
use std::time::Duration;

/// The event of what such a start held; its detail is `sends=<n> approvals=<n>`.
const HELD: &str = "record_put_back_held";
/// The event that the person was told of every [`HELD`] before it.
const TOLD: &str = "record_put_back_told";

/// How long after its `start` event a run may come to look at the record.
const STARTING: SignedDuration = SignedDuration::from_mins(10);
/// The longest one try to tell the person takes, and the time between two.
const TRY: Duration = Duration::from_secs(30);
const BETWEEN: Duration = Duration::from_secs(15);

/// What a start on an older record writes, in the transaction that finds it so.
pub(super) fn renew(conn: &Connection, db: &Path, now: Timestamp) -> Result<(), Error> {
    let new = is_new(conn, db, now)?;
    remind::renew(conn, now)?;
    let sends = gate::cancel_put_back(conn, now)?;
    let approvals = approval::revoke_unsent(conn, now)?;
    if new {
        return Ok(());
    }
    // The cards of requests stay as they are, and end with the resume (`EventLog::gate_opened`): one that
    // ends is edited, with its text, which the person may have had forgotten since.
    store::close_gate(conn, now)?;
    let detail = format!("sends={sends} approvals={approvals}");
    store::append(conn, now, HELD, "bot", &detail)
}

/// Whether such a start still waits for the person's resume word. Until then no card gets words of the
/// record in place of what it shows (`request.rs`, `decision.rs`): a forget since the copy may have taken
/// them off it, and the person can have them forgotten again first.
pub(super) fn holds(conn: &Connection) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM event WHERE kind = ?1
             AND id > (SELECT coalesce(max(id), 0) FROM event WHERE kind = ?2))",
        [HELD, store::kind::RESUME],
        |r| r.get(0),
    )?)
}

/// Whether the record was never used: it was never marked, no run but this one started on it, and it
/// holds nothing of the person that could go out. An older kureha did not mark, and the write of this
/// run's `start` event may have failed, so none of these is enough alone.
fn is_new(conn: &Connection, db: &Path, now: Timestamp) -> Result<bool, Error> {
    if life::ever_marked(conn, db)? {
        return Ok(false);
    }
    let holds: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM utterance) OR EXISTS (SELECT 1 FROM notice)
             OR EXISTS (SELECT 1 FROM approval) OR EXISTS (SELECT 1 FROM send)
             OR EXISTS (SELECT 1 FROM answer_pin) OR EXISTS (SELECT 1 FROM source_observation)
             OR EXISTS (SELECT 1 FROM reminder) OR EXISTS (SELECT 1 FROM request)
             OR EXISTS (SELECT 1 FROM job) OR EXISTS (SELECT 1 FROM decision)",
        [],
        |r| r.get(0),
    )?;
    if holds {
        return Ok(false);
    }
    let events: Vec<(String, String)> = conn
        .prepare(
            "SELECT kind, at FROM event
             WHERE kind = ?1 OR id = (SELECT min(id) FROM event) ORDER BY id LIMIT 2",
        )?
        .query_map([store::kind::START], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(match events.as_slice() {
        [] => true,
        [(kind, at)] if kind == store::kind::START => at
            .parse::<Timestamp>()
            .is_ok_and(|at| now.duration_since(at).abs() < STARTING),
        _ => false,
    })
}

/// The sends and the approvals of every such start the person was not told of; `None` with none.
fn untold(conn: &Connection) -> Result<Option<(usize, usize)>, Error> {
    let details: Vec<String> = conn
        .prepare(
            "SELECT detail FROM event WHERE kind = ?1
               AND id > (SELECT coalesce(max(id), 0) FROM event WHERE kind = ?2)",
        )?
        .query_map([HELD, TOLD], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let count = |detail: &str, name: &str| -> usize {
        let mut parts = detail.split(' ').filter_map(|p| p.split_once('='));
        let found = parts.find(|(n, _)| *n == name);
        found.and_then(|(_, v)| v.parse().ok()).unwrap_or(0)
    };
    let sum = |name| details.iter().map(|d| count(d, name)).sum();
    Ok((!details.is_empty()).then(|| (sum("sends"), sum("approvals"))))
}

/// Tells the person what the start held, whether or not the gate is open; returns once that is done, or
/// at once when there is nothing to tell. A DM whose answer was lost goes twice.
pub(super) async fn tell<D: Discord, M: Model>(bot: &Bot<D, M>) {
    let Some(events) = bot.inner.events.clone() else {
        return;
    };
    let mut taken = false;
    loop {
        let why = match tokio::time::timeout(TRY, once(bot, &events, &mut taken)).await {
            Ok(Ok(())) => return,
            Ok(Err(e)) => e,
            Err(_) => "no answer in time".to_string(),
        };
        let line = format!("what the start on an older record held could not be told yet: {why}");
        bot.inner.log.line(&line);
        tokio::time::sleep(BETWEEN).await;
    }
}

/// One try. `taken`: Discord took the DM in this run, and only the event is still to be written.
async fn once<D: Discord, M: Model>(
    bot: &Bot<D, M>,
    events: &EventLog,
    taken: &mut bool,
) -> Result<(), String> {
    if !*taken {
        let read = |c: &Connection| Ok::<_, Error>((untold(c)?, pin::is_set(c)?));
        let (held, pin) = events.with_conn(read).map_err(|e| e.to_string())?;
        let Some((sends, approvals)) = held else {
            return Ok(());
        };
        let Some(channel) = bot.dm_channel().await else {
            return Err("the DM is not open".to_string());
        };
        let mut turn = bot.inner.outbox.replies.turn();
        turn.come().await;
        let dm = said::put_back(sends, approvals, pin);
        answer_past_stop(&bot.inner, &stop::Origin::Channel(channel), dm).await?;
        *taken = true;
    }
    let now = bot.inner.now();
    let written = events.with_conn(|c| store::append(c, now, TOLD, "bot", ""));
    written.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &str) -> (std::path::PathBuf, Connection) {
        let file = format!("kureha-held-{name}-{}.db", std::process::id());
        let db = std::env::temp_dir().join(file);
        let _ = std::fs::remove_file(&db);
        let conn = store::open(&db).unwrap();
        (db, conn)
    }

    fn one(conn: &Connection, sql: &str) -> String {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// The card of a request is edited when its state changes, with its text, which may be one that was
    /// forgotten since: so it changes with the resume, before which the person can forget it again.
    #[test]
    fn a_card_of_a_request_stays_as_it_is_until_the_resume() {
        let (db, conn) = record("request");
        store::append(&conn, Timestamp::now(), "used", "", "").unwrap();
        conn.execute(
            "INSERT INTO request
                 (account, receiver, key, text, taken_out, state, why, state_at, run, made_at, name,
                  channel, message_id, form, drawn)
             VALUES (1, 'r', 'k', 'made up', 0, 'offered', '', '2026-12-26T00:00:00Z', '',
                     '2026-12-26T00:00:00Z', 'a.b', 1, 2, 'laid', 'offered::text')",
            [],
        )
        .unwrap();
        renew(&conn, &db, Timestamp::now()).unwrap();
        assert_eq!(one(&conn, "SELECT open || '' FROM gate"), "0");
        assert_eq!(one(&conn, "SELECT state FROM request"), "offered");
        EventLog::open(&db).unwrap().gate_opened().unwrap();
        assert_eq!(one(&conn, "SELECT state FROM request"), "dismissed");
    }

    /// The `start` event in it is of an earlier run that did not mark; this run's could not be written.
    #[test]
    fn a_record_that_holds_a_mail_is_not_new() {
        let (db, conn) = record("mail");
        let now = Timestamp::now();
        store::append(&conn, now, store::kind::START, "bot", "").unwrap();
        assert!(is_new(&conn, &db, now).unwrap());
        conn.execute(
            "INSERT INTO source_observation
                 (account, source, source_ref, version, body, detail, observed_at)
             VALUES (1, 'mail', 'm', 'v1', 'made up', '{}', '2026-12-26T00:00:00Z')",
            [],
        )
        .unwrap();
        assert!(!is_new(&conn, &db, now).unwrap());
    }
}
