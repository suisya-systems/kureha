//! Tells the person that the outside program cannot be read, that its service does not run, that
//! look-ups are off, and when each is over (kureha#321, `docs/outside-job.md`, sections 7 and 8).
//!
//! The two kinds of DM are kept apart:
//!
//! - **The desk.** What the questions about the jobs show is heard from [`Jobs::watch`] and written
//!   into [`Health`], under two sources for each desk; what was told is `Health`'s own mark, as for
//!   the other sources, and is not kept over a restart.
//!   - It cannot be read once the failed questions since the last good one span
//!     `KUREHA_UNREADABLE_MINUTES`, from the first of them to the latest. The time since the last good
//!     read does not count: between jobs nothing is read, and an ended job is asked about once an hour.
//!   - Its service does not run once two answers of questions begun [`APART`] or more give no sign of
//!     it within those minutes. One alone may come right after the machine woke.
//! - **Look-ups are off.** What was told is the [`TOLD`] events, each with the settings and the kinds
//!   of fault, never a value, and its notice. One counts while its notice is queued or sent, and only
//!   since the last `cleared`, which a start with `KUREHA_DESK` unset writes.
//!
//! This file writes no job. The texts shown to the person are this module's own.

use super::desk::{self, Cause, Settings, Wrong};
use super::health::{Health, HealthDm};
use super::job::{Jobs, Seen};
use super::outbox::Notice;
use super::{Bot, Discord, Model, NoticeKind, Outgoing};
use crate::Error;
use crate::store::{self, EventLog};
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

pub const TOLD: &str = "desk_told";
/// The reference of every [`TOLD`] event.
const REF: &str = "desk";
/// The detail of a [`TOLD`] event that forgets what was told; it has no notice.
const CLEARED: &str = "causes=cleared";
/// The causes of a [`TOLD`] event that says look-ups work again.
const ON: &str = "on";

const LOOK: Duration = Duration::from_secs(1);
const APART: SignedDuration = SignedDuration::from_secs(30);

// The sources of [`Health`], each followed by the desk's name, which is never shown.
const READ: &str = "desk:";
const SERVICE: &str = "desk_service:";

// ---- the desk

#[derive(Default)]
struct Desk {
    /// When the first failed question since the last good one began.
    failing: Option<Timestamp>,
    /// When the first question began whose answer showed no sign of the service.
    stale: Option<Timestamp>,
}

fn lock<T>(of: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    of.lock().unwrap_or_else(|p| p.into_inner())
}

/// Takes what one question came to into `health`.
fn heard(desks: &Mutex<HashMap<String, Desk>>, health: &Mutex<Health>, seen: Seen) {
    if let Seen::Asking(asked) = seen {
        return asking(desks, health, &asked);
    }
    let mut desks = lock(desks);
    let mut health = lock(health);
    let now = Instant::now();
    match seen {
        Seen::Failed { desk, began } => {
            let source = format!("{READ}{desk}");
            let entry = desks.entry(desk).or_default();
            // A clock that was set back starts the failure anew.
            let first = entry.failing.filter(|first| *first <= began);
            let first = *entry.failing.insert(first.unwrap_or(began));
            let lasted = Duration::try_from(began.duration_since(first)).unwrap_or_default();
            health.bad_for(&source, lasted, now);
        }
        Seen::Answered {
            desk,
            began,
            runner_seen_at,
        } => {
            health.well(&format!("{READ}{desk}"), now);
            let limit = health.limit().as_secs();
            let stale = runner_seen_at.is_none_or(|at| {
                let age = began.as_second().saturating_sub(at);
                u64::try_from(age).is_ok_and(|age| age >= limit)
            });
            let source = format!("{SERVICE}{desk}");
            let entry = desks.entry(desk).or_default();
            entry.failing = None;
            if !stale {
                entry.stale = None;
                health.well(&source, now);
                return;
            }
            let first = entry.stale.filter(|first| *first <= began);
            let first = *entry.stale.insert(first.unwrap_or(began));
            if began.duration_since(first) >= APART {
                health.bad_for(&source, Duration::MAX, now);
            }
        }
        // Returned on above.
        Seen::Asking(_) => {}
    }
}

/// Voids what is not yet told of every desk about which nothing is left to ask.
fn asking(desks: &Mutex<HashMap<String, Desk>>, health: &Mutex<Health>, asked: &BTreeSet<String>) {
    let mut desks = lock(desks);
    let mut health = lock(health);
    for (desk, entry) in desks.iter_mut().filter(|d| !asked.contains(d.0)) {
        *entry = Desk::default();
        health.unread(&format!("{READ}{desk}"));
        health.unread(&format!("{SERVICE}{desk}"));
    }
}

fn words(source: &str, warning: bool, minutes: u64) -> String {
    match (source.starts_with(SERVICE), warning) {
        (false, true) => format!(
            "調べもの係の様子を {minutes} 分のあいだ読めていません。頼んだものは残っていて、読めるまで聞き直します。"
        ),
        (false, false) => "調べもの係の様子をまた読めるようになりました。".to_string(),
        (true, true) => format!(
            "調べもの係のサービスが動いていないようです（{minutes} 分以内に動いた記録がありません）。進行中の調べものと、その費用の確定は、動くまで進みません。"
        ),
        (true, false) => "調べもの係のサービスがまた動いています。".to_string(),
    }
}

/// The DMs of the desks that are due now, each with the count of reads it rests on.
fn due(desks: &Mutex<HashMap<String, Desk>>, health: &Mutex<Health>) -> Vec<(HealthDm, u64)> {
    let desks = lock(desks);
    let health = lock(health);
    let now = Instant::now();
    let mut out = Vec::new();
    for desk in desks.keys() {
        for prefix in [READ, SERVICE] {
            let source = format!("{prefix}{desk}");
            for warning in [true, false] {
                let dm = HealthDm {
                    source: source.clone(),
                    warning,
                };
                if health.hand_over(&dm, now) {
                    out.push((dm, health.reads(&source)));
                }
            }
        }
    }
    out
}

// ---- look-ups off

fn kind(why: &Wrong) -> &'static str {
    match why {
        Wrong::Unset => "unset",
        Wrong::Unreadable => "unreadable",
        Wrong::Zero => "zero",
        Wrong::Negative => "negative",
        Wrong::TooLarge => "too_large",
        Wrong::NotAbove { .. } => "not_above",
    }
}

/// The settings and kinds of fault of `causes`, as an event names them.
fn named(causes: &[Cause]) -> String {
    let each: Vec<String> = causes
        .iter()
        .map(|c| format!("{}:{}", c.setting, kind(&c.why)))
        .collect();
    each.join(",")
}

fn set(causes: &str) -> BTreeSet<&str> {
    causes.split(',').collect()
}

/// The [`TOLD`] notices still `queued`, oldest first.
fn queued(conn: &Connection) -> Result<Vec<i64>, Error> {
    Ok(conn
        .prepare(
            "SELECT n.id FROM event e JOIN notice n
               ON n.id = CAST(substr(e.detail, instr(e.detail, 'notice=') + 7) AS INTEGER)
             WHERE e.kind = ?1 AND instr(e.detail, 'notice=') > 0 AND n.state = 'queued'
             ORDER BY e.id",
        )?
        .query_map([TOLD], |r| r.get(0))?
        .collect::<Result<_, _>>()?)
}

fn drop_notices(events: &EventLog, ids: &[i64]) -> Result<(), Error> {
    let dropped: Vec<(i64, String)> = ids.iter().map(|id| (*id, REF.to_string())).collect();
    if dropped.is_empty() {
        return Ok(());
    }
    events.notices_dropped(&dropped)
}

/// Once a run, whatever the gate is: what an earlier run left `queued` is dropped, to be judged
/// anew, and with `KUREHA_DESK` unset what was told is forgotten.
fn begin(events: &EventLog, unset: bool, now: Timestamp) -> Result<(), Error> {
    let left = events.with_conn(queued)?;
    drop_notices(events, &left)?;
    if !unset {
        return Ok(());
    }
    events.with_conn(|conn| -> Result<(), Error> {
        let newest: Option<String> = conn
            .query_row(
                "SELECT detail FROM event WHERE kind = ?1 ORDER BY id DESC LIMIT 1",
                [TOLD],
                |r| r.get(0),
            )
            .optional()?;
        if newest.is_some_and(|d| d != CLEARED) {
            store::append(conn, now, TOLD, REF, CLEARED)?;
        }
        Ok(())
    })
}

/// Writes the DM that look-ups are off, or work again, when the person was not told so: a `notice`
/// row and a [`TOLD`] event in one transaction. Gives the notice's id and text.
fn judge(
    conn: &Connection,
    settings: &Settings,
    now: Timestamp,
) -> Result<Option<(i64, String)>, Error> {
    let causes: &[Cause] = match settings {
        Settings::Unset => return Ok(None),
        Settings::On { .. } => &[],
        Settings::Off { causes, .. } => causes,
    };
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    // The newest that counts: since the last `cleared`, with a notice that is queued or sent.
    let last: Option<(String, String)> = tx
        .query_row(
            "SELECT e.detail, n.state FROM event e JOIN notice n
               ON n.id = CAST(substr(e.detail, instr(e.detail, 'notice=') + 7) AS INTEGER)
             WHERE e.kind = ?1 AND instr(e.detail, 'notice=') > 0
               AND n.state IN ('queued', 'sent')
               AND e.id > COALESCE((SELECT max(id) FROM event
                                    WHERE kind = ?1 AND detail = ?2), 0)
             ORDER BY e.id DESC LIMIT 1",
            params![TOLD, CLEARED],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if last.as_ref().is_some_and(|(_, state)| state == "queued") {
        return Ok(None);
    }
    let told = last
        .as_ref()
        .and_then(|(detail, _)| detail.strip_prefix("causes=")?.split_once(' '))
        .map(|(causes, _)| causes);
    let (names, text) = if causes.is_empty() {
        if told.is_none_or(|told| told == ON) {
            return Ok(None);
        }
        (
            ON.to_string(),
            "調べものが、また使えるようになりました。".to_string(),
        )
    } else {
        let names = named(causes);
        if told.is_some_and(|told| set(told) == set(&names)) {
            return Ok(None);
        }
        let text = format!(
            "調べものは、いま使えません（ほかの機能はそのまま動きます）：{}",
            desk::told(causes, true)
        );
        (names, text)
    };
    tx.execute(
        "INSERT INTO notice (state, body, created_at) VALUES ('queued', ?1, ?2)",
        params![text, now.to_string()],
    )?;
    let notice = tx.last_insert_rowid();
    let detail = format!("causes={names} notice={notice}");
    store::append(&tx, now, TOLD, REF, &detail)?;
    tx.commit()?;
    Ok(Some((notice, text)))
}

/// The newest `stop` or `resume` of the record.
fn last_stop(conn: &Connection) -> Result<i64, Error> {
    Ok(conn.query_row(
        "SELECT COALESCE(max(id), 0) FROM event WHERE kind IN (?1, ?2)",
        [store::kind::STOP, store::kind::RESUME],
        |r| r.get(0),
    )?)
}

// ---- the loop

/// Looks once a second, until the task is dropped. It does nothing without an event log or before
/// the bot has its jobs.
pub(super) async fn run<D: Discord, M: Model>(bot: &Bot<D, M>) {
    let inner = &bot.inner;
    let Some(events) = inner.events.clone() else {
        return;
    };
    let jobs: Arc<Jobs> = loop {
        if let Some(jobs) = inner.look_ups.jobs() {
            break jobs;
        }
        tokio::time::sleep(LOOK).await;
    };
    let unset = *jobs.settings() == Settings::Unset;
    while let Err(e) = begin(&events, unset, inner.now()) {
        inner
            .log
            .line(&format!("調べものの知らせの記録を直せません：{e}"));
        tokio::time::sleep(LOOK).await;
    }
    let desks: Arc<Mutex<HashMap<String, Desk>>> = Arc::default();
    let (heard_desks, health) = (desks.clone(), inner.health.clone());
    jobs.watch(move |seen| heard(&heard_desks, &health, seen));
    // What was queued, with the count of reads and of stops it was queued at.
    let mut sent: HashMap<(String, bool), (u64, (i64, u64))> = HashMap::new();
    let mut closed = 0;
    loop {
        // Read at every look: the last answer about a desk may have come since the one before.
        match jobs.asked() {
            Ok(asked) => asking(&desks, &inner.health, &asked),
            Err(e) => inner.log.line(&format!("調べものの記録が読めません：{e}")),
        }
        if !inner.children.is_open() {
            closed += 1;
        } else if let Some(channel) = bot.dm_channel().await {
            if let Err(e) = off(bot, &events, channel, jobs.settings()) {
                inner
                    .log
                    .line(&format!("調べものが使えないことを知らせられません：{e}"));
            }
            let stops = (events.with_conn(last_stop).unwrap_or_default(), closed);
            let due = due(&desks, &inner.health);
            let now: HashSet<(String, bool)> = due
                .iter()
                .map(|(dm, _)| (dm.source.clone(), dm.warning))
                .collect();
            sent.retain(|key, _| now.contains(key));
            let minutes = lock(&inner.health).limit().as_secs().div_ceil(60);
            for (dm, reads) in due {
                let key = (dm.source.clone(), dm.warning);
                // Once, and again only after a new read or a stop: a look alone brings no retry
                // forward.
                if sent.get(&key) == Some(&(reads, stops)) {
                    continue;
                }
                let text = words(&dm.source, dm.warning, minutes);
                if inner
                    .outbox
                    .enqueue_health(channel, Outgoing::composed(text), dm)
                {
                    sent.insert(key, (reads, stops));
                }
            }
        }
        tokio::time::sleep(LOOK).await;
    }
}

/// One look at whether the person is to be told that look-ups are off, or work again.
fn off<D: Discord, M: Model>(
    bot: &Bot<D, M>,
    events: &EventLog,
    channel: u64,
    settings: &Settings,
) -> Result<(), Error> {
    let inner = &bot.inner;
    // A notice the outbox no longer holds goes nowhere: one that was on its way at a stop and then
    // not taken. What it holds is read first, as it asks.
    let held = inner.outbox.held();
    // One that Discord took and the record did not mark is marked now, also over a stop that
    // marked it `dropped` since. Until then nothing is judged: the record does not know of it.
    for sent in inner.outbox.desk_unmarked() {
        let now = inner.now();
        events.with_conn(|conn| -> Result<(), Error> {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            store::mark_sent(&tx, &sent, "dropped", now)?;
            Ok(tx.commit()?)
        })?;
        inner.outbox.desk_marked(sent.id);
    }
    let lost: Vec<i64> = events
        .with_conn(queued)?
        .into_iter()
        .filter(|id| !held.contains(id))
        .collect();
    drop_notices(events, &lost)?;
    let now = inner.now();
    let Some((id, text)) = events.with_conn(|c| judge(c, settings, now))? else {
        return Ok(());
    };
    let reference = store::notice_ref(now);
    inner.outbox.desk_notice(id);
    let notice = Notice {
        kind: NoticeKind::Gate,
        id: Some(id),
        reference: reference.clone(),
    };
    if !inner
        .outbox
        .enqueue_notice(channel, Outgoing::composed(text), notice)
    {
        events.notices_dropped(&[(id, reference)])?;
    }
    Ok(())
}
