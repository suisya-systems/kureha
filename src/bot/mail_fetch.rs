//! What the program that fetches the mail says of itself (kureha#361): a small file it replaces
//! after each try, named by `KUREHA_MAIL_STATUS`. It holds when a fetch last went well and why the
//! latest one did not, so the person is told that mail stopped coming, also when that program itself
//! stopped. kureha reads this file and nothing else: it opens no connection and starts nothing.
//!
//! ```json
//! {"interface": 1, "last_good": "2027-01-04T00:00:00Z", "failing": null}
//! ```
//!
//! `last_good` is the "last read at" of the connector [`CONNECTOR`] in the record, and the word of
//! `failing` its position (empty for none), so a time that stands still is told as any stale
//! connector is. A file that gives no good fetch is an unreadable source (`health.rs`).

use super::connector;
use super::{Bot, Discord, Model};
use crate::store::EventLog;
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// The connector's name in `connector_read`, and the source's in the health marks.
pub const CONNECTOR: &str = "mail-fetch";
/// The one form of the file kureha reads.
const INTERFACE: u64 = 1;
/// The most bytes of the file that are read.
const MAX_BYTES: u64 = 64 * 1024;
/// How far ahead of kureha's clock the last good fetch may be.
const AHEAD: SignedDuration = SignedDuration::from_mins(5);

/// Why the latest fetch failed: the words of `failing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failing {
    SignedOut,
    Permission,
    Limit,
    Unreachable,
    Format,
    Other,
}

impl Failing {
    pub const ALL: [Failing; 6] = [
        Failing::SignedOut,
        Failing::Permission,
        Failing::Limit,
        Failing::Unreachable,
        Failing::Format,
        Failing::Other,
    ];

    /// The word in the file.
    pub fn word(self) -> &'static str {
        match self {
            Failing::SignedOut => "signed_out",
            Failing::Permission => "permission",
            Failing::Limit => "limit",
            Failing::Unreachable => "unreachable",
            Failing::Format => "format",
            Failing::Other => "other",
        }
    }

    pub fn of(word: &str) -> Option<Failing> {
        Failing::ALL.into_iter().find(|f| f.word() == word)
    }
}

/// A file that names a good fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fetched {
    pub last_good: Timestamp,
    pub failing: Option<Failing>,
}

/// Why a file names no good fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unknown {
    /// It reads, and no fetch went well yet.
    Never(Option<Failing>),
    /// It is not there, or does not open.
    Missing,
    /// It is not in the form kureha reads.
    Content,
    /// Its time is ahead of kureha's clock.
    Ahead,
    /// The setting names a link, or no full path; of the calendar's file alone (`calendar.rs`).
    Place,
}

/// What an outside program fetches and says the last good fetch of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fetches {
    Mail,
    Calendar,
}

impl Fetches {
    /// The connector's name in `connector_read`, and the source's in the health marks.
    pub fn connector(self) -> &'static str {
        match self {
            Fetches::Mail => CONNECTOR,
            Fetches::Calendar => super::calendar::FETCH,
        }
    }

    /// What `connector` is the last good fetch of; `None` for one that is read itself.
    pub(super) fn of(connector: &str) -> Option<Fetches> {
        [Fetches::Mail, Fetches::Calendar]
            .into_iter()
            .find(|f| f.connector() == connector)
    }
}

/// Reads the file at `path`; an error comes with what the log says of it.
pub fn read(path: &Path, now: Timestamp) -> Result<Fetched, (Unknown, String)> {
    let missing = |e: std::io::Error| (Unknown::Missing, e.to_string());
    // Asked before it is opened: opening a pipe would wait for its writer.
    if !std::fs::metadata(path).map_err(missing)?.is_file() {
        return Err((Unknown::Content, "it is not a regular file".into()));
    }
    let mut raw = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_BYTES + 1).read_to_end(&mut raw))
        .map_err(missing)?;
    if raw.len() as u64 > MAX_BYTES {
        return Err((
            Unknown::Content,
            format!("it is longer than {MAX_BYTES} bytes"),
        ));
    }
    judge(&raw, now)
}

fn judge(raw: &[u8], now: Timestamp) -> Result<Fetched, (Unknown, String)> {
    let content = |why: String| (Unknown::Content, why);
    let file: Value = serde_json::from_slice(raw).map_err(|e| content(e.to_string()))?;
    last_fetch(&file, now)
}

/// The three keys that the file of the mail and that of the calendar share. What is said of a fault
/// holds no word of the file but one of [`Failing`].
pub(super) fn last_fetch(file: &Value, now: Timestamp) -> Result<Fetched, (Unknown, String)> {
    let content = |why: String| (Unknown::Content, why);
    if file.get("interface").and_then(Value::as_u64) != Some(INTERFACE) {
        return Err(content(format!("its interface is not {INTERFACE}")));
    }
    let failing = match file.get("failing") {
        Some(Value::Null) => None,
        Some(Value::String(word)) => Some(
            Failing::of(word).ok_or_else(|| content("its `failing` is no known word".into()))?,
        ),
        _ => return Err(content("its `failing` is neither null nor a word".into())),
    };
    let last_good: Timestamp = match file.get("last_good") {
        Some(Value::Null) => {
            let word = failing.map_or("none", Failing::word);
            let why = format!("no fetch went well yet (failing: {word})");
            return Err((Unknown::Never(failing), why));
        }
        Some(Value::String(at)) => at
            .parse()
            .map_err(|_| content("its `last_good` is no time".into()))?,
        _ => return Err(content("its `last_good` is neither null nor a time".into())),
    };
    if last_good.duration_since(now) > AHEAD {
        return Err((Unknown::Ahead, "its `last_good` is ahead".into()));
    }
    Ok(Fetched { last_good, failing })
}

/// The line of the start when the file is named and no mail folder is: it is not read then.
pub fn unused(status: Option<&Path>, mail: bool) -> Option<String> {
    const UNUSED: &str = super::text::fixed("mail_status_unused");
    (status.is_some() && !mail).then(|| UNUSED.to_string())
}

impl<D: Discord, M: Model> Bot<D, M> {
    /// Sets the file the fetching program writes (`KUREHA_MAIL_STATUS`); `None`, the default, reads
    /// none, and a silence of the mail folders is told instead.
    pub fn set_mail_status(&self, path: Option<PathBuf>) {
        self.inner.mail_read.lock().unwrap().status = path;
    }

    pub(super) fn mail_status(&self) -> Option<PathBuf> {
        self.inner.mail_read.lock().unwrap().status.clone()
    }

    /// Takes what the record holds of the file out: it is no longer read, so nothing of it is due.
    pub(super) async fn forget_fetch(&self, events: &Arc<EventLog>) {
        let events = events.clone();
        let done = tokio::task::spawn_blocking(move || {
            events.with_conn(|conn| connector::keep_only(conn, 1, CONNECTOR, &[]))
        })
        .await;
        if let Ok(Err(e)) = done {
            self.inner.log.line(&format!(
                "could not take the mail program's times out of the record: {e}"
            ));
        }
    }

    /// One read of the file into the record. A file that gives no good fetch leaves the time of the
    /// last one known, and takes the reason that went with it away: it is not the reason of now.
    pub(super) async fn read_fetch(&self, events: &Arc<EventLog>, path: PathBuf) {
        let now = self.inner.now();
        let events = events.clone();
        let mark = self.inner.mail_read.lock().unwrap().fetch_written.clone();
        let found = tokio::task::spawn_blocking(move || {
            let found = read(&path, now);
            let failing = match &found {
                Ok(fetched) => fetched.failing,
                Err((Unknown::Never(failing), _)) => *failing,
                Err(_) => None,
            };
            let word = failing.map_or("", Failing::word);
            let kept: Result<(), crate::Error> = events.with_conn(|conn| {
                // What the row says is told only while it is what the file said last. The sender asks
                // for both under the lock held here, so the mark changes before it is let go: down
                // first, which is where any error leaves it.
                mark.store(false, Ordering::SeqCst);
                let at = match &found {
                    Ok(fetched) => Some(fetched.last_good),
                    Err(_) => {
                        connector::read_back(conn, 1, CONNECTOR)?.and_then(|r| r.last_read_at)
                    }
                };
                if let Some(at) = at {
                    connector::record_read(conn, 1, CONNECTOR, Some(word), at)?;
                }
                mark.store(true, Ordering::SeqCst);
                Ok(())
            });
            (found, kept)
        })
        .await;
        let found = match found {
            Ok((found, kept)) => {
                if let Err(e) = kept {
                    self.inner.log.line(&format!(
                        "could not write down when mail was last fetched: {e}"
                    ));
                }
                found
            }
            Err(e) => {
                self.inner.log.line(&format!(
                    "could not read the mail program's status file: {e}"
                ));
                return;
            }
        };
        let found = found.map(|fetched| fetched.last_good);
        let found = found.map_err(|(why, detail)| {
            self.inner.log.line(&format!(
                "the mail program's status file gives no good fetch: {detail}"
            ));
            why
        });
        if self.mark_fetch(Fetches::Mail, found) {
            self.tell_fetch(Fetches::Mail, found).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::health::Health;
    use super::*;

    /// What the sender asks last: a warning that waits holds the reason it was written with.
    #[test]
    fn a_warning_stands_only_for_the_reason_it_gives() {
        let mut health = Health::new();
        let now = tokio::time::Instant::now();
        let first = Unknown::Never(Some(Failing::Unreachable));
        let then = Unknown::Never(Some(Failing::SignedOut));
        health.failed_for(CONNECTOR, first, now);
        assert!(health.still_for(CONNECTOR, first));
        health.failed_for(CONNECTOR, then, now);
        assert!(!health.still_for(CONNECTOR, first));
        assert!(health.still_for(CONNECTOR, then));
    }
}
