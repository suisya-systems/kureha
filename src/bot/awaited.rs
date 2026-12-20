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
//! (default 3).

use super::{Bot, Discord, Model, mail};
use crate::Error;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use rusqlite::{Connection, params};
use std::collections::HashMap;
use std::path::PathBuf;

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
    /// The Maildir folder; `None` reads none (the record's rows are still judged).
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
        let days = match std::env::var(DAYS_SETTING) {
            Ok(v) if !v.trim().is_empty() => match v.trim().parse::<i64>() {
                Ok(d) if d >= 1 => d,
                _ => {
                    return Err(Error::Config(format!(
                        "設定 {DAYS_SETTING} は1以上の整数にしてください: {v}"
                    )));
                }
            },
            _ => DEFAULT_DAYS,
        };
        let self_addrs = std::env::var(SELF_SETTING)
            .unwrap_or_default()
            .split(',')
            .map(|a| a.trim().to_lowercase())
            .filter(|a| !a.is_empty())
            .collect();
        Ok(Settings {
            mail_dir: mail::folder(),
            self_addrs,
            days,
        })
    }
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
}

/// The threads of `account`'s mail that `self_addrs` wrote last and that nobody answered for
/// `days` days at `now`, longest waiting first.
pub fn awaited(
    conn: &Connection,
    account: i64,
    now: Timestamp,
    days: i64,
    self_addrs: &[String],
) -> Result<Vec<Awaited>, Error> {
    // The latest version of each message; the body is not selected.
    let mut stmt = conn.prepare(
        "SELECT source_ref, detail, observed_at FROM source_observation
         WHERE account = ?1 AND source = ?2 ORDER BY id",
    )?;
    let rows = stmt.query_map(params![account, mail::SOURCE], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut latest: HashMap<String, (String, String)> = HashMap::new();
    for row in rows {
        let (source_ref, detail, observed_at) = row?;
        latest.insert(source_ref, (detail, observed_at));
    }
    // Per thread: its newest message (by date; on a tie another sender's counts as newer) and
    // whether that message is the person's.
    let mut threads: HashMap<String, (Timestamp, bool)> = HashMap::new();
    for (detail, observed_at) in latest.into_values() {
        let Ok(detail) = serde_json::from_str::<serde_json::Value>(&detail) else {
            continue;
        };
        let text = |k: &str| detail.get(k).and_then(|v| v.as_str());
        let (Some(thread), Some(from)) = (text("thread"), text("from")) else {
            continue;
        };
        let Some(date) = text("date")
            .and_then(|d| d.parse::<Timestamp>().ok())
            .or_else(|| observed_at.parse::<Timestamp>().ok())
        else {
            continue;
        };
        let mine = self_addrs.iter().any(|a| a == from);
        let entry = threads.entry(thread.to_string()).or_insert((date, mine));
        if date > entry.0 || (date == entry.0 && !mine) {
            *entry = (date, mine);
        }
    }
    let mut out: Vec<Awaited> = threads
        .into_iter()
        .filter(|(_, (_, mine))| *mine)
        .filter_map(|(thread, (last, _))| {
            let waited = now.duration_since(last).as_hours() / 24;
            (waited >= days).then_some(Awaited {
                thread,
                last,
                days: waited,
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

fn head(n: usize, days: i64) -> String {
    format!("返信待ち {n}件（自分が最後に送って{days}日以上たったスレッド）")
}

fn line(item: &Awaited, zone: &TimeZone) -> String {
    let date = zone.to_datetime(item.last).strftime("%-m月%-d日");
    cut(
        &format!(
            "・{} — {date}に送信、{}日待ち",
            cut(&item.thread, KEY_LIMIT),
            item.days
        ),
        LINE_LIMIT,
    )
}

fn more(n: usize) -> String {
    format!("…ほか{n}件")
}

/// The section of the morning list for `list`: a heading, one line per thread, and a "more" line
/// when the lines do not fit in `budget` characters. `days` is the setting the list was made
/// with. Always at least the heading and one line are shown (the caller leaves room for them).
pub(super) fn section(list: &[Awaited], days: i64, zone: &TimeZone, budget: usize) -> String {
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

impl<D: Discord, M: Model> Bot<D, M> {
    /// Sets where the mail is read from and who the person is, for the morning list.
    pub fn set_awaited(&self, settings: Settings) {
        *self.inner.awaited.lock().unwrap() = settings;
    }
}
