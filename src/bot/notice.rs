//! A notice the partner raises by itself (kureha#95).
//!
//! At each list time the program chooses a few of the pending rows, hands them to the model, and
//! the model may answer with notices, each naming the rows it rests on (the [`Proposal`] schema).
//! The program then checks the answer: a notice naming a row that was not handed, one naming no
//! row, and one naming a row no longer current is dropped, and each drop is a
//! `partner_notice_dropped` event. The notices left are batched into one message, queued only
//! within the day's cap of non-urgent notices, and sent with a "useful" and a "not needed"
//! button. A press is written down once (`partner_notice_feedback`) and takes the buttons off.
//!
//! The cap is counted here from the rows that count towards it (morning lists, returns of put-off
//! entries) and from this module's own queued notices; the morning list's count does not see
//! these notices yet (it would need a change in `store.rs`).
//!
//! A notice the closed gate refused, or one an earlier run left `queued`, is marked `dropped`
//! (never replayed: the announcer's replay would send it without its buttons). A press whose edit
//! Discord refused has its buttons taken off at a later wake of the loop.
//!
//! The loop and the press keep to the tables that exist: the `notice` row, the sender's
//! `notice_message`, `list_slot` (one row per list time, with no notice, so no other loop sends
//! the notice) and the event log.

use super::outbox::Notice;
use super::{Bot, Button, Discord, Incoming, Inner, InteractionRef, Model, ModelError, Outgoing};
use super::{Source, morning, why};
use crate::proposal::{self, ObservationId, Proposal, Reason};
use crate::store::{self, DayCap};
use crate::{Error, order, screen};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::task::JoinHandle;

/// How many rows the program hands the partner at one list time.
const HANDED_MAX: usize = 5;

/// The longest a notice waits for the model.
const LIMIT: Duration = Duration::from_secs(60);

/// The longest the loop sleeps between two looks at the clock.
const MAX_WAIT: Duration = Duration::from_secs(60);

/// Discord refuses message content over this many characters.
const MESSAGE_LIMIT: usize = 2000;

/// The event kind of a notice dropped by the checks, with the reason in its detail.
const DROPPED: &str = "partner_notice_dropped";

/// The event kind of a press: `useful` or `not_needed` in its detail.
const FEEDBACK: &str = "partner_notice_feedback";

/// The start of the event reference of a notice raised here.
const REF: &str = "partner-notice@";

/// The prefix of a button's custom id: `kureha:notice:<useful|unneeded>:<notice id>`.
const PREFIX: &str = "kureha:notice:";

/// The fixed texts of this module, in the person's language.
enum Words {
    UsefulLabel,
    NotNeededLabel,
    Recorded,
    AlreadyRecorded,
    Failed,
    NotThisNotice,
}

impl Words {
    fn render(&self) -> String {
        match self {
            Words::UsefulLabel => "役に立った",
            Words::NotNeededLabel => "不要だった",
            Words::Recorded => "記録しました。",
            Words::AlreadyRecorded => "この通知への答えは、すでに記録済みです。",
            Words::Failed => "記録できませんでした。もう一度押してください。",
            Words::NotThisNotice => "この通知のボタンはもう使えません。",
        }
        .to_string()
    }

    fn fixed(&self) -> Outgoing {
        Outgoing {
            text: self.render(),
            buttons: Vec::new(),
        }
    }
}

/// What is handed to the model at one list time.
struct Hand {
    /// The whole prompt, for the model's stdin.
    prompt: String,
    /// The list (`answer`, `merge`, `hand_merge`) each handed id came from.
    parts: BTreeMap<ObservationId, &'static str>,
}

impl Hand {
    fn ids(&self) -> BTreeSet<ObservationId> {
        self.parts.keys().copied().collect()
    }

    /// The handed ids still current in `view`: the same id in the same list, and no other entry
    /// carrying that id.
    fn current(&self, view: &screen::View) -> BTreeSet<ObservationId> {
        view.entries
            .iter()
            .filter(|e| self.parts.get(&e.id) == Some(&e.part))
            .filter(|e| view.entries.iter().filter(|o| o.id == e.id).count() == 1)
            .map(|e| e.id)
            .collect()
    }
}

/// The rows the program chooses to hand over: the first [`HANDED_MAX`] of the ranked entries that
/// are not put off (`left_out`) and whose id no other entry carries. `None`
/// when there is none.
fn hand(view: &screen::View, left_out: &HashSet<i64>) -> Option<Hand> {
    let items = order::items(view);
    let mut count: BTreeMap<i64, usize> = BTreeMap::new();
    for item in &items {
        *count.entry(item.pending.id).or_default() += 1;
    }
    let chosen: Vec<_> = order::ranked(&items)
        .into_iter()
        .filter(|i| count[&i.pending.id] == 1)
        .filter(|i| !left_out.contains(&i.pending.id))
        .take(HANDED_MAX)
        .collect();
    if chosen.is_empty() {
        return None;
    }
    let entries: Vec<serde_json::Value> = chosen
        .iter()
        .map(|i| {
            json!({
                "id": i.pending.id,
                "heading": i.pending.heading,
                "recommendation": i.pending.recommended_answer,
                "age_s": i.pending.age_s,
                "holds_up": i.affects,
            })
        })
        .collect();
    let parts = chosen
        .iter()
        .map(|i| (i.pending.id, i.pending.part))
        .collect();
    let schema = proposal::schema();
    let prompt = format!(
        "You are the partner of one person. Below are some pending entries as JSON. If one or \
         more of them is worth putting in front of the person now, answer with a JSON array of \
         notices and nothing else (no prose, no code fence), each matching this JSON schema:\n\
         {schema}\n\
         Name in `observation_ids` the `id` of every entry the notice rests on, copied exactly; \
         a notice that names no entry, or an id not listed below, is thrown away. Write \
         `decide` and `why_now` in Japanese, one short line each. Answer `[]` when nothing needs \
         the person now.\n\
         Entries:\n{}\n",
        serde_json::Value::Array(entries)
    );
    Some(Hand { prompt, parts })
}

/// What the checks left of the partner's answer.
struct Checked {
    kept: Vec<Proposal>,
    /// One text per dropped notice, for the event log.
    dropped: Vec<String>,
}

/// Reads `answer` as notices and keeps those whose every named row was handed and is current.
fn check(
    answer: &str,
    handed: &BTreeSet<ObservationId>,
    current: &BTreeSet<ObservationId>,
) -> Checked {
    let Ok(proposals) = proposal::read(answer) else {
        return Checked {
            kept: Vec::new(),
            dropped: vec!["the answer is not a list of notices".to_string()],
        };
    };
    let (named, unnamed): (Vec<_>, Vec<_>) = proposals
        .into_iter()
        .partition(|p| !p.observation_ids.is_empty());
    let mut dropped: Vec<String> = unnamed
        .iter()
        .map(|_| "a notice naming no row".to_string())
        .collect();
    let checked = proposal::check(named, handed, current);
    dropped.extend(checked.dropped.iter().map(|d| match d.reason {
        Reason::NotHanded(id) => format!("a notice naming row {id}, which was not handed"),
        Reason::NotCurrent(id) => format!("a notice naming row {id}, which is no longer current"),
    }));
    Checked {
        kept: checked.kept,
        dropped,
    }
}

/// The message the kept notices are batched into, cut to fit one Discord message.
fn batch_text(kept: &[Proposal]) -> String {
    let text = kept
        .iter()
        .map(|p| format!("{}\n{}", p.decide, p.why_now))
        .collect::<Vec<_>>()
        .join("\n\n");
    if text.chars().count() <= MESSAGE_LIMIT {
        return text;
    }
    let mut cut: String = text.chars().take(MESSAGE_LIMIT - 1).collect();
    cut.push('…');
    cut
}

/// The two buttons of notice `id`.
fn buttons(id: i64) -> Vec<Button> {
    vec![
        Button {
            custom_id: format!("{PREFIX}useful:{id}"),
            label: Words::UsefulLabel.render(),
        },
        Button {
            custom_id: format!("{PREFIX}unneeded:{id}"),
            label: Words::NotNeededLabel.render(),
        },
    ]
}

/// The press a custom id names: whether it says "useful", and the notice's id.
fn parse(custom_id: &str) -> Option<(bool, i64)> {
    let (which, id) = custom_id.strip_prefix(PREFIX)?.split_once(':')?;
    let useful = match which {
        "useful" => true,
        "unneeded" => false,
        _ => return None,
    };
    Some((useful, id.parse().ok()?))
}

/// The non-urgent notices queued in the cap's day: the morning lists and the returns of put-off
/// entries, as the store counts them, and the notices raised here.
fn used(conn: &Connection, cap: &DayCap) -> Result<u32, Error> {
    let times: Vec<String> = conn
        .prepare(
            "SELECT created_at FROM notice
             WHERE id IN (SELECT notice_id FROM return_notice)
                OR id IN (SELECT notice_id FROM list_slot WHERE notice_id IS NOT NULL)",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut n = 0;
    for t in times {
        let t: Timestamp = t
            .parse()
            .map_err(|e: jiff::Error| Error::Command(format!("stored time {t:?}: {e}")))?;
        if t >= cap.from && t < cap.to {
            n += 1;
        }
    }
    n += store::events(conn, Some(cap.from))?
        .iter()
        .filter(|e| e.kind == store::kind::NOTICE_QUEUED && e.reference.starts_with(REF))
        .filter(|e| e.at < cap.to)
        .count() as u32;
    Ok(n)
}

fn slot_done(conn: &Connection, slot: &str) -> Result<bool, Error> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM list_slot WHERE slot = ?1",
        params![slot],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// What dealing with a slot's answer did.
enum Dealt {
    /// Notice `id` was queued, with event reference `reference`.
    Queued { id: i64, reference: String },
    /// Nothing is to be sent.
    Nothing,
}

/// Writes down, in one transaction, what became of one slot: its dropped notices, and either the
/// batched notice (`body`, naming `rows`) queued, or a `capped` event when the day's cap is used
/// up. The slot is written in each case.
fn deal(
    conn: &mut Connection,
    slot: &str,
    now: Timestamp,
    cap: DayCap,
    dropped: &[String],
    kept: Option<(&str, &[ObservationId])>,
) -> Result<Dealt, Error> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if slot_done(&tx, slot)? {
        return Ok(Dealt::Nothing);
    }
    let reference = format!("{REF}{slot}");
    for why in dropped {
        store::append(&tx, now, DROPPED, &reference, why)?;
    }
    let mut dealt = Dealt::Nothing;
    if let Some((body, rows)) = kept {
        if used(&tx, &cap)? >= cap.limit {
            store::append(
                &tx,
                now,
                store::kind::CAPPED,
                &reference,
                &format!("partner notice cap={}", cap.limit),
            )?;
        } else {
            tx.execute(
                "INSERT INTO notice (state, body, created_at) VALUES ('queued', ?1, ?2)",
                params![body, now.to_string()],
            )?;
            let id = tx.last_insert_rowid();
            let reference = format!("{reference}#{id}");
            let rows: Vec<String> = rows.iter().map(|r| r.to_string()).collect();
            store::append(
                &tx,
                now,
                store::kind::NOTICE_QUEUED,
                &reference,
                &format!("partner notice resting on rows {}", rows.join(",")),
            )?;
            dealt = Dealt::Queued { id, reference };
        }
    }
    tx.execute("INSERT INTO list_slot (slot) VALUES (?1)", params![slot])?;
    tx.commit()?;
    Ok(dealt)
}

/// Where each bot's database is, for the press: keyed by its event log. A press reaches the bot
/// by `Bot::handle`, which has no path of its own.
fn registry() -> &'static Mutex<Vec<(usize, PathBuf)>> {
    static PATHS: OnceLock<Mutex<Vec<(usize, PathBuf)>>> = OnceLock::new();
    PATHS.get_or_init(|| Mutex::new(Vec::new()))
}

fn key(events: &Arc<store::EventLog>) -> usize {
    Arc::as_ptr(events) as usize
}

/// What a press did.
enum Pressed {
    /// Written down; the notice's message was `message` in `channel`, sent with `body`.
    Recorded {
        channel: u64,
        message: u64,
        body: String,
    },
    /// Written down by an earlier press.
    Already,
    /// No notice raised here has this id.
    Unknown,
}

/// Writes the press of notice `id` down once, in one transaction.
fn record_press(db: &Path, id: i64, useful: bool, now: Timestamp) -> Result<Pressed, Error> {
    let mut conn = store::open(db)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let suffix = format!("#{id}");
    let events = store::events(&tx, None)?;
    let raised = events.iter().any(|e| {
        e.kind == store::kind::NOTICE_QUEUED
            && e.reference.starts_with(REF)
            && e.reference.ends_with(&suffix)
    });
    if !raised {
        return Ok(Pressed::Unknown);
    }
    let reference = format!("partner-notice{suffix}");
    if events
        .iter()
        .any(|e| e.kind == FEEDBACK && e.reference == reference)
    {
        return Ok(Pressed::Already);
    }
    let message: Option<(i64, i64, String)> = tx
        .query_row(
            "SELECT m.channel, m.message_id, n.body FROM notice_message m
             JOIN notice n ON n.id = m.notice_id WHERE m.notice_id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();
    store::append(
        &tx,
        now,
        FEEDBACK,
        &reference,
        if useful { "useful" } else { "not_needed" },
    )?;
    tx.commit()?;
    Ok(match message {
        Some((channel, message, body)) => Pressed::Recorded {
            channel: channel as u64,
            message: message as u64,
            body,
        },
        // Pressed before the sender kept the message: nothing to edit, still recorded.
        None => Pressed::Recorded {
            channel: 0,
            message: 0,
            body: String::new(),
        },
    })
}

/// A press of a notice's button, as a task of its own; `None` when `ev` is no such press.
pub(super) fn press<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    ev: &Incoming,
) -> Option<JoinHandle<()>> {
    let Incoming::Button {
        interaction,
        custom_id,
        ..
    } = ev
    else {
        return None;
    };
    let (useful, id) = parse(custom_id)?;
    Some(tokio::spawn(run_press(
        inner.clone(),
        interaction.clone(),
        useful,
        id,
    )))
}

/// One press: acknowledged at once, written down off the runtime, then answered; also while the
/// gate is closed, as a put-off press is.
async fn run_press<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    interaction: InteractionRef,
    useful: bool,
    id: i64,
) {
    if let Err(e) = inner.discord.defer(&interaction).await {
        inner.log.line(&format!("defer failed: {e}"));
    }
    let db = inner.events.as_ref().and_then(|events| {
        let k = key(events);
        registry()
            .lock()
            .unwrap()
            .iter()
            .find(|(p, _)| *p == k)
            .map(|(_, path)| path.clone())
    });
    let now = inner.now();
    let written = match db {
        Some(db) => {
            let path = db.clone();
            tokio::task::spawn_blocking(move || record_press(&path, id, useful, now))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string()))
                .map(|p| (p, db))
        }
        None => Err("no database to write the press in".to_string()),
    };
    let reply = match written {
        Ok((
            Pressed::Recorded {
                channel,
                message,
                body,
            },
            db,
        )) => {
            if message != 0 {
                take_off(&inner, &db, id, channel, message, body).await;
            }
            Words::Recorded
        }
        Ok((Pressed::Already, _)) => Words::AlreadyRecorded,
        Ok((Pressed::Unknown, _)) => Words::NotThisNotice,
        Err(e) => {
            inner
                .log
                .line(&format!("could not write the press down: {e}"));
            Words::Failed
        }
    };
    if let Err(e) = inner.discord.followup(&interaction, reply.fixed()).await {
        inner.log.line(&format!("press reply failed: {e}"));
    }
}

/// Edits notice `id`'s message to its same text with no buttons and writes that down. An edit
/// Discord refuses leaves `buttons_off` unset, so the loop tries again at its next wake.
async fn take_off<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    db: &Path,
    id: i64,
    channel: u64,
    message: u64,
    body: String,
) {
    let edited = inner
        .discord
        .edit(
            channel,
            message,
            Outgoing {
                text: body,
                buttons: Vec::new(),
            },
        )
        .await;
    if let Err(e) = edited {
        inner.log.line(&format!("edit failed: {e}"));
        return;
    }
    let db = db.to_path_buf();
    let off = tokio::task::spawn_blocking(move || {
        store::open(&db)?.execute(
            "UPDATE notice_message SET buttons_off = 1 WHERE notice_id = ?1",
            params![id],
        )?;
        Ok::<_, Error>(())
    })
    .await;
    if !matches!(off, Ok(Ok(()))) {
        inner.log.line("could not mark the notice's buttons off");
    }
}

/// A message of a pressed notice that still carries its buttons: (notice id, channel, message
/// id, body).
type Pending = (i64, u64, u64, String);

/// The sent notices of this module that were pressed and whose buttons are not yet taken off.
fn buttons_left(conn: &Connection) -> Result<Vec<Pending>, Error> {
    let pressed: BTreeSet<String> = store::events(conn, None)?
        .into_iter()
        .filter(|e| e.kind == FEEDBACK)
        .map(|e| e.reference)
        .collect();
    let rows = conn
        .prepare(
            "SELECT m.notice_id, m.channel, m.message_id, n.body
             FROM notice_message m JOIN notice n ON n.id = m.notice_id
             WHERE m.buttons_off = 0 AND n.state = 'sent' ORDER BY m.notice_id",
        )?
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)? as u64,
                r.get::<_, i64>(2)? as u64,
                r.get::<_, String>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .filter(|(id, ..)| pressed.contains(&format!("partner-notice#{id}")))
        .collect())
}

/// Marks notice `id` `dropped`, with a `notice_dropped` event, when it is still `queued`: a
/// notice that could not be handed to the sender is not left for a replay that would send it
/// with no buttons. Returns whether it was marked.
fn drop_queued(
    conn: &mut Connection,
    id: i64,
    reference: &str,
    why: &str,
    now: Timestamp,
) -> Result<bool, Error> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let n = tx.execute(
        "UPDATE notice SET state = 'dropped' WHERE id = ?1 AND state = 'queued'",
        params![id],
    )?;
    if n > 0 {
        store::append(&tx, now, store::kind::NOTICE_DROPPED, reference, why)?;
    }
    tx.commit()?;
    Ok(n > 0)
}

/// Drops the notices of this module an earlier run left `queued`: the replay of the announcer
/// would send them with no buttons, and their slot is dealt with, so they are not raised again.
fn drop_left_queued(conn: &mut Connection, now: Timestamp) -> Result<usize, Error> {
    let raised: Vec<(i64, String)> = store::events(conn, None)?
        .into_iter()
        .filter(|e| e.kind == store::kind::NOTICE_QUEUED && e.reference.starts_with(REF))
        .filter_map(|e| {
            let id = e.reference.rsplit_once('#')?.1.parse().ok()?;
            Some((id, e.reference))
        })
        .collect();
    let mut n = 0;
    for (id, reference) in raised {
        if drop_queued(conn, id, &reference, "left queued by an earlier run", now)? {
            n += 1;
        }
    }
    Ok(n)
}

impl<D: Discord, M: Model> Bot<D, M> {
    /// Raises the partner's notices at each list time, until the task is dropped. Each wake,
    /// while the gate is open, the latest list time of today that has passed is dealt with
    /// unless it was already; then it sleeps until the next list time, at most [`MAX_WAIT`]. A
    /// bot with no event log keeps no slots and raises none. `db` is the database the bot's
    /// event log is on.
    pub async fn notice_loop<S: Source>(&self, source: Arc<S>, db: PathBuf) {
        let Some(events) = self.inner.events.clone() else {
            return;
        };
        {
            let mut paths = registry().lock().unwrap();
            let k = key(&events);
            paths.retain(|(p, _)| *p != k);
            paths.push((k, db.clone()));
        }
        let conn = match store::open(&db) {
            Ok(conn) => Arc::new(Mutex::new(conn)),
            Err(e) => return self.log_notice("open the database", &e.to_string()),
        };
        {
            let (c, now) = (conn.clone(), self.inner.now());
            match tokio::task::spawn_blocking(move || drop_left_queued(&mut c.lock().unwrap(), now))
                .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => self.log_notice("drop the notices left queued", &e.to_string()),
                Err(e) => self.log_notice("drop the notices left queued", &e.to_string()),
            }
        }
        loop {
            self.retry_buttons(&db, &conn).await;
            let now = self.inner.now();
            let zone = self.inner.zone();
            let times = self.inner.list_times.lock().unwrap().clone();
            let local = zone.to_datetime(now);
            let date = local.date();
            if self.inner.children.is_open()
                && let Some(t) = times.iter().filter(|t| **t <= local.time()).max()
            {
                let slot = format!("notice {date} {}", t.strftime("%H:%M"));
                self.deal_with_notice_slot(&source, &events, &conn, &slot, now, &zone)
                    .await;
            }
            let mut wait = MAX_WAIT;
            if let Some(next) = times.iter().filter(|t| **t > local.time()).min()
                && let Ok(at) =
                    zone.to_timestamp(date.at(next.hour(), next.minute(), next.second(), 0))
            {
                let left = now.duration_until(at);
                if left.is_positive() {
                    wait = wait.min(left.unsigned_abs());
                }
            }
            tokio::time::sleep(wait).await;
        }
    }

    /// Hands the partner rows for `slot`, once, and deals with its answer. A read or a DM that
    /// fails leaves the slot open for the next wake; a model that fails closes it, so that a
    /// failing model is not asked again and again.
    async fn deal_with_notice_slot<S: Source>(
        &self,
        source: &Arc<S>,
        events: &Arc<store::EventLog>,
        conn: &Arc<Mutex<Connection>>,
        slot: &str,
        now: Timestamp,
        zone: &TimeZone,
    ) {
        let (c, s) = (conn.clone(), slot.to_string());
        match tokio::task::spawn_blocking(move || slot_done(&c.lock().unwrap(), &s)).await {
            Ok(Ok(false)) => {}
            Ok(Ok(true)) => return,
            Ok(Err(e)) => return self.log_notice("read the slot", &e.to_string()),
            Err(e) => return self.log_notice("read the slot", &e.to_string()),
        }
        let cap = match morning::day_cap(now, zone, *self.inner.non_urgent_cap.lock().unwrap()) {
            Ok(cap) => cap,
            Err(e) => return self.log_notice("compute the day", &e.to_string()),
        };
        let view = match self.read_view(source).await {
            Ok(view) => view,
            Err(e) => return self.log_notice("read makiba", &e),
        };
        let ev = events.clone();
        let known = tokio::task::spawn_blocking(move || ev.put_off_ids()).await;
        let left_out = match known {
            Ok(Ok(k)) => k,
            Ok(Err(e)) => return self.log_notice("read the put-off entries", &e.to_string()),
            Err(e) => return self.log_notice("read the put-off entries", &e.to_string()),
        };
        let Some(handed) = hand(&view, &left_out) else {
            self.close_slot(conn, slot, now, cap, &[], None).await;
            return;
        };
        // Past the day's cap no model call is spent: nothing could be queued.
        let (c, k) = (conn.clone(), cap);
        let spent = tokio::task::spawn_blocking(move || used(&c.lock().unwrap(), &k)).await;
        match spent {
            Ok(Ok(n)) if n >= cap.limit => {
                self.close_slot(conn, slot, now, cap, &[], Some(("", &[])))
                    .await;
                return;
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => return self.log_notice("count the day's notices", &e.to_string()),
            Err(e) => return self.log_notice("count the day's notices", &e.to_string()),
        }
        // The DM is opened before the model is asked: when it cannot be, the slot stays open.
        let Some(channel) = self.dm_channel().await else {
            return;
        };
        let answer = match self
            .inner
            .ask_model("notice", handed.prompt.clone(), Some(LIMIT))
            .await
        {
            Ok(answer) => answer,
            Err(ModelError::GateClosed | ModelError::Stopped) => return,
            Err(e) => {
                self.log_notice("ask the partner", &format!("{e:?}"));
                self.close_slot(conn, slot, now, cap, &[], None).await;
                return;
            }
        };
        // Which of the handed rows are still current is read again, after the answer.
        let src = source.clone();
        let reread = tokio::time::timeout(
            why::REREAD_LIMIT,
            tokio::task::spawn_blocking(move || src.read()),
        )
        .await;
        let current = match reread {
            Ok(Ok(Ok(text))) => match screen::read(&text) {
                Ok(view) => handed.current(&view),
                Err(_) => BTreeSet::new(),
            },
            _ => BTreeSet::new(),
        };
        let checked = check(&answer, &handed.ids(), &current);
        let body = batch_text(&checked.kept);
        let rows: Vec<ObservationId> = checked
            .kept
            .iter()
            .flat_map(|p| p.observation_ids.iter().copied())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let kept = (!checked.kept.is_empty()).then_some((body.as_str(), rows.as_slice()));
        let dealt = self
            .close_slot(conn, slot, now, cap, &checked.dropped, kept)
            .await;
        if let Some(Dealt::Queued { id, reference }) = dealt {
            let notice = Notice {
                id: Some(id),
                reference,
            };
            let msg = Outgoing {
                text: body,
                buttons: buttons(id),
            };
            // A gate closed since the check refuses it; the row is dropped, not left `queued`,
            // for nothing would send it with its buttons later.
            let reference = notice.reference.clone();
            if !self.inner.outbox.enqueue_notice(channel, msg, notice) {
                let c = conn.clone();
                let dropped = tokio::task::spawn_blocking(move || {
                    drop_queued(
                        &mut c.lock().unwrap(),
                        id,
                        &reference,
                        "the gate is closed",
                        now,
                    )
                })
                .await;
                if !matches!(dropped, Ok(Ok(_))) {
                    self.log_notice("drop a notice the gate refused", "write failed");
                }
            }
        }
    }

    /// Takes the buttons off the messages of pressed notices whose earlier edit failed.
    async fn retry_buttons(&self, db: &Path, conn: &Arc<Mutex<Connection>>) {
        let c = conn.clone();
        let left = tokio::task::spawn_blocking(move || buttons_left(&c.lock().unwrap())).await;
        let left = match left {
            Ok(Ok(left)) => left,
            Ok(Err(e)) => return self.log_notice("read the pressed notices", &e.to_string()),
            Err(e) => return self.log_notice("read the pressed notices", &e.to_string()),
        };
        for (id, channel, message, body) in left {
            take_off(&self.inner, db, id, channel, message, body).await;
        }
    }

    /// Writes down what became of `slot` (see [`deal`]). `None` when it could not be written.
    async fn close_slot(
        &self,
        conn: &Arc<Mutex<Connection>>,
        slot: &str,
        now: Timestamp,
        cap: DayCap,
        dropped: &[String],
        kept: Option<(&str, &[ObservationId])>,
    ) -> Option<Dealt> {
        let c = conn.clone();
        let slot = slot.to_string();
        let dropped = dropped.to_vec();
        let kept = kept.map(|(b, r)| (b.to_string(), r.to_vec()));
        let written = tokio::task::spawn_blocking(move || {
            deal(
                &mut c.lock().unwrap(),
                &slot,
                now,
                cap,
                &dropped,
                kept.as_ref().map(|(b, r)| (b.as_str(), r.as_slice())),
            )
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
        match written {
            Ok(dealt) => Some(dealt),
            Err(e) => {
                self.log_notice("write the slot", &e);
                None
            }
        }
    }

    async fn read_view<S: Source>(&self, source: &Arc<S>) -> Result<screen::View, String> {
        let src = source.clone();
        tokio::task::spawn_blocking(move || src.read())
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()))
            .and_then(|text| screen::read(&text).map_err(|e| e.to_string()))
    }

    fn log_notice(&self, what: &str, why: &str) {
        self.inner
            .log
            .line(&format!("partner notice: could not {what}: {why}"));
    }
}
