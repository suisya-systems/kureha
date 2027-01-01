//! A connector that reads Maildir folders into `source_observation` rows (kureha#93).
//!
//! The folders are named by the setting [`SETTING`]. Each message file under `cur/` and `new/` is
//! one row: source `mail`, `source_ref` the file's name without its flags (the part before `:`),
//! `version` a hash of the file's content, `body` the message as text. A message already read
//! with the same content makes no second row; a changed one makes a new version; one whose
//! content or `Message-ID` is in `deleted` (forget removed it) is not read in again.
//!
//! A message takes part once (kureha#231): a file whose `Message-ID` the record holds under
//! another name, or under the same name from another folder, makes no row, so the copy read first
//! stays the one. Two messages with one file name in two folders are told apart by their
//! `Message-ID`, or by their folder when one of them gives none: the later one's `source_ref` is
//! `<name>#<16 hex digits of a hash>`. While several folders are read, `detail` also holds
//! `folder`, the folder the row was read from.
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
//! `subject`, is filled when its message is read again; nothing else of the row changes. A subject
//! that hides a character (`layout::hidden_in`) is not filled in (kureha#290): the version stays
//! the same, so an approval given while the row had none would hold beside it, unseen.
//!
//! A message whose `date` is older than the window (kureha#232, [`DEFAULT_WINDOW_DAYS`] unless
//! set otherwise) is not stored when it is first read; one without a readable date is stored. A
//! message the record holds is left as it is, whatever its age.

use crate::Error;
use crate::bot::connector;
use crate::bot::layout::{Place, hidden_in};
use crate::store;
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, params};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// The setting that names the Maildir folder, or several.
pub const SETTING: &str = "KUREHA_MAIL_DIR";
/// The source name of a mail row.
pub const SOURCE: &str = "mail";
/// The connector's name in `connector_read`.
pub const CONNECTOR: &str = "mail";
/// The setting for the window in days (kureha#232).
pub const WINDOW_SETTING: &str = "KUREHA_MAIL_WINDOW_DAYS";
/// The window unless the setting says otherwise.
pub const DEFAULT_WINDOW_DAYS: i64 = 30;

/// Whether a message written at `date` is older than a window of `days` days at `now`.
pub fn older_than_window(date: Timestamp, now: Timestamp, days: i64) -> bool {
    let window = SignedDuration::from_secs(days.saturating_mul(86_400));
    now.checked_sub(window).is_ok_and(|since| date < since)
}

/// What one read did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    /// Rows written: messages or versions not in the record before.
    pub new: usize,
    /// Messages seen that needed no row (already read, forgotten, or older than the window).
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

fn detail_date(detail: &str) -> Option<Timestamp> {
    serde_json::from_str::<serde_json::Value>(detail)
        .ok()?
        .get("date")?
        .as_str()?
        .parse()
        .ok()
}

fn detail_subject(detail: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(detail)
        .ok()?
        .get("subject")?
        .as_str()
        .map(str::to_string)
}

/// `detail` without its `subject` when that hides a character, for a row the record holds already
/// (kureha#290): a reply to it may be approved, and no approval is bound to the subject.
fn without_hiding_subject(detail: String) -> String {
    let hides = |s: String| !hidden_in(&s, Place::Line).is_empty();
    if !detail_subject(&detail).is_some_and(hides) {
        return detail;
    }
    match serde_json::from_str::<serde_json::Value>(&detail) {
        Ok(serde_json::Value::Object(mut keys)) => {
            keys.remove("subject");
            serde_json::Value::Object(keys).to_string()
        }
        _ => detail,
    }
}

/// The value of [`SETTING`] as written (see [`folders`]); `None` when the person set none.
pub fn setting() -> Option<PathBuf> {
    std::env::var_os(SETTING)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The folders a value of [`SETTING`] names, each once, in order: full paths separated by commas.
/// Only a comma before a `/` (blanks between them aside) separates, so one folder whose name holds
/// a comma stays one.
pub fn folders(setting: &Path) -> Vec<PathBuf> {
    let bytes = setting.as_os_str().as_bytes();
    let mut out: Vec<PathBuf> = Vec::new();
    let mut add = |part: &[u8]| {
        let dir = PathBuf::from(OsStr::from_bytes(part));
        if !out.contains(&dir) {
            out.push(dir);
        }
    };
    let mut start = 0;
    for (i, _) in bytes.iter().enumerate().filter(|(_, b)| **b == b',') {
        let blanks = bytes[i + 1..].iter().take_while(|b| **b == b' ').count();
        let next = i + 1 + blanks;
        if i > start && bytes.get(next) == Some(&b'/') {
            add(&bytes[start..i]);
            start = next;
        }
    }
    add(&bytes[start..]);
    out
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
pub(super) fn content_hash(bytes: &[u8]) -> String {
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

/// Whether `dir` can be read as a mail folder: its directories are listed, no message is opened.
pub fn readable(dir: &Path) -> Result<(), Error> {
    message_files(dir).map(|_| ())
}

/// Reads one folder into the record and notes "last read at" as `now`. A failed read writes
/// nothing, and does not move "last read at".
pub fn read(conn: &Connection, account: i64, dir: &Path, now: Timestamp) -> Result<Report, Error> {
    let mut read = read_all(conn, account, &[dir.to_path_buf()], now)?;
    read.remove(0).result
}

/// What became of one folder of a read.
#[derive(Debug)]
pub struct FolderRead {
    pub dir: PathBuf,
    /// The folder's name in `connector_read` and in the health marks: [`CONNECTOR`] when it is the
    /// only one, else `mail:<its path>`.
    pub name: String,
    /// What the read did; [`Error::Config`], naming the folder, when it could not be read.
    pub result: Result<Report, Error>,
}

/// The folder a [`FolderRead::name`] names, when it is one of several.
pub fn folder_of(name: &str) -> Option<&str> {
    name.strip_prefix(CONNECTOR)?.strip_prefix(':')
}

/// Reads each folder of `dirs`, in order, into the record. A folder that cannot be read writes
/// nothing and leaves its own "last read at" where it was; the others are still read, and theirs
/// becomes `now`. An error of the record itself is returned, and then nothing was written. The
/// window is [`DEFAULT_WINDOW_DAYS`].
pub fn read_all(
    conn: &Connection,
    account: i64,
    dirs: &[PathBuf],
    now: Timestamp,
) -> Result<Vec<FolderRead>, Error> {
    read_all_within(conn, account, dirs, now, DEFAULT_WINDOW_DAYS)
}

/// [`read_all`] with a window of `window` days.
pub fn read_all_within(
    conn: &Connection,
    account: i64,
    dirs: &[PathBuf],
    now: Timestamp,
    window: i64,
) -> Result<Vec<FolderRead>, Error> {
    let listing = (dirs.len() > 1).then(|| Listing::new(dirs));
    let mut tx = conn.unchecked_transaction()?;
    let mut out = Vec::new();
    for dir in dirs {
        let name = match dirs {
            [_] => CONNECTOR.to_string(),
            _ => format!("{CONNECTOR}:{}", dir.display()),
        };
        // What a failed folder wrote before its failure is rolled back when `part` is dropped.
        let part = tx.savepoint()?;
        let result = match read_folder(&part, account, dir, dirs, listing.as_ref(), now, window) {
            Ok(report) => {
                connector::record_read(&part, account, &name, None, now)?;
                mark_first_read(&part, now)?;
                part.commit()?;
                Ok(report)
            }
            Err(e @ Error::Config(_)) => Err(e),
            Err(e) => return Err(e),
        };
        out.push(FolderRead {
            dir: dir.clone(),
            name,
            result,
        });
    }
    // A folder the setting no longer names is not read any more, so it is not stale either.
    let names: Vec<&str> = out.iter().map(|f| f.name.as_str()).collect();
    connector::keep_only(&tx, account, CONNECTOR, &names)?;
    tx.commit()?;
    Ok(out)
}

/// The event written once, at the first good read of mail, also of an empty folder; ref `mail`, no
/// detail. The rows alone do not say when that was: the folder can be empty, or its rows forgotten.
pub const FIRST_READ: &str = "mail_first_read";

fn mark_first_read(conn: &Connection, now: Timestamp) -> Result<(), Error> {
    let marked: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM event WHERE kind = ?1)",
        [FIRST_READ],
        |r| r.get(0),
    )?;
    if !marked {
        store::append(conn, now, FIRST_READ, CONNECTOR, "")?;
    }
    Ok(())
}

/// What the record holds under one `source_ref`.
#[derive(Default)]
struct Held {
    /// The `Message-ID` of its latest version.
    id: Option<String>,
    /// The folder it was read from, where that is known.
    folder: Option<String>,
}

/// The messages the record holds.
struct Known {
    refs: HashMap<String, Held>,
    /// Each file name with each content it had, and the `source_ref` that holds it.
    contents: HashMap<(String, String), String>,
    /// Each file name, with every `source_ref` it gave.
    names: HashMap<String, Vec<String>>,
    /// Every `Message-ID`.
    ids: HashSet<String>,
}

/// The message files of each of several folders, by file name; `None` for one that cannot be
/// listed.
struct Listing(HashMap<String, Option<HashMap<String, Vec<PathBuf>>>>);

impl Listing {
    fn new(dirs: &[PathBuf]) -> Self {
        let list = |dir: &PathBuf| {
            let mut out: HashMap<String, Vec<PathBuf>> = HashMap::new();
            for path in message_files(dir).ok()? {
                let file = path.file_name().unwrap_or_default().to_string_lossy();
                let name = stable_name(&file).to_string();
                out.entry(name).or_default().push(path);
            }
            Some(out)
        };
        Listing(
            dirs.iter()
                .map(|d| (d.display().to_string(), list(d)))
                .collect(),
        )
    }

    /// Whether `folder` was listed and has no file named `name`.
    fn lacks(&self, folder: &str, name: &str) -> bool {
        matches!(self.0.get(folder), Some(Some(files)) if !files.contains_key(name))
    }

    /// Whether a file named `name` of any folder has a content that `is` accepts; also when a
    /// folder or such a file cannot be read, since then nothing says that none has.
    fn may_hold(&self, name: &str, is: impl Fn(&str) -> bool) -> bool {
        self.0.values().any(|files| match files {
            None => true,
            Some(files) => files.get(name).is_some_and(|paths| {
                paths.iter().any(|p| match fs::read(p) {
                    Ok(b) => is(&content_hash(&b)),
                    Err(_) => true,
                })
            }),
        })
    }
}

impl Known {
    /// `dirs` are the folders the setting names; a row of any other has no known folder.
    fn load(conn: &Connection, account: i64, dirs: &[PathBuf]) -> Result<Self, Error> {
        let named: HashSet<String> = dirs.iter().map(|d| d.display().to_string()).collect();
        let mut known = Known {
            refs: HashMap::new(),
            contents: HashMap::new(),
            names: HashMap::new(),
            ids: HashSet::new(),
        };
        let mut stmt = conn.prepare(
            "SELECT source_ref, version, json_extract(detail, '$.message_id'),
                    json_extract(detail, '$.folder')
             FROM source_observation WHERE account = ?1 AND source = ?2 ORDER BY id",
        )?;
        let mut rows = stmt.query(params![account, SOURCE])?;
        while let Some(r) = rows.next()? {
            let folder = r.get::<_, Option<String>>(3)?;
            let folder = folder.filter(|f| named.contains(f));
            known.add(r.get(0)?, r.get(1)?, r.get(2)?, folder);
        }
        Ok(known)
    }

    fn add(
        &mut self,
        source_ref: String,
        version: String,
        id: Option<String>,
        folder: Option<String>,
    ) {
        self.ids.extend(id.clone());
        // The file's name: a `source_ref` without the mark `source_ref` below puts after it.
        let name = match source_ref.rsplit_once('#') {
            Some((name, mark)) if mark.len() == MARK => name,
            _ => &source_ref,
        };
        self.contents
            .insert((name.to_string(), version), source_ref.clone());
        if !self.refs.contains_key(&source_ref) {
            let refs = self.names.entry(name.to_string()).or_default();
            refs.push(source_ref.clone());
        }
        let held = self.refs.entry(source_ref).or_default();
        held.id = id;
        if folder.is_some() {
            held.folder = folder;
        }
    }

    /// The `source_ref` of the message with content `version` in a file named `name`: that name,
    /// unless the record holds another message under it (two folders can use one file name).
    /// `folder` is the file's folder when several are read. `None`: the file is another folder's
    /// copy of the message held under its name, with other bytes.
    fn source_ref(
        &self,
        name: &str,
        version: &str,
        id: Option<&str>,
        folder: Option<&str>,
    ) -> Option<String> {
        if let Some(source_ref) = self.holding(name, version) {
            return Some(source_ref.to_string());
        }
        // The same file of the same folder with new content is a new version.
        let own = |source_ref: &&String| {
            self.refs.get(*source_ref).is_some_and(|h| {
                h.folder.as_deref() == folder
                    && (h.id.is_none() || id.is_none() || h.id.as_deref() == id)
            })
        };
        if folder.is_some()
            && let Some(source_ref) = self.names.get(name).and_then(|r| r.iter().find(own))
        {
            return Some(source_ref.clone());
        }
        let source_ref = self.by_id(name, id);
        let (Some(held), Some(folder)) = (self.refs.get(&source_ref), folder) else {
            return Some(source_ref);
        };
        if held.id.is_some() && id.is_some() {
            None
        } else {
            // One of the two gives no `Message-ID`, so nothing says they are one message.
            Some(marked(name, folder))
        }
    }

    /// The `source_ref` that holds the content `version` of a file named `name`.
    fn holding(&self, name: &str, version: &str) -> Option<&str> {
        let content = (name.to_string(), version.to_string());
        self.contents.get(&content).map(String::as_str)
    }

    /// `name`, or its marked form when the record holds a message with another `Message-ID` there.
    fn by_id(&self, name: &str, id: Option<&str>) -> String {
        match (self.refs.get(name).and_then(|h| h.id.as_deref()), id) {
            (Some(held), Some(id)) if held != id => marked(name, id),
            _ => name.to_string(),
        }
    }

    /// Settles whose a row is that no folder of `dirs` is known to own (it was stored while one
    /// folder was read, or its folder left the setting), before a file of `folder` with its name
    /// and other content is placed: while a folder still holds the content the record has, or one
    /// cannot be read, it is left to that folder; else the file is that message, changed.
    fn settle(
        &mut self,
        name: &str,
        version: &str,
        id: Option<&str>,
        folder: &str,
        listing: &Listing,
    ) {
        let source_ref = self.by_id(name, id);
        let unowned = self
            .refs
            .get(&source_ref)
            .is_some_and(|h| h.folder.is_none());
        if !unowned || self.holding(name, version).is_some() {
            return;
        }
        let still_held = listing.may_hold(name, |v| self.holding(name, v) == Some(&source_ref));
        if !still_held && let Some(held) = self.refs.get_mut(&source_ref) {
            held.folder = Some(folder.to_string());
        }
    }
}

/// The `source_ref` of a second message in a file named `name`, told apart by `by`.
fn marked(name: &str, by: &str) -> String {
    format!("{name}#{}", &message_key(by)[..MARK])
}

/// The length of the hash that tells two messages with one file name apart.
pub(crate) const MARK: usize = 16;

/// What a `deleted` row keeps of a forgotten message's `Message-ID`, so that another copy of the
/// message is not read in again.
pub fn message_key(message_id: &str) -> String {
    content_hash(message_id.as_bytes())
}

/// Reads the messages of `dir`, one of the folders `dirs`, into the record; `listing` is there
/// when they are several.
fn read_folder(
    tx: &Connection,
    account: i64,
    dir: &Path,
    dirs: &[PathBuf],
    listing: Option<&Listing>,
    now: Timestamp,
    window: i64,
) -> Result<Report, Error> {
    let several = listing.map(|l| (dir.display().to_string(), l));
    let folder = several.as_ref().map(|(folder, _)| folder.clone());
    let files = message_files(dir)?;
    let mut known = Known::load(tx, account, dirs)?;
    let mut report = Report {
        new: 0,
        skipped: 0,
        filled: 0,
    };
    // Whether this read brought in a message the record did not hold (kureha#233).
    let mut arrived = false;
    // One message in memory at a time.
    for path in files {
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            // A mail client moved or removed it since the listing.
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(unreadable(dir, e)),
        };
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        let version = content_hash(&bytes);
        let mut detail = detail_of(&bytes);
        let id = detail["message_id"].as_str().map(str::to_string);
        if let Some((folder, listing)) = &several {
            detail["folder"] = folder.as_str().into();
            known.settle(stable_name(&file), &version, id.as_deref(), folder, listing);
        }
        let detail = detail.to_string();
        let source_ref = known.source_ref(
            stable_name(&file),
            &version,
            id.as_deref(),
            folder.as_deref(),
        );
        let key = id.as_deref().map(message_key);
        // The same content, or the same `Message-ID`, is the same message, also under another name.
        let forgotten: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM deleted
             WHERE account = ?1 AND source = ?2 AND (version = ?3 OR message_key = ?4))",
            params![account, SOURCE, version, key],
            |r| r.get(0),
        )?;
        if forgotten && key.is_some() {
            // Forgotten before `message_key` was kept: its other copies are known from now on.
            tx.execute(
                "UPDATE deleted SET message_key = ?4
                 WHERE account = ?1 AND source = ?2 AND version = ?3 AND message_key IS NULL",
                params![account, SOURCE, version, key],
            )?;
        }
        // Another copy of a message the record holds: it takes part once (kureha#231).
        let source_ref = source_ref.filter(|r| {
            known.refs.contains_key(r) || !id.as_ref().is_some_and(|id| known.ids.contains(id))
        });
        let Some(source_ref) = source_ref else {
            report.skipped += 1;
            continue;
        };
        // Older than the window when first read: not stored (kureha#232).
        let too_old = !known.refs.contains_key(&source_ref)
            && detail_date(&detail).is_some_and(|d| older_than_window(d, now, window));
        let written = if forgotten || too_old {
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
            arrived |= !known.refs.contains_key(&source_ref);
            known.add(source_ref, version, id, folder.clone());
        } else {
            report.skipped += 1;
            // A row stored before `detail` was written gets it now, from the file's headers (so
            // also when its body has expired); nothing else of the row changes.
            let detail = without_hiding_subject(detail);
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
                // A message stored while one folder was read, or moved here since, gets its folder.
                if let Some((folder, listing)) = &several
                    && let Some(held) = known.refs.get_mut(&source_ref)
                    && held
                        .folder
                        .as_ref()
                        .is_none_or(|f| f != folder && listing.lacks(f, stable_name(&file)))
                {
                    held.folder = Some(folder.clone());
                    tx.execute(
                        "UPDATE source_observation SET detail = json_set(detail, '$.folder', ?4)
                         WHERE account = ?1 AND source = ?2 AND source_ref = ?3",
                        params![account, SOURCE, source_ref, folder],
                    )?;
                }
            }
        }
    }
    if arrived {
        store::append(tx, now, connector::ARRIVED, CONNECTOR, "")?;
    }
    Ok(report)
}
