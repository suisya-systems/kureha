//! What the gate's checks say of a send, and the record of their refusals (kureha#176).
//!
//! [`flags`] runs the checks of a send's kind for `gate::judge`, which every path of the gate goes
//! through. A check is admitted again at each call, on the real past drafts the record holds then:
//! the bodies of the `sent` sends of the kind, each with the text of the mails its executor was
//! handed and the body sent before it in the thread. A past draft whose mails are no longer whole
//! (forgotten, expired, or stored before `draft_source`) is not tried, and a check with none left
//! is not admitted. The draft being judged is not let through that way: when its own mails are
//! not whole, every admitted check flags it.
//!
//! The record is three events, which hold ids and the check's fixed name, never a reason or any
//! mail text:
//! - [`REFUSED`] (`approval@<id>`): a check refused that approval's draft; once per check and
//!   approval. `first` names the first approval of the same draft with the same body it refused,
//!   so that a draft approved again unchanged stays one refusal.
//! - [`WARNED`] (`approval@<id>`): the checks a warning named; the button under it names the event.
//! - [`OVER`] (`send@<number>`): the send numbered for a body a check refused. Once that send is
//!   `sent`, the refusal was a false reject.
//!
//! A draft sent over a check's own refusal is counted as its false reject and is not among the
//! past drafts that check is tried on; it stays one for every other check.
//!
//! The texts shown to the person are this module's own, in the person's language (Japanese).

use super::checks::{Checks, Sample, Verdict, admit};
use super::mail_text;
use crate::Error;
use crate::store;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// The one account there is (`account` table).
const ACCOUNT: i64 = 1;

pub const REFUSED: &str = "check_refused";
pub const WARNED: &str = "check_warned";
pub const OVER: &str = "send_over_refusal";

// The texts.
const NO_SOURCE: &str = "元のメールの本文が残っていないため、確かめられません。";
const COUNTS: &str = "検査ごとの件数（止めた下書き／そのうち、そのまま送られたもの）:";
const NO_COUNTS: &str = "検査の記録はまだありません。";

/// The longest reason shown, in characters, and the least room for one worth showing.
const REASON_MAX: usize = 200;
const REASON_MIN: usize = 20;

/// A check that does not let a draft through as it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flag {
    pub check: &'static str,
    /// Shown to the person only: it can quote the mail.
    pub reason: String,
    /// False when the check could not be run, which is no refusal of the check's.
    pub refused: bool,
}

#[derive(Serialize, Deserialize)]
struct Refusal {
    check: String,
    first: i64,
}

#[derive(Serialize, Deserialize)]
struct Warned {
    checks: Vec<String>,
}

fn approval_ref(id: i64) -> String {
    format!("approval@{id}")
}

/// A mail thread: its source, and the thread's name or, for a mail without one, its own ref.
type Thread = (String, Option<String>, String);

fn thread_of(source: String, source_ref: String, thread: Option<String>) -> Thread {
    match thread {
        Some(t) => (source, Some(t), String::new()),
        None => (source, None, source_ref),
    }
}

/// A send that went, oldest first in [`sent`].
struct Sent {
    number: i64,
    kind: String,
    at: Timestamp,
    draft_id: i64,
    body: String,
    thread: Thread,
}

fn sent(conn: &Connection) -> Result<Vec<Sent>, Error> {
    type Row = (i64, String, Option<String>, i64, String, Thread);
    let rows: Vec<Row> = conn
        .prepare(
            "SELECT s.number, s.kind, s.done_at, a.draft_id, a.body, o.source, o.source_ref,
                    CAST(json_extract(o.detail, '$.thread') AS TEXT)
             FROM send s
             JOIN approval a ON a.id = s.approval_id AND a.account = s.account
             JOIN draft d ON d.id = a.draft_id AND d.account = s.account
             JOIN matter m ON m.id = d.matter_id AND m.account = s.account
             JOIN source_observation o ON o.id = m.source_observation_id AND o.account = s.account
             WHERE s.account = ?1 AND s.state = 'sent'",
        )?
        .query_map(params![ACCOUNT], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                thread_of(r.get(5)?, r.get(6)?, r.get(7)?),
            ))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (number, kind, at, draft_id, body, thread) in rows {
        // Compared as instants, not as text: the stored times have no fixed width.
        let at = at
            .unwrap_or_default()
            .parse()
            .map_err(|e| Error::Config(format!("a stored time does not read: {e}")))?;
        out.push(Sent {
            number,
            kind,
            at,
            draft_id,
            body,
            thread,
        });
    }
    out.sort_by_key(|s| (s.at, s.number));
    Ok(out)
}

/// The text of the mails the executor of draft `draft_id` was handed, in the order it was; `None`
/// when they are not all there with their bodies, or the draft has no record of them.
fn source_text(conn: &Connection, draft_id: i64) -> Result<Option<String>, Error> {
    let rows: Vec<Option<String>> = conn
        .prepare(
            "SELECT CASE WHEN o.body_expired_at IS NULL THEN o.body END
             FROM draft_source d
             LEFT JOIN source_observation o
                    ON o.id = d.source_observation_id AND o.account = d.account
             WHERE d.account = ?1 AND d.draft_id = ?2
             ORDER BY o.observed_at, o.id",
        )?
        .query_map(params![ACCOUNT, draft_id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    if rows.is_empty() {
        return Ok(None);
    }
    let texts: Option<Vec<String>> = rows
        .into_iter()
        .map(|body| body.map(|b| mail_text::read(&b).text))
        .collect();
    Ok(texts.map(|t| t.join("\n\n")))
}

/// The sends that went over a refusal, per check.
fn sent_over(conn: &Connection) -> Result<BTreeSet<(String, i64)>, Error> {
    let rows: Vec<(String, i64)> = conn
        .prepare(
            "SELECT e.detail, s.number FROM event e
             JOIN send s ON e.\"ref\" = 'send@' || s.number
             WHERE e.kind = ?1 AND s.account = ?2 AND s.state = 'sent'",
        )?
        .query_map(params![OVER, ACCOUNT], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    rows.into_iter()
        .map(|(detail, number)| Ok((serde_json::from_str::<Refusal>(&detail)?.check, number)))
        .collect()
}

/// The admitted checks of kind `kind` that do not let approval `approval_id`'s draft through.
pub(super) fn flags(
    conn: &Connection,
    checks: &Checks,
    kind: &str,
    approval_id: i64,
) -> Result<Vec<Flag>, Error> {
    let of_kind: Vec<_> = checks.iter().filter(|c| c.kind() == kind).collect();
    if of_kind.is_empty() {
        return Ok(Vec::new());
    }
    let sent = sent(conn)?;
    let mut past: Vec<(i64, Sample)> = Vec::new();
    for (i, s) in sent.iter().enumerate() {
        if s.kind != kind {
            continue;
        }
        if let Some(source) = source_text(conn, s.draft_id)? {
            let before = sent[..i].iter().rev().find(|p| p.thread == s.thread);
            past.push((
                s.number,
                Sample {
                    body: s.body.clone(),
                    source,
                    previous: before.map(|p| p.body.clone()),
                },
            ));
        }
    }
    let over = sent_over(conn)?;
    let (body, draft_id, thread): (String, i64, Thread) = conn.query_row(
        "SELECT a.body, a.draft_id, o.source, o.source_ref,
                CAST(json_extract(o.detail, '$.thread') AS TEXT)
         FROM approval a
         JOIN draft d ON d.id = a.draft_id AND d.account = a.account
         JOIN matter m ON m.id = d.matter_id AND m.account = a.account
         JOIN source_observation o ON o.id = m.source_observation_id AND o.account = a.account
         WHERE a.id = ?1 AND a.account = ?2",
        params![approval_id, ACCOUNT],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                thread_of(r.get(2)?, r.get(3)?, r.get(4)?),
            ))
        },
    )?;
    let draft = source_text(conn, draft_id)?.map(|source| Sample {
        body,
        source,
        previous: sent
            .iter()
            .rev()
            .find(|p| p.thread == thread)
            .map(|p| p.body.clone()),
    });
    let mut out = Vec::new();
    for check in of_kind {
        let name = check.name();
        let samples: Vec<Sample> = past
            .iter()
            .filter(|(number, _)| !over.contains(&(name.to_string(), *number)))
            .map(|(_, s)| s.clone())
            .collect();
        let Ok(in_use) = admit(Box::new(Arc::clone(check)), &samples) else {
            continue;
        };
        match &draft {
            None => out.push(Flag {
                check: name,
                reason: NO_SOURCE.to_string(),
                refused: false,
            }),
            Some(d) => {
                if let Verdict::Refuse(reason) = in_use.judge(d) {
                    out.push(Flag {
                        check: name,
                        reason,
                        refused: true,
                    });
                }
            }
        }
    }
    Ok(out)
}

/// The refusals of the draft of approval `approval_id` with that approval's body, oldest first,
/// each with whether it was written for this approval.
fn refusals_of(conn: &Connection, approval_id: i64) -> Result<Vec<(Refusal, bool)>, Error> {
    let rows: Vec<(String, bool)> = conn
        .prepare(
            "SELECT e.detail, a.id = me.id FROM approval me
             JOIN approval a ON a.account = me.account AND a.draft_id = me.draft_id
                            AND a.body = me.body
             JOIN event e ON e.kind = ?2 AND e.\"ref\" = 'approval@' || a.id
             WHERE me.id = ?1 AND me.account = ?3 ORDER BY e.id",
        )?
        .query_map(params![approval_id, REFUSED, ACCOUNT], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<_, _>>()?;
    rows.into_iter()
        .map(|(detail, own)| Ok((serde_json::from_str(&detail)?, own)))
        .collect()
}

/// Writes the refusals among `flags` of approval `approval_id`, each once per check.
pub(super) fn record(
    conn: &Connection,
    approval_id: i64,
    flags: &[Flag],
    now: Timestamp,
) -> Result<(), Error> {
    let known = refusals_of(conn, approval_id)?;
    for f in flags.iter().filter(|f| f.refused) {
        let mut same = known.iter().filter(|(r, _)| r.check == f.check);
        if same.clone().any(|(_, own)| *own) {
            continue;
        }
        let refusal = Refusal {
            check: f.check.to_string(),
            first: same.next().map_or(approval_id, |(r, _)| r.first),
        };
        store::append(
            conn,
            now,
            REFUSED,
            &approval_ref(approval_id),
            &serde_json::to_string(&refusal)?,
        )?;
    }
    Ok(())
}

/// Writes, for the send just numbered `number` for approval `approval_id`, which refusals of the
/// same body it goes over.
pub(super) fn link(
    conn: &Connection,
    approval_id: i64,
    number: i64,
    now: Timestamp,
) -> Result<(), Error> {
    let over: BTreeSet<(String, i64)> = refusals_of(conn, approval_id)?
        .into_iter()
        .map(|(r, _)| (r.check, r.first))
        .collect();
    for (check, first) in over {
        store::append(
            conn,
            now,
            OVER,
            &format!("send@{number}"),
            &serde_json::to_string(&Refusal { check, first })?,
        )?;
    }
    Ok(())
}

/// Writes that a warning named the checks of `flags`; returns the event the button names.
pub(super) fn warned(
    conn: &Connection,
    approval_id: i64,
    flags: &[Flag],
    now: Timestamp,
) -> Result<i64, Error> {
    let checks = flags.iter().map(|f| f.check.to_string()).collect();
    store::append(
        conn,
        now,
        WARNED,
        &approval_ref(approval_id),
        &serde_json::to_string(&Warned { checks })?,
    )?;
    Ok(conn.last_insert_rowid())
}

/// The checks the warning of event `event` named to the person for approval `approval_id`; none
/// when it is not such an event.
pub(super) fn shown(conn: &Connection, approval_id: i64, event: i64) -> Result<Vec<String>, Error> {
    let detail: Option<String> = conn
        .query_row(
            "SELECT detail FROM event WHERE id = ?1 AND kind = ?2 AND \"ref\" = ?3",
            params![event, WARNED, approval_ref(approval_id)],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match detail {
        Some(d) => serde_json::from_str::<Warned>(&d)?.checks,
        None => Vec::new(),
    })
}

/// One line per flag, naming every check whole, in at most `room` characters with the line breaks
/// between them. The reasons share what the names leave, and are left out when that is too
/// little. `None` when the names alone do not fit.
pub(super) fn lines(flags: &[Flag], room: usize) -> Option<String> {
    let names: Vec<String> = flags
        .iter()
        .map(|f| format!("・検査「{}」", f.check))
        .collect();
    let taken = names.iter().map(|n| n.chars().count() + 1).sum::<usize>();
    let left = (room + 1).checked_sub(taken)?;
    // Each share holds the `: ` before the reason too.
    let share = left / flags.len().max(1);
    let out: Vec<String> = names
        .into_iter()
        .zip(flags)
        .map(|(name, f)| {
            if share < REASON_MIN {
                return name;
            }
            let reason = f.reason.split_whitespace().collect::<Vec<_>>().join(" ");
            let reason = super::awaited::escape_cut(&reason, REASON_MAX.min(share - 2));
            format!("{name}: {reason}")
        })
        .collect();
    Some(out.join("\n"))
}

/// One check's numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Count {
    pub check: String,
    /// The drafts it refused.
    pub refused: usize,
    /// Those of them the person then sent unchanged: its false rejects.
    pub false_rejects: usize,
}

/// The numbers of each check of `checks` and each that has a refusal on record, by name. They
/// rest on events and sends alone, which a forget leaves.
pub fn counts(conn: &Connection, checks: &Checks) -> Result<Vec<Count>, Error> {
    type Firsts = BTreeSet<i64>;
    let mut by: BTreeMap<String, (Firsts, Firsts)> = checks
        .iter()
        .map(|c| (c.name().to_string(), Default::default()))
        .collect();
    let rows: Vec<(String, bool)> = conn
        .prepare(
            "SELECT e.detail, e.kind = ?2 FROM event e
             LEFT JOIN send s ON e.\"ref\" = 'send@' || s.number
             WHERE e.kind = ?1 OR (e.kind = ?2 AND s.state = 'sent')",
        )?
        .query_map(params![REFUSED, OVER], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (detail, over) in rows {
        let r: Refusal = serde_json::from_str(&detail)?;
        let (refused, wrong) = by.entry(r.check).or_default();
        if over {
            wrong.insert(r.first);
        } else {
            refused.insert(r.first);
        }
    }
    Ok(by
        .into_iter()
        .map(|(check, (refused, wrong))| Count {
            check,
            refused: refused.len(),
            false_rejects: wrong.len(),
        })
        .collect())
}

/// The numbers for the person: each check's name and its two counts, nothing else.
pub fn render(counts: &[Count]) -> String {
    if counts.is_empty() {
        return format!("{NO_COUNTS}\n");
    }
    let mut out = format!("{COUNTS}\n");
    for c in counts {
        out.push_str(&format!(
            "検査「{}」: 止めた {} 件、そのまま送られた {} 件\n",
            c.check, c.refused, c.false_rejects
        ));
    }
    out
}

/// Prints the numbers (`kureha checks`).
pub fn print(db: &std::path::Path) -> Result<(), Error> {
    let conn = store::open(db)?;
    let text = render(&counts(&conn, &Checks::program())?);
    std::io::Write::write_all(&mut std::io::stdout().lock(), text.as_bytes())?;
    Ok(())
}
