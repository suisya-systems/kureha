//! Body expiry (kureha#103): the body of a `source_observation` row is emptied once the row is
//! older than a set age, and the row stays.
//!
//! What stays is the row's source, `source_ref`, `version` and `detail`, so its `UNIQUE` key still
//! stops the message being read in again as new, and what is awaited can still be worked out from
//! `detail`. `body_expired_at` says when the body was emptied. A matter or a draft that rested on
//! such a row says so ([`matter_basis`], [`draft_basis`]) instead of showing an empty text.
//!
//! The age is the setting [`SETTING`] (days, default [`DEFAULT_DAYS`]). It is read when the pass
//! runs, so a changed setting applies to rows already in the record. The same pass empties the text of
//! a request that has been in its state for as long (`gate/request.rs`, which does it).

use crate::Error;
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::PathBuf;
use std::time::Duration;

/// The setting for the age, in days, at which a body is emptied.
pub const SETTING: &str = "KUREHA_BODY_DAYS";
/// The days unless the setting says otherwise.
pub const DEFAULT_DAYS: i64 = 30;
/// How long the background pass waits between two runs.
const EVERY: Duration = Duration::from_secs(3600);

/// The age from [`SETTING`]. One that is not a whole number of at least 1 is a configuration
/// error naming the setting.
pub fn days() -> Result<i64, Error> {
    days_by(&|name| std::env::var_os(name))
}

/// [`days`], from the settings `var` gives.
pub(crate) fn days_by(var: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Result<i64, Error> {
    match var(SETTING).and_then(|v| v.into_string().ok()) {
        Some(v) if !v.trim().is_empty() => match v.trim().parse::<i64>() {
            Ok(d) if d >= 1 => Ok(d),
            _ => Err(Error::Config(format!(
                "設定 {SETTING} は1以上の整数にしてください: {v}"
            ))),
        },
        _ => Ok(DEFAULT_DAYS),
    }
}

/// What is from this time or before is `days` old at `now`.
fn cutoff(now: Timestamp, days: i64) -> Result<Timestamp, Error> {
    now.checked_sub(SignedDuration::from_hours(days.saturating_mul(24)))
        .map_err(|e| Error::Config(format!("設定 {SETTING} が大きすぎます: {e}")))
}

/// Empties the body of each row of `account` observed `days` or more before `now` whose body is
/// still kept, and returns how many it emptied. A row whose body is empty already is left alone.
pub fn expire_bodies(
    conn: &Connection,
    account: i64,
    now: Timestamp,
    days: i64,
) -> Result<usize, Error> {
    let cutoff = cutoff(now, days)?;
    let tx = conn.unchecked_transaction()?;
    let due: Vec<i64> = {
        let mut stmt = tx.prepare(
            "SELECT id, observed_at FROM source_observation
             WHERE account = ?1 AND body_expired_at IS NULL",
        )?;
        let rows = stmt
            .query_map([account], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?
            // A read error fails the pass (nothing is changed); the next run tries again.
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            // A time that does not read is never judged old: its body is kept.
            .filter(|(_, at)| at.parse::<Timestamp>().is_ok_and(|t| t <= cutoff))
            .map(|(id, _)| id)
            .collect()
    };
    for id in &due {
        tx.execute(
            "UPDATE source_observation SET body = '', body_expired_at = ?2
             WHERE id = ?1 AND body_expired_at IS NULL",
            params![id, now.to_string()],
        )?;
    }
    tx.commit()?;
    Ok(due.len())
}

/// The words that tell the person the mail a matter or draft rested on has expired.
fn expired_words(source: &str, source_ref: &str, at: &str) -> String {
    format!("元にした{source}({source_ref})の本文は {at} に期限切れで消えています")
}

/// `Some(words)` when the matter rested on a source row whose body has expired, else `None`
/// (also for a matter that names no source row, or no matter).
pub fn matter_basis(
    conn: &Connection,
    account: i64,
    matter_id: i64,
) -> Result<Option<String>, Error> {
    let found = conn
        .query_row(
            "SELECT s.source, s.source_ref, s.body_expired_at
             FROM matter m JOIN source_observation s ON s.id = m.source_observation_id
             WHERE m.account = ?1 AND m.id = ?2 AND s.body_expired_at IS NOT NULL",
            params![account, matter_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    Ok(found.map(|(source, source_ref, at)| expired_words(&source, &source_ref, &at)))
}

/// The same for a draft, through its matter.
pub fn draft_basis(
    conn: &Connection,
    account: i64,
    draft_id: i64,
) -> Result<Option<String>, Error> {
    let matter: Option<i64> = conn
        .query_row(
            "SELECT matter_id FROM draft WHERE account = ?1 AND id = ?2",
            params![account, draft_id],
            |r| r.get(0),
        )
        .optional()?;
    match matter {
        Some(m) => matter_basis(conn, account, m),
        None => Ok(None),
    }
}

/// Runs [`expire_bodies`] once now and then every hour, and with it the expiry of the requests' texts
/// (kureha#374), on a thread of its own with its own connection to the database at `db`. A failed run
/// of either is a line on stderr and holds up no other; the next run tries again.
pub fn spawn(db: PathBuf, days: i64) {
    std::thread::spawn(move || {
        loop {
            let now = Timestamp::now();
            match crate::store::open(&db) {
                Ok(c) => {
                    match expire_bodies(&c, 1, now, days) {
                        Ok(0) => {}
                        Ok(n) => eprintln!("kureha: emptied the body of {n} observation(s)"),
                        Err(e) => eprintln!("kureha: could not expire bodies: {e}"),
                    }
                    match cutoff(now, days).and_then(|at| super::request::expire(&c, at, now)) {
                        Ok(0) => {}
                        Ok(n) => eprintln!("kureha: emptied the text of {n} request(s)"),
                        Err(e) => eprintln!("kureha: could not expire the requests: {e}"),
                    }
                }
                Err(e) => eprintln!("kureha: could not expire bodies: {e}"),
            }
            std::thread::sleep(EVERY);
        }
    });
}
