//! What `kureha week` says beside makiba's times (kureha#234): what became of the drafts, the mail
//! threads that were missed, and the days on which the person did not use kureha. Counts only: no
//! subject, address or text of a mail. No model is called.
//!
//! - *Drafts*: those whose DM Discord first accepted in the week ([`approval::OFFER_SENT`]) and
//!   that are still in the record; a forgotten one is in no number. Each is in exactly one of:
//!   dismissed (its matter is `dropped`), approved after an edit, approved as it was (its latest
//!   `track_record` row), or left. All as of the week's end.
//! - *Missed*: [`needs_reply::missed`]. It is not known, rather than 0, while the person's own
//!   addresses are not set or the record holds no mail of theirs.
//! - *Unused days*: of the seven calendar days, in the person's time zone, that end with the week's
//!   end, those with no [`ACT`] event. A day is judged only when the acts of all of it were
//!   recorded: the day the bot first recorded acts ([`RECORDED`]) and a day still running count
//!   only once something was done in them. So `days_counted` can be less than seven.
//!
//! This module alone writes the two events, with no detail: [`ACT`] at each message and button
//! press of the person's own DM and at each page of kureha's they opened or sent a form of.

use super::{approval, needs_reply};
use crate::Error;
use crate::store::{self, EventLog};
use crate::week::Week;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// The event of something the person did; ref `button`, `message` or `page`, no detail.
pub const ACT: &str = "person_act";
/// The event written once, at the first start of a kureha that records [`ACT`].
pub const RECORDED: &str = "person_act_recorded";

/// The one account there is.
const ACCOUNT: i64 = 1;

/// The calendar days looked at.
const DAYS: i64 = 7;

// The week's texts, in the person's conversation language (Japanese).
const DRAFTS: &str = "今週はじめてお見せした返信の下書き";
const AS_IS: &str = "　そのまま承認";
const EDITED: &str = "　直して承認";
const DISMISSED: &str = "　返信不要にした";
const LEFT: &str = "　承認も返信不要もしていない";
const MISSED: &str = "見落とし（kureha が返信が必要と挙げる前に、ご自分で返信したスレッド）";
const NO_ADDRESS: &str =
    "分かりません（ご自分のアドレスを KUREHA_MAIL_SELF に設定すると数えられます）";
const NO_OWN_MAIL: &str =
    "分かりません（ご自分が送ったメールが、kureha の読むフォルダに見つかりません）";
const UNUSED: &str = "kureha を使わなかった日（ボタンもDMも画面も使わなかった日）";

/// Records that the person did something (`what` is `button` or `message`), in a task of its own,
/// so that the answer to it does not wait.
pub(super) fn acted(events: Arc<EventLog>, what: &'static str, now: Timestamp) {
    tokio::spawn(async move {
        if let Err(e) = events.with_conn(|c| store::append(c, now, ACT, what, "")) {
            eprintln!("kureha: could not write the {ACT} event: {e}");
        }
    });
}

/// Records that the person opened a page of kureha's, or sent a form of one, when the answer's
/// `status` says that they did (a refused request is nobody's act).
pub(super) fn page_answered(db: &Path, status: u16, now: Timestamp) {
    if !matches!(status, 200 | 409) {
        return;
    }
    let written = Connection::open(db).map_err(Error::from).and_then(|c| {
        c.busy_timeout(Duration::from_secs(5))?;
        store::append(&c, now, ACT, "page", "")
    });
    if let Err(e) = written {
        eprintln!("kureha: could not write the {ACT} event: {e}");
    }
}

/// Marks, once, from when the person's acts are recorded. Called at the bot's start.
pub fn on_start(conn: &Connection, now: Timestamp) -> Result<(), Error> {
    if first(conn, RECORDED)?.is_none() {
        store::append(conn, now, RECORDED, "bot", "")?;
    }
    Ok(())
}

fn first(conn: &Connection, kind: &str) -> Result<Option<Timestamp>, Error> {
    let at: Option<String> = conn
        .query_row(
            "SELECT at FROM event WHERE kind = ?1 ORDER BY id LIMIT 1",
            [kind],
            |r| r.get(0),
        )
        .optional()?;
    Ok(at.and_then(|t| t.parse().ok()))
}

/// What became of the drafts first shown in the week.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Drafts {
    pub offered: usize,
    pub approved_as_is: usize,
    pub approved_edited: usize,
    pub dismissed: usize,
    pub left: usize,
}

/// The numbers this module adds to the week's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Numbers {
    pub drafts: Drafts,
    pub missed: needs_reply::Missed,
    pub unused_days: usize,
    /// The days that could be judged.
    pub days_counted: usize,
}

fn drafts(conn: &Connection, week: &Week) -> Result<Drafts, Error> {
    let shown: Vec<(i64, String)> = conn
        .prepare("SELECT CAST(\"ref\" AS INTEGER), at FROM event WHERE kind = ?1 ORDER BY id")?
        .query_map([approval::OFFER_SENT], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut first_shown: BTreeMap<i64, Timestamp> = BTreeMap::new();
    for (draft, at) in shown {
        if let Ok(at) = at.parse::<Timestamp>() {
            first_shown
                .entry(draft)
                .and_modify(|t| *t = at.min(*t))
                .or_insert(at);
        }
    }
    let by_end = |at: Option<String>| {
        at.and_then(|t| t.parse::<Timestamp>().ok())
            .is_some_and(|t| t <= week.until)
    };
    let mut matter = conn.prepare(
        "SELECT m.state, m.closed_at FROM draft d
         JOIN matter m ON m.id = d.matter_id AND m.account = d.account
         WHERE d.account = ?1 AND d.id = ?2",
    )?;
    let mut track = conn.prepare(
        "SELECT edited, at FROM track_record WHERE account = ?1 AND draft_id = ?2 ORDER BY id DESC",
    )?;
    let mut out = Drafts::default();
    for (draft, at) in first_shown {
        if at < week.from || at > week.until {
            continue;
        }
        let found: Option<(String, Option<String>)> = matter
            .query_row(params![ACCOUNT, draft], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((state, closed_at)) = found else {
            continue;
        };
        out.offered += 1;
        if state == "dropped" && by_end(closed_at) {
            out.dismissed += 1;
            continue;
        }
        let approvals: Vec<(bool, Option<String>)> = track
            .query_map(params![ACCOUNT, draft], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        match approvals.into_iter().find(|(_, at)| by_end(at.clone())) {
            Some((true, _)) => out.approved_edited += 1,
            Some((false, _)) => out.approved_as_is += 1,
            None => out.left += 1,
        }
    }
    Ok(out)
}

/// The unused days and the days that could be judged.
fn unused(conn: &Connection, week: &Week, zone: &TimeZone) -> Result<(usize, usize), Error> {
    let day = |t: Timestamp| zone.to_datetime(t).date();
    let acts: BTreeSet<_> = conn
        .prepare("SELECT at FROM event WHERE kind = ?1")?
        .query_map([ACT], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?
        .iter()
        .filter_map(|t| t.parse::<Timestamp>().ok())
        .filter(|t| *t <= week.until)
        .map(day)
        .collect();
    let recorded = first(conn, RECORDED)?.map(day);
    // The last day the week holds something of: at midnight sharp, the day before.
    let last_instant = week.until.checked_sub(1.nanosecond()).unwrap_or(week.until);
    let last = day(last_instant);
    let last_is_over = day(week.until) > last;
    let (mut unused, mut counted) = (0, 0);
    for back in 0..DAYS {
        let Ok(d) = last.checked_sub(back.days()) else {
            break;
        };
        if acts.contains(&d) {
            counted += 1;
        } else if recorded.is_some_and(|r| r < d) && (d != last || last_is_over) {
            counted += 1;
            unused += 1;
        }
    }
    Ok((unused, counted))
}

/// The numbers of `week`, from the record alone.
pub fn numbers(
    conn: &Connection,
    week: &Week,
    self_addrs: &[String],
    zone: &TimeZone,
) -> Result<Numbers, Error> {
    let (unused_days, days_counted) = unused(conn, week, zone)?;
    Ok(Numbers {
        drafts: drafts(conn, week)?,
        missed: needs_reply::missed(conn, ACCOUNT, self_addrs, week.from, week.until)?,
        unused_days,
        days_counted,
    })
}

/// Whether the week says anything of mail (kureha#413): mail is `connected`, a draft was shown in
/// the week, or the record holds a mail.
pub fn shows_mail(conn: &Connection, n: &Numbers, connected: bool) -> Result<bool, Error> {
    if connected || n.drafts.offered > 0 {
        return Ok(true);
    }
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM source_observation WHERE account = ?1 AND source = ?2)",
        params![ACCOUNT, super::mail::SOURCE],
        |r| r.get(0),
    )?)
}

/// The numbers as lines, `name<TAB>value`; without `mail`, the unused days alone.
pub fn render(n: &Numbers, mail: bool) -> String {
    let unused = format!(
        "{UNUSED}\t{}日（数えられた{}日のうち）\n",
        n.unused_days, n.days_counted
    );
    if !mail {
        return unused;
    }
    let d = &n.drafts;
    let missed = match n.missed {
        needs_reply::Missed::Threads(n) => format!("{n}件"),
        needs_reply::Missed::NoAddress => NO_ADDRESS.to_string(),
        needs_reply::Missed::NoOwnMail => NO_OWN_MAIL.to_string(),
    };
    format!(
        "{DRAFTS}\t{}件\n{AS_IS}\t{}件\n{EDITED}\t{}件\n{DISMISSED}\t{}件\n{LEFT}\t{}件\n\
         {MISSED}\t{missed}\n{unused}",
        d.offered, d.approved_as_is, d.approved_edited, d.dismissed, d.left,
    )
}

/// Adds the numbers to what `kureha week` prints (`text` is the JSON object when `json`, which
/// keeps every key whatever `mail` says).
pub fn append(n: &Numbers, mail: bool, json: bool, text: String) -> Result<String, Error> {
    if !json {
        return Ok(format!("{text}{}", render(n, mail)));
    }
    let mut v: Value = serde_json::from_str(&text)?;
    let d = &n.drafts;
    v["drafts"] = json!({
        "offered": d.offered,
        "approved_as_is": d.approved_as_is,
        "approved_edited": d.approved_edited,
        "dismissed": d.dismissed,
        "left": d.left,
    });
    v["missed"] = match n.missed {
        needs_reply::Missed::Threads(n) => json!(n),
        needs_reply::Missed::NoAddress | needs_reply::Missed::NoOwnMail => Value::Null,
    };
    v["unused_days"] = json!(n.unused_days);
    v["days_counted"] = json!(n.days_counted);
    Ok(format!("{}\n", serde_json::to_string_pretty(&v)?))
}
