//! Whether makiba is connected (kureha#360). kureha is of use without it, so "not connected" is a
//! state of its own: nothing is read, listed or told about it. A connected makiba that cannot be
//! read is a fault, and is told.
//!
//! It is decided once, at the start, from three facts: the setting [`SETTING`], whether the record
//! shows a good read, and whether the program is on `PATH`. A record that shows a good read keeps
//! makiba connected, so an uninstalled one is told as unreadable, unless the setting turns it off.
//!
//! A start with the setting `off` writes [`TURNED_OFF`], and the bot's first recorded read after it
//! writes [`TURNED_BACK`] (kureha#411). Between the two makiba is [`away`]: what the record holds of
//! its entries is old, so nothing is told, returned, listed, put off or answered from it, also when a
//! later start has connected makiba and no read has succeeded yet. That first read tells every entry
//! that still waits as new.
//!
//! The parts below it know makiba's command and files: `screen.rs` reads its entries, `answer.rs` runs
//! its answer command, `keys.rs` finds its key files, `requests.rs` reads what became of the requests.

pub(crate) mod answer;
pub(crate) mod keys;
pub(crate) mod requests;
pub(crate) mod screen;

use crate::store::{self, EventLog, kind};
use crate::{Error, doctor};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::ffi::OsStr;
use std::path::Path;

/// The setting that connects makiba (`on`) or turns it off (`off`).
pub const SETTING: &str = "KUREHA_MAKIBA";

/// The program kureha looks for on `PATH`.
pub(crate) const PROGRAM: &str = "makiba";

/// The kind of the event of a start that turned makiba off.
pub const TURNED_OFF: &str = "makiba_off";
/// The kind of the event of the first read the bot recorded after a [`TURNED_OFF`].
pub const TURNED_BACK: &str = "makiba_back";

/// The answer to a put-off press while makiba is [`away`].
pub(crate) const LATER_AWAY: &str = "⚪ いまは makiba とつながっていないため、後回しにしませんでした。まだ残っている判断待ちは、つながったときにもう一度お知らせします。";
/// The answers to a press on an answer button, and on the one that asks for an explanation, while
/// they cannot be used.
pub(crate) const ANSWER_OFF: &str = "回答は送っていません。ボタンでの回答は、いま使えない設定です。あなた自身のシェルでの `makiba answer` で回答してください。";
pub(crate) const EXPLAIN_OFF: &str = "説明は頼んでいません。ボタンは、いま使えない設定です。あなた自身のシェルでの `makiba answer` で頼めます。";

/// The one account of a record.
const ACCOUNT: i64 = 1;

/// Why makiba is connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The setting is `on`.
    Set,
    /// The setting has a value that is neither `on` nor `off`.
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

/// What the log and `kureha doctor` say of a value that is neither `on` nor `off`. The value is not
/// repeated.
pub(crate) const WRONG: &str = "KUREHA_MAKIBA に書けるのは on か off だけです。いまの値は使えないため、つなぐものとして扱います";

/// Whether the setting turns makiba off.
pub(crate) fn is_off(setting: Option<&OsStr>) -> bool {
    setting.is_some_and(|v| v == "off")
}

/// Why makiba is connected; `None` when it is not. An empty setting is an unset one.
pub fn connected(setting: Option<&OsStr>, was_read: bool, on_path: bool) -> Option<Why> {
    match setting.filter(|v| !v.is_empty()) {
        Some(v) if v == "on" => Some(Why::Set),
        off @ Some(_) if is_off(off) => None,
        Some(_) => Some(Why::Wrong),
        None if was_read => Some(Why::Read),
        None => on_path.then_some(Why::OnPath),
    }
}

/// What `kureha doctor` says of a makiba that is not connected, with this setting.
pub(crate) fn not_connected(setting: Option<&OsStr>) -> String {
    let by = if is_off(setting) {
        "（KUREHA_MAKIBA=off で外しています）"
    } else {
        ""
    };
    format!(
        "つないでいません{by}。つなぐには、makiba を PATH に置き、KUREHA_MAKIBA=on と書いてください"
    )
}

/// The newest turn off or back in the record. The default is that of a record with none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Turn {
    event: i64,
    pub away: bool,
}

/// The newest turn in the record.
pub fn turn(conn: &Connection) -> Result<Turn, Error> {
    let newest = conn
        .query_row(
            "SELECT id, kind = ?1 FROM event WHERE kind IN (?1, ?2) ORDER BY id DESC LIMIT 1",
            [TURNED_OFF, TURNED_BACK],
            |r| {
                Ok(Turn {
                    event: r.get(0)?,
                    away: r.get(1)?,
                })
            },
        )
        .optional()?;
    Ok(newest.unwrap_or_default())
}

/// Whether makiba was turned off and the bot has recorded no read of it since.
pub fn away(conn: &Connection) -> Result<bool, Error> {
    Ok(turn(conn)?.away)
}

/// Turns makiba off in the record, in one transaction, at a start with the setting `off`: no queued
/// DM about its entries is left, and an unreadable spell ends.
fn turn_off(conn: &Connection, now: Timestamp) -> Result<(), Error> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    drop_queued(&tx, now)?;
    if !away(&tx)? {
        store::append(&tx, now, TURNED_OFF, "bot", "")?;
    }
    store::end_spell(&tx, now)?;
    Ok(tx.commit()?)
}

/// Drops each queued DM about makiba's entries: one that names an entry; a morning list that was
/// made with entries, which can name none when a read by hand came in between; and one queued as
/// new entries or as "entries gone", which a kureha older than `notice_entry` left with no entry.
/// That last one is known by a time alone, so the mark of every other kind goes before it.
fn drop_queued(tx: &Connection, now: Timestamp) -> Result<(), Error> {
    type Row = (i64, String, Option<String>, Option<String>);
    let unmarked: Vec<i64> = store::queued_notices(tx)?.iter().map(|q| q.id).collect();
    let rows: Vec<(Row, bool)> = tx
        .prepare(
            "SELECT n.id, n.created_at, r.\"ref\", s.slot,
                    s.slot IS NULL AND NOT EXISTS (
                        SELECT 1 FROM notice_entry WHERE notice_id = n.id)
             FROM notice n
             LEFT JOIN return_notice r ON r.notice_id = n.id
             LEFT JOIN list_slot s ON s.notice_id = n.id
             WHERE n.state = 'queued' AND (
                 EXISTS (SELECT 1 FROM notice_entry WHERE notice_id = n.id)
                 OR (s.slot IS NOT NULL AND NOT EXISTS (
                     SELECT 1 FROM event WHERE kind = ?1
                         AND \"ref\" = 'morning-list@' || s.slot || '#' || n.id
                         AND detail LIKE 'morning list of 0 entries%'))
                 OR (s.slot IS NULL AND EXISTS (
                     SELECT 1 FROM event WHERE kind = ?1
                         AND \"ref\" = 'pending-dm@' || n.created_at)
                     AND NOT EXISTS (
                     SELECT 1 FROM event e WHERE e.kind = ?2
                         AND CAST(substr(e.detail, instr(e.detail, 'notice=') + 7) AS INTEGER) = n.id)))
             ORDER BY n.id",
        )?
        .query_map([kind::NOTICE_QUEUED, crate::bot::draft::TOLD], |r| {
            Ok(((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?), r.get(4)?))
        })?
        .collect::<Result<_, _>>()?;
    for ((id, created_at, returned, slot), by_time) in rows {
        if by_time && !unmarked.contains(&id) {
            continue;
        }
        let reference = match (returned, &slot) {
            (Some(reference), _) => reference,
            (None, Some(slot)) => format!("morning-list@{slot}#{id}"),
            (None, None) => store::queued_ref(tx, id, store::parse_time(&created_at)?)?,
        };
        tx.execute("UPDATE notice SET state = 'dropped' WHERE id = ?1", [id])?;
        store::append(
            tx,
            now,
            kind::NOTICE_DROPPED,
            &reference,
            "makiba is turned off",
        )?;
        if slot.is_some() {
            // The list of that time is made again, from mail alone. A forget finds a list by its
            // slot, so the words of this one go with the slot.
            tx.execute("DELETE FROM list_slot WHERE notice_id = ?1", [id])?;
            tx.execute(
                "UPDATE notice SET body = '', layout = NULL WHERE id = ?1",
                [id],
            )?;
        }
    }
    Ok(())
}

/// Before the first read after makiba was turned off is recorded, in its transaction: ends each
/// put-off that came due meanwhile, with no DM of its own, and takes the entries on the screen
/// (`shown`) out of what was last seen, so that each is recorded and told as new. `now` is the bot's
/// clock, by which a put-off is due; `at` is when the read is recorded.
pub(crate) fn show_anew(
    tx: &Connection,
    shown: &[i64],
    now: Timestamp,
    at: Timestamp,
) -> Result<(), Error> {
    let waiting: Vec<(i64, String, i64, String)> = tx
        .prepare(
            "SELECT pr.id, pr.review_at, o.source_id, o.part FROM promise pr
             JOIN observation o ON o.id = pr.observation_id
             WHERE pr.state = 'waiting' ORDER BY pr.id",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    for (id, review_at, entry, part) in waiting {
        if store::parse_time(&review_at)? > now {
            continue;
        }
        let (state, event) = match shown.contains(&entry) {
            true => ("returned", kind::PROMISE_DUE),
            false => ("gone", kind::PROMISE_GONE),
        };
        tx.execute(
            "UPDATE promise SET state = ?2 WHERE id = ?1",
            params![id, state],
        )?;
        let (entry, detail) = (format!("{part}:{entry}"), format!("promise {id}"));
        store::append(tx, at, event, &entry, &detail)?;
    }
    for entry in shown {
        tx.execute("DELETE FROM present WHERE source_id = ?1", [entry])?;
    }
    Ok(())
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
/// holds; one with the setting `off` also turns it off in the record.
pub fn at_start(
    events: &EventLog,
    setting: Option<&OsStr>,
    path: &OsStr,
    mail: bool,
) -> Result<(bool, Vec<String>), Error> {
    let on_path = doctor::find_executable(PROGRAM, path).is_some();
    let why = connected(setting, events.with_conn(was_read)?, on_path);
    let mut lines = vec![names(why.is_some(), mail)];
    lines.extend(warning(why, false).map(str::to_string));
    if is_off(setting) {
        events.with_conn(|conn| turn_off(conn, Timestamp::now()))?;
    } else if why.is_none() {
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
const CANNOT_TELL: &str = "サービスの記録を読めないため、makiba をつないでいるかは分かりません";

/// What there is to warn of in how it was decided; `untold`: only the record could tell, and it does
/// not read.
pub(crate) fn warning(why: Option<Why>, untold: bool) -> Option<&'static str> {
    match why {
        Some(Why::Wrong) => Some(WRONG),
        _ => untold.then_some(CANNOT_TELL),
    }
}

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
