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
//!
//! A folder that another program fills reads well when that program stops, so a silence is told
//! too (kureha#233, [`silence_due`]): no new message read in for a set time. Its marks, written by
//! [`silence_told`], name when the silence began.

use crate::Error;
use jiff::Timestamp;
use jiff::tz::TimeZone;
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

/// Writes down where `connector` stands and no time, so that it never counts as stale.
pub(super) fn set_position(
    conn: &Connection,
    account: i64,
    connector: &str,
    position: &str,
) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO connector_read (account, connector, position) VALUES (?1, ?2, ?3)
         ON CONFLICT (account, connector) DO UPDATE SET position = excluded.position",
        params![account, connector, position],
    )?;
    Ok(())
}

/// Writes down that `connector` was read, with no time, so that it never counts as stale: only that
/// it was ever read (kureha#360). A row that is there stays as it is, and nothing is written then.
pub(crate) fn mark_read(conn: &Connection, account: i64, connector: &str) -> Result<(), Error> {
    if read_back(conn, account, connector)?.is_none() {
        conn.execute(
            "INSERT OR IGNORE INTO connector_read (account, connector) VALUES (?1, ?2)",
            params![account, connector],
        )?;
    }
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

/// The stored position of `connector`; empty when there is none.
pub fn position(conn: &Connection, account: i64, connector: &str) -> Result<String, Error> {
    let read = read_back(conn, account, connector)?;
    Ok(read.and_then(|r| r.position).unwrap_or_default())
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

/// The event of a read that brought in a message the record did not hold (kureha#233), written by
/// `mail::read_all`; ref `mail`, no detail. The rows alone do not say it: they can be forgotten.
pub const ARRIVED: &str = "mail_arrived";
/// The told marks of a silent spell and of its end; ref `mail`, detail: when the spell began.
const SILENT_TOLD: &str = "mail_silent_told";
const BACK_TOLD: &str = "mail_back_told";

/// How long no new mail may arrive before the person is told, unless the setting says otherwise
/// (`KUREHA_MAIL_SILENT_HOURS`).
pub const DEFAULT_SILENT_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);

/// A DM about mail that stopped arriving, or arrives again. `since` is when a new message was last
/// read in before the silence; with none ever, when mail was first read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Silence {
    Silent { since: Timestamp },
    Back { since: Timestamp },
}

impl Silence {
    /// The fixed text, in the person's language, the time in `zone`.
    pub fn words(&self, zone: &TimeZone) -> String {
        match self {
            Silence::Silent { since } => format!(
                "{} から、新しいメールがメールフォルダに届いていません。メールを取ってくるプログラムを確認してください。",
                zone.to_datetime(*since).strftime("%-m月%-d日 %H:%M")
            ),
            Silence::Back { .. } => "メールフォルダに新しいメールがまた届きました。".to_string(),
        }
    }
}

/// When a new message was last read in, over all folders together; else when mail was first
/// read. `None` before any good read.
fn last_arrival(conn: &Connection, account: i64) -> Result<Option<Timestamp>, Error> {
    // A row's first version alone: a changed file is not a new message. The rows count too, for a
    // record written before `ARRIVED` was.
    let mut stmt = conn.prepare(
        "SELECT at FROM (SELECT at FROM event WHERE kind = ?1 ORDER BY id DESC LIMIT 1)
         UNION ALL
         SELECT at FROM (SELECT at FROM event WHERE kind = ?2 ORDER BY id LIMIT 1)
         UNION ALL
         SELECT max(first) FROM (
             SELECT min(observed_at) AS first FROM source_observation
             WHERE account = ?3 AND source = ?4 GROUP BY source_ref)",
    )?;
    let mut rows = stmt.query(params![
        ARRIVED,
        crate::bot::mail::FIRST_READ,
        account,
        crate::bot::mail::SOURCE
    ])?;
    let mut last = None;
    while let Some(row) = rows.next()? {
        if let Some(at) = row.get::<_, Option<String>>(0)? {
            last = last.max(Some(parse(&at)?));
        }
    }
    Ok(last)
}

/// When the silent spell of the latest warning Discord took began.
fn silent_told(conn: &Connection, account: i64) -> Result<Option<Timestamp>, Error> {
    let detail = conn
        .query_row(
            "SELECT detail FROM event WHERE kind = ?1 AND account = ?2 ORDER BY id DESC LIMIT 1",
            params![SILENT_TOLD, account],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    detail.map(|d| parse(&d)).transpose()
}

fn back_told(conn: &Connection, account: i64, since: Timestamp) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM event WHERE kind = ?1 AND detail = ?2 AND account = ?3)",
        params![BACK_TOLD, since.to_string(), account],
        |r| r.get(0),
    )?)
}

/// The DM due about arriving mail: a warning once nothing new arrived for `limit` and this spell
/// was not told; else, where the latest told spell ended, its end. A spell that begins before
/// that end was told takes its place.
pub fn silence_due(
    conn: &Connection,
    account: i64,
    limit: Duration,
    now: Timestamp,
) -> Result<Option<Silence>, Error> {
    let Some(last) = last_arrival(conn, account)? else {
        return Ok(None);
    };
    let told = silent_told(conn, account)?;
    if told == Some(last) {
        return Ok(None);
    }
    let age = now.duration_since(last);
    if !age.is_negative() && age.unsigned_abs() >= limit {
        return Ok(Some(Silence::Silent { since: last }));
    }
    match told {
        Some(since) if !back_told(conn, account, since)? => Ok(Some(Silence::Back { since })),
        _ => Ok(None),
    }
}

/// Whether a queued `dm` is still to be sent: it is the one [`silence_due`] gives at `now`, so
/// an end that waits for its retry is withheld once the next silence has passed the limit.
pub fn silence_still_due(
    conn: &Connection,
    account: i64,
    limit: Duration,
    now: Timestamp,
    dm: Silence,
) -> Result<bool, Error> {
    Ok(silence_due(conn, account, limit, now)? == Some(dm))
}

/// Discord took `dm`: the one write of its told mark.
pub fn silence_told(
    conn: &Connection,
    account: i64,
    dm: Silence,
    now: Timestamp,
) -> Result<(), Error> {
    let (kind, since) = match dm {
        Silence::Silent { since } => (SILENT_TOLD, since),
        Silence::Back { since } => (BACK_TOLD, since),
    };
    conn.execute(
        "INSERT INTO event (at, kind, \"ref\", detail, account) VALUES (?1, ?2, 'mail', ?3, ?4)",
        params![now.to_string(), kind, since.to_string(), account],
    )?;
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store;
    use jiff::SignedDuration;

    /// The end of a silent spell that still waits to be sent is withheld once the next silence has
    /// passed the limit: "mail arrives again" would be false.
    #[test]
    fn a_waiting_end_of_a_silence_is_not_sent_in_the_next_silence() -> Result<(), Error> {
        let conn = store::open(std::path::Path::new(":memory:"))?;
        let t0: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
        let after = |hours| t0 + SignedDuration::from_hours(hours);
        let limit = DEFAULT_SILENT_LIMIT;
        store::append(&conn, t0, ARRIVED, "mail", "")?;
        silence_told(&conn, 1, Silence::Silent { since: t0 }, after(25))?;
        store::append(&conn, after(30), ARRIVED, "mail", "")?;
        let back = Silence::Back { since: t0 };
        assert_eq!(silence_due(&conn, 1, limit, after(31))?, Some(back));
        assert!(silence_still_due(&conn, 1, limit, after(31), back)?);
        assert!(!silence_still_due(&conn, 1, limit, after(55), back)?);
        Ok(())
    }
}
