//! The track record of each kind of send (kureha#106): the amount the person edited a draft by
//! is that kind's record, and `kureha week` prints it.
//!
//! A `track_record` row is written by [`record`], which the approval act ([`super::approval`])
//! calls inside its own transaction, and by nothing else: no model output, executor answer or
//! proposal reaches it, and the row is rolled back with the approval if it cannot be written.
//! The kind is computed from the approved content alone (`kind_of`), never read from a draft's
//! own field. The edit amount is the number of characters that must be inserted, deleted or
//! replaced to turn the draft's body into the approved one (0 for an approval as it is). Under
//! "show only" the person's edits are normal and demote nothing; this module only counts them.
//!
//! What the week prints is counts and amounts per kind: no mail text, subject, address or name.
//! The kind's key names the connector, the operation, the account number and the content class
//! only.

use super::kind::{Connector, Operation, SendContent, kind_of};
use crate::Error;
use crate::week::Week;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The one account there is (`account` table).
const ACCOUNT: i64 = 1;

/// The step of the ladder a kind with no `kind_stage` row is on.
const SHOW_ONLY: &str = "show_only";

/// The most cells of the edit-distance table filled; a larger difference counts as a full
/// rewrite of the differing middle.
const CELLS_MAX: usize = 25_000_000;

// The week's texts, in the person's conversation language (Japanese).
const HEAD: &str = "今週の承認（種類ごと。前の週にお見せした下書きの承認も含みます）";

/// The number of single-character insertions, deletions and replacements that turn `from` into
/// `to`. The common start and end are set aside first; where what is left is too large to
/// compare, it counts as the longer of the two middles.
pub fn edit_amount(from: &str, to: &str) -> i64 {
    let a: Vec<char> = from.chars().collect();
    let b: Vec<char> = to.chars().collect();
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[start..]
        .iter()
        .rev()
        .zip(b[start..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (a, b) = (&a[start..a.len() - end], &b[start..b.len() - end]);
    if a.is_empty() || b.is_empty() {
        return a.len().max(b.len()) as i64;
    }
    if a.len().saturating_mul(b.len()) > CELLS_MAX {
        return a.len().max(b.len()) as i64;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, x) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(x != y);
            cur[j + 1] = sub.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()] as i64
}

/// Writes the track row of an approval act: `approved` is the body the person approved, `draft`
/// the draft's own. Called by the approval act inside its transaction, and nowhere else.
pub(super) fn record(
    conn: &Connection,
    draft_id: i64,
    draft: &str,
    approved: &str,
    recipients: &str,
    by: &str,
    now: Timestamp,
) -> Result<(), Error> {
    let to: Vec<String> = serde_json::from_str(recipients)
        .map_err(|e| Error::Command(format!("a draft's recipients are not a list: {e}")))?;
    let to: Vec<&str> = to.iter().map(String::as_str).collect();
    // The addresses of the thread, from the record of the mail the matter names.
    let party: Vec<String> = conn
        .prepare(
            "SELECT DISTINCT json_extract(t.detail, '$.from')
             FROM draft d
             JOIN matter m ON m.id = d.matter_id AND m.account = d.account
             JOIN source_observation s ON s.id = m.source_observation_id AND s.account = d.account
             JOIN source_observation t ON t.account = s.account AND t.source = s.source
                  AND json_extract(t.detail, '$.thread') = json_extract(s.detail, '$.thread')
             WHERE d.id = ?1 AND d.account = ?2 AND json_extract(t.detail, '$.from') IS NOT NULL",
        )?
        .query_map(params![draft_id, ACCOUNT], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let party: Vec<&str> = party.iter().map(String::as_str).collect();
    let account = ACCOUNT.to_string();
    let kind = kind_of(&SendContent {
        connector: Connector::Mail,
        operation: Operation::Reply,
        account: &account,
        recipients: &to,
        thread_party: &party,
        body: approved,
        attachments: 0,
    })
    .key();
    // The step the sample was shown at: "show only" under the ladder's hold and while an absence
    // is current, so that an edit made then is only the record and a delegated kind is not
    // dropped by it.
    let stage: String = if super::ladder::shown_only(conn, now)? {
        SHOW_ONLY.to_string()
    } else {
        conn.query_row(
            "SELECT stage FROM kind_stage WHERE account = ?1 AND kind = ?2",
            params![ACCOUNT, kind],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_else(|| SHOW_ONLY.to_string())
    };
    // The line breaks a browser rewrote are not the person's edit.
    let amount = edit_amount(
        &super::approval::line_breaks(draft),
        &super::approval::line_breaks(approved),
    );
    conn.execute(
        "INSERT INTO track_record
             (account, kind, draft_id, stage, edited, edit_amount, by, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            ACCOUNT,
            kind,
            draft_id,
            stage,
            i64::from(amount > 0),
            amount,
            by,
            now.to_string()
        ],
    )?;
    super::ladder::settle(conn, &kind, now)
}

/// One kind's numbers of the week.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindWeek {
    pub kind: String,
    pub approved: usize,
    pub edited: usize,
    pub edit_amount: i64,
}

/// The track rows written in the week, per kind (by kind key).
pub fn per_kind(conn: &Connection, week: &Week) -> Result<Vec<KindWeek>, Error> {
    let rows: Vec<(String, i64, i64, String)> = conn
        .prepare(
            "SELECT kind, edited, edit_amount, at FROM track_record WHERE account = ?1 ORDER BY id",
        )?
        .query_map(params![ACCOUNT], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut by: BTreeMap<String, KindWeek> = BTreeMap::new();
    for (kind, edited, amount, at) in rows {
        let Ok(at) = at.parse::<Timestamp>() else {
            continue;
        };
        if at < week.from || at > week.until {
            continue;
        }
        let k = by.entry(kind.clone()).or_insert(KindWeek {
            kind,
            approved: 0,
            edited: 0,
            edit_amount: 0,
        });
        k.approved += 1;
        k.edited += usize::from(edited != 0);
        k.edit_amount += amount;
    }
    Ok(by.into_values().collect())
}

/// The lines `kureha week` adds: nothing when no draft was approved in the week.
pub fn render(kinds: &[KindWeek]) -> String {
    if kinds.is_empty() {
        return String::new();
    }
    let mut out = format!("{HEAD}\n");
    for k in kinds {
        out.push_str(&format!(
            "　{}\t承認{}件\tうち直して承認{}件\t直した文字数{}\n",
            super::methods::label(&k.kind),
            k.approved,
            k.edited,
            k.edit_amount
        ));
    }
    out
}

/// The same as JSON, the value of the `track` key.
pub fn to_json(kinds: &[KindWeek]) -> Value {
    Value::Array(
        kinds
            .iter()
            .map(|k| {
                json!({
                    "kind": k.kind,
                    "approved": k.approved,
                    "edited": k.edited,
                    "edit_amount": k.edit_amount,
                })
            })
            .collect(),
    )
}

/// Adds the track record to what `kureha week` printed (`text` is the JSON object when `json`).
/// With no approval in the week the output is left as it was.
pub fn append(conn: &Connection, week: &Week, json: bool, text: String) -> Result<String, Error> {
    let kinds = per_kind(conn, week)?;
    if kinds.is_empty() {
        return Ok(text);
    }
    if !json {
        return Ok(format!("{text}{}", render(&kinds)));
    }
    let mut v: Value = serde_json::from_str(&text)?;
    v["track"] = to_json(&kinds);
    Ok(format!("{}\n", serde_json::to_string_pretty(&v)?))
}

#[cfg(test)]
mod tests {
    use super::edit_amount;

    #[test]
    fn the_amount_is_the_characters_changed() {
        assert_eq!(edit_amount("abc", "abc"), 0);
        assert_eq!(edit_amount("abc", "abXc"), 1);
        assert_eq!(edit_amount("abc", "aXc"), 1);
        assert_eq!(edit_amount("abc", ""), 3);
        assert_eq!(edit_amount("", "ab"), 2);
        assert_eq!(edit_amount("kitten", "sitting"), 3);
        assert_eq!(edit_amount("ありがとう", "ありがとうございます"), 5);
    }
}
