//! Where each connector last read up to, and when (kureha#98). Both live in the `connector_read`
//! table, so a restart reads them back: nothing already read is announced again (the connector
//! resumes from its stored position) and nothing new is skipped (a read that finds nothing new
//! keeps the old position).
//!
//! A source last read longer ago than the limit is told to the person once. Whether it was told
//! is not a column of its own: the told mark is one `connector_stale_told` event whose detail is
//! the `last_read_at` it was told for. A new read changes `last_read_at`, so the next stale spell
//! has no such event and is told again; the same spell is told only once, also across a restart.
//! The writer of the mark is [`told`], called once Discord took the DM.

use crate::Error;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use std::time::Duration;

/// The event kind of the mark that a stale spell was told; its ref is `<account>/<connector>`.
const TOLD: &str = "connector_stale_told";

/// How long a connector may go unread before the person is told, unless the setting says
/// otherwise (`KUREHA_STALE_MINUTES`).
pub const DEFAULT_LIMIT: Duration = Duration::from_secs(60 * 60);

/// What the record holds of one connector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    /// Where the connector read up to, in its own terms.
    pub position: Option<String>,
    /// When it last read.
    pub last_read_at: Option<Timestamp>,
}

/// A connector last read longer ago than the limit, and not yet told to the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stale {
    pub connector: String,
    pub last_read_at: Timestamp,
}

/// The fixed text of this module, in the person's language.
pub fn words(stale: &Stale) -> String {
    format!(
        "「{}」を最後に読めたのは {} です。しばらく読めていません。",
        stale.connector, stale.last_read_at
    )
}

fn reference(account: i64, connector: &str) -> String {
    format!("{account}/{connector}")
}

/// A read of `connector` finished at `at`. A `position` of `None` keeps the stored position (a
/// read that found nothing new); the time always moves.
pub fn record_read(
    conn: &Connection,
    account: i64,
    connector: &str,
    position: Option<&str>,
    at: Timestamp,
) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO connector_read (account, connector, position, last_read_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (account, connector) DO UPDATE SET
             position = COALESCE(excluded.position, position),
             last_read_at = excluded.last_read_at",
        params![account, connector, position, at.to_string()],
    )?;
    Ok(())
}

/// Removes the times of `connector` and of its folders (`<connector>:<folder>`) that are not in
/// `names`: what is no longer read is not stale.
pub fn keep_only(
    conn: &Connection,
    account: i64,
    connector: &str,
    names: &[&str],
) -> Result<(), Error> {
    conn.execute(
        "DELETE FROM connector_read
         WHERE account = ?1
           AND (connector = ?2 OR substr(connector, 1, length(?2) + 1) = ?2 || ':')
           AND connector NOT IN (SELECT value FROM json_each(?3))",
        params![account, connector, serde_json::json!(names).to_string()],
    )?;
    Ok(())
}

/// What the record holds of `connector`; `None` when it was never read.
pub fn read_back(conn: &Connection, account: i64, connector: &str) -> Result<Option<Read>, Error> {
    let row = conn
        .query_row(
            "SELECT position, last_read_at FROM connector_read
             WHERE account = ?1 AND connector = ?2",
            params![account, connector],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .optional()?;
    row.map(|(position, at)| {
        Ok(Read {
            position,
            last_read_at: at.map(|s| parse(&s)).transpose()?,
        })
    })
    .transpose()
}

fn parse(s: &str) -> Result<Timestamp, Error> {
    s.parse()
        .map_err(|e| Error::Config(format!("a connector_read time does not read: {s}: {e}")))
}

/// The connectors last read at least `limit` before `now` whose stale spell was not told yet.
pub fn stale(
    conn: &Connection,
    account: i64,
    limit: Duration,
    now: Timestamp,
) -> Result<Vec<Stale>, Error> {
    let mut stmt = conn.prepare(
        "SELECT connector, last_read_at FROM connector_read
         WHERE account = ?1 AND last_read_at IS NOT NULL ORDER BY connector",
    )?;
    let rows = stmt
        .query_map([account], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = Vec::new();
    for (connector, at) in rows {
        let last_read_at = parse(&at)?;
        let age = now.duration_since(last_read_at);
        if age.is_negative() || age.unsigned_abs() < limit {
            continue;
        }
        let found = Stale {
            connector,
            last_read_at,
        };
        if !is_told(conn, account, &found)? {
            out.push(found);
        }
    }
    Ok(out)
}

/// Whether `stale` is still to be told: not told yet, and the connector was not read since (a
/// read since ends the spell, and its warning would be false).
pub fn still_due(conn: &Connection, account: i64, stale: &Stale) -> Result<bool, Error> {
    let current = read_back(conn, account, &stale.connector)?.and_then(|r| r.last_read_at);
    Ok(current == Some(stale.last_read_at) && !is_told(conn, account, stale)?)
}

/// Whether the stale spell `stale` (the `last_read_at` it was found for) was told already.
pub fn is_told(conn: &Connection, account: i64, stale: &Stale) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM event WHERE kind = ?1 AND \"ref\" = ?2 AND detail = ?3 AND account = ?4)",
        params![
            TOLD,
            reference(account, &stale.connector),
            stale.last_read_at.to_string(),
            account
        ],
        |r| r.get(0),
    )?)
}

/// The person was told that `stale` is stale: the one write of the told mark.
pub fn told(conn: &Connection, account: i64, stale: &Stale, now: Timestamp) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO event (at, kind, \"ref\", detail, account) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            now.to_string(),
            TOLD,
            reference(account, &stale.connector),
            stale.last_read_at.to_string(),
            account
        ],
    )?;
    Ok(())
}
