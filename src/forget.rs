//! "Forget" a source row (kureha#96).
//!
//! [`forget`] deletes every version of one source row (`source`, `source_ref`) of an account, and
//! what was derived from it in the record: the matters that name it, their drafts and approvals,
//! and the track-record rows of those drafts. The methods learned from those drafts are emptied
//! (`methods::forget`; their rows stay, with no text). A draft of another mail written with such
//! a method is deleted too while it has no approval, and the draft pass writes it again; one the
//! person approved stays. The same holds for a draft of another mail that was written from the
//! forgotten one (kureha#193, `draft_source`); a draft stored before that table has no record of
//! its rows, so it stays and the answer counts it. It keeps one `deleted` row per source row, which
//! also stops the connector from reading the same version in again. It leaves the `handover`
//! rows alone: they are what the answer is made from. The whole of it is one transaction, so a
//! failure part way deletes nothing.
//!
//! kureha cannot delete what a model provider already received; the answer says which provider
//! was handed the row, and when, and that this part stays. The sends (numbered, holding no
//! content of the mail) are left as they are. Its texts are here, in the person's language
//! (Japanese).

use super::decision::{Named, One, Others, Reached, Shown};
use crate::Error;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use rusqlite::{Connection, TransactionBehavior, params};
use std::path::Path;

/// The one account there is (`account` table).
const ACCOUNT: i64 = 1;

/// One handover of the forgotten rows: one provider, one time, so many rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handed {
    pub at: String,
    pub provider: String,
    pub model: Option<String>,
    pub rows: usize,
    /// The record cannot tell whether it was these rows that were handed, or earlier ones that had
    /// their ids (kureha#451).
    pub uncertain: bool,
}

/// What a forget did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forgotten {
    pub source: String,
    pub source_ref: String,
    /// The versions of the source row that were deleted.
    pub rows: usize,
    /// The derived rows that were deleted with them (matters, drafts, approvals, track record).
    pub derived: usize,
    /// Every handover of the deleted rows to a model provider, oldest first.
    pub handovers: Vec<Handed>,
    /// What became of the drafts of other mails written with a method learned from the deleted
    /// rows; `None` when no method was learned from them.
    pub with_method: Option<WithMethod>,
    /// What became of the drafts of other mails that were written from the deleted rows
    /// (`draft_source`); `None` when none was.
    pub with_thread: Option<WithThread>,
    /// The drafts of other mails of the same thread that have no `draft_source` row (stored
    /// before kureha#193): they stay, since nothing says whether they were written from it.
    pub unrecorded: usize,
}

/// The drafts of other mails that were written from the deleted rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WithThread {
    /// Those the person approved: they stay, with their approvals.
    pub kept: usize,
    /// Those with no approval: deleted, and written again by the draft pass.
    pub deleted: usize,
}

/// The drafts of other mails written with a method that a forget emptied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WithMethod {
    /// Those the person approved: they stay, with their approvals.
    pub kept: usize,
    /// Those with no approval: deleted, and written again by the draft pass.
    pub deleted: usize,
}

/// Why nothing was forgotten.
#[derive(Debug)]
pub enum Refused {
    /// There is no such source row.
    NotFound,
    /// A mail's file name that does not name one stored mail (kureha#254): several have it, or only
    /// one stored with a mark after it. These, the one stored under the name alone first.
    Held { name: String, mails: Vec<Holder> },
    /// The record failed; everything is as it was.
    Store(Error),
}

impl From<Error> for Refused {
    fn from(e: Error) -> Self {
        Refused::Store(e)
    }
}

impl From<rusqlite::Error> for Refused {
    fn from(e: rusqlite::Error) -> Self {
        Refused::Store(e.into())
    }
}

/// Whether any of the `source_observation` rows `ids` of `account` was forgotten: the row is gone
/// (only [`forget`] and [`forget_exact`] delete one, and an id is never used again) or has its `deleted` row. Asked
/// in the transaction that stores what a model answered about those rows (kureha#190).
pub fn any_forgotten(conn: &Connection, account: i64, ids: &[i64]) -> rusqlite::Result<bool> {
    let mut kept = conn.prepare(
        "SELECT EXISTS (SELECT 1 FROM source_observation s
                        WHERE s.account = ?1 AND s.id = ?2
                          AND NOT EXISTS (SELECT 1 FROM deleted d
                              WHERE d.account = s.account AND d.source = s.source
                                AND d.source_ref = s.source_ref AND d.version = s.version))",
    )?;
    for id in ids {
        if !kept.query_row(params![account, id], |r| r.get::<_, bool>(0))? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// One of the mails stored under one file name, with what tells it apart, from its latest version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    pub source_ref: String,
    /// The folder it was read from, where that is known.
    pub folder: Option<String>,
    /// Its `Date` header, where that can be read.
    pub date: Option<String>,
    /// When that version was read in.
    pub read_at: String,
}

/// The mails stored under the file name `name`: as `name`, or as `name#<mark>` (`bot::mail`).
fn holders(conn: &Connection, account: i64, name: &str) -> rusqlite::Result<Vec<Holder>> {
    let mut stmt = conn.prepare(
        "SELECT source_ref, json_extract(detail, '$.folder'), json_extract(detail, '$.date'),
                observed_at
         FROM source_observation
         WHERE id IN (SELECT max(id) FROM source_observation
                      WHERE account = ?1 AND source = 'mail'
                        AND (source_ref = ?2
                             OR (length(source_ref) = length(?2) + 1 + ?3
                                 AND substr(source_ref, 1, length(?2) + 1) = ?2 || '#'
                                 AND substr(source_ref, length(?2) + 2) NOT GLOB '*[^0-9a-f]*'))
                      GROUP BY source_ref)
         ORDER BY source_ref <> ?2, source_ref",
    )?;
    stmt.query_map(params![account, name, super::mail::MARK as i64], |r| {
        Ok(Holder {
            source_ref: r.get(0)?,
            folder: r.get(1)?,
            date: r.get(2)?,
            read_at: r.get(3)?,
        })
    })?
    .collect()
}

/// Forgets the source row `source`/`source_ref` of `account`, all in one transaction. A mail's
/// file name that several stored mails have names none of them: nothing is deleted. Nor when the
/// only mail with the name is stored with a mark after it.
pub fn forget(
    conn: &mut Connection,
    account: i64,
    source: &str,
    source_ref: &str,
    now: Timestamp,
) -> Result<Forgotten, Refused> {
    forget_row(conn, account, source, source_ref, false, now)
}

/// [`forget`] of the row stored under exactly `source_ref`, also when other mails have that file
/// name.
pub fn forget_exact(
    conn: &mut Connection,
    account: i64,
    source: &str,
    source_ref: &str,
    now: Timestamp,
) -> Result<Forgotten, Refused> {
    forget_row(conn, account, source, source_ref, true, now)
}

fn forget_row(
    conn: &mut Connection,
    account: i64,
    source: &str,
    source_ref: &str,
    exact: bool,
    now: Timestamp,
) -> Result<Forgotten, Refused> {
    // The write lock from the start: an approval is either in before this reads, or finds its
    // draft gone; and no read of mail adds a second holder of the name after the look for one.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !exact && source == "mail" {
        let held = holders(&tx, account, source_ref)?;
        // Also one mail that is not stored under the name alone: "not found" would say it is gone.
        if held.len() > 1 || held.iter().any(|h| h.source_ref != source_ref) {
            return Err(Refused::Held {
                name: source_ref.to_string(),
                mails: held,
            });
        }
    }
    // Each version, with what is kept of its `Message-ID` (kureha#231).
    let rows: Vec<(i64, String, Option<String>)> = {
        let mut stmt = tx.prepare(
            "SELECT id, version, json_extract(detail, '$.message_id') FROM source_observation
             WHERE account = ?1 AND source = ?2 AND source_ref = ?3 ORDER BY id",
        )?;
        stmt.query_map(params![account, source, source_ref], |r| {
            let message_id: Option<String> = r.get(2)?;
            Ok((
                r.get(0)?,
                r.get(1)?,
                message_id.as_deref().map(super::mail::message_key),
            ))
        })?
        .collect::<Result<_, _>>()?
    };
    if rows.is_empty() {
        return Err(Refused::NotFound);
    }
    // Integer ids from the record itself, so they are safe to put in the statements.
    let ids = rows
        .iter()
        .map(|(id, _, _)| id.to_string())
        .collect::<Vec<_>>()
        .join(",");

    // What was derived from the rows, the last-made kind first.
    let matters =
        format!("SELECT id FROM matter WHERE account = ?1 AND source_observation_id IN ({ids})");
    let draft_ids: Vec<i64> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT id FROM draft WHERE account = ?1 AND matter_id IN ({matters})"
        ))?;
        stmt.query_map(params![account], |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    // The methods learned from the edits of those drafts (kureha#109).
    let method_ids = super::methods::learned_from(&tx, &draft_ids)?;

    // The rows themselves, and what was derived from them, as a provider was handed them.
    let handovers: Vec<Handed> = {
        let list = |ids: &[i64]| ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let (drafts, methods) = (list(&draft_ids), list(&method_ids));
        let mut stmt = tx.prepare(&format!(
            "SELECT at, provider, model, count(*) FROM handover
             WHERE account = ?1
               AND ((source_table = 'source_observation' AND source_id IN ({ids}))
                    OR (source_table = 'draft' AND source_id IN ({drafts}))
                    OR (source_table = 'approval' AND source_id IN
                        (SELECT id FROM approval WHERE account = ?1 AND draft_id IN ({drafts})))
                    OR (source_table = 'method' AND source_id IN ({methods})))
             GROUP BY at, provider, model ORDER BY at, provider"
        ))?;
        stmt.query_map(params![account], |r| {
            Ok(Handed {
                at: r.get(0)?,
                provider: r.get(1)?,
                model: r.get(2)?,
                rows: r.get::<_, i64>(3)? as usize,
                // None of these ids is used again, but a method's, whose rows are never deleted.
                uncertain: false,
            })
        })?
        .collect::<Result<_, _>>()?
    };

    // The drafts of other mails written with those methods: one with an approval row, held or
    // revoked, is the person's act and stays; the others go with the methods.
    let others: Vec<(i64, bool)> = {
        let list = |ids: &[i64]| ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let (drafts, methods) = (list(&draft_ids), list(&method_ids));
        let mut stmt = tx.prepare(&format!(
            "SELECT d.id, EXISTS (SELECT 1 FROM approval a
                                  WHERE a.account = d.account AND a.draft_id = d.id)
             FROM draft d
             WHERE d.account = ?1 AND d.method_id IN ({methods}) AND d.id NOT IN ({drafts})
             ORDER BY d.id"
        ))?;
        stmt.query_map(params![account], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?
    };
    let kept = others.iter().filter(|(_, approved)| *approved).count();
    let with_method = (!method_ids.is_empty()).then_some(WithMethod {
        kept,
        deleted: others.len() - kept,
    });
    // kureha#193: the drafts of other matters that were written from the forgotten rows, by
    // `draft_source`. The same rule: an approved one stays. One already counted above is not
    // counted again.
    let from_rows: Vec<(i64, bool)> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT d.id, EXISTS (SELECT 1 FROM approval a
                                  WHERE a.account = d.account AND a.draft_id = d.id)
             FROM draft d
             WHERE d.account = ?1
               AND d.matter_id NOT IN ({matters})
               AND EXISTS (SELECT 1 FROM draft_source s
                           WHERE s.draft_id = d.id AND s.source_observation_id IN ({ids}))
             ORDER BY d.id"
        ))?;
        let all: Vec<(i64, bool)> = stmt
            .query_map(params![account], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        all.into_iter()
            .filter(|(id, _)| !others.iter().any(|(o, _)| o == id))
            .collect()
    };
    let thread_kept = from_rows.iter().filter(|(_, approved)| *approved).count();
    let with_thread = (!from_rows.is_empty()).then_some(WithThread {
        kept: thread_kept,
        deleted: from_rows.len() - thread_kept,
    });
    // Drafts of other mails of the same thread with no record of what they were written from.
    // (not one the forgotten method already sends away: that one is deleted, not kept)
    let deleted_by_method = others
        .iter()
        .filter(|(_, approved)| !approved)
        .map(|(id, _)| id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let unrecorded: i64 = tx.query_row(
        &format!(
            "SELECT count(*) FROM draft d
             JOIN matter m ON m.id = d.matter_id AND m.account = d.account
             JOIN source_observation o ON o.id = m.source_observation_id
             WHERE d.account = ?1 AND o.id NOT IN ({ids}) AND d.id NOT IN ({deleted_by_method})
               AND json_extract(o.detail, '$.thread') IN
                   (SELECT json_extract(f.detail, '$.thread') FROM source_observation f
                    WHERE f.id IN ({ids}) AND json_extract(f.detail, '$.thread') IS NOT NULL)
               AND NOT EXISTS (SELECT 1 FROM draft_source s WHERE s.draft_id = d.id)"
        ),
        params![account],
        |r| r.get(0),
    )?;
    let gone: Vec<i64> = draft_ids
        .into_iter()
        .chain(others.iter().filter(|(_, a)| !a).map(|(id, _)| *id))
        .chain(from_rows.iter().filter(|(_, a)| !a).map(|(id, _)| *id))
        .collect();

    // Read by the approvals and matters deleted below, so before them.
    let mut derived = forget_notices(&tx, account, &gone, &matters, now)?;
    derived += super::methods::forget(&tx, account, &method_ids, now)?;
    for id in &gone {
        derived += tx.execute(
            "DELETE FROM track_record WHERE account = ?1 AND draft_id = ?2",
            params![account, id],
        )?;
    }
    // Approvals and the content they were shown and bound against (`approval_shown`) are written
    // by the approval module alone, so it deletes them. The events that name those rows hold
    // ids only and stay: the event log is never changed.
    derived += super::approval::delete_for_drafts(&tx, account, &gone)?;
    for id in &gone {
        derived += super::approval::forget_shown(&tx, *id)?;
        derived += tx.execute(
            "DELETE FROM draft WHERE account = ?1 AND id = ?2",
            params![account, id],
        )?;
        tx.execute("DELETE FROM draft_source WHERE draft_id = ?1", [id])?;
        // kureha#195: the claims a draft makes hold what a mail said; they go with the draft.
        tx.execute("DELETE FROM draft_claim WHERE draft_id = ?1", [id])?;
    }
    derived += tx.execute(
        &format!("DELETE FROM matter WHERE account = ?1 AND source_observation_id IN ({ids})"),
        params![account],
    )?;

    for (id, version, message_key) in &rows {
        tx.execute(
            "INSERT INTO deleted (account, at, source_table, source_id, forget_ref, source,
                                  source_ref, version, message_key)
             VALUES (?1, ?2, 'source_observation', ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                account,
                now.to_string(),
                id,
                format!("forget@{now}"),
                source,
                source_ref,
                version,
                message_key
            ],
        )?;
    }
    tx.execute(
        &format!("DELETE FROM source_observation WHERE account = ?1 AND id IN ({ids})"),
        params![account],
    )?;
    tx.commit()?;
    Ok(Forgotten {
        source: source.to_string(),
        source_ref: source_ref.to_string(),
        rows: rows.len(),
        derived,
        handovers,
        with_method,
        with_thread,
        unrecorded: unrecorded as usize,
    })
}

/// The notices that can hold text of the forgotten mail (kureha#205), in the forget's transaction.
///
/// - The gate's offers of the drafts `drafts` and the refusals told of the matters `matters` (a
///   subselect) name the mail's subject: their rows are emptied, and returned as a count.
/// - Every offer still queued and every morning list, sent or not, is emptied, since any of them
///   may quote the mail or name its subject and sender, and nothing records which.
/// - Each of those still queued is dropped. The outbox's sender sends only a queued row, so none
///   goes out. The gate offers a live approval again at its next pass, and with its slot free the
///   morning loop makes today's list again, both from what is left. A list already sent keeps its
///   row and its slot, so it is not made again.
fn forget_notices(
    tx: &Connection,
    account: i64,
    drafts: &[i64],
    matters: &str,
    now: Timestamp,
) -> Result<usize, Error> {
    let drafts = drafts
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let notice = super::gate::EVENT_NOTICE;
    let named: Vec<i64> = tx
        .prepare(&format!(
            "SELECT DISTINCT n.id FROM event e JOIN notice n ON n.id = {notice}
             WHERE n.body <> ''
               AND ((e.kind = ?2 AND e.\"ref\" IN
                        (SELECT 'approval@' || id FROM approval
                         WHERE account = ?1 AND draft_id IN ({drafts})))
                    OR (e.kind = ?3 AND e.\"ref\" IN
                        (SELECT 'matter@' || id FROM matter WHERE id IN ({matters}))))
             ORDER BY n.id"
        ))?
        .query_map(
            params![account, super::gate::OFFERED_EVENT, super::draft::TOLD],
            |r| r.get(0),
        )?
        .collect::<Result<_, _>>()?;
    let any: Vec<i64> = tx
        .prepare(&format!(
            "SELECT id FROM notice
             WHERE (state = 'queued' AND id IN (SELECT {notice} FROM event e WHERE e.kind = ?1))
                OR id IN (SELECT notice_id FROM list_slot WHERE notice_id IS NOT NULL)
             ORDER BY id"
        ))?
        .query_map([super::gate::OFFERED_EVENT], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for id in named.iter().chain(&any) {
        let dropped = tx.execute(
            "UPDATE notice SET state = 'dropped' WHERE id = ?1 AND state = 'queued'",
            [id],
        )?;
        if dropped == 1 {
            tx.execute("DELETE FROM list_slot WHERE notice_id = ?1", [id])?;
            crate::store::append(
                tx,
                now,
                crate::store::kind::NOTICE_DROPPED,
                &format!("notice@{id}"),
                "withdrawn by forget",
            )?;
        }
        tx.execute(
            "UPDATE notice SET body = '', layout = NULL WHERE id = ?1",
            [id],
        )?;
        tx.execute(
            "UPDATE notice_message SET shown = NULL WHERE notice_id = ?1",
            [id],
        )?;
    }
    Ok(named.len())
}

/// The answer to a forget that was done, for the person.
pub fn words(f: &Forgotten) -> String {
    let mut text = format!(
        "「{}」を削除しました（{} 件、関連する記録 {} 件を含む）。「削除済み」の印、モデル提供元に渡した記録、送信の記録、操作の履歴は残ります。\n",
        f.source_ref, f.rows, f.derived
    );
    if let Some(w) = &f.with_method {
        text.push_str(&format!(
            "ここから学んだ書き方も空にしました。その書き方で書いた、ほかのメールの下書きのうち、承認済みの {} 件は残し、まだ承認していない {} 件は削除しました（その書き方を使わずに書き直します）。\n",
            w.kept, w.deleted
        ));
    }
    if let Some(w) = &f.with_thread {
        text.push_str(&format!(
            "このメールを読んで書いた、ほかのメールの下書きのうち、承認済みの {} 件は残し、まだ承認していない {} 件は削除しました（このメールを使わずに書き直します）。\n",
            w.kept, w.deleted
        ));
    }
    if f.unrecorded > 0 {
        text.push_str(&format!(
            "同じやり取りのほかのメールの下書き {} 件は、このメールを使ったかどうかの記録がないため、残しました。\n",
            f.unrecorded
        ));
    }
    text.push_str(&handed_words(&f.handovers));
    if f.source == super::calendar::SOURCE {
        text.push_str(
            "予定のファイルにある写しと、カレンダーにある元の予定は、kureha からは消せません。\n",
        );
    }
    text.push_str("削除前に取ったバックアップには、この内容がまだ残っています。");
    text
}

/// Marks the handovers of the rows `ids` of `table` as those of deleted rows (kureha#451): every
/// delete of an `utterance` or `about_you` row calls it, in its transaction and after its handovers
/// were read. A later row with the same id is not the one they name.
pub(crate) fn rows_gone(conn: &Connection, table: &str, ids: &[i64]) -> rusqlite::Result<()> {
    let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    conn.execute(
        &format!(
            "UPDATE handover SET row_state = 1 WHERE source_table = ?1 AND source_id IN ({list})"
        ),
        [table],
    )?;
    Ok(())
}

/// The handovers of `ids` of one source table (`handover.source_table`), oldest first; one entry
/// per provider, model and time, and apart from it one for those of them that are not certain
/// (kureha#181: `forget --before` and the page's delete use it).
pub fn handed_of(
    conn: &Connection,
    account: i64,
    table: &str,
    ids: &[i64],
) -> Result<Vec<Handed>, Error> {
    handed_of_all(conn, account, &[(table, ids)])
}

/// [`handed_of`] for rows of several tables together: a prompt that carried several of them is one entry,
/// since it writes all its rows with one time.
pub fn handed_of_all(
    conn: &Connection,
    account: i64,
    all: &[(&str, &[i64])],
) -> Result<Vec<Handed>, Error> {
    let mut groups = Groups::new();
    for (table, ids) in all {
        add_handed(conn, account, table, ids, &mut groups)?;
    }
    Ok(groups.into_values().collect())
}

type Groups = std::collections::BTreeMap<(Timestamp, String, Option<String>, bool), Handed>;

fn add_handed(
    conn: &Connection,
    account: i64,
    table: &str,
    ids: &[i64],
    groups: &mut Groups,
) -> Result<(), Error> {
    let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    // `utterance` and `about_you` ids are reused after a delete (no AUTOINCREMENT), so a delete
    // marks the handovers of its rows (`rows_gone`), and those are left out. One not marked is of the
    // row that has the id now, whatever its time: a writer may have taken its time before the row was
    // recorded (kureha#451). One written before there was the mark (null) is certain only when it was
    // written at or after the row could first be handed, which for an "about you" row is its
    // confirmation. The rows must still be there: call this before deleting them.
    // The instants are compared parsed, not as text (a fractional second sorts wrongly as text).
    let born = match table {
        "utterance" => "(SELECT at FROM utterance WHERE id = h.source_id)",
        "about_you" => {
            "(SELECT coalesce(confirmed_at, proposed_at) FROM about_you
              WHERE id = h.source_id AND account = h.account)"
        }
        _ => "NULL",
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT h.at, h.provider, h.model, {born}, h.row_state IS NULL FROM handover h
         WHERE h.account = ?1 AND h.source_table = ?2 AND h.source_id IN ({list})
           AND h.row_state IS NOT 1"
    ))?;
    let rows = stmt.query_map(params![account, table], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, bool>(4)?,
        ))
    })?;
    for row in rows {
        let (at, provider, model, born, unmarked) = row?;
        let instant: Timestamp = at
            .parse()
            .map_err(|e: jiff::Error| Error::Command(format!("stored time {at:?}: {e}")))?;
        // A row's time that does not read settles nothing.
        let uncertain =
            unmarked && born.is_some_and(|b| b.parse::<Timestamp>().map_or(true, |b| instant < b));
        groups
            .entry((instant, provider.clone(), model.clone(), uncertain))
            .or_insert(Handed {
                at,
                provider,
                model,
                rows: 0,
                uncertain,
            })
            .rows += 1;
    }
    Ok(())
}

/// The lines that say which provider was handed the rows, and when, and that kureha cannot take
/// it back; with none, that nothing was handed.
pub fn handed_words(handed: &[Handed]) -> String {
    if handed.is_empty() {
        return "この内容は、モデル提供元には渡していません。".to_string();
    }
    handed_parts(
        handed,
        "次のモデル提供元には、すでに渡してあります。渡した分は kureha からは削除できません：",
        "次の記録は、この内容を渡したときのものか、前に削除した別の内容のものか、確かめられません。渡していた場合、渡した分は kureha からは削除できません：",
    )
}

/// The lines of the certain handovers under `certain`, and those of the others under `unsure`; a head
/// with no line under it is left out.
pub(super) fn handed_parts(handed: &[Handed], certain: &str, unsure: &str) -> String {
    let (others, sure): (Vec<Handed>, Vec<Handed>) =
        handed.iter().cloned().partition(|h| h.uncertain);
    let mut text = String::new();
    for (head, part) in [(certain, sure), (unsure, others)] {
        if !part.is_empty() {
            text.push_str(&format!("{head}\n{}", handed_lines(&part)));
        }
    }
    text
}

/// One line per handover: provider, model, time, how many rows.
pub fn handed_lines(handed: &[Handed]) -> String {
    let mut text = String::new();
    for h in handed {
        let model = h
            .model
            .as_deref()
            .map(|m| format!("（{m}）"))
            .unwrap_or_default();
        text.push_str(&format!(
            "- {}{model}、{}、{} 件\n",
            h.provider, h.at, h.rows
        ));
    }
    text
}

/// One line per decision: its number, whether it was confirmed, its title.
fn decision_lines<'a>(named: impl Iterator<Item = &'a Named>) -> String {
    named
        .map(|d| {
            let state = if d.confirmed {
                "確認済み"
            } else {
                "未確認"
            };
            format!("- 決めごと {}（{state}）：{}\n", d.id, d.title)
        })
        .collect()
}

/// Where the words of a forgotten decision may still be.
const DECISION_LEFT: &str = "決めごとの文は、次のところに残っていることがあります：これまでに取ったバックアップ、モデル提供元に渡した会話、Discord にあるあなたのメッセージ、kureha の答えの DM（kureha からは消せません）、頼んだお知らせの文、kureha が書き換えられない決めごとのカード。ほかのカードの文は、kureha が動いているときに消します。Discord が受け付けないあいだは、残ります。\n";

/// What `forget --before` says of the decisions that went (kureha#355), and of what went with them;
/// nothing when none did.
pub fn decision_words(gone: &[Named], kept: &[Named], replaced: &[i64], answers: usize) -> String {
    if gone.is_empty() {
        return String::new();
    }
    let mut text = String::new();
    let (through, made): (Vec<&Named>, Vec<&Named>) = gone.iter().partition(|d| d.through);
    for (which, named) in [
        ("消した会話から作った決めごと", made),
        ("その内容が入っているかもしれない決めごと", through),
    ] {
        if !named.is_empty() {
            text.push_str(&format!(
                "{which} {}件も消しました：\n{}",
                named.len(),
                decision_lines(named.into_iter())
            ));
        }
    }
    text.push_str(&along_words("消した", answers, kept));
    text.push_str(&replaced_words(replaced));
    text.push_str(DECISION_LEFT);
    text
}

/// What becomes of the decisions that a forgotten one had replaced (kureha#455).
fn replaced_words(replaced: &[i64]) -> String {
    if replaced.is_empty() {
        return String::new();
    }
    let ids: Vec<String> = replaced.iter().map(i64::to_string).collect();
    format!(
        "決めごと {} は、置き換え済みのままです。また使うときは、もう一度「決めた：」で書いてください。\n",
        ids.join("、")
    )
}

/// The answers that went with forgotten decisions, and the decisions that were kept.
fn along_words(which: &str, answers: usize, kept: &[Named]) -> String {
    let mut text = String::new();
    if answers > 0 {
        text.push_str(&format!(
            "{which}決めごとを見て書いた、または見たかもしれない kureha の答え {answers}件も、記録から消しました。\n"
        ));
    }
    if !kept.is_empty() {
        let ids: Vec<String> = kept.iter().map(|d| d.id.to_string()).collect();
        text.push_str(&format!(
            "残した決めごとには、消した決めごとの内容が入っていることがあります：{}\n",
            ids.join("、")
        ));
    }
    text
}

/// Which forget asks what becomes of the confirmed decisions that would go too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asking {
    Before(Timestamp),
    Decision(i64),
}

/// Which decision has the number now, for the person to know it by (kureha#482).
fn shown_words(d: &Shown) -> String {
    let what: String = d.what.lines().map(|l| format!("  > {l}\n")).collect();
    format!(
        "決めごと {} は、いまの記録では次のものです：\n- 決めごと {}（{}）：{}\n  決めたこと：\n{what}  決めた日 {}、{}、もと {}\n古い記録に戻したあとは、前に見た番号が別の決めごとのものになっていることがあります。消したいものかどうか、題と決めたことを確かめてください。\n",
        d.id, d.id, d.state, d.title, d.day, d.until, d.source
    )
}

/// What a forget says when it deleted nothing: which decision it is for, when it is for one, the other
/// decisions that would go too, and what to type to go on. `again`: the command named a code, which is
/// not theirs.
pub fn decisions_ask_words(reached: &Reached, asking: Asking, again: bool) -> String {
    let mut text = String::new();
    if again {
        text.push_str("前に見せたときと、消える決めごとが変わっています。\n");
    }
    // Its command, what it is for, and whose words the answers and the later decisions may hold.
    let (command, itself, whose) = match asking {
        Asking::Before(before) => {
            text.push_str("まだ何も消していません。会話も、そのままです。\n");
            (
                format!("kureha forget --before {before}"),
                "会話".to_string(),
                "消える決めごと".to_string(),
            )
        }
        Asking::Decision(id) => {
            text.push_str("まだ何も消していません。\n");
            let itself = format!("決めごと {id} ");
            (
                format!("kureha forget --decision {id}"),
                itself.clone(),
                itself,
            )
        }
    };
    if let Some(asked) = &reached.asked {
        text.push_str(&shown_words(asked));
    }
    if reached.code.is_empty() {
        text.push_str(&format!(
            "いまは、一緒に消える確認済みの決めごとはありません。{itself}を消すときは、次のように打ってください：\n  {command}\n"
        ));
        return text;
    }
    let mut made = Vec::new();
    if matches!(asking, Asking::Before(_)) {
        made.extend(reached.all.iter().filter(|d| d.confirmed && !d.through));
    }
    if !made.is_empty() {
        text.push_str("この会話を消すと、そこから残した確認済みの決めごとも消えます：\n");
        text.push_str(&decision_lines(made.into_iter()));
    }
    let keepable = reached.keepable().count();
    if keepable > 0 {
        text.push_str(&format!(
            "{whose}を見て書いた kureha の答えも消します。そのあとの会話から残した、確認済みの決めごとが {keepable}件あります：\n{}{whose}の内容が、この中に入っているかもしれません。\n",
            decision_lines(reached.keepable())
        ));
    }
    let asked = |d: &&Named| asking == Asking::Decision(d.id);
    let named: Vec<&Named> = reached
        .all
        .iter()
        .filter(|d| !d.confirmed && !asked(d))
        .collect();
    let drafts = named.len();
    if drafts > 0 {
        text.push_str(&format!(
            "ほかに、まだ確認していない決めごとの下書き {drafts}件も消えます"
        ));
        match asking {
            Asking::Before(_) => text.push_str("。\n"),
            Asking::Decision(_) => {
                text.push_str(&format!("：\n{}", decision_lines(named.into_iter())));
            }
        }
    }
    let code = &reached.code;
    let (go, word) = match asking {
        Asking::Before(_) => (
            "決めごとも一緒に消してよければ、次のように打ってください",
            "--and-those",
        ),
        Asking::Decision(_) if keepable == 0 => (
            "この決めごとを消すときは、次のように打ってください",
            "--this",
        ),
        Asking::Decision(_) => (
            "これらも一緒に消すときは、次のように打ってください",
            "--and-those",
        ),
    };
    text.push_str(&format!("{go}：\n  {command} {word} {code}\n"));
    if keepable > 0 {
        let rest = match (asking, drafts > 0) {
            (Asking::Before(_), _) => {
                "あとの会話から残したものだけを残して、ほかを消すときは".into()
            }
            (_, true) => format!("これらを残して、{itself}と、下書きと、答えだけを消すときは"),
            (_, false) => format!("これらを残して、{itself}と答えだけを消すときは"),
        };
        text.push_str(&format!(
            "{rest}、次のように打ってください：\n  {command} --keep-those {code}\n"
        ));
    }
    if matches!(asking, Asking::Decision(_)) {
        text.push_str(&format!(
            "違うときは、何も打たなくてかまいません。{NUMBERS}\n"
        ));
    }
    text
}

/// Where the person sees which number each decision has now.
const NUMBERS: &str = "いまの番号は `kureha decisions` で見られます。";

/// Behind the calls of forgotten decisions: one counts too that was handed only a later answer or
/// decision, which may hold their words.
pub const MAY_HOLD: &str = "決めごとの内容が入っていたかもしれない分も、数に入っています。\n";

/// Which provider was handed forgotten decisions or answers, from which day to which, and how often; one
/// line for each provider and model. Nothing when the record knows of no such call.
fn calls_words(handed: &[Handed], zone: &TimeZone) -> Result<String, Error> {
    if handed.is_empty() {
        return Ok(String::new());
    }
    // One call is one time, provider and model; one certain row of it makes the call certain.
    let mut each: std::collections::BTreeMap<_, bool> = Default::default();
    for h in handed {
        let at = crate::store::parse_time(&h.at)?;
        *each
            .entry((at, h.provider.as_str(), h.model.as_deref()))
            .or_insert(true) &= h.uncertain;
    }
    let mut calls: std::collections::BTreeMap<_, (Date, Date, usize)> = Default::default();
    for ((at, provider, model), uncertain) in each {
        let day = zone.to_datetime(at).date();
        let (from, to, count) = calls
            .entry((uncertain, provider, model))
            .or_insert((day, day, 0));
        *from = day.min(*from);
        *to = day.max(*to);
        *count += 1;
    }
    let mut text = String::new();
    for (unsure, head) in [
        (
            false,
            "この決めごとと答えは、次のモデル提供元に渡しました。渡した分は kureha からは削除できません（渡す直前に止まった分も、数に入っていることがあります）：",
        ),
        (
            true,
            "次の記録は、この決めごとと答えを渡したときのものか、前に削除した別の内容のものか、確かめられません。渡していた場合、渡した分は kureha からは削除できません：",
        ),
    ] {
        let mut part = calls.iter().filter(|(key, _)| key.0 == unsure).peekable();
        if part.peek().is_some() {
            text.push_str(&format!("{head}\n"));
        }
        for (&(_, provider, model), &(from, to, count)) in part {
            let model = model.map(|m| format!("（{m}）")).unwrap_or_default();
            text.push_str(&format!(
                "- {provider}{model}、{from} から {to} まで、{count}回\n"
            ));
        }
    }
    text.push_str(MAY_HOLD);
    Ok(text)
}

/// `kureha forget --decision <id>`: forgets one decision, and what may hold its words, and prints the
/// answer. It always asks first: it shows which decision has the number, and goes on only with the code
/// that it gives (kureha#482).
pub fn run_decision(db: &Path, id: &str, others: Others, zone: &TimeZone) -> Result<(), Error> {
    // Not `Error::Command`, whose words say that makiba failed.
    let refused = |words: String| Error::Io(std::io::Error::other(words));
    let number: i64 = id.parse().map_err(|_| {
        refused(format!(
            "--decision {id:?}：番号ではありません。何も消していません。"
        ))
    })?;
    let conn = crate::store::open(db)?;
    let gone = match super::decision::forget_one(&conn, number, others, zone, Timestamp::now())? {
        One::Done(gone) => gone,
        One::NotThere => {
            println!(
                "決めごと {number} の文は、記録にありません。何も消していません。\n古い記録に戻したあとは、前に見た番号の決めごとが、いまの記録にないことがあります。{NUMBERS}"
            );
            return Ok(());
        }
        One::Asks(reached) => {
            let again = others != Others::Unsaid;
            print!(
                "{}",
                decisions_ask_words(&reached, Asking::Decision(number), again)
            );
            return Err(refused("まだ何も消していません。".into()));
        }
    };
    print!(
        "決めごとを消しました：\n{}{}{}{}もとになった会話は消していません。消すときは `kureha forget --before <時刻>` を使ってください。\n{DECISION_LEFT}",
        decision_lines(gone.decisions.iter()),
        along_words("この", gone.answers, &gone.kept),
        replaced_words(&gone.replaced),
        calls_words(&gone.handed, zone)?,
    );
    Ok(())
}

/// What `forget --before` says when the requests' texts could not be emptied, after the rest was done.
pub const REQUESTS_FAILED: &str = "頼みごとの文は、消せませんでした。上に書いた分は削除してあります。もう一度このコマンドを実行してください。";

/// What `forget --before` says of the requests (kureha#374), a line each; nothing when there was none
/// to say anything of.
pub fn request_words(e: &super::request::Erased) -> String {
    let mut text = String::new();
    if e.emptied > 0 {
        text.push_str(&format!("頼みごと {}件の文も消しました。", e.emptied));
        if e.ended > 0 {
            text.push_str(&format!(
                "このうち {}件は、まだ渡していなかったので、やめたことにしました。もう渡せません。",
                e.ended
            ));
        }
        text.push('\n');
    }
    if !e.handed.is_empty() {
        text.push_str("文を消した頼みごとのうち、次のものは、もう渡してあるか、届いたか分からないものです。届いた文は、kureha からは消すことも、取り消すこともできません：\n");
    }
    for h in &e.handed {
        let what = match h.held {
            true => "が預かりました",
            false => "に届いたか分かりません",
        };
        text.push_str(&format!(
            "- 頼みごと {}：{} {what}（{}）\n",
            h.id, h.receiver, h.at
        ));
    }
    if e.handed_before > 0 {
        text.push_str(&format!(
            "前に文を消した頼みごと {}件も、もう渡してあるか、届いたか分からないものです。届いた文は、kureha からは消すことも、取り消すこともできません。\n",
            e.handed_before
        ));
    }
    if !e.calling.is_empty() {
        let ids: Vec<String> = e.calling.iter().map(i64::to_string).collect();
        text.push_str(&format!(
            "頼みごと {} は、いま渡しているところなので、文を消していません。1分ほどおいて、もう一度このコマンドを実行してください。kureha が止まっているときは、動かしてから実行してください。\n",
            ids.join("、")
        ));
    }
    if e.answered > 0 {
        text.push_str("渡し先からの返事をお知らせした DM は残ります。その理由の文に、頼みごとの内容が書かれていることがあります。\n");
    }
    // Also when all of it was emptied before: the expiry says nothing to the person.
    if e.emptied > 0 || e.emptied_before > 0 {
        text.push_str("頼みごとの文は、次のところに残っていることがあります：これまでに取ったバックアップ、Discord にあるあなたのメッセージ、「届いたか分かりません」とお知らせした DM（文のはじめの部分）、kureha が書き換えられない頼みごとのカード（送ったときに Discord の返事が途切れたもの）。ほかのカードの文は、kureha が動いているときに消します。Discord が受け付けないあいだは、残ります。\n");
    }
    text
}

/// The answer to a forget that did nothing, for the person.
pub fn refused_words(r: &Refused) -> String {
    match r {
        Refused::NotFound => "その記録は見つかりませんでした。何も削除していません。".to_string(),
        Refused::Held { name, mails } => held_words(name, mails),
        Refused::Store(_) => {
            "削除の途中で失敗したため、何も削除していません。もう一度お試しください。".to_string()
        }
    }
}

/// The mails that have one file name, each with the command that deletes it.
fn held_words(name: &str, mails: &[Holder]) -> String {
    let which = match mails.len() {
        1 => "削除するには、次のコマンドを打ってください",
        _ => "削除するメールのコマンドを打ってください",
    };
    let mut text = format!(
        "このファイル名のメールは {} 通あります。まだ何も削除していません。{which}：\n",
        mails.len()
    );
    for h in mails {
        let folder = h.folder.as_deref().unwrap_or("記録なし");
        let date = match &h.date {
            Some(d) => d.clone(),
            None => format!("記録なし（{} に読み込み）", h.read_at),
        };
        let exact = if h.source_ref == name { " --exact" } else { "" };
        let quoted = h.source_ref.replace('\'', r"'\''");
        text.push_str(&format!(
            "- 「{}」フォルダ：{folder}、日付：{date}\n    kureha forget --source mail --ref '{quoted}'{exact}\n",
            h.source_ref
        ));
    }
    text
}

/// `kureha forget --source <source> --ref <ref> [--exact]`: forgets the row and prints the
/// answer.
pub fn run(db: &Path, source: &str, source_ref: &str, exact: bool) -> Result<(), Error> {
    let mut conn = crate::store::open(db)?;
    let forgetting = if exact { forget_exact } else { forget };
    match forgetting(&mut conn, ACCOUNT, source, source_ref, Timestamp::now()) {
        Ok(f) => println!("{}", words(&f)),
        Err(r) => {
            println!("{}", refused_words(&r));
            match r {
                Refused::Store(e) => return Err(e),
                Refused::Held { .. } => {
                    return Err(Error::Command("nothing was forgotten yet".into()));
                }
                Refused::NotFound => {}
            }
        }
    }
    Ok(())
}
