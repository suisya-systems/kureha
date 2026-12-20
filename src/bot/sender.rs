//! The sender (kureha#97): where a send that passed the gate goes. There is one implementation,
//! [`DryRunSender`], which writes the send to the `send` table with its number and sends nothing:
//! no mail, no post to an outside service. The only message that leaves kureha for the world is
//! the Discord DM to the person (`discord.rs`); `tests/sender.rs` scans the crate for any other
//! way out.
//!
//! The texts shown to the person are this module's own, in the person's language (Japanese).

use crate::error::Error;
use jiff::Timestamp;
use rusqlite::{Connection, params};

/// What the result column of a send holds when the dry-run sender wrote it.
pub const DRY_RUN_RESULT: &str = "dry-run";

const NONE: &str = "記録された送信はまだありません(実際には何も送っていません)。";
const HEADING: &str = "記録された送信(実際には送っていません):";
const ENTRY: &str = "#{number} {at} {connector}/{operation} 宛先 {recipients}\n    {body}";

/// A send that passed the gate, as the sender receives it: the approval it carries is the one
/// the gate checked it against, and `kind` is the gate's own, never the AI's.
#[derive(Clone, Debug)]
pub struct Outgoing {
    pub account: i64,
    pub approval_id: i64,
    pub kind: String,
    pub connector: String,
    pub operation: String,
    pub at: Timestamp,
}

/// Where a send goes. It returns the send's number.
pub trait Sender {
    fn send(&self, conn: &Connection, out: &Outgoing) -> Result<i64, Error>;

    /// Takes the send the gate numbered `number` and wrote `unknown` (kureha#105), and writes
    /// it `sent` once it went. An error leaves it `unknown`: the gate never hands it over again.
    fn deliver(&self, conn: &Connection, number: i64, out: &Outgoing) -> Result<(), Error>;
}

/// The one sender: it writes the send to the record as sent, with the result `dry-run`.
pub struct DryRunSender;

impl Sender for DryRunSender {
    fn send(&self, conn: &Connection, out: &Outgoing) -> Result<i64, Error> {
        let at = out.at.to_string();
        let tx = conn.unchecked_transaction()?;
        let approved: i64 = tx.query_row(
            "SELECT count(*) FROM approval WHERE id = ?1 AND account = ?2 AND revoked_at IS NULL",
            params![out.approval_id, out.account],
            |r| r.get(0),
        )?;
        if approved == 0 {
            return Err(Error::Config(format!(
                "send refused: approval {} is not a live approval of account {}",
                out.approval_id, out.account
            )));
        }
        tx.execute(
            "INSERT INTO send (account, approval_id, kind, connector, operation, state,
                               queued_at, send_after, done_at, result)
             VALUES (?1, ?2, ?3, ?4, ?5, 'sent', ?6, ?6, ?6, ?7)",
            params![
                out.account,
                out.approval_id,
                out.kind,
                out.connector,
                out.operation,
                at,
                DRY_RUN_RESULT
            ],
        )?;
        let number = tx.last_insert_rowid();
        tx.commit()?;
        Ok(number)
    }

    fn deliver(&self, conn: &Connection, number: i64, out: &Outgoing) -> Result<(), Error> {
        let n = conn.execute(
            "UPDATE send SET state = 'sent', done_at = ?4, result = ?5
             WHERE number = ?1 AND account = ?2 AND approval_id = ?3 AND state = 'unknown'",
            params![
                number,
                out.account,
                out.approval_id,
                out.at.to_string(),
                DRY_RUN_RESULT
            ],
        )?;
        if n != 1 {
            return Err(Error::Config(format!(
                "send {number} is not one the gate handed over"
            )));
        }
        Ok(())
    }
}

/// One entry of the list: the holes of [`ENTRY`] filled in one pass, so that a `{...}` inside a
/// value (a recipient such as `"{body}"@example.com`) stays as written.
fn entry(number: i64, at: &str, connector: &str, operation: &str, to: &str, body: &str) -> String {
    let mut out = String::new();
    let mut rest = ENTRY;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let j = rest[i..].find('}').map_or(rest.len(), |j| i + j + 1);
        match &rest[i..j] {
            "{number}" => out.push_str(&number.to_string()),
            "{at}" => out.push_str(at),
            "{connector}" => out.push_str(connector),
            "{operation}" => out.push_str(operation),
            "{recipients}" => out.push_str(to),
            "{body}" => out.push_str(body),
            other => out.push_str(other),
        }
        rest = &rest[j..];
    }
    out.push_str(rest);
    out
}

/// What the dry-run sender wrote, oldest first, for the person (`kureha sends`).
pub fn list_sends(conn: &Connection) -> Result<String, Error> {
    let mut stmt = conn.prepare(
        "SELECT s.number, s.done_at, s.connector, s.operation, a.recipients, a.body
         FROM send s JOIN approval a ON a.id = s.approval_id
         WHERE s.result = ?1 ORDER BY s.number",
    )?;
    let rows = stmt
        .query_map(params![DRY_RUN_RESULT], |r| {
            Ok(entry(
                r.get(0)?,
                &r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                &r.get::<_, String>(2)?,
                &r.get::<_, String>(3)?,
                &r.get::<_, String>(4)?,
                &r.get::<_, String>(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if rows.is_empty() {
        return Ok(format!("{NONE}\n"));
    }
    Ok(format!("{HEADING}\n{}\n", rows.join("\n")))
}

/// Prints the list for the person (`kureha sends`).
pub fn print_sends(db: &std::path::Path) -> Result<(), Error> {
    let conn = crate::store::open(db)?;
    let text = list_sends(&conn)?;
    std::io::Write::write_all(&mut std::io::stdout().lock(), text.as_bytes())?;
    Ok(())
}
