//! Copies of kureha's database: one before a schema change, one per local day (the last 7 kept).
//!
//! A copy is written with SQLite's `VACUUM INTO` to a temporary name and renamed into place, so a
//! copy that exists is a whole one. The copies sit beside the database: `kureha.db.before-v<N>`
//! (N the schema version the migration brings the database to) and `kureha.db.daily.<YYYY-MM-DD>`.
//!
//! A daily copy gets its name only after the record was marked anew (`gate/life.rs`), so that the
//! next start knows such a copy from the record that went on.

use crate::Error;
use crate::bot::life;
use crate::store::{self, kind};
use jiff::{Timestamp, tz::TimeZone};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// How many daily copies are kept.
pub const KEEP_DAILY: usize = 7;

fn beside(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    db.with_file_name(name)
}

/// Where the copy made before migrating to schema version `target` goes.
pub fn before_path(db: &Path, target: i64) -> PathBuf {
    beside(db, &format!(".before-v{target}"))
}

/// Where the daily copy of `date` (`YYYY-MM-DD`) goes.
pub fn daily_path(db: &Path, date: &str) -> PathBuf {
    beside(db, &format!(".daily.{date}"))
}

/// Writes a whole copy of `conn`'s database to `dest`, replacing a copy already there.
pub fn copy(conn: &Connection, dest: &Path) -> Result<(), Error> {
    copy_then(conn, dest, || Ok(()))
}

/// As [`copy`]; the copy gets its name only once `then` was done.
fn copy_then(
    conn: &Connection,
    dest: &Path,
    then: impl FnOnce() -> Result<(), Error>,
) -> Result<(), Error> {
    // A name of its own per copy: two copies at once never touch each other's output.
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let tmp = beside(
        dest,
        &format!(
            ".{}-{}.tmp",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ),
    );
    let _ = std::fs::remove_file(&tmp);
    let written = conn
        .execute("VACUUM INTO ?1", [tmp.to_string_lossy().as_ref()])
        .map_err(Error::from)
        .and_then(|_| then())
        .and_then(|_| std::fs::rename(&tmp, dest).map_err(Error::from));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::Backup(format!("{}: {e}", dest.display())));
    }
    Ok(())
}

/// Writes today's daily copy of the database at `db`, unless it exists, and drops the oldest
/// beyond [`KEEP_DAILY`]. "Today" is the date at `now` in `zone`. Returns the copy written.
pub fn daily(db: &Path, now: Timestamp, zone: &TimeZone) -> Result<Option<PathBuf>, Error> {
    let today = zone.to_datetime(now).date().to_string();
    let dest = daily_path(db, &today);
    let written = if dest.exists() {
        None
    } else {
        let conn = Connection::open(db)?;
        // The record goes on from here with an event the copy lacks, so that the copy is known when
        // it is put back (kureha#460).
        copy_then(&conn, &dest, || life::mark(&conn, db, now))?;
        Some(dest)
    };
    // Also when today's copy exists: a prune that failed earlier is retried at the next check.
    prune(db)?;
    Ok(written)
}

/// Removes all but the newest [`KEEP_DAILY`] daily copies of `db`.
fn prune(db: &Path) -> Result<(), Error> {
    let prefix = beside(db, ".daily.")
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let dir = db
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut dated: Vec<(String, PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(date) = name.strip_prefix(&prefix)
            && is_date(date)
        {
            dated.push((date.to_string(), entry.path()));
        }
    }
    dated.sort();
    let extra = dated.len().saturating_sub(KEEP_DAILY);
    for (_, path) in dated.into_iter().take(extra) {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

fn is_date(s: &str) -> bool {
    s.len() == 10
        && s.char_indices().all(|(i, c)| match i {
            4 | 7 => c == '-',
            _ => c.is_ascii_digit(),
        })
}

/// The bot's daily backup: checks now and then every `every`, and writes the day's copy once.
/// A failure goes to stderr and the event log; the bot goes on and tries again next time.
pub async fn daily_loop(db: PathBuf, events: Arc<store::EventLog>, every: Duration) {
    let zone = TimeZone::system();
    loop {
        let (path, zone2) = (db.clone(), zone.clone());
        let result =
            tokio::task::spawn_blocking(move || daily(&path, Timestamp::now(), &zone2)).await;
        match result {
            Ok(Ok(Some(dest))) => {
                events.record(kind::BACKUP_WRITTEN, "daily", &dest.display().to_string())
            }
            Ok(Ok(None)) => {}
            Ok(Err(e)) => {
                eprintln!("kureha: daily backup failed: {e}");
                events.record(kind::BACKUP_FAILED, "daily", &e.to_string());
            }
            Err(e) => eprintln!("kureha: daily backup task failed: {e}"),
        }
        tokio::time::sleep(every).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kureha-backup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn daily_names(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".daily."))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn one_daily_copy_per_local_day_keeping_the_last_seven() {
        let d = dir("daily");
        let db = d.join("kureha.db");
        drop(store::open(&db).unwrap());
        let tokyo = TimeZone::get("Asia/Tokyo").unwrap();

        // 15:30 UTC on the 1st is 00:30 on the 2nd in Tokyo: the local day decides the name.
        let first = daily(&db, at("2026-12-01T15:30:00Z"), &tokyo)
            .unwrap()
            .unwrap();
        assert_eq!(first, d.join("kureha.db.daily.2026-12-02"));
        assert_eq!(
            daily(&db, at("2026-12-02T10:00:00Z"), &tokyo).unwrap(),
            None
        );
        assert_eq!(daily_names(&d).len(), 1);

        for day in 3..=12 {
            let t = at(&format!("2026-12-{day:02}T03:00:00Z"));
            assert!(daily(&db, t, &tokyo).unwrap().is_some());
        }
        let names = daily_names(&d);
        assert_eq!(names.len(), KEEP_DAILY);
        assert_eq!(names.first().unwrap(), "kureha.db.daily.2026-12-06");
        assert_eq!(names.last().unwrap(), "kureha.db.daily.2026-12-12");

        // A daily copy is a database that opens and reads.
        let copy = Connection::open(d.join("kureha.db.daily.2026-12-12")).unwrap();
        let v: i64 = copy
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, store::SCHEMA_VERSION);
    }

    #[test]
    fn a_failed_copy_leaves_no_partial_file() {
        let d = dir("copy-fail");
        let db = d.join("kureha.db");
        let conn = store::open(&db).unwrap();
        // The rename onto a non-empty folder fails after the copy was written.
        let dest = d.join("copy");
        std::fs::create_dir_all(dest.join("x")).unwrap();
        assert!(matches!(copy(&conn, &dest), Err(Error::Backup(_))));
        let leftovers = std::fs::read_dir(&d)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")
            })
            .count();
        assert_eq!(leftovers, 0);
    }

    /// A daily copy that has its name always lacks the newest marking (kureha#460).
    #[test]
    fn a_daily_copy_whose_marking_fails_gets_no_name_and_the_next_try_makes_it() {
        let d = dir("mark-fail");
        let db = d.join("kureha.db");
        drop(store::open(&db).unwrap());
        // A folder stands where the mark is written first.
        let blocks = d.join("kureha.db.mark.tmp");
        std::fs::create_dir(&blocks).unwrap();
        let now = at("2026-12-02T03:00:00Z");
        assert!(daily(&db, now, &TimeZone::UTC).is_err());
        assert_eq!(daily_names(&d), Vec::<String>::new());
        std::fs::remove_dir(&blocks).unwrap();

        let copy = daily(&db, now, &TimeZone::UTC).unwrap().unwrap();
        let marked = |db: &Path| -> i64 {
            let sql = "SELECT count(*) FROM event WHERE kind = 'record_marked'";
            let conn = Connection::open(db).unwrap();
            conn.query_row(sql, [], |r| r.get(0)).unwrap()
        };
        assert_eq!(marked(&db), marked(&copy) + 1);
        assert!(d.join("kureha.db.mark").is_file());
    }

    #[test]
    fn copies_made_at_once_are_each_whole() {
        let d = dir("concurrent");
        let db = d.join("kureha.db");
        drop(store::open(&db).unwrap());
        let dest = d.join("copy");
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let (db, dest) = (db.clone(), dest.clone());
                std::thread::spawn(move || copy(&Connection::open(&db).unwrap(), &dest).unwrap())
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let c = Connection::open(&dest).unwrap();
        let v: i64 = c
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, store::SCHEMA_VERSION);
    }

    #[test]
    fn a_prune_that_failed_is_retried_when_the_days_copy_exists() {
        let d = dir("prune-retry");
        let db = d.join("kureha.db");
        drop(store::open(&db).unwrap());
        let utc = TimeZone::UTC;
        for day in 1..=9 {
            std::fs::write(d.join(format!("kureha.db.daily.2026-12-{day:02}")), b"x").unwrap();
        }
        // Today's copy exists and nine are there: nothing is written, the extra two go.
        assert_eq!(daily(&db, at("2026-12-09T03:00:00Z"), &utc).unwrap(), None);
        let names = daily_names(&d);
        assert_eq!(names.len(), KEEP_DAILY);
        assert_eq!(names[0], "kureha.db.daily.2026-12-03");
    }
}
