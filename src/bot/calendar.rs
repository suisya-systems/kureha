//! Today's events in the morning list (kureha#444), from a file that a program outside replaces after
//! each fetch, named by `KUREHA_CALENDAR`. kureha reads this file and nothing else: it opens no
//! connection, starts nothing and holds no credential.
//!
//! ```json
//! {"interface": 1, "last_good": "2027-01-04T00:00:00Z", "failing": null,
//!  "from": "2027-01-04T00:00:00Z", "to": "2027-01-18T00:00:00Z",
//!  "events": [{"calendar": "made-up", "id": "made-up-1", "title": "Made-up meeting", "place": "",
//!    "notes": "", "start": "2027-01-04T01:00:00Z", "end": "2027-01-04T02:00:00Z", "all_day": false,
//!    "status": "confirmed", "answer": "accepted"}]}
//! ```
//!
//! Every key is needed, and a file with one fault changes nothing. The first three keys are judged as
//! those of the mail program's file (`mail_fetch.rs`).
//!
//! Each version of an event is one row of `source_observation`: `detail` holds what is shown (title,
//! place, times), `body` the notes alone, which the expiry empties. Which events stand is the list of
//! (`source_ref`, `version`) of the last good file, with the period it is of, in `position` of the
//! connector [`CONNECTOR`], a row with no time; when that file was fetched, and why the latest fetch failed, is the connector
//! [`FETCH`]. An event is shown only while its row is there, so a forgotten one is gone at once, and
//! [`record`] writes none again whose `source_ref` was forgotten, whatever its version.
//!
//! No event goes to a model: nothing here makes a matter, and no prompt takes a row of [`SOURCE`].

use super::layout::{Place, hidden_in};
use super::mail::content_hash;
use super::mail_fetch::{Failing, Fetched, Fetches, Unknown, last_fetch};
use super::{Bot, Discord, Model, connector, later, text};
use crate::Error;
use crate::store::{self, EventLog};
use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The setting that names the file.
pub const SETTING: &str = "KUREHA_CALENDAR";
/// The source of the rows in `source_observation`.
pub const SOURCE: &str = "calendar";
/// The connector whose `position` is the list of the events that stand.
pub const CONNECTOR: &str = "calendar";
/// The connector whose time is the last good fetch.
pub const FETCH: &str = "calendar-fetch";
/// The one account there is (`account` table).
const ACCOUNT: i64 = 1;
/// How often the file is read.
const EVERY: Duration = Duration::from_secs(5 * 60);
/// The most bytes of the file that are read.
const MAX_BYTES: u64 = 4 * 1024 * 1024;
/// The most characters of a title or a place that are recorded.
const MAX_NAME: usize = 200;
/// The name of the calendar among the systems that are connected.
const NAME: &str = text::fixed("say_calendar");

/// What a bot holds of the calendar.
#[derive(Default)]
pub(super) struct State {
    path: Mutex<Option<PathBuf>>,
    /// Whether the record holds what the file said last.
    written: Arc<AtomicBool>,
    /// Held across a read, so that the loop and the morning list never read at once.
    gate: tokio::sync::Mutex<()>,
}

/// An event as the morning list shows it. The title and the place are words from outside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Listed {
    /// When it is, in kureha's own words.
    pub(super) when: String,
    pub(super) title: String,
    pub(super) place: String,
}

/// How old what is known of the events is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AsOf {
    Fresh,
    /// The last good fetch was this long ago or longer that it is said, at this time in the person's zone.
    Old(String),
    /// No fetch ever went well, or the last good one is not of the whole rest of the day.
    Unknown,
}

/// The events of the day that are not over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Today {
    pub(super) events: Vec<Listed>,
    pub(super) as_of: AsOf,
}

impl Today {
    /// That of a bot with no calendar.
    fn unset() -> Today {
        Today {
            events: Vec::new(),
            as_of: AsOf::Fresh,
        }
    }
}

/// When an event is. The end of one of whole days is the day after its last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum When {
    Days(Date, Date),
    Times(Timestamp, Timestamp),
}

/// A row that an event of the file is to have.
struct Row {
    source_ref: String,
    version: String,
    detail: String,
    notes: String,
    /// Neither cancelled nor declined by the person.
    stands: bool,
}

/// What a file with a good fetch says.
struct File {
    fetched: Fetched,
    period: Period,
    rows: Vec<Row>,
}

/// From when to when the events were fetched.
type Period = (Timestamp, Timestamp);

/// Reads the file at `path`; an error comes with what the log says of it, which holds no word of the
/// file but one of the six of `failing`.
fn read(path: &Path, now: Timestamp) -> Result<File, (Unknown, String)> {
    let content = |why: String| (Unknown::Content, why);
    let missing = |e: std::io::Error| (Unknown::Missing, e.to_string());
    if !path.is_absolute() {
        return Err((Unknown::Place, "its path is not a full one".into()));
    }
    // A link would leave the file in a folder that is not kept from the model. Judged on the open file;
    // opening a pipe does not wait for its writer.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP) => (Unknown::Place, "it is a link".into()),
            _ => missing(e),
        })?;
    if !file.metadata().map_err(missing)?.is_file() {
        return Err(content("it is not a regular file".into()));
    }
    let mut raw = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(missing)?;
    if raw.len() as u64 > MAX_BYTES {
        return Err(content(format!("it is longer than {MAX_BYTES} bytes")));
    }
    let file: Value = serde_json::from_slice(&raw).map_err(|e| content(e.to_string()))?;
    let fetched = last_fetch(&file, now);
    if let Err((Unknown::Content, why)) = fetched {
        return Err(content(why));
    }
    let period = period(&file).map_err(content)?;
    let rows = rows(&file).map_err(content)?;
    Ok(File {
        fetched: fetched?,
        period,
        rows,
    })
}

fn period(of: &Value) -> Result<Period, String> {
    let (from, to) = (time(of, "from")?, time(of, "to")?);
    if from >= to {
        return Err("its `from` is not before its `to`".into());
    }
    Ok((from, to))
}

/// The rows of the events in `file`, or the rule that one breaks and where it stands in the list.
fn rows(file: &Value) -> Result<Vec<Row>, String> {
    let Some(events) = file.get("events").and_then(Value::as_array) else {
        return Err("its `events` is no list".into());
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (n, event) in events.iter().enumerate() {
        let at = |why: String| format!("event {}: {why}", n + 1);
        let row = row(event).map_err(at)?;
        if !seen.insert(row.source_ref.clone()) {
            return Err(at("its `calendar` and `id` stand twice".into()));
        }
        out.push(row);
    }
    Ok(out)
}

fn row(event: &Value) -> Result<Row, String> {
    let (calendar, id) = (word(event, "calendar")?, word(event, "id")?);
    if calendar.is_empty() || id.is_empty() {
        return Err("its `calendar` or its `id` is empty".into());
    }
    let (title, place) = (word(event, "title")?, word(event, "place")?);
    let notes = word(event, "notes")?;
    let status = word(event, "status")?;
    if !["confirmed", "tentative", "cancelled"].contains(&status) {
        return Err("its `status` is no known word".into());
    }
    let answer = word(event, "answer")?;
    if !["accepted", "tentative", "declined", "needs_action", ""].contains(&answer) {
        return Err("its `answer` is no known word".into());
    }
    let when = match event.get("all_day").and_then(Value::as_bool) {
        Some(true) => {
            let (start, end) = (date(event, "start")?, date(event, "end")?);
            if end <= start {
                return Err("its `end` is not after its `start`".into());
            }
            When::Days(start, end)
        }
        Some(false) => {
            let (start, end) = (time(event, "start")?, time(event, "end")?);
            if end < start {
                return Err("its `end` is before its `start`".into());
            }
            When::Times(start, end)
        }
        None => return Err("its `all_day` is neither true nor false".into()),
    };
    let (start, end, all_day) = when.parts();
    let whole = json!([title, place, notes, start, end, all_day, status, answer]);
    let hash = |v: Value| content_hash(v.to_string().as_bytes());
    Ok(Row {
        source_ref: hash(json!([calendar, id])),
        version: hash(whole),
        detail: json!({
            "title": name(title),
            "place": name(place),
            "start": start,
            "end": end,
            "all_day": all_day,
        })
        .to_string(),
        notes: notes.to_string(),
        stands: status != "cancelled" && answer != "declined",
    })
}

fn word<'a>(of: &'a Value, key: &str) -> Result<&'a str, String> {
    let word = of.get(key).and_then(Value::as_str);
    word.ok_or_else(|| format!("its `{key}` is no text"))
}

fn time(of: &Value, key: &str) -> Result<Timestamp, String> {
    let time = word(of, key)?.parse();
    time.map_err(|_| format!("its `{key}` is no time with a zone"))
}

fn date(of: &Value, key: &str) -> Result<Date, String> {
    let word = word(of, key)?;
    // A time would read as the date in it.
    let date = word.parse().ok().filter(|d: &Date| d.to_string() == word);
    date.ok_or_else(|| format!("its `{key}` is no date"))
}

/// A title or a place as it is recorded: one line, cut.
fn name(s: &str) -> String {
    let blank = |c: char| if c.is_control() { ' ' } else { c };
    s.chars().take(MAX_NAME).map(blank).collect()
}

impl When {
    fn parts(self) -> (String, String, bool) {
        match self {
            When::Days(start, end) => (start.to_string(), end.to_string(), true),
            When::Times(start, end) => (start.to_string(), end.to_string(), false),
        }
    }

    /// What its words in the list are on the day `today`; `None` when it is not of that day, or is over at
    /// `now`.
    fn on(self, today: Date, now: Timestamp, zone: &TimeZone) -> Option<String> {
        match self {
            When::Days(start, end) => {
                let last = end.yesterday().unwrap_or(end);
                (start <= today && today <= last).then(|| {
                    if start == last {
                        return text::fixed("laid_event_all_day").to_string();
                    }
                    text::fixed("laid_event_all_days")
                        .replace("{from}", &day(start))
                        .replace("{to}", &day(last))
                })
            }
            When::Times(start, end) => {
                let from = zone.to_datetime(start);
                if from.date() > today || end <= now {
                    return None;
                }
                let first = clock(from, today);
                if start == end {
                    return Some(first);
                }
                let to = zone.to_datetime(end);
                let tomorrow = today.tomorrow().is_ok_and(|d| d == to.date());
                let last = if tomorrow && to.time() == Time::midnight() {
                    "24:00".to_string()
                } else {
                    clock(to, today)
                };
                Some(format!("{first}〜{last}"))
            }
        }
    }

    /// Its words in the print of the record, each day with its year.
    fn whole(self, zone: &TimeZone) -> String {
        let day = |d: Date| d.strftime("%Y年%-m月%-d日").to_string();
        match self {
            When::Days(start, end) => {
                let last = end.yesterday().unwrap_or(end);
                let all_day = text::fixed("laid_event_all_day");
                if start == last {
                    return format!("{} {all_day}", day(start));
                }
                format!("{}〜{} {all_day}", day(start), day(last))
            }
            When::Times(start, end) => {
                let (from, to) = (zone.to_datetime(start), zone.to_datetime(end));
                let first = format!("{} {}", day(from.date()), from.strftime("%-H:%M"));
                if start == end {
                    return first;
                }
                if from.date() == to.date() {
                    return format!("{first}〜{}", to.strftime("%-H:%M"));
                }
                format!("{first}〜{} {}", day(to.date()), to.strftime("%-H:%M"))
            }
        }
    }
}

fn day(date: Date) -> String {
    date.strftime("%-m月%-d日").to_string()
}

/// A time of day, with its day where that is not `today`.
fn clock(at: DateTime, today: Date) -> String {
    let time = at.strftime("%-H:%M");
    if at.date() == today {
        return time.to_string();
    }
    format!("{} {time}", day(at.date()))
}

/// An event as its row holds it.
struct Kept {
    when: When,
    title: String,
    place: String,
}

impl Kept {
    fn of(detail: &str) -> Result<Kept, Error> {
        let wrong = |why: String| Error::Config(format!("a recorded event does not read: {why}"));
        let detail: Value = serde_json::from_str(detail).map_err(|e| wrong(e.to_string()))?;
        let when = if detail.get("all_day") == Some(&Value::Bool(true)) {
            let start = date(&detail, "start").map_err(wrong)?;
            When::Days(start, date(&detail, "end").map_err(wrong)?)
        } else {
            let start = time(&detail, "start").map_err(wrong)?;
            When::Times(start, time(&detail, "end").map_err(wrong)?)
        };
        Ok(Kept {
            when,
            title: word(&detail, "title").map_err(wrong)?.to_string(),
            place: word(&detail, "place").map_err(wrong)?.to_string(),
        })
    }
}

/// Brings the record to what the file said, in one transaction. A file that gives no good fetch leaves
/// the events and the time of the last one, and takes the reason that went with it away, as
/// `mail_fetch.rs` does.
fn record(
    conn: &Connection,
    found: &Result<File, (Unknown, String)>,
    now: Timestamp,
) -> Result<(), Error> {
    // The write lock from the start: a forget of another process is before the look at `deleted` or
    // after the rows.
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    match found {
        Ok(file) => {
            let word = file.fetched.failing.map_or("", Failing::word);
            let mut standing = Vec::new();
            for row in &file.rows {
                let forgotten: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM deleted
                                    WHERE account = ?1 AND source = ?2 AND source_ref = ?3)",
                    params![ACCOUNT, SOURCE, row.source_ref],
                    |r| r.get(0),
                )?;
                if forgotten {
                    continue;
                }
                tx.execute(
                    "INSERT OR IGNORE INTO source_observation
                         (account, source, source_ref, version, body, detail, observed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        ACCOUNT,
                        SOURCE,
                        row.source_ref,
                        row.version,
                        row.notes,
                        row.detail,
                        now.to_string()
                    ],
                )?;
                if row.stands {
                    standing.push((&row.source_ref, &row.version));
                }
            }
            let (from, to) = (file.period.0.to_string(), file.period.1.to_string());
            let stand = json!({"from": from, "to": to, "events": standing});
            connector::set_position(&tx, ACCOUNT, CONNECTOR, &stand.to_string())?;
            connector::record_read(&tx, ACCOUNT, FETCH, Some(word), file.fetched.last_good)?;
        }
        Err((why, _)) => {
            let word = match why {
                Unknown::Never(Some(failing)) => failing.word(),
                _ => "",
            };
            let last = connector::read_back(&tx, ACCOUNT, FETCH)?.and_then(|r| r.last_read_at);
            if let Some(at) = last {
                connector::record_read(&tx, ACCOUNT, FETCH, Some(word), at)?;
            }
        }
    }
    Ok(tx.commit()?)
}

/// The (`source_ref`, `version`) of an event.
type Key = (String, String);

/// The events that stand, and the period they are of; `None` before the first good file.
fn standing(conn: &Connection) -> Result<Option<(Period, Vec<Key>)>, Error> {
    let position = connector::position(conn, ACCOUNT, CONNECTOR)?;
    if position.is_empty() {
        return Ok(None);
    }
    let wrong = |why: String| Error::Config(format!("the list of the events does not read: {why}"));
    let mut stand: Value = serde_json::from_str(&position).map_err(|e| wrong(e.to_string()))?;
    let period = period(&stand).map_err(wrong)?;
    let events = serde_json::from_value(stand["events"].take());
    Ok(Some((period, events.map_err(|e| wrong(e.to_string()))?)))
}

/// Whether `period` holds the day `now` falls on in `zone` from `now` to its end.
fn covers((from, to): Period, now: Timestamp, zone: &TimeZone) -> Result<bool, Error> {
    let end = zone.to_datetime(now).date().tomorrow();
    let end = end.and_then(|next| zone.to_timestamp(next.to_datetime(Time::midnight())));
    let end = end.map_err(|e| Error::Config(format!("the day has no end: {e}")))?;
    Ok(from <= now && end <= to)
}

/// The events of the day `now` falls on in `zone`, and how old they are; `limit` is from when on that
/// is said.
fn today(
    conn: &Connection,
    now: Timestamp,
    zone: &TimeZone,
    limit: Duration,
) -> Result<Today, Error> {
    let date = zone.to_datetime(now).date();
    let (covered, keys) = match standing(conn)? {
        Some((period, keys)) => (covers(period, now, zone)?, keys),
        None => (false, Vec::new()),
    };
    let mut found = Vec::new();
    for (source_ref, version) in keys {
        // No row: it was forgotten.
        let detail: Option<String> = conn
            .query_row(
                "SELECT detail FROM source_observation
                 WHERE account = ?1 AND source = ?2 AND source_ref = ?3 AND version = ?4",
                params![ACCOUNT, SOURCE, source_ref, version],
                |r| r.get(0),
            )
            .optional()?;
        let Some(kept) = detail.as_deref().map(Kept::of).transpose()? else {
            continue;
        };
        if let Some(when) = kept.when.on(date, now, zone) {
            found.push((kept.when, kept.title, kept.place, when));
        }
    }
    // Those of whole days first, then by start, end and title.
    found.sort();
    let events = found
        .into_iter()
        .map(|(_, title, place, when)| Listed { when, title, place })
        .collect();
    let last = connector::read_back(conn, ACCOUNT, FETCH)?.and_then(|r| r.last_read_at);
    let as_of = match last {
        None => AsOf::Unknown,
        Some(at) => {
            let age = now.duration_since(at);
            if !age.is_negative() && age.unsigned_abs() >= limit {
                AsOf::Old(later::local(at, zone))
            } else if covered {
                AsOf::Fresh
            } else {
                AsOf::Unknown
            }
        }
    };
    Ok(Today { events, as_of })
}

impl<D: Discord, M: Model> Bot<D, M> {
    /// Sets the file with the events (`KUREHA_CALENDAR`); `None`, the default, reads none.
    pub fn set_calendar(&self, path: Option<PathBuf>) {
        *self.inner.calendar.path.lock().unwrap() = path;
    }

    fn calendar(&self) -> Option<PathBuf> {
        self.inner.calendar.path.lock().unwrap().clone()
    }

    /// Reads the file with the events every five minutes, until the task is dropped, and tells the
    /// person when it does not read or its program stopped. With none set it takes what the record holds
    /// of the connector out and ends.
    pub async fn calendar_loop(&self) {
        let Some(events) = self.inner.events.clone() else {
            return;
        };
        if self.calendar().is_none() {
            let done = tokio::task::spawn_blocking(move || {
                events.with_conn(|conn| {
                    connector::keep_only(conn, ACCOUNT, CONNECTOR, &[])?;
                    connector::keep_only(conn, ACCOUNT, FETCH, &[])
                })
            })
            .await;
            if let Ok(Err(e)) = done {
                self.inner.log.line(&format!(
                    "could not take the calendar's times out of the record: {e}"
                ));
            }
            return;
        }
        loop {
            self.read_calendar(&events).await;
            let calendar = |fetches: Option<Fetches>| fetches == Some(Fetches::Calendar);
            let written = self.inner.calendar.written.clone();
            self.tell_stale_of(calendar, written).await;
            tokio::time::sleep(EVERY).await;
        }
    }

    /// One read of the loop.
    async fn read_calendar(&self, events: &Arc<EventLog>) {
        if let Some(Err(e)) = self.take_calendar(events, |_| Ok(())).await {
            self.inner
                .log
                .line(&format!("could not write the events down: {e}"));
        }
    }

    /// The events for a morning list made at `now`, after a read of the file; an error of the record is
    /// one, as a list without them would say that there are none.
    pub(super) async fn events_for_list(
        &self,
        events: &Arc<EventLog>,
        now: Timestamp,
        zone: &TimeZone,
    ) -> Result<Today, String> {
        let (zone, limit) = (zone.clone(), self.stale_limit());
        let listed = move |conn: &Connection| today(conn, now, &zone, limit);
        let today = self.take_calendar(events, listed).await;
        today.unwrap_or_else(|| Ok(Today::unset()))
    }

    /// Reads the file into the record and gives what `then` finds in the record afterwards; `None` with no
    /// file set. What is wrong with the file goes to the log and, past the unreadable limit, to the person:
    /// by every read, so that no warning goes out that a later read has found untrue.
    async fn take_calendar<T: Send + 'static>(
        &self,
        events: &Arc<EventLog>,
        then: impl FnOnce(&Connection) -> Result<T, Error> + Send + 'static,
    ) -> Option<Result<T, String>> {
        let path = self.calendar()?;
        let reading = self.inner.calendar.gate.lock().await;
        let (events, written) = (events.clone(), self.inner.calendar.written.clone());
        let now = self.inner.now();
        let done = tokio::task::spawn_blocking(move || {
            let found = read(&path, now);
            let then = events.with_conn(|conn| {
                // As in `mail_fetch.rs`: the sender asks for the mark and the row under this lock.
                written.store(false, Ordering::SeqCst);
                record(conn, &found, now)?;
                written.store(true, Ordering::SeqCst);
                then(conn)
            });
            (found.map(|file| file.fetched.last_good), then)
        });
        let (found, then) = match done.await {
            Ok(done) => done,
            Err(e) => return Some(Err(e.to_string())),
        };
        let found = found.map_err(|(why, detail)| {
            self.inner.log.line(&format!(
                "the file with the events gives no good fetch: {detail}"
            ));
            why
        });
        // Marked in the order of the reads; told after them, as Discord can take its time.
        let due = self.mark_fetch(Fetches::Calendar, found);
        drop(reading);
        if due {
            self.tell_fetch(Fetches::Calendar, found).await;
        }
        Some(then.map_err(|e| e.to_string()))
    }
}

/// `line`, which names the systems that are connected, with the calendar named too when it is.
pub fn named(line: &str, connected: bool) -> String {
    const NONE: &str = "なし";
    match (connected, line.strip_suffix(NONE)) {
        (false, _) => line.to_string(),
        (true, Some(head)) => format!("{head}{NAME}"),
        (true, None) => format!("{line}、{NAME}"),
    }
}

/// `s` with nothing in it that a terminal obeys or does not show.
fn plain(s: &str) -> String {
    let mut s: String = s.chars().filter(|c| !c.is_control()).collect();
    // Without one of them, another may no longer be part of a sign that is drawn.
    loop {
        let hidden: HashSet<usize> = hidden_in(&s, Place::Line)
            .into_iter()
            .map(|(at, _)| at)
            .collect();
        if hidden.is_empty() {
            return s;
        }
        let shown = s.char_indices().filter(|(at, _)| !hidden.contains(at));
        s = shown.map(|(_, c)| c).collect();
    }
}

/// Every event of the record, one version each: the one that stands, else the newest.
fn list(conn: &Connection, zone: &TimeZone) -> Result<String, Error> {
    let standing = standing(conn)?.map(|(_, keys)| keys);
    let standing: HashSet<Key> = standing.into_iter().flatten().collect();
    let mut rows = conn.prepare(
        "SELECT source_ref, version, detail FROM source_observation
         WHERE account = ?1 AND source = ?2 ORDER BY id",
    )?;
    let rows = rows
        .query_map(params![ACCOUNT, SOURCE], |r| {
            Ok(((r.get(0)?, r.get(1)?), r.get(2)?))
        })?
        .collect::<Result<Vec<((String, String), String)>, _>>()?;
    let mut events: BTreeMap<String, (bool, String)> = BTreeMap::new();
    for (key, detail) in rows {
        let stands = standing.contains(&key);
        let earlier = events.get(&key.0).is_some_and(|(stood, _)| *stood);
        if stands || !earlier {
            events.insert(key.0, (stands, detail));
        }
    }
    if events.is_empty() {
        return Ok(format!("{}\n", text::fixed("calendar_none")));
    }
    let mut lines = Vec::new();
    for (source_ref, (_, detail)) in events {
        let kept = Kept::of(&detail)?;
        let title = match plain(&kept.title) {
            title if title.trim().is_empty() => text::fixed("laid_event_unnamed").to_string(),
            title => title,
        };
        let place = match plain(&kept.place) {
            place if place.trim().is_empty() => String::new(),
            place => format!(" ・ {place}"),
        };
        let first = match kept.when {
            When::Days(start, _) => zone.to_timestamp(start.to_datetime(Time::midnight())),
            When::Times(start, _) => Ok(start),
        };
        let line = format!(
            "{} {title}{place}\n  ref: {source_ref}\n",
            kept.when.whole(zone)
        );
        lines.push((first.unwrap_or(Timestamp::MIN), line));
    }
    lines.sort();
    Ok(lines.into_iter().map(|(_, line)| line).collect())
}

/// `kureha calendar`: prints every event of the record, with the ref that `kureha forget` takes.
pub fn print(db: &Path, zone: &TimeZone) -> Result<(), Error> {
    let text = list(&store::open(db)?, zone)?;
    std::io::Write::write_all(&mut std::io::stdout().lock(), text.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::health::HealthDm;
    use super::super::{
        Children, Clock, Config, InteractionRef, ModelError, Outgoing, StderrLog, mail_fetch,
    };
    use super::*;

    const NOW: &str = "2027-01-04T00:00:00Z";

    fn folder(name: &str) -> PathBuf {
        let dir = format!("kureha-calendar-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(dir);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(path: &Path, from: &str, to: &str) {
        let file = json!({"interface": 1, "last_good": NOW, "failing": null,
                          "from": from, "to": to, "events": []});
        std::fs::write(path, file.to_string()).unwrap();
    }

    /// An empty list of events says that there are none only for a day the file is about.
    #[test]
    fn a_period_without_the_rest_of_the_day_leaves_its_events_unknown() {
        let dir = folder("period");
        let conn = store::open(&dir.join("kureha.db")).unwrap();
        let path = dir.join("calendar.json");
        let zone = TimeZone::get("Asia/Tokyo").unwrap();
        // 09:00 there; the day ends at 15:00 UTC.
        let now: Timestamp = NOW.parse().unwrap();
        for (from, to, known) in [
            (NOW, "2027-01-04T15:00:00Z", AsOf::Fresh),
            ("2027-01-01T00:00:00Z", "2027-01-18T00:00:00Z", AsOf::Fresh),
            (NOW, "2027-01-04T14:59:59Z", AsOf::Unknown),
            (
                "2027-01-04T00:00:01Z",
                "2027-01-18T00:00:00Z",
                AsOf::Unknown,
            ),
            (
                "2027-01-04T15:00:00Z",
                "2027-01-05T15:00:00Z",
                AsOf::Unknown,
            ),
            (
                "2027-01-01T00:00:00Z",
                "2027-01-03T00:00:00Z",
                AsOf::Unknown,
            ),
        ] {
            put(&path, from, to);
            record(&conn, &read(&path, now), now).unwrap();
            let today = today(&conn, now, &zone, Duration::from_secs(3600)).unwrap();
            assert_eq!(today.as_of, known, "{from} to {to}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A Discord that never says which channel the person's is.
    struct Idle;

    impl Discord for Idle {
        async fn open_dm(&self, _: u64) -> Result<u64, String> {
            std::future::pending().await
        }
        async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
            Ok(())
        }
        async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
            Ok(())
        }
        async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
            Ok(())
        }
        async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
            Ok(())
        }
    }

    impl Model for Idle {
        async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
            Ok(String::new())
        }
    }

    impl Clock for Idle {
        fn now(&self) -> Timestamp {
            NOW.parse().unwrap()
        }
    }

    /// The sender asks the health marks just before a warning goes: a read for the list counts there as one
    /// of the loop does, also while the DM of an earlier read waits for Discord.
    #[tokio::test]
    async fn a_read_for_the_list_takes_an_untrue_warning_back() {
        let dir = folder("health");
        let events = Arc::new(EventLog::open(&dir.join("kureha.db")).unwrap());
        let config = Config {
            person: 1,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        };
        let log = Arc::new(StderrLog);
        let bot = Bot::with_events(config, Arc::new(Idle), Idle, log, events.clone());
        bot.set_clock(Arc::new(Idle));
        bot.set_unreadable_limit(Duration::ZERO);
        let path = dir.join("calendar.json");
        bot.set_calendar(Some(path.clone()));
        let warning = HealthDm {
            source: FETCH.into(),
            warning: true,
        };
        let instant = tokio::time::Instant::now;
        let missing = Unknown::Missing;
        let health = &bot.inner.health;
        health.lock().unwrap().failed_for(FETCH, missing, instant());
        assert!(health.lock().unwrap().hand_over(&warning, instant()));

        let now: Timestamp = NOW.parse().unwrap();
        // The file is there and does not read: another reason, whose warning waits for Discord.
        std::fs::write(&path, "{}").unwrap();
        let (first, ev) = (bot.clone(), events.clone());
        let first =
            tokio::spawn(async move { first.events_for_list(&ev, now, &TimeZone::UTC).await });
        tokio::time::timeout(Duration::from_secs(20), async {
            while !health.lock().unwrap().still_for(FETCH, Unknown::Content) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the first read marks its reason");
        assert!(!health.lock().unwrap().still_for(FETCH, missing));
        // It reads again.
        put(&path, NOW, "2027-01-18T00:00:00Z");
        let utc = TimeZone::UTC;
        let second = bot.events_for_list(&events, now, &utc);
        let second = tokio::time::timeout(Duration::from_secs(20), second).await;
        second.expect("the second read waits for no DM").unwrap();
        assert!(!first.is_finished(), "the first still waits for Discord");
        first.abort();
        assert!(!health.lock().unwrap().hand_over(&warning, instant()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_the_log_says_of_a_time_ahead_holds_no_word_of_the_file() {
        let file = json!({"interface": 1, "last_good": "2027-02-03T04:05:06Z", "failing": null});
        let (_, why) = mail_fetch::last_fetch(&file, NOW.parse().unwrap()).unwrap_err();
        assert!(!why.contains("2027"), "{why}");
    }
}
