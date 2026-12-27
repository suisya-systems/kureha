//! `kureha week`: the week's numbers, worked out from the `event` table alone. No model is
//! called and no other table is read here; the command adds the approvals per kind
//! (`bot/track.rs`) and what became of the drafts, the missed mail and the unused days
//! (`bot/weekly.rs`), which read other tables too.
//!
//! Reading of the log:
//! - An entry is *asked* at the `asked_at=` its `observation_recorded` event carries (the event's
//!   own time for an event written before that detail existed) and *told* when the notice queued
//!   in the same write (`notice_queued`, ref `pending-dm@<time>`, or that of the entry's
//!   explanation, `store::explained_ref`) is first `notice_sent`.
//! - An entry is *gone* at the first `gone` event for its ref after its latest observation.
//! - The window is the seven days up to `until`; its cohort is the observations recorded in it.

use crate::store::{self, Event, kind};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// The week's numbers. Times are whole seconds; a median of two middle values rounds down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Week {
    pub from: Timestamp,
    pub until: Timestamp,
    /// Distinct entries whose notice was sent.
    pub told: usize,
    pub asked_to_told_median_s: Option<i64>,
    pub asked_to_told_worst_s: Option<i64>,
    pub told_to_gone_median_s: Option<i64>,
    /// Entries that went before their notice was sent (or whose notice never was).
    pub gone_before_told: usize,
    pub stops: usize,
    pub restarts: usize,
    /// Seconds the source could not be read, from `source_unreadable` to the next
    /// `source_readable`, or to the start that found it not connected (`source_off`).
    pub unreadable_s: i64,
}

struct Obs {
    reference: String,
    asked: Timestamp,
    at: Timestamp,
    gone: Option<Timestamp>,
}

fn median(v: &mut [i64]) -> Option<i64> {
    v.sort_unstable();
    let n = v.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => Some(v[n / 2]),
        _ => Some((v[n / 2 - 1] + v[n / 2]).div_euclid(2)),
    }
}

fn secs(from: Timestamp, to: Timestamp) -> i64 {
    to.duration_since(from).as_secs()
}

fn asked_at(e: &Event) -> Timestamp {
    e.detail
        .split_whitespace()
        .find_map(|w| w.strip_prefix("asked_at="))
        .and_then(|t| t.parse().ok())
        .unwrap_or(e.at)
}

/// The numbers of the seven days up to `until`, from the events in the order they were written.
pub fn compute(events: &[Event], until: Timestamp) -> Week {
    let from = until
        .checked_sub(SignedDuration::from_hours(7 * 24))
        .unwrap_or(Timestamp::MIN);
    let events: Vec<&Event> = events.iter().filter(|e| e.at <= until).collect();

    let notices = store::Told::of(&events);

    let mut obs: Vec<Obs> = Vec::new();
    let mut latest: HashMap<&str, usize> = HashMap::new();
    let (mut stops, mut starts, mut first_start) = (0, 0, None);
    let mut unreadable_s = 0;
    let mut down_since: Option<Timestamp> = None;
    // An unreadable interval, clipped to the window.
    let clipped = |since: Timestamp, end: Timestamp| {
        let (a, b) = (since.max(from), end.min(until));
        if b > a { secs(a, b) } else { 0 }
    };
    for e in &events {
        match e.kind.as_str() {
            kind::OBSERVATION_RECORDED if e.at >= from => {
                latest.insert(&e.reference, obs.len());
                obs.push(Obs {
                    reference: e.reference.clone(),
                    asked: asked_at(e),
                    at: e.at,
                    gone: None,
                });
            }
            kind::GONE => {
                if let Some(&i) = latest.get(e.reference.as_str())
                    && obs[i].gone.is_none()
                {
                    obs[i].gone = Some(e.at);
                }
            }
            kind::STOP if e.at >= from => stops += 1,
            kind::START => {
                first_start.get_or_insert(e.at);
                if e.at >= from {
                    starts += 1;
                }
            }
            kind::SOURCE_UNREADABLE => {
                down_since.get_or_insert(e.at);
            }
            kind::SOURCE_READABLE | kind::SOURCE_OFF => {
                if let Some(s) = down_since.take() {
                    unreadable_s += clipped(s, e.at);
                }
            }
            _ => {}
        }
    }
    if let Some(s) = down_since {
        unreadable_s += clipped(s, until);
    }
    // The first start ever is not a restart.
    let restarts = starts - usize::from(first_start.is_some_and(|t| t >= from));

    let (mut ask_told, mut told_gone) = (Vec::new(), Vec::new());
    let mut told_refs = HashSet::new();
    let mut gone_before_told = 0;
    for o in &obs {
        let told = notices.at(o.at, &o.reference);
        if let Some(t) = told {
            told_refs.insert(o.reference.as_str());
            ask_told.push(secs(o.asked, t));
        }
        if let Some(g) = o.gone {
            match told {
                Some(t) if g >= t => told_gone.push(secs(t, g)),
                _ => gone_before_told += 1,
            }
        }
    }
    Week {
        from,
        until,
        told: told_refs.len(),
        asked_to_told_worst_s: ask_told.iter().copied().max(),
        asked_to_told_median_s: median(&mut ask_told),
        told_to_gone_median_s: median(&mut told_gone),
        gone_before_told,
        stops,
        restarts,
        unreadable_s,
    }
}

/// A length of time as the person reads it; a dash where there is none.
fn dur(s: Option<i64>) -> String {
    let Some(s) = s else {
        return "—".to_string();
    };
    match (s / 3600, s % 3600 / 60, s % 60) {
        (0, 0, s) => format!("{s}秒"),
        (0, m, s) => format!("{m}分{s}秒"),
        (h, m, _) => format!("{h}時間{m}分"),
    }
}

/// The numbers as lines, `name<TAB>value`, in the person's conversation language (Japanese) and
/// their time zone. With `makiba` not connected its lines are left out, unless the week holds
/// something of it (kureha#413).
pub fn render(w: &Week, zone: &TimeZone, makiba: bool) -> String {
    let at = |t: Timestamp| zone.to_datetime(t).strftime("%Y-%m-%d %H:%M").to_string();
    let makiba = makiba || w.told > 0 || w.gone_before_told > 0 || w.unreadable_s > 0;
    let theirs = |lines: String| if makiba { lines } else { String::new() };
    format!(
        "期間\t{} から {} まで\n{}停止した回数\t{}回\n再起動した回数\t{}回\n{}",
        at(w.from),
        at(w.until),
        theirs(format!(
            "お知らせした makiba の判断待ち\t{}件\n\
             依頼からお知らせまで（中央値）\t{}\n依頼からお知らせまで（最長）\t{}\n\
             お知らせから片付くまで（中央値）\t{}\nお知らせの前に片付いた判断待ち\t{}件\n",
            w.told,
            dur(w.asked_to_told_median_s),
            dur(w.asked_to_told_worst_s),
            dur(w.told_to_gone_median_s),
            w.gone_before_told,
        )),
        w.stops,
        w.restarts,
        theirs(format!(
            "makiba を読めなかった時間\t{}\n",
            dur(Some(w.unreadable_s))
        ))
    )
}

/// The same numbers as JSON; a time that has no value is `null`.
pub fn to_json(w: &Week) -> Value {
    json!({
        "from": w.from.to_string(),
        "until": w.until.to_string(),
        "told": w.told,
        "asked_to_told_median_s": w.asked_to_told_median_s,
        "asked_to_told_worst_s": w.asked_to_told_worst_s,
        "told_to_gone_median_s": w.told_to_gone_median_s,
        "gone_before_told": w.gone_before_told,
        "stops": w.stops,
        "restarts": w.restarts,
        "source_unreadable_s": w.unreadable_s,
    })
}
