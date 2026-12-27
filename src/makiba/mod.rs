//! Whether makiba is connected (kureha#360). kureha is of use without it, so "not connected" is a
//! state of its own: nothing is read, listed or told about it. A connected makiba that cannot be
//! read is a fault, and is told.
//!
//! It is decided once, at the start, from three facts: the setting [`SETTING`], whether the record
//! shows a good read, and whether the program is on `PATH`. A record that shows a good read keeps
//! makiba connected, so an uninstalled one is told as unreadable; there is no way to turn it off
//! yet. So "not connected" means that nobody was ever told of an entry.

use crate::store::{self, EventLog, kind};
use crate::{Error, doctor};
use rusqlite::{Connection, params};
use std::ffi::OsStr;
use std::path::Path;

/// The setting that connects makiba; its one value is `on`.
pub const SETTING: &str = "KUREHA_MAKIBA";

/// The program kureha looks for on `PATH`.
pub(crate) const PROGRAM: &str = "makiba";

/// The one account of a record.
const ACCOUNT: i64 = 1;

/// Why makiba is connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The setting is `on`.
    Set,
    /// The setting has a value that is not `on`.
    Wrong,
    /// The record shows a good read.
    Read,
    /// The program is on `PATH`.
    OnPath,
}

impl Why {
    /// The words of `kureha doctor`.
    pub(crate) fn words(self) -> &'static str {
        match self {
            Why::Set => "KUREHA_MAKIBA=on",
            Why::Wrong => "KUREHA_MAKIBA の値が使えません",
            Why::Read => "前に読めた記録があります",
            Why::OnPath => "PATH に makiba があります",
        }
    }
}

/// What the log and `kureha doctor` say of a value that is not `on`. The value is not repeated.
pub(crate) const WRONG: &str = "KUREHA_MAKIBA に書けるのは on だけです（外す設定はまだありません）。いまの値は使えないため、つなぐものとして扱います";

/// Why makiba is connected; `None` when it is not. An empty setting is an unset one.
pub fn connected(setting: Option<&OsStr>, was_read: bool, on_path: bool) -> Option<Why> {
    match setting.filter(|v| !v.is_empty()) {
        Some(v) if v == "on" => Some(Why::Set),
        Some(_) => Some(Why::Wrong),
        None if was_read => Some(Why::Read),
        None => on_path.then_some(Why::OnPath),
    }
}

/// Whether the record shows a good read of makiba: the mark of [`mark_read`], or, in a record from
/// before the mark, an observation, a recovery, or a partner's notice, which names entries and
/// leaves no observation of its own. `kureha doctor` asks a record whose schema nothing has brought
/// up to date yet: a table that is not there shows no read.
pub fn was_read(conn: &Connection) -> Result<bool, Error> {
    let there = |table: &str| {
        conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [table],
            |r| r.get::<_, bool>(0),
        )
    };
    let marked = there("connector_read")?
        && conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM connector_read WHERE account = ?1 AND connector = ?2)",
            params![ACCOUNT, PROGRAM],
            |r| r.get(0),
        )?;
    let observed = || {
        Ok::<bool, Error>(
            there("observation")?
                && conn.query_row("SELECT EXISTS (SELECT 1 FROM observation)", [], |r| {
                    r.get(0)
                })?,
        )
    };
    let logged = || {
        Ok::<bool, Error>(
            there("event")?
                && conn.query_row(
                    "SELECT EXISTS (SELECT 1 FROM event WHERE kind IN (?1, ?2)
                         OR (kind = ?3 AND substr(\"ref\", 1, length(?4)) = ?4))",
                    params![
                        kind::OBSERVATION_RECORDED,
                        kind::SOURCE_READABLE,
                        kind::NOTICE_QUEUED,
                        store::PARTNER_NOTICE_REF
                    ],
                    |r| r.get(0),
                )?,
        )
    };
    Ok(marked || observed()? || logged()?)
}

/// As [`was_read`], of the record at `db`, which is opened read-only; none there shows no read.
pub(crate) fn was_read_at(db: &Path) -> Result<bool, Error> {
    if matches!(db.try_exists(), Ok(false)) {
        return Ok(false);
    }
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
    was_read(&Connection::open_with_flags(db, flags)?)
}

/// Writes down that makiba was read well, once in the life of a record. Called in the same step as
/// the read, before anything that a stop or a failing Discord could end.
pub fn mark_read(conn: &Connection) -> Result<(), Error> {
    crate::bot::connector::mark_read(conn, ACCOUNT, PROGRAM)
}

/// Decides at the start of the bot whether makiba is connected, and gives the lines for the log;
/// `mail` is whether mail is. A start without makiba ends an unreadable spell the record still
/// holds.
pub fn at_start(
    events: &EventLog,
    setting: Option<&OsStr>,
    path: &OsStr,
    mail: bool,
) -> Result<(bool, Vec<String>), Error> {
    let on_path = doctor::find_executable(PROGRAM, path).is_some();
    let why = connected(setting, events.with_conn(was_read)?, on_path);
    let mut lines = vec![names(why.is_some(), mail)];
    if why == Some(Why::Wrong) {
        lines.push(WRONG.to_string());
    }
    if why.is_none() {
        events.source_off()?;
    }
    Ok((why.is_some(), lines))
}

/// Whether makiba is connected, for a command run by hand (kureha#413): by this environment's
/// setting and `PATH` and by the record.
pub fn here(conn: &Connection) -> Result<bool, Error> {
    let setting = std::env::var_os(SETTING);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let on_path = doctor::find_executable(PROGRAM, &path).is_some();
    Ok(connected(setting.as_deref(), was_read(conn)?, on_path).is_some())
}

/// What `kureha doctor` says where only the record could tell, and it does not read (kureha#413).
pub(crate) const CANNOT_TELL: &str =
    "サービスの記録を読めないため、makiba をつないでいるかは分かりません";

/// The systems that are connected, in the person's words.
pub(crate) fn names(makiba: bool, mail: bool) -> String {
    let names = match (makiba, mail) {
        (true, true) => "makiba、メール",
        (true, false) => "makiba",
        (false, true) => "メール",
        (false, false) => "なし",
    };
    format!("つないでいるもの：{names}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn at(name: &str) -> PathBuf {
        let name = format!("kureha-makiba-{name}-{}.db", std::process::id());
        let path = std::env::temp_dir().join(name);
        let _ = std::fs::remove_file(&path);
        path
    }

    /// `kureha doctor` reads the record before anything brings its schema up to date: a table that
    /// is not there yet shows no read, and hides none that another table shows.
    #[test]
    fn a_record_of_an_older_schema_shows_the_reads_it_holds() {
        let path = at("older");
        let conn = Connection::open(&path).unwrap();
        // An empty file, as one that was only created.
        assert!(!was_read_at(&path).unwrap());
        conn.execute_batch("CREATE TABLE observation (id INTEGER PRIMARY KEY)")
            .unwrap();
        assert!(!was_read_at(&path).unwrap());
        conn.execute_batch("INSERT INTO observation VALUES (1)")
            .unwrap();
        assert!(was_read_at(&path).unwrap());
        // What is no database at all is an error, not "never read".
        drop(conn);
        std::fs::write(&path, "no database at all. ".repeat(30)).unwrap();
        assert!(was_read_at(&path).is_err());
        let _ = std::fs::remove_file(&path);
    }

    /// The run never looks at the spell again, so a start that cannot end it does not go on as if
    /// it had.
    #[test]
    fn a_start_that_cannot_end_a_spell_says_so() {
        let path = at("refused");
        let events = EventLog::open(&path).unwrap();
        events.source_read(false);
        let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON event
                      BEGIN SELECT RAISE(ABORT, 'refused'); END";
        events.with_conn(|c| c.execute_batch(refuse)).unwrap();
        let start = || at_start(&events, None, OsStr::new(""), false);
        assert!(start().is_err());
        events
            .with_conn(|c| c.execute_batch("DROP TRIGGER refuse"))
            .unwrap();
        assert!(!start().unwrap().0);
        let kinds = |c: &Connection| store::events(c, None).unwrap();
        let last = events.with_conn(kinds).pop().unwrap();
        assert_eq!(last.kind, kind::SOURCE_OFF);
        drop(events);
        let _ = std::fs::remove_file(&path);
    }

    /// A spell that `source_off` ended is over: a good read after it is no recovery.
    #[test]
    fn a_good_read_after_the_end_of_a_spell_writes_nothing() {
        let path = at("spell");
        let events = EventLog::open(&path).unwrap();
        events.source_read(false);
        events.source_off().unwrap();
        events.source_read(true);
        let kinds = |c: &Connection| store::events(c, None).unwrap();
        let last = events.with_conn(kinds).pop().unwrap();
        assert_eq!(last.kind, kind::SOURCE_OFF);
        drop(events);
        let _ = std::fs::remove_file(&path);
    }
}
