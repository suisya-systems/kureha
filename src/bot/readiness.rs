//! `kureha ready`: whether kureha has lived long enough to be trusted with the person's answers,
//! counted from the `event` table alone. No model is called and no other table is read.
//!
//! The count is met when, over the whole record up to now: at least `told` entries were told,
//! at most `lost_max` were lost, at least `restarts` restarts were survived, and the median time
//! from asked to told is under `median_s` seconds. Every number is a setting with a default
//! (`KUREHA_READY_TOLD` 20, `KUREHA_READY_LOST` 0, `KUREHA_READY_RESTARTS` 3,
//! `KUREHA_READY_MEDIAN_SECONDS` 120).
//!
//! - *Told*: distinct entries whose notice (`notice_queued` at the observation's time) was
//!   `notice_sent`.
//! - *Lost*: distinct entries that went (`gone`) without any notice of them sent, and were never
//!   told; and entries still open and untold whose age since asked is past `median_s` (the time a
//!   telling must meet). A younger open untold entry is *waiting*: shown, not counted lost.
//! - The time the person had the source turned off (`store::TURNED_OFF` to `store::TURNED_BACK`)
//!   ages no entry, and one that went in it is lost only when it was already too old by then
//!   (kureha#411).
//! - *Restarts survived*: `start` events after the first one in the record.
//! - Asked is the `asked_at=` of the observation (its own time when absent); told is the first
//!   `notice_sent` of its notice.
//!
//! An empty record, or one with no told entry, never passes: a median of nothing is not "under".

use crate::Error;
use crate::store::{self, Event, kind};
use jiff::{SignedDuration, Timestamp};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// The four settings of the count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Targets {
    pub told: usize,
    pub lost_max: usize,
    pub restarts: usize,
    pub median_s: i64,
}

impl Default for Targets {
    fn default() -> Self {
        Targets {
            told: 20,
            lost_max: 0,
            restarts: 3,
            median_s: 120,
        }
    }
}

fn setting<T: std::str::FromStr>(name: &str, default: T) -> Result<T, Error> {
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => v
            .trim()
            .parse()
            .map_err(|_| Error::Config(format!("{name} は整数ではありません"))),
        _ => Ok(default),
    }
}

impl Targets {
    /// The defaults, each replaced by its environment setting when set.
    pub fn from_env() -> Result<Self, Error> {
        let d = Targets::default();
        Ok(Targets {
            told: setting("KUREHA_READY_TOLD", d.told)?,
            lost_max: setting("KUREHA_READY_LOST", d.lost_max)?,
            restarts: setting("KUREHA_READY_RESTARTS", d.restarts)?,
            median_s: setting("KUREHA_READY_MEDIAN_SECONDS", d.median_s)?,
        })
    }
}

/// What the record shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Numbers {
    pub told: usize,
    /// Entries that went without being told.
    pub lost: usize,
    /// Entries open and untold, of any age.
    pub waiting: usize,
    /// Seconds from asked to `until`, of each entry counted in `waiting`, without those the source
    /// was turned off for.
    pub waiting_ages_s: Vec<i64>,
    /// The same up to when it went, of each entry that went untold while the source was turned off;
    /// not counted in `lost`.
    pub off_ages_s: Vec<i64>,
    pub restarts: usize,
    pub median_s: Option<i64>,
}

impl Numbers {
    /// Lost as the count judges it: the entries that went untold, and the open ones not told
    /// within the time a telling must meet (`median_s`), as well as those that were past it when the
    /// source was turned off and went meanwhile. Such a stuck entry fails readiness instead of
    /// waiting for ever.
    pub fn lost_by(&self, t: &Targets) -> usize {
        let late = self.off_ages_s.iter().filter(|a| **a > t.median_s);
        self.lost + self.stuck_by(t) + late.count()
    }

    /// Entries open and untold that are still younger than `median_s`.
    pub fn waiting_by(&self, t: &Targets) -> usize {
        self.waiting - self.stuck_by(t)
    }

    fn stuck_by(&self, t: &Targets) -> usize {
        self.waiting_ages_s
            .iter()
            .filter(|a| **a > t.median_s)
            .count()
    }
}

fn asked_at(e: &Event) -> Timestamp {
    e.detail
        .split_whitespace()
        .find_map(|w| w.strip_prefix("asked_at="))
        .and_then(|t| t.parse().ok())
        .unwrap_or(e.at)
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

/// The numbers from the events (in the order written) up to `until`.
pub fn count(events: &[Event], until: Timestamp) -> Numbers {
    struct Obs<'a> {
        reference: &'a str,
        asked: Timestamp,
        at: Timestamp,
        gone: bool,
        /// The age its entry had already, where the first read after the source was turned off
        /// recorded it anew.
        before: SignedDuration,
        /// Its age when it went, where it went while the source was turned off.
        off_age: Option<SignedDuration>,
    }
    /// The times the source was turned off, oldest first; the last can have no end yet.
    #[derive(Default)]
    struct Off(Vec<(Timestamp, Option<Timestamp>)>);
    impl Off {
        fn is_now(&self) -> bool {
            self.0.last().is_some_and(|(_, end)| end.is_none())
        }
        /// The time from `asked` to `at`, without that the source was turned off for. Whole seconds
        /// are made of it only once it is added up: cut before, they could let an entry age.
        fn age(&self, asked: Timestamp, at: Timestamp) -> SignedDuration {
            let off = self.0.iter().map(|(from, end)| {
                let (from, end) = ((*from).max(asked), end.unwrap_or(at).min(at));
                end.duration_since(from).max(SignedDuration::ZERO)
            });
            off.fold(at.duration_since(asked), |age, off| age - off)
        }
    }
    let mut off = Off::default();
    let events: Vec<&Event> = events.iter().filter(|e| e.at <= until).collect();
    let notices = store::Told::of(&events);
    let mut obs: Vec<Obs> = Vec::new();
    let mut latest: HashMap<&str, usize> = HashMap::new();
    let mut starts = 0usize;
    for e in &events {
        match e.kind.as_str() {
            kind::OBSERVATION_RECORDED => {
                let before = latest
                    .insert(&e.reference, obs.len())
                    .map(|i| &obs[i])
                    .filter(|o| off.is_now() && !o.gone)
                    .map_or(SignedDuration::ZERO, |o| o.before + off.age(o.asked, e.at));
                obs.push(Obs {
                    reference: &e.reference,
                    asked: asked_at(e),
                    at: e.at,
                    gone: false,
                    before,
                    off_age: None,
                });
            }
            kind::GONE => {
                if let Some(&i) = latest.get(e.reference.as_str()) {
                    obs[i].gone = true;
                    obs[i].off_age = off
                        .is_now()
                        .then(|| obs[i].before + off.age(obs[i].asked, e.at));
                }
            }
            store::TURNED_OFF if !off.is_now() => off.0.push((e.at, None)),
            store::TURNED_BACK => {
                if let Some((_, end @ None)) = off.0.last_mut() {
                    *end = Some(e.at);
                }
            }
            kind::START => starts += 1,
            _ => {}
        }
    }
    let mut ask_told = Vec::new();
    let (mut told, mut gone_untold) = (HashSet::new(), HashSet::new());
    let mut gone_off: HashMap<&str, SignedDuration> = HashMap::new();
    for o in &obs {
        match notices.at(o.at, o.reference) {
            Some(t) => {
                told.insert(o.reference);
                ask_told.push(t.duration_since(o.asked).as_secs());
            }
            None if o.gone => match o.off_age {
                Some(age) => {
                    let oldest = gone_off.entry(o.reference).or_insert(age);
                    *oldest = age.max(*oldest);
                }
                None => {
                    gone_untold.insert(o.reference);
                }
            },
            None => {}
        }
    }
    // An entry told at some point is not lost; one whose latest observation is open and untold
    // is waiting, and lost once it has waited too long (see `Numbers::lost_by`).
    let open: Vec<(&str, i64)> = latest
        .iter()
        .filter(|(r, i)| {
            let o = &obs[**i];
            !o.gone && !told.contains(*r) && notices.at(o.at, r).is_none()
        })
        .map(|(r, i)| {
            let age = obs[*i].before + off.age(obs[*i].asked, until);
            (*r, age.as_secs())
        })
        .collect();
    // An entry that went untold and came back open is counted once, as waiting.
    let closed = |r: &str| !told.contains(r) && !open.iter().any(|(o, _)| *o == r);
    let lost = gone_untold.iter().filter(|r| closed(r)).count();
    let off_ages_s = gone_off
        .iter()
        .filter(|(r, _)| closed(r) && !gone_untold.contains(*r))
        .map(|(_, age)| age.as_secs())
        .collect();
    let waiting_ages_s: Vec<i64> = open.iter().map(|(_, a)| *a).collect();
    Numbers {
        told: told.len(),
        lost,
        waiting: waiting_ages_s.len(),
        waiting_ages_s,
        off_ages_s,
        restarts: starts.saturating_sub(1),
        median_s: median(&mut ask_told),
    }
}

/// What is still missing, one line each, in the person's language; empty when the count is met.
pub fn missing(n: &Numbers, t: &Targets) -> Vec<String> {
    let mut out = Vec::new();
    if n.told < t.told {
        out.push(format!(
            "伝えた件数が足りません: {} 件 / {} 件(あと {} 件)",
            n.told,
            t.told,
            t.told - n.told
        ));
    }
    if n.lost_by(t) > t.lost_max {
        out.push(format!(
            "取りこぼしが多すぎます: {} 件(許容は {} 件まで)",
            n.lost_by(t),
            t.lost_max
        ));
    }
    if n.restarts < t.restarts {
        out.push(format!(
            "再起動を越えた回数が足りません: {} 回 / {} 回(あと {} 回)",
            n.restarts,
            t.restarts,
            t.restarts - n.restarts
        ));
    }
    match n.median_s {
        None => out.push("伝えるまでの時間の中央値を出せません: 伝えた記録がまだありません".into()),
        Some(m) if m >= t.median_s => out.push(format!(
            "伝えるまでの時間の中央値が長すぎます: {m} 秒(目標は {} 秒未満)",
            t.median_s
        )),
        Some(_) => {}
    }
    out
}

/// The report: the four numbers, then whether the count is met and what is missing.
pub fn render(n: &Numbers, t: &Targets) -> String {
    let median = n
        .median_s
        .map_or_else(|| "-".to_string(), |m| format!("{m} 秒"));
    let mut s = format!(
        "伝えた件数\t{} 件(目標 {} 件以上)\n取りこぼし\t{} 件(許容 {} 件まで)\n\
         再起動を越えた回数\t{} 回(目標 {} 回以上)\n伝えるまでの中央値\t{}(目標 {} 秒未満)\n\
         まだ伝えていない未解決\t{} 件\n",
        n.told,
        t.told,
        n.lost_by(t),
        t.lost_max,
        n.restarts,
        t.restarts,
        median,
        t.median_s,
        n.waiting_by(t)
    );
    let m = missing(n, t);
    if m.is_empty() {
        s.push_str("判定\t満たしています\n");
    } else {
        s.push_str("判定\t満たしていません\n");
        for line in m {
            s.push_str(&format!("不足\t{line}\n"));
        }
    }
    s
}

/// Reads the record at `db` and prints the report.
pub fn run(db: &Path, now: Timestamp) -> Result<(), Error> {
    let targets = Targets::from_env()?;
    let conn = store::open(db)?;
    let numbers = count(&store::events(&conn, None)?, now);
    std::io::Write::write_all(
        &mut std::io::stdout().lock(),
        render(&numbers, &targets).as_bytes(),
    )?;
    Ok(())
}
