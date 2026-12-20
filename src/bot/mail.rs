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
//!
//! `detail` holds what the message's header block says (kureha#101), so what is awaited can be
//! worked out without the body, which expires: `thread` (the first id of `References`, else the
//! `In-Reply-To` id, else the message's own `Message-ID`; no angle brackets, lower case), `from`
//! (the first `From` address, lower case), `date` (the `Date` header as RFC 3339 UTC) and
//! `message_id`, and (kureha#134) `subject` (encoded words decoded, at most 200 characters; left
//! out when the message gives none or its charset is not UTF-8, US-ASCII or ISO-8859-1). A key the
//! message does not give is left out. A row stored before this, with `detail` `{}` or without
//! `subject`, is filled when its message is read again; nothing else of the row changes.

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
    /// Rows that had no `detail` and were given it from their message's headers.
    pub filled: usize,
}

/// The first id (`<id>` or a bare token) of a header value, without brackets, in lower case.
fn first_id(value: &str) -> Option<String> {
    let token = match value.find('<') {
        Some(start) => {
            let rest = &value[start + 1..];
            rest[..rest.find('>')?].to_string()
        }
        None => value.split_whitespace().next()?.to_string(),
    };
    let token = token.trim().to_lowercase();
    (!token.is_empty()).then_some(token)
}

/// The address of the first mailbox of a `From` value, in lower case.
fn first_address(value: &str) -> Option<String> {
    // The first `<...>` outside a quoted name (`"Doe, Jane" <a@b>`), else the text up to the
    // first comma outside quotes.
    let mut quoted = false;
    let mut open = None;
    let mut comma = value.len();
    for (i, c) in value.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '<' if !quoted && open.is_none() => open = Some(i),
            ',' if !quoted && open.is_none() => {
                comma = i;
                break;
            }
            _ => {}
        }
    }
    let address = match open {
        Some(a) => {
            let rest = &value[a + 1..];
            &rest[..rest.find('>')?]
        }
        None => &value[..comma],
    };
    let address = address.trim().to_lowercase();
    (address.contains('@') && !address.contains(char::is_whitespace)).then_some(address)
}

/// The longest subject kept, in characters.
const SUBJECT_LIMIT: usize = 200;

fn base64_value(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes().filter(|c| *c != b'=') {
        acc = (acc << 6) | u32::from(base64_value(c)?);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn q_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'_' => out.push(b' '),
            b'=' => {
                let hex = text.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    Some(out)
}

/// One encoded word (`=?charset?B|Q?text?=`) as text; `None` when it is not one, or its charset
/// is not UTF-8, US-ASCII or ISO-8859-1.
fn decode_word(word: &str) -> Option<String> {
    let inner = word.strip_prefix("=?")?.strip_suffix("?=")?;
    let mut parts = inner.split('?');
    let (charset, encoding, text) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let charset = charset.split('*').next()?.to_lowercase();
    let bytes = match encoding {
        "B" | "b" => base64_decode(text)?,
        "Q" | "q" => q_decode(text)?,
        _ => return None,
    };
    match charset.as_str() {
        "utf-8" | "us-ascii" => Some(String::from_utf8_lossy(&bytes).into_owned()),
        "iso-8859-1" | "latin1" => Some(bytes.iter().map(|b| char::from(*b)).collect()),
        _ => None,
    }
}

/// A `Subject` value as text: encoded words decoded (blanks between two of them dropped), control
/// characters made blanks, cut to [`SUBJECT_LIMIT`] characters. `None` when empty or when an
/// encoded word cannot be decoded (the raw word is not shown).
fn decode_subject(value: &str) -> Option<String> {
    let mut out = String::new();
    let mut after_word = false;
    let mut rest = value;
    while !rest.is_empty() {
        let blank = rest.len() - rest.trim_start().len();
        let (space, tail) = rest.split_at(blank);
        let end = tail.find(char::is_whitespace).unwrap_or(tail.len());
        let (word, next) = tail.split_at(end);
        rest = next;
        if word.is_empty() {
            out.push_str(space);
            continue;
        }
        if word.starts_with("=?") && word.ends_with("?=") && word.len() >= 6 {
            let decoded = decode_word(word)?;
            if !after_word {
                out.push_str(space);
            }
            out.push_str(&decoded);
            after_word = true;
        } else {
            out.push_str(space);
            out.push_str(word);
            after_word = false;
        }
    }
    let text: String = out
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(SUBJECT_LIMIT)
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// What the header block of a message says, as the `detail` of its row (see the module text).
pub fn detail_of(bytes: &[u8]) -> serde_json::Value {
    let text = String::from_utf8_lossy(bytes);
    // The header block ends at the first blank line; a line starting with a blank continues the
    // line before.
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            break;
        }
        if line.starts_with([' ', '\t']) {
            if let Some((_, value)) = headers.last_mut() {
                value.push(' ');
                value.push_str(line.trim());
            }
        } else if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_lowercase(), value.trim().to_string()));
        }
    }
    let get = |name: &str| {
        headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    };
    let message_id = get("message-id").and_then(first_id);
    let thread = get("references")
        .and_then(first_id)
        .or_else(|| get("in-reply-to").and_then(first_id))
        .or_else(|| message_id.clone());
    let from = get("from").and_then(first_address);
    let date = get("date")
        .and_then(|d| jiff::fmt::rfc2822::parse(d).ok())
        .map(|z| z.timestamp().to_string());
    let subject = get("subject").and_then(decode_subject);
    let mut out = serde_json::Map::new();
    for (key, value) in [
        ("subject", subject),
        ("thread", thread),
        ("from", from),
        ("date", date),
        ("message_id", message_id),
    ] {
        if let Some(value) = value {
            out.insert(key.to_string(), serde_json::Value::String(value));
        }
    }
    serde_json::Value::Object(out)
}

fn detail_subject(detail: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(detail)
        .ok()?
        .get("subject")?
        .as_str()
        .map(str::to_string)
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
    let mut report = Report {
        new: 0,
        skipped: 0,
        filled: 0,
    };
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
        let detail = detail_of(&bytes).to_string();
        let written = if forgotten {
            0
        } else {
            tx.execute(
                "INSERT OR IGNORE INTO source_observation
                     (account, source, source_ref, version, body, detail, observed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    account,
                    SOURCE,
                    source_ref,
                    version,
                    String::from_utf8_lossy(&bytes),
                    detail,
                    now.to_string()
                ],
            )?
        };
        if written == 1 {
            report.new += 1;
        } else {
            report.skipped += 1;
            // A row stored before `detail` was written gets it now, from the file's headers (so
            // also when its body has expired); nothing else of the row changes.
            if !forgotten && detail != "{}" {
                report.filled += tx.execute(
                    "UPDATE source_observation SET detail = ?5
                     WHERE account = ?1 AND source = ?2 AND source_ref = ?3 AND version = ?4
                       AND detail = '{}'",
                    params![account, SOURCE, source_ref, version, detail],
                )?;
                // A row stored before `subject` was written gets that key alone.
                if let Some(subject) = detail_subject(&detail) {
                    report.filled += tx.execute(
                        "UPDATE source_observation SET detail = json_set(detail, '$.subject', ?5)
                         WHERE account = ?1 AND source = ?2 AND source_ref = ?3 AND version = ?4
                           AND json_extract(detail, '$.subject') IS NULL",
                        params![account, SOURCE, source_ref, version, subject],
                    )?;
                }
            }
        }
    }
    connector::record_read(&tx, account, CONNECTOR, None, now)?;
    tx.commit()?;
    Ok(report)
}
