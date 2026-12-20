//! A connector that reads a Maildir folder into `source_observation` rows (kureha#93).
//!
//! The folder is named by the setting [`SETTING`]. Each message file under `cur/` and `new/` is
//! one row: source `mail`, `source_ref` the file's name without its flags (the part before `:`),
//! `version` a hash of the file's content, `body` the message as text. A message already read
//! with the same content makes no second row; a changed one makes a new version; one whose
//! (source, ref, version) is in `deleted` (forget removed it) is not read in again.
//!
//! The connector only reads: it lists directories and reads files, and has no code path that
//! writes to the folder, moves a message or sends. The body is stored in the record only; nothing
//! here hands it to a model.

use crate::Error;
use crate::bot::connector;
use jiff::Timestamp;
use rusqlite::{Connection, params};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// The setting that names the Maildir folder.
pub const SETTING: &str = "KUREHA_MAIL_DIR";
/// The source name of a mail row.
pub const SOURCE: &str = "mail";
/// The connector's name in `connector_read`.
pub const CONNECTOR: &str = "mail";

/// What one read did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    /// Rows written: messages or versions not in the record before.
    pub new: usize,
    /// Messages seen that needed no row (already read, or forgotten).
    pub skipped: usize,
}

/// The folder from [`SETTING`]; `None` when the person set none.
pub fn folder() -> Option<PathBuf> {
    std::env::var_os(SETTING)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn unreadable(dir: &Path, e: impl std::fmt::Display) -> Error {
    Error::Config(format!(
        "設定 {SETTING} のメールフォルダ {} を読めません: {e}",
        dir.display()
    ))
}

/// The file name without its Maildir flags (`name:2,FS` is `name`).
fn stable_name(file: &str) -> &str {
    file.split(':').next().unwrap_or(file)
}

/// FNV-1a over 128 bits, as 32 hex digits: the same bytes give the same text in every build.
fn content_hash(bytes: &[u8]) -> String {
    let mut h: u128 = 0x6c62272e07bb014262b821756295c58d;
    for b in bytes {
        h ^= u128::from(*b);
        h = h.wrapping_mul(0x0000000001000000000000000000013b);
    }
    format!("{h:032x}")
}

/// The message files of the folder, sorted by path. Only reads directories.
fn message_files(dir: &Path) -> Result<Vec<PathBuf>, Error> {
    let mut out = Vec::new();
    let mut any = false;
    for sub in ["cur", "new"] {
        let entries = match fs::read_dir(dir.join(sub)) {
            Ok(e) => e,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(unreadable(dir, e)),
        };
        any = true;
        for entry in entries {
            let entry = entry.map_err(|e| unreadable(dir, e))?;
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if entry.file_type().map_err(|e| unreadable(dir, e))?.is_file() {
                out.push(entry.path());
            }
        }
    }
    if !any {
        return Err(unreadable(dir, "cur も new もありません"));
    }
    out.sort();
    Ok(out)
}

/// Reads the folder once into the record and notes "last read at" as `now`. A failed read writes
/// nothing, and does not move "last read at".
pub fn read(conn: &Connection, account: i64, dir: &Path, now: Timestamp) -> Result<Report, Error> {
    let files = message_files(dir)?;
    // One message in memory at a time; an error leaves the transaction to roll back.
    let tx = conn.unchecked_transaction()?;
    let mut report = Report { new: 0, skipped: 0 };
    for path in files {
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            // A mail client moved or removed it since the listing.
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(unreadable(dir, e)),
        };
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        let source_ref = stable_name(&file).to_string();
        let version = content_hash(&bytes);
        let forgotten: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM deleted
             WHERE account = ?1 AND source = ?2 AND source_ref = ?3 AND version = ?4)",
            params![account, SOURCE, source_ref, version],
            |r| r.get(0),
        )?;
        let written = if forgotten {
            0
        } else {
            tx.execute(
                "INSERT OR IGNORE INTO source_observation
                     (account, source, source_ref, version, body, observed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    account,
                    SOURCE,
                    source_ref,
                    version,
                    String::from_utf8_lossy(&bytes),
                    now.to_string()
                ],
            )?
        };
        if written == 1 {
            report.new += 1;
        } else {
            report.skipped += 1;
        }
    }
    connector::record_read(&tx, account, CONNECTOR, None, now)?;
    tx.commit()?;
    Ok(report)
}
