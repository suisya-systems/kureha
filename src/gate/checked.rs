//! What the gate's checks say of a send, and the record of their refusals (kureha#176).
//!
//! [`flags`] runs the checks of a send's kind for `gate::judge`, which every path of the gate goes
//! through. A check is admitted again at each call, on the real past drafts the record holds then:
//! the bodies of the `sent` sends of the kind, each with the text of the mails its executor was
//! handed and the body sent before it in the thread. A past draft whose mails are no longer whole
//! (forgotten, expired, or stored before `draft_source`) is not tried, and a check with none left
//! is not admitted. The draft being judged is not let through that way: when its own mails are
//! not whole, every admitted check flags it. Each draft comes with the claims table its executor
//! wrote ([`claims_of`], kureha#177); a check that judges by it is tried only on past drafts that
//! have one.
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
//! A check that is not admitted stops nothing, so the person is told ([`tell_unused`],
//! kureha#198): once per check and reason, and once when it is in use again. What was told is the
//! [`TOLD`] events (`check@<name>`), each naming its state and its notice, never mail text.
//!
//! The texts shown to the person are this module's own, in the person's language (Japanese).

use super::checks::{Check, Checks, InUse, NotAdmitted, Sample, Verdict, admit};
use super::claims::{Claim, Claims, numerals};
use super::mail_text;
use crate::Error;
use crate::store;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// The one account there is (`account` table).
const ACCOUNT: i64 = 1;

pub const REFUSED: &str = "check_refused";
pub const WARNED: &str = "check_warned";
pub const OVER: &str = "send_over_refusal";
pub const TOLD: &str = "check_told";

/// The state a [`TOLD`] event names when the check is in use again; any other is a
/// [`NotAdmitted::code`].
const IN_USE: &str = "in-use";

// The texts.
const UNUSED_MEANS: &str = "この検査が使えるようになるまで、下書きはこの検査を通さずに扱います。また使えるようになったら知らせます。";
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

/// The claims table of draft `draft_id`, whose body to send is `body` (kureha#177); with no row when
/// the record holds none. A claim's mail counts only when the executor was handed it.
fn claims_of(conn: &Connection, draft_id: i64, body: &str) -> Result<Claims, Error> {
    let rows: Vec<Claim> = conn
        .prepare(
            "SELECT c.claim, c.value, CASE WHEN o.body_expired_at IS NULL THEN o.body END
             FROM draft_claim c
             LEFT JOIN draft_source d
                    ON d.account = c.account AND d.draft_id = c.draft_id
                   AND d.source_observation_id = c.source_observation_id
             LEFT JOIN source_observation o
                    ON o.id = d.source_observation_id AND o.account = d.account
             WHERE c.account = ?1 AND c.draft_id = ?2
             ORDER BY c.rowid",
        )?
        .query_map(params![ACCOUNT, draft_id], |r| {
            let mail: Option<String> = r.get(2)?;
            Ok(Claim {
                claim: r.get(0)?,
                value: r.get(1)?,
                source: mail.map(|m| mail_text::read(&m).text),
            })
        })?
        .collect::<Result<_, _>>()?;
    let written: String = conn.query_row(
        "SELECT body FROM draft WHERE account = ?1 AND id = ?2",
        params![ACCOUNT, draft_id],
        |r| r.get(0),
    )?;
    let by_person = &numerals(body) - &numerals(&written);
    Ok(Claims { rows, by_person })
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

/// The past drafts of kind `kind` among `sent` whose mails are whole, each with its send's number.
fn past_of(conn: &Connection, sent: &[Sent], kind: &str) -> Result<Vec<(i64, Sample)>, Error> {
    let mut past = Vec::new();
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
                    claims: Some(claims_of(conn, s.draft_id, &s.body)?),
                },
            ));
        }
    }
    Ok(past)
}

/// Whether `check` is in use on the past drafts `past`, those sent over its own refusal (`over`)
/// left out: the one answer, for the gate's judgement and for what the person is told.
fn admitted(
    check: &Arc<dyn Check>,
    past: &[(i64, Sample)],
    over: &BTreeSet<(String, i64)>,
) -> Result<InUse, NotAdmitted> {
    let name = check.name().to_string();
    let samples: Vec<Sample> = past
        .iter()
        .filter(|(number, _)| !over.contains(&(name.clone(), *number)))
        .map(|(_, s)| s.clone())
        .collect();
    admit(Box::new(Arc::clone(check)), &samples)
}

/// Queues the person's DM for each check of `checks` whose state they were not told: a `notice`
/// row and a [`TOLD`] event, all in one transaction. Returns each notice's id and text, and whether
/// it says that the check is in use again.
///
/// An event counts while its notice is queued or sent; one whose notice was dropped (a stop, a
/// restart) was never told. Each reason is told once until "in use again" is told, which starts
/// over; a check in use is told only when it was told not to be. While a check's notice is
/// queued nothing more is written for it, so its DMs never overtake each other.
pub(super) fn tell_unused(
    conn: &Connection,
    checks: &Checks,
    now: Timestamp,
) -> Result<Vec<(i64, String, bool)>, Error> {
    let mut out = Vec::new();
    if checks.iter().next().is_none() {
        return Ok(out);
    }
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let sent = sent(&tx)?;
    let over = sent_over(&tx)?;
    let mut past: BTreeMap<String, Vec<(i64, Sample)>> = BTreeMap::new();
    for check in checks.iter() {
        let name = check.name();
        let reference = format!("check@{name}");
        let Some(told) = told_unused(&tx, &reference)? else {
            continue;
        };
        if !past.contains_key(check.kind()) {
            past.insert(check.kind().to_string(), past_of(&tx, &sent, check.kind())?);
        }
        let (state, text) = match admitted(check, &past[check.kind()], &over) {
            Ok(_) if told.is_empty() => continue,
            Ok(_) => (
                IN_USE.to_string(),
                format!("検査「{name}」をまた使っています。"),
            ),
            Err(why) if told.contains(&why.code()) => continue,
            Err(why) => (
                why.code(),
                format!("{}\n{UNUSED_MEANS}", why.words_without_mail(name)),
            ),
        };
        tx.execute(
            "INSERT INTO notice (state, body, created_at) VALUES ('queued', ?1, ?2)",
            params![text, now.to_string()],
        )?;
        let notice = tx.last_insert_rowid();
        let detail = format!("state={state} notice={notice}");
        store::append(&tx, now, TOLD, &reference, &detail)?;
        out.push((notice, text, state == IN_USE));
    }
    tx.commit()?;
    Ok(out)
}

/// The reasons the person was told the check of `reference` is not in use for, since they were
/// last told it is; `None` while one of its notices is still queued.
fn told_unused(conn: &Connection, reference: &str) -> Result<Option<BTreeSet<String>>, Error> {
    let rows: Vec<(String, String)> = conn
        .prepare(&format!(
            "SELECT e.detail, n.state FROM event e JOIN notice n ON n.id = {}
             WHERE e.kind = ?1 AND e.\"ref\" = ?2 AND n.state IN ('queued', 'sent')
             ORDER BY e.id",
            super::gate::EVENT_NOTICE
        ))?
        .query_map(params![TOLD, reference], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut told = BTreeSet::new();
    for (detail, notice) in rows {
        if notice == "queued" {
            return Ok(None);
        }
        let state = detail
            .strip_prefix("state=")
            .and_then(|d| d.split_once(' '))
            .map_or("", |(state, _)| state);
        if state == IN_USE {
            told.clear();
        } else {
            told.insert(state.to_string());
        }
    }
    Ok(Some(told))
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
    let past = past_of(conn, &sent, kind)?;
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
    let claims = Some(claims_of(conn, draft_id, &body)?);
    let draft = source_text(conn, draft_id)?.map(|source| Sample {
        claims,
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
        // One not in use stops nothing; `tell_unused` tells the person.
        let Ok(in_use) = admitted(check, &past, &over) else {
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
            if share < REASON_MIN || f.reason.is_empty() {
                return name;
            }
            let reason = f.reason.split_whitespace().collect::<Vec<_>>().join(" ");
            let reason = super::awaited::escape_cut(&reason, REASON_MAX.min(share - 2));
            format!("{name}: {reason}")
        })
        .collect();
    Some(out.join("\n"))
}

/// `flags` with the checks' names alone: what a `notice` row may keep (kureha#205).
pub(super) fn without_reasons(flags: &[Flag]) -> Vec<Flag> {
    flags
        .iter()
        .map(|f| Flag {
            reason: String::new(),
            ..f.clone()
        })
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::claims::ClaimsCheck;

    #[test]
    fn a_numeral_the_person_added_to_a_draft_with_no_claims_is_theirs() {
        let dir = std::env::temp_dir().join(format!("kureha-checked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conn = store::open(&dir.join("kureha.db")).unwrap();
        for (written, body, passes) in [
            ("承知しました。", "承知しました。14 時に。", true),
            ("9 時に。", "9 時に。14 時まで。", false),
        ] {
            conn.execute(
                "INSERT INTO draft (account, matter_id, body, recipients, written_at)
                 VALUES (1, 1, ?1, '[]', '2026-12-21T09:00:00Z')",
                [written],
            )
            .unwrap();
            let sample = Sample {
                body: body.to_string(),
                source: String::new(),
                previous: None,
                claims: Some(claims_of(&conn, conn.last_insert_rowid(), body).unwrap()),
            };
            let verdict = ClaimsCheck::new().judge(&sample);
            assert_eq!(verdict == Verdict::Pass, passes, "{body}: {verdict:?}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
