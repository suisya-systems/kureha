//! Awaited replies (kureha#101): a mail thread whose newest message the person wrote, and nobody
//! answered for the set number of days, is listed in the morning list.
//!
//! The program works it out from the rows of `source_observation` (source `mail`) and their
//! `detail` (see `mail.rs`) alone: no model decides what is awaited, no body is read, and an
//! expired body changes nothing. At each list slot the bot first reads the Maildir folder
//! (`KUREHA_MAIL_DIR`, when set) into the record, then lists what is awaited.
//!
//! Settings: `KUREHA_MAIL_SELF` (the person's addresses, separated by commas; with none, nothing
//! is awaited, since the program does not guess who the person is) and `KUREHA_AWAITED_DAYS`
//! (default 3). A thread whose newest message is older than the window
//! (`KUREHA_MAIL_WINDOW_DAYS`, see `mail.rs`) is not listed.

use super::layout::said;
use super::mail_fetch::{Failing, Fetches};
use super::{Bot, Discord, Model, connector, mail};
use crate::Error;
use crate::store::EventLog;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use rusqlite::{Connection, params};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The setting that names the person's own addresses.
pub const SELF_SETTING: &str = "KUREHA_MAIL_SELF";
/// The setting for the number of days after which a thread is awaited.
pub const DAYS_SETTING: &str = "KUREHA_AWAITED_DAYS";
/// The days unless the setting says otherwise.
pub const DEFAULT_DAYS: i64 = 3;

/// The longest the thread key of a line is shown.
const KEY_LIMIT: usize = 60;
/// The most characters of one line.
const LINE_LIMIT: usize = 120;

/// What the morning list needs to read the mail and to judge a thread.
#[derive(Debug, Clone)]
pub struct Settings {
    /// The Maildir folder, or several as [`mail::folders`] reads them; `None` reads none (the
    /// record's rows are still judged).
    pub mail_dir: Option<PathBuf>,
    /// The person's own addresses, in lower case.
    pub self_addrs: Vec<String>,
    /// A thread is awaited after this many days.
    pub days: i64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            mail_dir: None,
            self_addrs: Vec::new(),
            days: DEFAULT_DAYS,
        }
    }
}

impl Settings {
    /// Reads the settings from the environment. A `KUREHA_AWAITED_DAYS` that is not a whole number
    /// of at least 1 is a configuration error naming it.
    pub fn from_env() -> Result<Self, Error> {
        let days = days_by(&|name| std::env::var_os(name))?;
        Ok(Settings {
            mail_dir: mail::setting(),
            self_addrs: self_addrs(),
            days,
        })
    }
}

/// `KUREHA_AWAITED_DAYS` from the settings `var` gives, as [`Settings::from_env`] reads it.
pub(crate) fn days_by(var: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Result<i64, Error> {
    match var(DAYS_SETTING).and_then(|v| v.into_string().ok()) {
        Some(v) if !v.trim().is_empty() => match v.trim().parse::<i64>() {
            Ok(d) if d >= 1 => Ok(d),
            _ => Err(Error::Config(format!(
                "設定 {DAYS_SETTING} は1以上の整数にしてください: {v}"
            ))),
        },
        _ => Ok(DEFAULT_DAYS),
    }
}

/// The person's own addresses from [`SELF_SETTING`], in lower case; none when it is not set.
pub fn self_addrs() -> Vec<String> {
    addresses(&std::env::var(SELF_SETTING).unwrap_or_default())
}

/// The addresses a value of [`SELF_SETTING`] names.
pub fn addresses(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|a| a.trim().to_lowercase())
        .filter(|a| !a.is_empty())
        .collect()
}

/// One thread the person awaits a reply to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Awaited {
    /// The thread key (see `mail.rs`).
    pub thread: String,
    /// When the person's last message of the thread was written.
    pub last: Timestamp,
    /// Whole days since then.
    pub days: i64,
    /// The subject of that message, without a leading reply or forward mark; `None` where none
    /// is stored (kureha#134).
    pub subject: Option<String>,
    /// The address of the newest message of the thread from anyone but the person, where one
    /// is stored.
    pub other: Option<String>,
}

/// What `awaited` keeps of a thread while it reads the rows.
struct Thread {
    last: Timestamp,
    mine: bool,
    subject: Option<String>,
    other: Option<(Timestamp, String)>,
}

/// A subject without leading `Re:`, `Fwd:` or `Fw:` marks (any case), trimmed; `None` when
/// nothing is left.
pub(super) fn plain_subject(subject: &str) -> Option<String> {
    let mut rest = subject.trim();
    loop {
        let lower = rest.to_lowercase();
        let Some(mark) = ["re:", "fwd:", "fw:"]
            .iter()
            .find(|m| lower.starts_with(*m))
        else {
            break;
        };
        // The marks are ASCII, so their length is a boundary of `rest` too.
        rest = rest[mark.len()..].trim_start();
    }
    (!rest.is_empty()).then(|| rest.to_string())
}

/// The threads of `account`'s mail that `self_addrs` wrote last and that nobody answered for
/// `days` days at `now`, longest waiting first; a thread older than
/// [`mail::DEFAULT_WINDOW_DAYS`] is left out.
pub fn awaited(
    conn: &Connection,
    account: i64,
    now: Timestamp,
    days: i64,
    self_addrs: &[String],
) -> Result<Vec<Awaited>, Error> {
    awaited_within(
        conn,
        account,
        now,
        days,
        self_addrs,
        mail::DEFAULT_WINDOW_DAYS,
    )
}

/// [`awaited`] with a window of `window` days.
pub fn awaited_within(
    conn: &Connection,
    account: i64,
    now: Timestamp,
    days: i64,
    self_addrs: &[String],
    window: i64,
) -> Result<Vec<Awaited>, Error> {
    // The latest version of each message; the body is not selected.
    let mut stmt = conn.prepare(
        "SELECT source_ref, detail FROM source_observation
         WHERE account = ?1 AND source = ?2 ORDER BY id",
    )?;
    let rows = stmt.query_map(params![account, mail::SOURCE], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut latest: HashMap<String, String> = HashMap::new();
    for row in rows {
        let (source_ref, detail) = row?;
        latest.insert(source_ref, detail);
    }
    // Per thread: its newest message (by date; on a tie another sender's counts as newer), whether
    // that message is the person's, its subject, and the newest sender who is not the person.
    let mut threads: HashMap<String, Thread> = HashMap::new();
    for detail in latest.into_values() {
        let Ok(detail) = serde_json::from_str::<serde_json::Value>(&detail) else {
            continue;
        };
        let text = |k: &str| detail.get(k).and_then(|v| v.as_str());
        let (Some(thread), Some(from)) = (text("thread"), text("from")) else {
            continue;
        };
        // A message without a valid date in `detail` is not judged: its time would be invented.
        let Some(date) = text("date").and_then(|d| d.parse::<Timestamp>().ok()) else {
            continue;
        };
        let mine = self_addrs.iter().any(|a| a == from);
        let subject = text("subject").map(str::to_string);
        let entry = threads.entry(thread.to_string()).or_insert(Thread {
            last: date,
            mine,
            subject: subject.clone(),
            other: None,
        });
        if date > entry.last || (date == entry.last && !mine) {
            entry.last = date;
            entry.mine = mine;
            entry.subject = subject;
        }
        if !mine && entry.other.as_ref().is_none_or(|(at, _)| date > *at) {
            entry.other = Some((date, from.to_string()));
        }
    }
    let mut out: Vec<Awaited> = threads
        .into_iter()
        .filter(|(_, t)| t.mine && !mail::older_than_window(t.last, now, window))
        .filter_map(|(thread, t)| {
            let waited = now.duration_since(t.last).as_hours() / 24;
            (waited >= days).then_some(Awaited {
                thread,
                last: t.last,
                days: waited,
                subject: t.subject.as_deref().and_then(plain_subject),
                other: t.other.map(|(_, a)| a),
            })
        })
        .collect();
    out.sort_by(|a, b| b.days.cmp(&a.days).then_with(|| a.thread.cmp(&b.thread)));
    Ok(out)
}

fn cut(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(limit - 1).collect();
    cut.push('…');
    cut
}

/// `text` as plain text in a Discord message: each character Discord reads as formatting, a
/// link or a mention is written with a backslash before it. The result is at most `limit`
/// characters, counting the backslashes, and is cut with `…` between whole characters.
pub(super) fn escape_cut(text: &str, limit: usize) -> String {
    let pieces: Vec<String> = text
        .chars()
        .map(|c| {
            if "\\*_~`|>#[]()<".contains(c) {
                format!("\\{c}")
            } else {
                c.to_string()
            }
        })
        .collect();
    let width = |p: &[String]| p.iter().map(|s| s.chars().count()).sum::<usize>();
    if width(&pieces) <= limit {
        return pieces.concat();
    }
    let mut kept = 0;
    let mut out = String::new();
    for piece in &pieces {
        let n = piece.chars().count();
        if kept + n > limit.saturating_sub(1) {
            break;
        }
        kept += n;
        out.push_str(piece);
    }
    out.push('…');
    out
}

fn head(n: usize, days: i64) -> String {
    format!("返信待ち {n}件（自分が最後に送って{days}日以上たったスレッド）")
}

fn line(item: &Awaited, zone: &TimeZone) -> String {
    let date = zone.to_datetime(item.last).strftime("%-m月%-d日");
    // The subject, as text, with the other party's address after it; the thread key where no
    // subject is stored. The tail is kept whole when the line is cut, so the subject is cut first.
    let tail = format!(" — {date}に送信、{}日待ち", item.days);
    let who = match (&item.subject, &item.other) {
        (Some(_), Some(other)) => format!(" ({})", escape_cut(other, KEY_LIMIT)),
        _ => String::new(),
    };
    let name = match &item.subject {
        Some(subject) => {
            let room = LINE_LIMIT
                .saturating_sub(tail.chars().count() + who.chars().count() + 1)
                .clamp(2, KEY_LIMIT);
            escape_cut(subject, room)
        }
        None => cut(&item.thread, KEY_LIMIT),
    };
    cut(&format!("・{name}{who}{tail}"), LINE_LIMIT)
}

pub(super) fn more(n: usize) -> String {
    format!("…ほか{n}件")
}

/// The section of the morning list for `list`: a heading, one line per thread, and a "more" line
/// when the lines do not fit in `budget` characters. `days` is the setting the list was made
/// with. Always at least the heading and one line are shown (the caller leaves room for them).
pub fn section(list: &[Awaited], days: i64, zone: &TimeZone, budget: usize) -> String {
    let mut text = head(list.len(), days);
    for (n, item) in list.iter().enumerate() {
        let line = format!("\n{}", line(item, zone));
        let left = list.len() - n - 1;
        let tail = if left == 0 {
            0
        } else {
            more(left).chars().count() + 1
        };
        if n > 0 && text.chars().count() + line.chars().count() + tail > budget {
            text.push('\n');
            text.push_str(&more(list.len() - n));
            return text;
        }
        text.push_str(&line);
    }
    text
}

/// How often the mail folder is read unless the setting says otherwise.
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(300);

/// When the mail folder was last read by the timer, and how often it is.
pub(super) struct MailRead {
    every: Duration,
    /// The last read the timer made; `None` while no timer runs.
    timer_last: Option<tokio::time::Instant>,
    /// How long a connector may go unread before the person is told (kureha#125).
    stale_limit: Duration,
    /// The window in days (kureha#232).
    window: i64,
    /// How long no new mail may arrive before the person is told (kureha#233).
    silent_limit: Duration,
    /// The file the fetching program writes (kureha#361, `mail_fetch.rs`).
    pub(super) status: Option<PathBuf>,
    /// The record holds what the last read of that file said. False with no such file and after a
    /// write that failed: the row can be an old one then, and nothing is told by it.
    pub(super) fetch_written: Arc<AtomicBool>,
}

impl MailRead {
    /// The window in days.
    pub(super) fn window(&self) -> i64 {
        self.window
    }
}

impl Default for MailRead {
    fn default() -> Self {
        MailRead {
            every: DEFAULT_INTERVAL,
            timer_last: None,
            stale_limit: connector::DEFAULT_LIMIT,
            window: mail::DEFAULT_WINDOW_DAYS,
            silent_limit: connector::DEFAULT_SILENT_LIMIT,
            status: None,
            fetch_written: Arc::default(),
        }
    }
}

impl<D: Discord, M: Model> Bot<D, M> {
    /// Sets how long a connector may go unread before the person is told (default 60 minutes).
    pub fn set_stale_limit(&self, limit: Duration) {
        self.inner.mail_read.lock().unwrap().stale_limit = limit;
    }

    /// One look at the connectors: each one last read longer ago than the limit, whose stale
    /// spell was not told yet, is queued as one DM. Queueing marks nothing: the outbox's sender
    /// calls [`connector::told`] once Discord took the DM, so a DM that a stop cancelled, a closed
    /// gate refused or Discord refused is told again at a later look (kureha#125). The last good
    /// fetch of the calendar is left to the calendar's own loop.
    pub async fn tell_stale(&self) {
        let written = self.inner.mail_read.lock().unwrap().fetch_written.clone();
        let mine = |fetches: Option<Fetches>| fetches != Some(Fetches::Calendar);
        self.tell_stale_of(mine, written).await;
    }

    /// How long a connector may go unread before the person is told.
    pub(super) fn stale_limit(&self) -> Duration {
        self.inner.mail_read.lock().unwrap().stale_limit
    }

    /// As [`Bot::tell_stale`], of the connectors that `mine` picks by what they are the last good
    /// fetch of. A DM about a fetch goes only while the record holds what its file said last
    /// (`written`).
    pub(super) async fn tell_stale_of(
        &self,
        mine: fn(Option<Fetches>) -> bool,
        written: Arc<AtomicBool>,
    ) {
        let Some(events) = self.inner.events.clone() else {
            return;
        };
        let limit = self.stale_limit();
        let now = self.inner.now();
        let due = tokio::task::spawn_blocking(move || {
            events.with_conn(|conn| {
                connector::stale(conn, 1, limit, now)?
                    .into_iter()
                    .map(|stale| (Fetches::of(&stale.connector), stale))
                    .filter(|(fetches, _)| mine(*fetches))
                    .map(|(fetches, stale)| {
                        // A program's file has a DM of its own, which says why.
                        let word = match fetches {
                            Some(of) => {
                                let word = connector::position(conn, 1, &stale.connector)?;
                                Some((of, word))
                            }
                            None => None,
                        };
                        Ok((stale, word))
                    })
                    .collect::<Result<Vec<_>, crate::Error>>()
            })
        })
        .await;
        let due = match due {
            Ok(Ok(due)) => due,
            Ok(Err(e)) => {
                self.inner
                    .log
                    .line(&format!("could not look for stale connectors: {e}"));
                return;
            }
            Err(_) => return,
        };
        if due.is_empty() || !self.inner.children.is_open() {
            return;
        }
        let Some(channel) = self.dm_channel().await else {
            return;
        };
        for (stale, word) in due {
            if let Some((of, word)) = word {
                if written.load(Ordering::SeqCst) {
                    let why = Failing::of(&word);
                    let msg = said::fetch_stale(of, stale.last_read_at, why, &self.inner.zone());
                    let written = written.clone();
                    let outbox = &self.inner.outbox;
                    outbox.enqueue_fetch(channel, msg, stale, word, written);
                }
                continue;
            }
            let plain = super::Outgoing::composed(connector::words(&stale));
            let msg = said::stale(&stale, &self.inner.zone(), plain);
            self.inner.outbox.enqueue_stale(channel, msg, stale);
        }
    }

    /// Sets how long no new mail may arrive before the person is told (default 24 hours).
    pub fn set_mail_silent_limit(&self, limit: Duration) {
        self.inner.mail_read.lock().unwrap().silent_limit = limit;
    }

    /// One look at whether mail still arrives (kureha#233): the DM that is due, if any, is
    /// queued. As with [`Bot::tell_stale`], the sender marks it once Discord took it. Nothing is
    /// told where the fetching program says itself when it last fetched well (kureha#361).
    pub async fn tell_silent(&self) {
        let Some(events) = self.inner.events.clone() else {
            return;
        };
        if self.mail_status().is_some() {
            return;
        }
        let limit = self.inner.mail_read.lock().unwrap().silent_limit;
        let now = self.inner.now();
        let due = tokio::task::spawn_blocking(move || {
            events.with_conn(|conn| connector::silence_due(conn, 1, limit, now))
        })
        .await;
        let dm = match due {
            Ok(Ok(Some(dm))) => dm,
            Ok(Ok(None)) | Err(_) => return,
            Ok(Err(e)) => {
                self.inner
                    .log
                    .line(&format!("could not look for new mail: {e}"));
                return;
            }
        };
        if !self.inner.children.is_open() {
            return;
        }
        let Some(channel) = self.dm_channel().await else {
            return;
        };
        let zone = self.inner.zone();
        let msg = said::silence(&dm, &zone, super::Outgoing::composed(dm.words(&zone)));
        let clock = self.inner.clock.lock().unwrap().clone();
        self.inner
            .outbox
            .enqueue_silence(channel, msg, dm, limit, clock);
    }

    /// Sets where the mail is read from and who the person is, for the morning list.
    pub fn set_awaited(&self, settings: Settings) {
        *self.inner.awaited.lock().unwrap() = settings;
    }

    /// Sets the window in days: older mail is neither stored nor listed as awaited (default
    /// [`mail::DEFAULT_WINDOW_DAYS`]).
    pub fn set_mail_window(&self, days: i64) {
        self.inner.mail_read.lock().unwrap().window = days;
    }

    /// Sets how often the mail folder is read by [`Bot::mail_loop`] (default 5 minutes).
    pub fn set_mail_interval(&self, every: Duration) {
        self.inner.mail_read.lock().unwrap().every = every;
    }

    /// Reads the mail folder (`KUREHA_MAIL_DIR`) on a timer, until the task is dropped; with no
    /// folder set, or a bot with no event log, it reads nothing and returns.
    pub async fn mail_loop(&self) {
        let Some(events) = self.inner.events.clone() else {
            return;
        };
        let connected = self.inner.awaited.lock().unwrap().mail_dir.is_some();
        if !connected || self.mail_status().is_none() {
            self.forget_fetch(&events).await;
        }
        if !connected {
            return;
        }
        if self.inner.awaited.lock().unwrap().self_addrs.is_empty() {
            self.inner.log.line(&format!(
                "{SELF_SETTING} is not set: no mail thread is judged as needing a reply"
            ));
        }
        loop {
            {
                // Held across the read: a morning list that wants the mail waits for it.
                let _reading = self.inner.mail_gate.lock().await;
                self.read_mail_into(&events, self.inner.now()).await;
                // Marked once the read is done, so a list never skips for a read in flight.
                self.inner.mail_read.lock().unwrap().timer_last = Some(tokio::time::Instant::now());
            }
            // kureha#361: before the look for what is stale, which goes by the time it gives.
            if let Some(status) = self.mail_status() {
                self.read_fetch(&events, status).await;
            }
            // kureha#125: a connector gone unread past its limit is told once per stale spell.
            self.tell_stale().await;
            // kureha#233: after the read, so mail that waited out a stop of the bot counts.
            self.tell_silent().await;
            // kureha#139: the new mail is judged after the read, outside the read's lock, so a
            // morning list does not wait for the model.
            self.judge_mail(&events).await;
            // kureha#140: then one draft for each new needs-reply matter, offered to the person.
            if let Err(e) = self.draft_matters().await {
                self.inner
                    .log
                    .line(&format!("could not write the drafts: {e}"));
            }
            let every = self.inner.mail_read.lock().unwrap().every;
            tokio::time::sleep(every).await;
        }
    }

    /// The morning list's read of the mail: waits for a read in flight, then is skipped when the
    /// timer read the folder within its interval, so the folder is not read twice in a row.
    pub(super) async fn read_mail_for_list(&self, events: &Arc<EventLog>, now: Timestamp) {
        let _reading = self.inner.mail_gate.lock().await;
        {
            let mark = self.inner.mail_read.lock().unwrap();
            if let Some(last) = mark.timer_last
                && last.elapsed() < mark.every
            {
                return;
            }
        }
        self.read_mail_into(events, now).await;
    }

    /// One read of each folder into the record. A folder's failed read is a log line and, past the
    /// unreadable limit, one DM naming the setting and the folder; it is told again only after a
    /// good read of that folder.
    async fn read_mail_into(&self, events: &Arc<EventLog>, now: Timestamp) {
        let Some(setting) = self.inner.awaited.lock().unwrap().mail_dir.clone() else {
            return;
        };
        let window = self.inner.mail_read.lock().unwrap().window;
        let ev = events.clone();
        let result = tokio::task::spawn_blocking(move || {
            ev.with_conn(|conn| {
                mail::read_all_within(conn, 1, &mail::folders(&setting), now, window)
            })
        })
        .await;
        match result {
            Ok(Ok(folders)) => {
                // The record took this read: an earlier failure of the record itself is over.
                if folders.len() > 1 {
                    self.source_read(mail::SOURCE, 0).await;
                }
                for folder in folders {
                    match folder.result {
                        Ok(_) => self.source_read(&folder.name, 0).await,
                        Err(e) => {
                            self.inner
                                .log
                                .line(&format!("could not read the mail folder: {e}"));
                            self.source_failed(&folder.name, &e).await;
                        }
                    }
                }
            }
            Ok(Err(e)) => {
                self.inner
                    .log
                    .line(&format!("could not read the mail folder: {e}"));
                self.source_failed(mail::SOURCE, &e).await;
            }
            Err(e) => self
                .inner
                .log
                .line(&format!("could not read the mail folder: {e}")),
        }
    }
}
