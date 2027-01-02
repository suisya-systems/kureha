//! The outbox: every send of work waits here and is sent by one sender task, one at a time.
//! The gate is checked immediately before each send, the last point where a send can still be
//! withheld; stop empties the queue.
//!
//! A "working" note is a send that carries the stop button and is edited without it when its
//! work ends. The outbox tracks each note from its queueing to its end, so that the button never
//! outlives the work whatever the order of the send and the end: ended before it is sent, the
//! note is never sent; ended while it is being sent, it is edited as soon as it is sent.

use super::approval::{self, Offer};
use super::connector::{self, Silence, Stale};
use super::decision_answer::{Beneath, Look};
use super::health::{Health, HealthDm};
use super::history::Delivery;
use super::layout::{self, Dm, LaidError, Laying, said};
use super::mail_fetch::Unknown;
use super::replies::Replies;
use super::text::Text;
use super::{Began, Children, Clock, Discord, Log, Outgoing};
use crate::store::{EventLog, Sent, Took, kind};
use jiff::Timestamp;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

/// How long a failed send of a notice or health DM waits before its first retry; each further
/// failure doubles the wait, up to 64 times the first.
pub const DEFAULT_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(30);

/// The channel of an item whose DM channel is opened when it is sent; Discord has none of id 0.
const UNOPENED: u64 = 0;

/// The account whose connectors the stale DMs are about (the one mail is read for).
const STALE_ACCOUNT: i64 = 1;

/// What a DM about a connector says; its told mark is in the record (`connector.rs`).
#[derive(Clone)]
enum Watch {
    /// The connector has not been read for too long.
    Unread(Stale),
    /// No new mail arrives, or it arrives again (kureha#233), judged again before each send by
    /// the limit and clock it was queued with.
    Mail(Silence, Duration, Arc<dyn Clock>),
    /// The last good fetch of the mail stands still, with the word the mail program gave for it
    /// (kureha#361): due only while the record holds both as they were, and holds what the file
    /// said last (`MailRead::fetch_written`).
    Fetch(Stale, String, Arc<AtomicBool>),
}

/// The same DM, whenever it was queued.
impl PartialEq for Watch {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Watch::Unread(a), Watch::Unread(b)) => a == b,
            (Watch::Mail(a, ..), Watch::Mail(b, ..)) => a == b,
            (Watch::Fetch(a, why, _), Watch::Fetch(b, other, _)) => a == b && why == other,
            _ => false,
        }
    }
}

impl Watch {
    fn still_due(&self, conn: &rusqlite::Connection) -> bool {
        match self {
            Watch::Unread(stale) => connector::still_due(conn, STALE_ACCOUNT, stale),
            Watch::Mail(dm, limit, clock) => {
                connector::silence_still_due(conn, STALE_ACCOUNT, *limit, clock.now(), *dm)
            }
            // One whose reason cannot be checked is dropped, not sent: nothing marks it told, so a
            // later look queues it again with the reason of then.
            Watch::Fetch(stale, word, written) => {
                let due = connector::still_due(conn, STALE_ACCOUNT, stale).and_then(|due| {
                    let now = connector::position(conn, STALE_ACCOUNT, &stale.connector)?;
                    Ok(due && now == *word)
                });
                return written.load(Ordering::SeqCst) && due.unwrap_or(false);
            }
        }
        .unwrap_or(true)
    }

    fn told(&self, conn: &rusqlite::Connection) -> Result<(), crate::Error> {
        let now = jiff::Timestamp::now();
        match self {
            Watch::Unread(stale) | Watch::Fetch(stale, ..) => {
                connector::told(conn, STALE_ACCOUNT, stale, now)
            }
            Watch::Mail(dm, ..) => connector::silence_told(conn, STALE_ACCOUNT, *dm, now),
        }
    }
}

/// What a queued send is, for [`Outbox::end_note`].
pub type NoteToken = u64;

enum NoteState {
    /// Queued, or being sent.
    Pending,
    /// The work ended before the send finished; the text the note is edited to.
    Ended(Text),
    /// Sent, and still carrying the button.
    Sent(SentNote),
}

/// How long the edit that ends a note, or shows an answer, may take, with the waits Discord's rate
/// limits ask for.
pub(super) const EDIT_WAIT: Duration = Duration::from_secs(60);

/// A note as Discord took it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SentNote {
    channel: u64,
    id: u64,
    /// Taken laid out: it can never be edited to plain text.
    laid: bool,
}

impl SentNote {
    /// Edits the note to `text`, without any button, in the form Discord took it. Whatever is
    /// wrong with the layout of the edit, the button goes. An edit not answered for in
    /// [`EDIT_WAIT`] is given up.
    pub(super) async fn end<D: Discord>(self, discord: &D, text: Text) -> Result<(), String> {
        tokio::time::timeout(EDIT_WAIT, self.edit(discord, text))
            .await
            .unwrap_or_else(|_| Err("no answer in time".to_string()))
    }

    async fn edit<D: Discord>(self, discord: &D, text: Text) -> Result<(), String> {
        let SentNote { channel, id, laid } = self;
        let Dm { plain, laying } = said::fixed(text);
        if laid && let Laying::Said(said) = &laying {
            let edited = match laying.laid(plain.clone()) {
                Some(msg) => discord.edit_laid(channel, id, msg).await,
                None => Ok(()),
            };
            return match edited {
                Err(LaidError::Refused(_)) => {
                    discord.edit_laid(channel, id, said.bare(plain)).await
                }
                edited => edited,
            }
            .map_err(|e| e.to_string());
        }
        discord.edit(channel, id, plain).await
    }
}

/// Builds the message of an item that waits for the DM channel, once the channel opens: a link
/// is issued then, so that the one the person gets works. `None` when it is no longer due.
pub(super) type Build = Arc<dyn Fn() -> Option<Outgoing> + Send + Sync>;

/// How the message of a waiting item is made: plain, or with a layout.
#[derive(Clone)]
pub(super) struct Made {
    build: Build,
    /// Used in place of `build` when there is one.
    dm: Option<Arc<dyn Fn() -> Option<Dm> + Send + Sync>>,
}

impl Made {
    pub(super) fn dm(dm: impl Fn() -> Option<Dm> + Send + Sync + 'static) -> Made {
        let dm = Arc::new(dm);
        let plain = dm.clone();
        Made {
            build: Arc::new(move || plain().map(|dm| dm.plain)),
            dm: Some(dm),
        }
    }
}

impl From<Build> for Made {
    fn from(build: Build) -> Made {
        Made { build, dm: None }
    }
}

/// An item that waits for the person's DM channel (see [`Outbox::enqueue_made`]).
#[derive(Clone)]
struct Late {
    /// For a link, its turn: once a newer link of its page is queued or handed out, this item
    /// is obsolete, so that one link goes per start and none ends a newer one's token.
    turn: Option<Turn>,
    person: u64,
    /// As in [`Made`].
    build: Build,
    dm: Option<Arc<dyn Fn() -> Option<Dm> + Send + Sync>>,
}

/// The page a link is for, and which of its links it is (see [`Outbox::supersede`]).
pub(super) type Turn = (&'static str, u64);

/// The person's DM channel, once opened; the bot and the sender share it.
pub(super) type DmChannel = Arc<Mutex<Option<u64>>>;

struct Item {
    /// Set while the item waits for the DM channel to open; `msg` is then not yet built.
    late: Option<Late>,
    /// The turn of a link once `msg` is built (see [`Late`]): its stand-in is asked again too.
    turn: Option<Turn>,
    channel: u64,
    msg: Outgoing,
    /// How `msg` is laid out, if it is.
    laying: Laying,
    note: Option<NoteToken>,
    /// A notice (see [`Outbox::enqueue_notice`]).
    notice: Option<Notice>,
    /// A health DM (see [`Outbox::enqueue_health`]).
    health: Option<HealthDm>,
    /// What a health DM says is wrong with its source, where it says so by itself (see
    /// [`Outbox::enqueue_health_for`]).
    why: Option<Unknown>,
    /// A DM about a connector (see [`Outbox::enqueue_stale`] and [`Outbox::enqueue_silence`]).
    stale: Option<Watch>,
    /// A part of a model's answer (see [`Outbox::enqueue_answer`]).
    answer: Option<Part>,
    /// A draft's approval DM (see [`Outbox::enqueue_offer`]).
    offer: Option<Offer>,
    /// The refusal of this item's layout is still to be written to the record: it is not sent
    /// until it is, so that a replay never sends that layout again (kureha#395).
    unwritten: bool,
    /// Failed sends of this item so far.
    attempts: u32,
    /// Not to be sent before this: a failed send waits here for its retry.
    due: Option<Instant>,
}

/// A part of a model's answer.
#[derive(Clone)]
struct Part {
    of: Arc<Delivery>,
    /// It is the program's own word on the answer, which says nothing without it.
    beneath: bool,
    /// What such a word names, to be looked at again before it is sent (kureha#526).
    look: Option<Arc<Look>>,
}

/// Every kind of notice kureha sends to the person by itself: the one list (kureha#166). Each
/// kind takes the same paths: live delivery by its owner, the cancel of a stop (in the outbox's
/// memory, and in the record), the replay at a restart, and the day's cap of non-urgent notices.
/// A new kind is added here first; `tests/notice_kinds.rs` matches on this list without a
/// default arm, so it does not build until that test drives the new kind through the paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    /// The DM announcing new pending entries (`notify.rs`).
    PendingList,
    /// A morning list (`morning.rs`).
    MorningList,
    /// The return of a put-off entry (`later.rs`).
    Return,
    /// A notice the partner raised by itself (`notice.rs`).
    Partner,
    /// A money cap told to the person (`money.rs`).
    MoneyCap,
    /// An offer, a cancel button or an outcome of the send gate (`gate/gate.rs`).
    Gate,
    /// A refusal of a draft told to the person (`draft.rs`).
    DraftRefusal,
    /// A host the model child's relay refused (`Bot::egress_loop`): it has no row.
    RefusedHost,
    /// That this run has no model, and why (`no_model.rs`).
    NoModel,
    /// What the person asked to be told of: its card, its receipt, or its time (`remind.rs`).
    Reminder,
}

/// What a restart does with a notice of a kind that an earlier run left `queued`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtStart {
    /// It is sent again.
    Sent,
    /// It is marked `dropped`, and its owner makes it again from its own record if it is still
    /// due.
    Dropped,
    /// The kind has no row: nothing is left to replay.
    NoRow,
}

impl NoticeKind {
    /// All kinds.
    pub const ALL: [NoticeKind; 10] = [
        NoticeKind::PendingList,
        NoticeKind::MorningList,
        NoticeKind::Return,
        NoticeKind::Partner,
        NoticeKind::MoneyCap,
        NoticeKind::Gate,
        NoticeKind::DraftRefusal,
        NoticeKind::RefusedHost,
        NoticeKind::NoModel,
        NoticeKind::Reminder,
    ];

    /// Whether a notice of this kind is written down as a `notice` row before it is queued.
    pub fn has_row(self) -> bool {
        self != NoticeKind::RefusedHost
    }

    /// Whether `store::non_urgent_count` counts it towards the day's cap of non-urgent notices.
    pub fn counts_to_cap(self) -> bool {
        matches!(
            self,
            NoticeKind::MorningList | NoticeKind::Return | NoticeKind::Partner
        )
    }

    /// What a restart does with one an earlier run left `queued`.
    pub fn at_start(self) -> AtStart {
        match self {
            NoticeKind::Partner | NoticeKind::Gate | NoticeKind::NoModel | NoticeKind::Reminder => {
                AtStart::Dropped
            }
            NoticeKind::RefusedHost => AtStart::NoRow,
            _ => AtStart::Sent,
        }
    }
}

/// A queued notice: its kind, its `notice` row when it has one, and its event reference.
#[derive(Debug, Clone)]
pub(super) struct Notice {
    pub(super) kind: NoticeKind,
    pub(super) id: Option<i64>,
    pub(super) reference: String,
}

/// What a message is held to as it is queued.
#[derive(Debug, Clone, Copy)]
pub(super) enum Hold {
    /// The gate as it is now.
    Gate,
    /// The beginning of work that asked the model (kureha#487): it queues nothing once a stop came
    /// since, also when a resume followed. `None` is work that a stop met as it began.
    Work(Option<Began>),
}

#[derive(Default)]
struct Notes {
    next: NoteToken,
    states: HashMap<NoteToken, NoteState>,
}

pub struct Outbox {
    queue: Mutex<VecDeque<Item>>,
    notes: Mutex<Notes>,
    ready: Notify,
    gate: Arc<Children>,
    /// Counts the cancels; changed under the queue's lock.
    generation: AtomicU64,
    /// The rows of the notices being sent now: taken from the queue, Discord's answer not yet
    /// written. A stop leaves them as they are (see [`Outbox::in_flight`]).
    flying: Mutex<std::collections::HashSet<i64>>,
    /// The DMs of reminders that Discord took and whose row could not be marked: the promise loop
    /// counts each as sent and marks it later (kureha#359).
    unmarked: Mutex<Vec<Sent>>,
    /// The rows of the DMs of `gate/desk_watch.rs`, and what Discord took of them without a mark:
    /// the watch marks each later (kureha#321).
    desk: Mutex<std::collections::HashSet<i64>>,
    desk_unmarked: Mutex<Vec<Sent>>,
    /// The turn of the newest link of each key. Taken after the queue's lock, never before.
    turns: Mutex<HashMap<&'static str, u64>>,
    /// The order of the replies sent past the queue; a queued link stands in it while it is sent.
    pub(super) replies: Replies,
    /// Whether this run can act on an answer button; asked at each send of a DM that has some.
    pub(super) answers: AtomicBool,
    /// The bot's clock: the age a returned entry shows is taken at each send.
    pub(super) clock: Mutex<Arc<dyn Clock>>,
}

/// Takes a notice's row out of [`Outbox::in_flight`] when its send is over.
struct Flight {
    outbox: Arc<Outbox>,
    id: Option<i64>,
}

impl Drop for Flight {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            self.outbox.flying.lock().unwrap().remove(&id);
        }
    }
}

impl Outbox {
    pub(super) fn new(gate: Arc<Children>) -> Self {
        Outbox {
            queue: Mutex::new(VecDeque::new()),
            notes: Mutex::new(Notes::default()),
            ready: Notify::new(),
            gate,
            generation: AtomicU64::new(0),
            flying: Mutex::new(std::collections::HashSet::new()),
            unmarked: Mutex::default(),
            desk: Mutex::default(),
            desk_unmarked: Mutex::default(),
            turns: Mutex::new(HashMap::new()),
            replies: Replies::default(),
            answers: AtomicBool::new(false),
            clock: Mutex::new(Arc::new(super::SystemClock)),
        }
    }

    /// Whether a message held to `hold` may be queued now. To be asked under the queue's lock, which
    /// stop's cancel takes too: a stop is counted before it cancels, so what is queued before the
    /// count is dropped by the cancel, and what comes after it is refused here.
    fn may_queue(&self, hold: Hold) -> bool {
        match hold {
            Hold::Gate => self.gate.is_open(),
            Hold::Work(began) => began.is_some_and(|began| self.gate.unstopped_since(began)),
        }
    }

    /// Takes the next turn of `key`, for a newer link: every earlier one that still waits for
    /// the DM channel is obsolete, also one whose opening is under way. To be called before the
    /// first wait on the way to the queue, and before the newer link is handed out.
    pub(super) fn supersede(&self, key: &'static str) -> Turn {
        let _queue = self.queue.lock().unwrap();
        let mut turns = self.turns.lock().unwrap();
        let turn = turns.entry(key).or_default();
        *turn += 1;
        (key, *turn)
    }

    fn superseded(&self, turn: Option<Turn>) -> bool {
        turn.is_some_and(|(key, turn)| self.turns.lock().unwrap().get(key) != Some(&turn))
    }

    /// The rows of the notices being sent now. Their send's result is not known: a stop leaves
    /// each `queued`, so that it goes once after a resume if Discord did not take it.
    pub(super) fn in_flight(&self) -> Vec<i64> {
        self.flying.lock().unwrap().iter().copied().collect()
    }

    /// The rows of every notice that waits here or is being sent, read under the queue's lock: a
    /// send that failed is back in the queue before it is out of the flight, so none is missed. To
    /// be read before [`Outbox::unmarked`] and the rows' states, which a send writes first.
    pub(super) fn held(&self) -> std::collections::HashSet<i64> {
        let queue = self.queue.lock().unwrap();
        let mut held = self.flying.lock().unwrap().clone();
        held.extend(queue.iter().filter_map(|i| i.notice.as_ref()?.id));
        held
    }

    /// The notice of the row `id` is one of the watch's.
    pub(super) fn desk_notice(&self, id: i64) {
        self.desk.lock().unwrap().insert(id);
    }

    /// What Discord took of the watch's DMs without a mark in the record.
    pub(super) fn desk_unmarked(&self) -> Vec<Sent> {
        self.desk_unmarked.lock().unwrap().clone()
    }

    /// The row `id` of the watch is marked now.
    pub(super) fn desk_marked(&self, id: i64) {
        self.desk_unmarked.lock().unwrap().retain(|s| s.id != id);
    }

    /// What Discord took of the reminders' DMs without a mark in the record.
    pub(super) fn unmarked(&self) -> Vec<Sent> {
        self.unmarked.lock().unwrap().clone()
    }

    /// `marked` are in the record now.
    pub(super) fn marked(&self, marked: &[Sent]) {
        let mut unmarked = self.unmarked.lock().unwrap();
        unmarked.retain(|s| !marked.contains(s));
    }

    /// How many stops have cancelled the queue: a caller that waits before it queues reads it
    /// before and after, and queues nothing when a stop came between.
    pub(super) fn cancels(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Puts a notice, health DM, stale-connector DM or approval DM whose send failed back at the head of the queue, to be sent
    /// again after a wait that doubles with each failure. It stays in the queue, so a stop's
    /// cancel counts and drops it like any waiting send, and a closed gate holds it back. A send
    /// that was in flight when a stop cancelled (`generation` is no longer current) is not put
    /// back, and false says so: the stop withheld it. Its notice row stays `queued` for the next
    /// start where the send's result is not known; one that never reached Discord is the
    /// caller's to drop. A health
    /// DM waiting here counts as the one queued for its source, so no second one is queued, and
    /// [`Health::hand_over`] asks again when it is due.
    fn retry(&self, mut item: Item, generation: u64) -> bool {
        item.attempts = item.attempts.saturating_add(1);
        item.due =
            Some(Instant::now() + DEFAULT_RETRY_DELAY * (1u32 << (item.attempts - 1).min(6)));
        let mut queue = self.queue.lock().unwrap();
        if self.generation.load(Ordering::SeqCst) != generation {
            return false;
        }
        if item.late.as_ref().is_some_and(|l| self.superseded(l.turn)) {
            return true;
        }
        // The same health DM queued meanwhile has the fresher text: it replaces this one.
        if item.health.is_some()
            && queue
                .iter()
                .any(|i| i.health.is_some() && i.health == item.health)
        {
            return true;
        }
        if item.stale.is_some() && queue.iter().any(|i| i.stale == item.stale) {
            return true;
        }
        queue.push_front(item);
        drop(queue);
        self.ready.notify_one();
        true
    }

    /// Puts an item taken at `generation` back at the head of the queue; one that a stop
    /// cancelled since is dropped. Returns whether it was put back.
    fn requeue(&self, item: Item, generation: u64) -> bool {
        let mut queue = self.queue.lock().unwrap();
        if self.generation.load(Ordering::SeqCst) != generation {
            return false;
        }
        queue.push_front(item);
        drop(queue);
        self.ready.notify_one();
        true
    }

    /// As [`Outbox::requeue`], for an item taken while it waited for the DM channel: its message
    /// is built here, under the queue's lock, so never after a stop cancelled it (building a link
    /// issues its token). One that is no longer due is dropped. While the gate is closed it stays
    /// unbuilt, for the stop's cancel.
    fn requeue_built(&self, mut item: Item, late: Late, channel: u64, generation: u64) {
        let mut queue = self.queue.lock().unwrap();
        if self.generation.load(Ordering::SeqCst) != generation || self.superseded(late.turn) {
            return;
        }
        if self.gate.is_open() {
            let made = match &late.dm {
                Some(dm) => dm(),
                None => (late.build)().map(Dm::from),
            };
            let Some(Dm { plain, laying }) = made else {
                return;
            };
            item.turn = late.turn;
            item.channel = channel;
            item.msg = plain;
            item.laying = laying;
        } else {
            item.late = Some(late);
        }
        queue.push_front(item);
        drop(queue);
        self.ready.notify_one();
    }

    /// When the earliest waiting retry is due, if any.
    fn next_due(&self) -> Option<Instant> {
        self.queue
            .lock()
            .unwrap()
            .iter()
            .filter_map(|i| i.due)
            .min()
    }

    /// Queues a health DM; returns false, dropping it, when the gate is closed. One already
    /// waiting for the same source and kind is not queued twice (one that waits for a retry is
    /// made due now, as the read that queues it again says it still is). Queueing marks nothing: the
    /// sender asks [`Health`] at hand-over and marks it once Discord took it.
    pub(super) fn enqueue_health(&self, channel: u64, msg: impl Into<Dm>, dm: HealthDm) -> bool {
        self.enqueue_health_for(channel, msg.into(), dm, None)
    }

    /// As [`Outbox::enqueue_health`], for a warning that says `why`: it goes only while its source
    /// still fails for that reason (kureha#361).
    pub(super) fn enqueue_health_for(
        &self,
        channel: u64,
        msg: Dm,
        dm: HealthDm,
        why: Option<Unknown>,
    ) -> bool {
        let Dm { plain: msg, laying } = msg;
        let mut queue = self.queue.lock().unwrap();
        // Checked under the queue's lock, which stop's cancel takes too.
        if !self.gate.is_open() {
            return false;
        }
        if let Some(waiting) = queue.iter_mut().find(|i| i.health.as_ref() == Some(&dm)) {
            // A fresh read still says it is due: one that waits for its retry goes now, with the
            // fresh text (the count or the error may have changed since).
            waiting.due = None;
            waiting.msg = msg;
            waiting.laying = laying;
            waiting.why = why;
            drop(queue);
            self.ready.notify_one();
            return true;
        }
        queue.push_back(Item {
            late: None,
            turn: None,
            channel,
            msg,
            laying,
            note: None,
            notice: None,
            health: Some(dm),
            why,
            stale: None,
            answer: None,
            offer: None,
            unwritten: false,
            attempts: 0,
            due: None,
        });
        drop(queue);
        self.ready.notify_one();
        true
    }

    /// Queues a stale-connector DM; returns false, dropping it, when the gate is closed. One
    /// already waiting for the same stale spell is not queued twice (one that waits for its retry
    /// is made due now). Queueing marks nothing: the sender calls [`connector::told`] once
    /// Discord took it.
    pub(super) fn enqueue_stale(&self, channel: u64, msg: impl Into<Dm>, stale: Stale) -> bool {
        self.enqueue_watch(channel, msg.into(), Watch::Unread(stale))
    }

    /// As [`Outbox::enqueue_stale`], for the mail program's last good fetch and the `word` the DM
    /// says why by. It goes only while `written` holds.
    pub(super) fn enqueue_fetch(
        &self,
        channel: u64,
        msg: Dm,
        stale: Stale,
        word: String,
        written: Arc<AtomicBool>,
    ) -> bool {
        self.enqueue_watch(channel, msg, Watch::Fetch(stale, word, written))
    }

    /// Queues a DM about arriving mail, as [`Outbox::enqueue_stale`] does; the sender calls
    /// [`connector::silence_told`] once Discord took it.
    pub(super) fn enqueue_silence(
        &self,
        channel: u64,
        msg: impl Into<Dm>,
        dm: Silence,
        limit: Duration,
        clock: Arc<dyn Clock>,
    ) -> bool {
        self.enqueue_watch(channel, msg.into(), Watch::Mail(dm, limit, clock))
    }

    fn enqueue_watch(&self, channel: u64, msg: Dm, watch: Watch) -> bool {
        let Dm { plain: msg, laying } = msg;
        let mut queue = self.queue.lock().unwrap();
        if !self.gate.is_open() {
            return false;
        }
        if let Some(waiting) = queue.iter_mut().find(|i| i.stale.as_ref() == Some(&watch)) {
            waiting.due = None;
            drop(queue);
            self.ready.notify_one();
            return true;
        }
        queue.push_back(Item {
            late: None,
            turn: None,
            channel,
            msg,
            laying,
            note: None,
            notice: None,
            health: None,
            why: None,
            stale: Some(watch),
            answer: None,
            offer: None,
            unwritten: false,
            attempts: 0,
            due: None,
        });
        drop(queue);
        self.ready.notify_one();
        true
    }

    /// Queues a draft's approval DM; returns false, dropping it, when `hold` refuses it. The
    /// sender asks [`approval::offer_due`] before each try, sends it again after a failed one,
    /// and writes [`approval::OFFER_SENT`] once Discord took it. With no `channel` (the DM could
    /// not be opened) the sender opens it at each try.
    pub(super) fn enqueue_offer(
        &self,
        hold: Hold,
        channel: Option<u64>,
        msg: impl Into<Dm>,
        offer: Offer,
    ) -> bool {
        let Dm { plain: msg, laying } = msg.into();
        let mut queue = self.queue.lock().unwrap();
        if !self.may_queue(hold) {
            return false;
        }
        queue.push_back(Item {
            late: None,
            turn: None,
            channel: channel.unwrap_or(UNOPENED),
            msg,
            laying,
            note: None,
            notice: None,
            health: None,
            why: None,
            stale: None,
            answer: None,
            offer: Some(offer),
            unwritten: false,
            attempts: 0,
            due: None,
        });
        drop(queue);
        self.ready.notify_one();
        true
    }

    /// Queues a message that is built when the sender takes it, with the DM channel open. With
    /// `waits`, the DM could not be opened just now: the sender tries again with the outbox's
    /// doubling waits (the first one already counted). A link carries the `turn` its caller
    /// took; one of a page whose link already waits keeps that item's place, as `made` now makes it,
    /// so that one goes: with its waits, or at once when the DM has opened since. A stop cancels
    /// it like any waiting send. Returns false, dropping it, when the gate is closed, a newer
    /// link of its page was queued or handed out since its turn, or a stop came since the caller
    /// read `since` from [`Outbox::cancels`], also when a resume followed it.
    pub(super) fn enqueue_made(
        &self,
        since: u64,
        waits: bool,
        turn: Option<Turn>,
        person: u64,
        notice: Option<Notice>,
        made: Made,
    ) -> bool {
        self.enqueue_made_of(Hold::Gate, since, waits, turn, person, notice, made)
    }

    /// [`Outbox::enqueue_made`] for a message that `hold` may refuse too.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn enqueue_made_of(
        &self,
        hold: Hold,
        since: u64,
        waits: bool,
        turn: Option<Turn>,
        person: u64,
        notice: Option<Notice>,
        made: Made,
    ) -> bool {
        let Made { build, dm } = made;
        let mut queue = self.queue.lock().unwrap();
        // All checked under the queue's lock, which stop's cancel and `supersede` take too.
        if !self.may_queue(hold)
            || self.generation.load(Ordering::SeqCst) != since
            || self.superseded(turn)
        {
            return false;
        }
        let late = Late {
            turn,
            person,
            build,
            dm,
        };
        if let Some((key, _)) = turn
            && let Some(waiting) = queue.iter_mut().find(|i| {
                i.late
                    .as_ref()
                    .is_some_and(|l| l.turn.is_some_and(|t| t.0 == key))
            })
        {
            waiting.late = Some(late);
            if !waits {
                waiting.due = None;
                drop(queue);
                self.ready.notify_one();
            }
            return true;
        }
        queue.push_back(Item {
            late: Some(late),
            turn: None,
            channel: UNOPENED,
            msg: Outgoing::composed(String::new()),
            laying: Laying::Plain,
            note: None,
            notice,
            health: None,
            why: None,
            stale: None,
            answer: None,
            offer: None,
            unwritten: false,
            attempts: u32::from(waits),
            due: waits.then(|| Instant::now() + DEFAULT_RETRY_DELAY),
        });
        drop(queue);
        self.ready.notify_one();
        true
    }

    /// [`Outbox::enqueue_made`] with a plain message, as the tests below queue it.
    #[cfg(test)]
    fn enqueue_unopened(
        &self,
        since: u64,
        waits: bool,
        turn: Option<Turn>,
        person: u64,
        notice: Option<Notice>,
        build: Build,
    ) -> bool {
        self.enqueue_made(since, waits, turn, person, notice, build.into())
    }

    /// Queues a message for a channel; returns false, dropping it, when the gate is closed.
    /// The work path sends through this; so may a test.
    pub fn enqueue(&self, channel: u64, msg: Outgoing) -> bool {
        self.enqueue_dm(channel, msg.into())
    }

    /// As [`Outbox::enqueue`], for a message that may be laid out.
    pub(super) fn enqueue_dm(&self, channel: u64, msg: Dm) -> bool {
        let Dm { plain: msg, laying } = msg;
        let mut queue = self.queue.lock().unwrap();
        // Checked under the queue's lock, which stop's cancel takes too: a send is either queued
        // before the cancel, which drops it, or refused. None is left behind for a resume to send.
        if !self.gate.is_open() {
            return false;
        }
        queue.push_back(Item {
            late: None,
            turn: None,
            channel,
            msg,
            laying,
            note: None,
            notice: None,
            health: None,
            why: None,
            stale: None,
            answer: None,
            offer: None,
            unwritten: false,
            attempts: 0,
            due: None,
        });
        drop(queue);
        self.ready.notify_one();
        true
    }

    /// Queues the parts of a model's answer, and `beneath` them the program's own word on it, in one
    /// step, so that no part of another answer comes between them (kureha#453); false, dropping them
    /// all, when `hold` refuses them. The answer's row is written by the sender once every part was
    /// accepted (see [`Delivery`]); a part dropped here, or from the queue by a stop's cancel, records
    /// it as stopped. What is `beneath` is not sent once a part of its answer failed.
    pub(super) fn enqueue_answer_of(
        &self,
        hold: Hold,
        channel: u64,
        parts: Vec<Dm>,
        beneath: Vec<Dm>,
        answer: Arc<Delivery>,
    ) -> bool {
        let beneath = beneath.into_iter().map(Beneath::from).collect();
        self.enqueue_answer_looked(hold, channel, parts, beneath, answer)
    }

    /// [`Outbox::enqueue_answer_of`] with what each of `beneath` was made from: it is looked at again
    /// right before it is sent.
    pub(super) fn enqueue_answer_looked(
        &self,
        hold: Hold,
        channel: u64,
        parts: Vec<Dm>,
        beneath: Vec<Beneath>,
        answer: Arc<Delivery>,
    ) -> bool {
        let parts = parts.into_iter().map(|dm| (dm, false, None));
        let beneath = beneath.into_iter().map(|b| (b.dm, true, b.look));
        let mut queue = self.queue.lock().unwrap();
        if !self.may_queue(hold) {
            return false;
        }
        for (Dm { plain: msg, laying }, beneath, look) in parts.chain(beneath) {
            queue.push_back(Item {
                late: None,
                turn: None,
                channel,
                msg,
                laying,
                note: None,
                notice: None,
                health: None,
                why: None,
                stale: None,
                answer: Some(Part {
                    of: answer.clone(),
                    beneath,
                    look: look.map(Arc::new),
                }),
                offer: None,
                unwritten: false,
                attempts: 0,
                due: None,
            });
        }
        drop(queue);
        self.ready.notify_one();
        true
    }

    /// [`Outbox::enqueue_answer_of`] held to the gate alone, as the tests below queue it.
    #[cfg(test)]
    fn enqueue_answer(
        &self,
        channel: u64,
        parts: Vec<Dm>,
        beneath: Vec<Dm>,
        answer: Arc<Delivery>,
    ) -> bool {
        self.enqueue_answer_of(Hold::Gate, channel, parts, beneath, answer)
    }

    /// Queues a notice whose queueing is already written down. Returns false, leaving it out,
    /// when the gate is closed; its row, if it has one, is then still `queued`, and the caller
    /// marks it `dropped` (`Bot::enqueue_or_drop`), as a stop does for the ones it finds.
    pub(super) fn enqueue_notice(&self, channel: u64, msg: impl Into<Dm>, notice: Notice) -> bool {
        self.enqueue_notice_of(Hold::Gate, channel, msg, notice)
    }

    /// [`Outbox::enqueue_notice`] for a notice that `hold` may refuse.
    pub(super) fn enqueue_notice_of(
        &self,
        hold: Hold,
        channel: u64,
        msg: impl Into<Dm>,
        notice: Notice,
    ) -> bool {
        let Dm { plain: msg, laying } = msg.into();
        // A bot with no event log writes no row, so a kind may lack one; a row-less kind never
        // has one.
        debug_assert!(
            notice.id.is_none() || notice.kind.has_row(),
            "{:?}",
            notice.kind
        );
        let mut queue = self.queue.lock().unwrap();
        // Checked under the queue's lock, which stop's cancel takes too.
        if !self.may_queue(hold) {
            return false;
        }
        queue.push_back(Item {
            late: None,
            turn: None,
            channel,
            msg,
            laying,
            note: None,
            notice: Some(notice),
            health: None,
            why: None,
            stale: None,
            answer: None,
            offer: None,
            unwritten: false,
            attempts: 0,
            due: None,
        });
        drop(queue);
        self.ready.notify_one();
        true
    }

    /// Queues a note whose buttons are to be removed when its work ends; `None`, dropping it,
    /// when `hold` refuses it.
    pub(super) fn enqueue_note(
        &self,
        hold: Hold,
        channel: u64,
        msg: impl Into<Dm>,
    ) -> Option<NoteToken> {
        let Dm { plain: msg, laying } = msg.into();
        // The queue's lock first, then the notes', as stop's cancel takes them; the gate is
        // checked under both.
        let mut queue = self.queue.lock().unwrap();
        if !self.may_queue(hold) {
            return None;
        }
        let token = {
            let mut notes = self.notes.lock().unwrap();
            notes.next += 1;
            let token = notes.next;
            notes.states.insert(token, NoteState::Pending);
            token
        };
        queue.push_back(Item {
            late: None,
            turn: None,
            channel,
            msg,
            laying,
            note: Some(token),
            notice: None,
            health: None,
            why: None,
            stale: None,
            answer: None,
            offer: None,
            unwritten: false,
            attempts: 0,
            due: None,
        });
        drop(queue);
        self.ready.notify_one();
        Some(token)
    }

    /// Ends a note's work with `text`. Returns the note when it is sent and the caller is to edit
    /// it; otherwise the sender edits it, or drops it, by itself.
    pub(super) fn end_note(&self, token: NoteToken, text: Text) -> Option<SentNote> {
        let mut notes = self.notes.lock().unwrap();
        match notes.states.get(&token)? {
            NoteState::Pending => {
                notes.states.insert(token, NoteState::Ended(text));
                None
            }
            NoteState::Sent(sent) => {
                let sent = *sent;
                notes.states.remove(&token);
                Some(sent)
            }
            NoteState::Ended(_) => None,
        }
    }

    /// Ends every note not yet ended, as [`Outbox::end_note`] does each; returns the sent ones.
    pub(super) fn end_all_notes(&self, text: Text) -> Vec<SentNote> {
        let tokens: Vec<NoteToken> = self.notes.lock().unwrap().states.keys().copied().collect();
        tokens
            .into_iter()
            .filter_map(|t| self.end_note(t, text.clone()))
            .collect()
    }

    /// Empties the queue; returns how many waiting sends it dropped.
    pub fn cancel_all(&self) -> usize {
        self.cancel_all_notices().0
    }

    /// Empties the queue; returns how many waiting sends it dropped, and the notices among them
    /// that have a row, as (id, event reference).
    pub(super) fn cancel_all_notices(&self) -> (usize, Vec<(i64, String)>) {
        let (n, notices, _) = self.cancel_noting_in_flight();
        (n, notices)
    }

    /// As [`Outbox::cancel_all_notices`], and the rows of the notices being sent, sampled under
    /// the queue's lock, which `pop` holds from its gate check to noting its row: none is missed.
    pub(super) fn cancel_noting_in_flight(&self) -> (usize, Vec<(i64, String)>, Vec<i64>) {
        let mut queue = self.queue.lock().unwrap();
        let sending = self.in_flight();
        let n = queue.len();
        let mut notes = self.notes.lock().unwrap();
        let mut notices = Vec::new();
        // A send in flight now is of the generation before this one: if it fails, it is not
        // sent again (see `retry`). A health DM dropped here marked nothing: the mark is written
        // only once Discord took it.
        self.generation.fetch_add(1, Ordering::SeqCst);
        for item in queue.drain(..) {
            if let Some(token) = item.note {
                notes.states.remove(&token);
            }
            if let Some(Notice {
                id: Some(id),
                reference,
                ..
            }) = item.notice
            {
                notices.push((id, reference));
            }
        }
        (n, notices, sending)
    }

    /// How many sends are waiting.
    pub fn len(&self) -> usize {
        self.queue.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The next send, or `None` while the queue is empty or the gate is closed: the last point
    /// where a send can be withheld. A closed gate leaves the queue as it is, under the queue's
    /// lock, so a stop's cancel (which comes after the gate closes) finds every waiting send,
    /// counts it and marks its notice dropped; at a shutdown its notice stays `queued` for the
    /// next start.
    ///
    /// Returns the item with the cancel generation it was taken in. A health DM never overtakes
    /// an earlier one of the same source that waits for its retry: the person must not get a
    /// recovery before the warning it follows.
    fn pop(&self) -> Option<(Item, u64)> {
        let mut queue = self.queue.lock().unwrap();
        if !self.gate.is_open() {
            return None;
        }
        let now = Instant::now();
        let at = (0..queue.len()).find(|&n| {
            let i = &queue[n];
            i.due.is_none_or(|d| d <= now)
                && !i.health.as_ref().is_some_and(|h| {
                    queue
                        .iter()
                        .take(n)
                        .any(|e| e.health.as_ref().is_some_and(|eh| eh.source == h.source))
                })
        })?;
        let item = queue.remove(at)?;
        // Noted under the queue's lock, which stop's cancel takes: no row is in neither.
        if let Some(Notice { id: Some(id), .. }) = &item.notice {
            self.flying.lock().unwrap().insert(*id);
        }
        Some((item, self.generation.load(Ordering::SeqCst)))
    }

    /// Whether a note is still to be sent: not ended, not cancelled.
    fn note_is_pending(&self, token: NoteToken) -> bool {
        let mut notes = self.notes.lock().unwrap();
        match notes.states.get(&token) {
            Some(NoteState::Pending) => true,
            _ => {
                notes.states.remove(&token);
                false
            }
        }
    }

    /// Records a note's send (`None`: Discord took none); returns the note and what to edit it to
    /// when its work ended meanwhile.
    fn note_sent(&self, token: NoteToken, sent: Option<SentNote>) -> Option<(SentNote, Text)> {
        let mut notes = self.notes.lock().unwrap();
        match (notes.states.remove(&token), sent) {
            (Some(NoteState::Pending), Some(sent)) => {
                notes.states.insert(token, NoteState::Sent(sent));
                None
            }
            (Some(NoteState::Ended(text)), Some(sent)) => Some((sent, text)),
            _ => None,
        }
    }
}

/// What the sender finds of a notice's row right before Discord.
enum Ready {
    /// It goes; with what this send shows, and whether Discord already refused its layout.
    Goes(Option<Box<layout::Layout>>, bool),
    /// It does not.
    No,
    /// Its entries are all gone: the queued line (id, reference, text) goes in its place.
    Instead((i64, String, String)),
}

/// Starts the one sender task; it runs as long as the runtime does.
pub(super) fn spawn_sender<D: Discord>(
    outbox: Arc<Outbox>,
    discord: Arc<D>,
    log: Arc<dyn Log>,
    events: Option<Arc<EventLog>>,
    health: Arc<Mutex<Health>>,
    dm_channel: DmChannel,
) {
    let log_for = events.clone();
    let event = move |kind: &str, reference: &str, detail: &str| {
        if let Some(events) = &log_for {
            events.record(kind, reference, detail);
        }
    };
    tokio::spawn(async move {
        loop {
            let Some((item, generation)) = outbox.pop() else {
                // `notify_one` keeps a permit, so an item queued since `pop` is not missed. With
                // the gate closed nothing is queued again, so the sender waits for good; with it
                // open, a retry waiting for its time ends the wait too.
                match outbox.next_due().filter(|_| outbox.gate.is_open()) {
                    Some(at) => {
                        tokio::select! {
                            () = outbox.ready.notified() => {}
                            () = tokio::time::sleep_until(at) => {}
                        }
                    }
                    None => outbox.ready.notified().await,
                }
                continue;
            };
            let _flight = Flight {
                outbox: outbox.clone(),
                id: item.notice.as_ref().and_then(|n| n.id),
            };
            let Item {
                late,
                turn,
                channel,
                mut msg,
                mut laying,
                note,
                notice,
                health: dm,
                why,
                stale,
                answer,
                offer,
                unwritten,
                attempts,
                due,
            } = item;
            // An item that waits for the DM channel: once it opens, the message is built and
            // queued again with the channel, so that all that is asked before a send is asked.
            if let Some(late) = late {
                let known = *dm_channel.lock().unwrap();
                let opened = match known {
                    Some(c) => Ok(c),
                    None => discord.open_dm(late.person).await,
                };
                let mut again = Item {
                    late: None,
                    turn,
                    channel,
                    msg,
                    laying,
                    note,
                    notice,
                    health: dm,
                    why,
                    stale,
                    answer,
                    offer,
                    unwritten,
                    attempts,
                    due,
                };
                match opened {
                    Ok(c) => {
                        *dm_channel.lock().unwrap() = Some(c);
                        outbox.requeue_built(again, late, c, generation);
                    }
                    Err(e) => {
                        log.line(&format!("could not open the DM: {e}"));
                        again.late = Some(late);
                        outbox.retry(again, generation);
                    }
                }
                continue;
            }
            // A link, or the stand-in of one Discord refused, goes only while no newer one of its
            // page was handed out: that one ended its token. Its place is taken first and kept until
            // Discord answered, so that a newer link asked for meanwhile comes after it.
            let _place = turn.map(|_| outbox.replies.turn());
            if outbox.superseded(turn) {
                continue;
            }
            // It would stand beneath another answer, as if it spoke of that one.
            if answer.as_ref().is_some_and(|p| p.beneath && p.of.failed()) {
                continue;
            }
            // What the person forgot since a frame beneath an answer was queued is not sent in it
            // (kureha#526): asked here, the last point before Discord.
            if let (Some(look), Some(events)) =
                (answer.as_ref().and_then(|p| p.look.as_deref()), &events)
                && let Some(made) = look.again(events, log.as_ref())
            {
                msg = made.plain;
                // A layout that Discord refused stays its plain stand-in.
                if !matches!(laying, Laying::StandIn) {
                    laying = made.laying;
                }
            }
            // A DM about a connector goes only while it is still due: the told mark is asked
            // here, the last point before Discord.
            if let (Some(stale), Some(events)) = (&stale, &events)
                && !events.with_conn(|c| stale.still_due(c))
            {
                continue;
            }
            // A health DM goes only while its source is still where it would put it: the owner
            // of the mark decides here, the last point before Discord.
            if let Some(dm) = &dm {
                let health = health.lock().unwrap();
                if !health.hand_over(dm, tokio::time::Instant::now())
                    || why.is_some_and(|why| !health.still_for(&dm.source, why))
                {
                    continue;
                }
            }
            let reference = notice
                .as_ref()
                .map(|n| n.reference.clone())
                .or_else(|| offer.map(|o| format!("draft@{}", o.draft_id)))
                .unwrap_or_else(|| "reply".to_string());
            let Some(token) = note else {
                let mut again = Item {
                    late: None,
                    turn,
                    channel,
                    msg: msg.clone(),
                    laying: laying.clone(),
                    note: None,
                    notice: notice.clone(),
                    health: dm.clone(),
                    why,
                    stale: stale.clone(),
                    answer: None,
                    offer,
                    unwritten,
                    attempts,
                    due,
                };
                // An approval DM goes only while it is still due: asked here, the last point
                // before Discord. When the record cannot be read it waits like a failed send.
                if let (Some(offer), Some(events)) = (&offer, &events) {
                    match events.with_conn(|c| approval::offer_due(c, offer)) {
                        Ok(true) => {}
                        Ok(false) => continue,
                        Err(e) => {
                            log.line(&format!("an offer could not be read, not sent yet: {e}"));
                            outbox.retry(again, generation);
                            continue;
                        }
                    }
                }
                if let Some(offer) = offer
                    && channel == UNOPENED
                {
                    match discord.open_dm(offer.person).await {
                        // Opening took time: it is queued again with its channel, so that all
                        // that is asked before a send is asked again.
                        Ok(c) => {
                            again.channel = c;
                            outbox.requeue(again, generation);
                        }
                        Err(e) => {
                            log.line(&format!("could not open the DM: {e}"));
                            event(kind::SEND_FAILED, &reference, &e);
                            outbox.retry(again, generation);
                        }
                    }
                    continue;
                }
                // A notice with a row goes only while the row is `queued`: a forget, in another
                // process, drops the row of a DM that can hold text of the forgotten mail
                // (kureha#205). When the row cannot be read the DM waits like a failed send.
                if let (Some(Notice { id: Some(id), .. }), Some(events)) = (&notice, &events) {
                    let on = outbox.answers.load(Ordering::SeqCst);
                    let clock = outbox.clock.lock().unwrap().clone();
                    let ready = events.with_conn(|c| {
                        if unwritten && !crate::store::layout_refused(c, &reference, *id)? {
                            let now = Timestamp::now();
                            let detail = crate::store::refused_detail(*id);
                            crate::store::append(
                                c,
                                now,
                                kind::LAYOUT_REFUSED,
                                &reference,
                                &detail,
                            )?;
                        }
                        // A new-entry DM whose entries are all gone is not sent as news.
                        let stored = crate::store::notice_layout(c, *id)?;
                        // One with no layout, or one that does not read, is asked too.
                        let of_new = stored
                            .as_deref()
                            .and_then(layout::Layout::read)
                            .is_none_or(|l| l.is_of_new_entries());
                        let closed = if of_new {
                            crate::store::drop_closed_notice(
                                c,
                                *id,
                                &reference,
                                clock.now(),
                                layout::closed_line,
                            )?
                        } else {
                            None
                        };
                        if let Some(line) = closed {
                            return Ok(Ready::Instead(line));
                        }
                        // A layout Discord refused is not sent again, also by a replay.
                        let refused = crate::store::layout_refused(c, &reference, *id)?;
                        let now = match &mut laying {
                            Laying::Laid(layout) if !refused => {
                                super::answer::before_send(c, *id, layout, on)?
                            }
                            _ => None,
                        };
                        let queued = crate::store::notice_queued(c, *id)?;
                        let goes = queued && super::remind::in_time(c, *id, || clock.now())?;
                        Ok::<_, crate::Error>(if goes {
                            Ready::Goes(now.map(Box::new), refused)
                        } else {
                            Ready::No
                        })
                    });
                    again.laying = laying.clone();
                    match ready {
                        // What this one send shows; a later one is asked anew.
                        Ok(Ready::Goes(now, refused)) => {
                            again.unwritten = false;
                            if let Some(now) = now {
                                laying = Laying::Laid(now);
                            }
                            if refused
                                && let Some((stand_in, next)) = laying.refused(again.msg.clone())
                            {
                                again.msg = stand_in.clone();
                                again.laying = next.clone();
                                msg = stand_in;
                                laying = next;
                            }
                        }
                        Ok(Ready::No) => continue,
                        Ok(Ready::Instead((line_id, line_ref, body))) => {
                            again.msg = Outgoing::composed(body);
                            again.laying = Laying::Plain;
                            again.notice = Some(Notice {
                                kind: NoticeKind::PendingList,
                                id: Some(line_id),
                                reference: line_ref.clone(),
                            });
                            again.unwritten = false;
                            again.attempts = 0;
                            again.due = None;
                            if !outbox.requeue(again, generation)
                                && let Err(e) = events.notices_dropped(&[(line_id, line_ref)])
                            {
                                log.line(&format!("could not mark notice {line_id} dropped: {e}"));
                            }
                            continue;
                        }
                        Err(e) => {
                            log.line(&format!("notice {id} could not be read, not sent yet: {e}"));
                            // A stop that cancelled meanwhile left the row to this send.
                            if !outbox.retry(again, generation)
                                && let Err(e) = events.notices_dropped(&[(*id, reference.clone())])
                            {
                                log.line(&format!("could not mark notice {id} dropped: {e}"));
                            }
                            continue;
                        }
                    }
                }
                // A notice with a row that carries buttons keeps the id of its message, so that
                // the buttons can be taken off when nothing is left for them to act on; so does
                // one that is laid out, whose words are kept with the message for the page.
                let keeps_id = (!msg.buttons.is_empty() || matches!(laying, Laying::Laid(_)))
                    && notice.as_ref().is_some_and(|n| n.id.is_some())
                    && events.is_some();
                // What Discord takes with this send, for a DM that has a layout.
                let mut took = None;
                if let Laying::Laid(layout) | Laying::Aging(layout) = &mut laying {
                    let now = outbox.clock.lock().unwrap().now();
                    layout.aged(now);
                }
                if let Laying::Aging(layout) = &laying {
                    msg = layout.stand_in(msg.buttons);
                }
                // Whether its words may be kept for the page.
                let kept = laying.kept();
                let sent = match laying.laid(msg.clone()) {
                    Some(laid) => {
                        took = Some(Took {
                            laid: true,
                            shown: kept.then(|| layout::readable(&laid.components)),
                        });
                        if keeps_id {
                            discord.send_laid_note(channel, laid).await
                        } else {
                            discord.send_laid(channel, laid).await.map(|()| None)
                        }
                    }
                    None => {
                        if matches!(
                            laying,
                            Laying::StandIn | Laying::StandInUnkept | Laying::Aging(_)
                        ) {
                            took = Some(Took {
                                laid: false,
                                shown: kept.then(|| layout::readable_text(&msg.text)),
                            });
                        }
                        let sent = if keeps_id || took.is_some() {
                            discord.send_note(channel, msg).await
                        } else {
                            discord.send(channel, msg).await.map(|()| None)
                        };
                        sent.map_err(LaidError::Failed)
                    }
                };
                // Discord took nothing of a layout it refused, and never will: its plain
                // stand-in goes instead. It is queued like any send, so that a stop, the gate
                // and the row are asked again before the second request.
                if let Err(LaidError::Refused(e)) = &sent
                    && let Some((stand_in, next)) = laying.refused(again.msg.clone())
                {
                    log.line(&format!("a layout was refused, sent as plain text: {e}"));
                    again.msg = stand_in;
                    again.laying = next;
                    again.answer = answer.clone();
                    if let Some(events) = &events {
                        let detail = match &notice {
                            Some(Notice { id: Some(id), .. }) => crate::store::refused_detail(*id),
                            _ => String::new(),
                        };
                        let written = events.with_conn(|c| {
                            let now = Timestamp::now();
                            crate::store::append(c, now, kind::LAYOUT_REFUSED, &reference, &detail)
                        });
                        if let Err(e) = written {
                            log.line(&format!("could not write that a layout was refused: {e}"));
                            again.unwritten = matches!(&notice, Some(Notice { id: Some(_), .. }));
                        }
                    }
                    // A stop that cancelled meanwhile left the row to this send, which is over.
                    if !outbox.requeue(again, generation)
                        && let (Some(Notice { id: Some(id), .. }), Some(events)) =
                            (&notice, &events)
                        && let Err(e) = events.notices_dropped(&[(*id, reference)])
                    {
                        log.line(&format!("could not mark notice {id} dropped: {e}"));
                    }
                    continue;
                }
                match sent.map_err(|e| e.to_string()) {
                    // Discord accepted it: only now is the row marked `sent`, or the health DM's
                    // source marked, or the answer recorded (when this was its last part). A
                    // kill before the mark leaves the row `queued`, so the person may get this
                    // DM twice; accepted.
                    Ok(_) if stale.is_some() => {
                        if let (Some(stale), Some(events)) = (&stale, &events) {
                            let marked = events.with_conn(|c| stale.told(c));
                            if let Err(e) = marked {
                                log.line(&format!("could not mark the stale DM as told: {e}"));
                            }
                        }
                    }
                    Ok(_) if offer.is_some() => {
                        if let Some(offer) = offer {
                            event(approval::OFFER_SENT, &offer.draft_id.to_string(), "");
                        }
                    }
                    Ok(message) => match (&notice, &events, &dm) {
                        (
                            Some(Notice {
                                id: Some(id),
                                reference,
                                kind,
                            }),
                            Some(events),
                            _,
                        ) => {
                            let detail = format!("channel {channel}");
                            let message = message.map(|m| (channel, m));
                            let marked =
                                events.notice_sent(*id, reference, &detail, message, took.as_ref());
                            let desk = outbox.desk.lock().unwrap().contains(id);
                            if !marked && (*kind == NoticeKind::Reminder || desk) {
                                let kept = if desk {
                                    &outbox.desk_unmarked
                                } else {
                                    &outbox.unmarked
                                };
                                kept.lock().unwrap().push(Sent {
                                    id: *id,
                                    reference: reference.clone(),
                                    detail,
                                    message,
                                    took,
                                });
                            }
                        }
                        (Some(_), _, _) => {
                            event(kind::NOTICE_SENT, &reference, &format!("channel {channel}"))
                        }
                        (None, _, Some(dm)) => health.lock().unwrap().delivered(dm),
                        (None, _, None) => {
                            if let Some(answer) = &answer {
                                answer.of.part_sent(log.as_ref());
                            }
                        }
                    },
                    Err(e) => {
                        log.line(&format!("send failed: {e}"));
                        event(kind::SEND_FAILED, &reference, &e);
                        if let Some(answer) = &answer {
                            answer.of.part_failed();
                        }
                        // A notice, a health DM or an approval DM is not lost with its failed
                        // send: it is sent again until Discord takes it (a health DM only while
                        // its source is still where it would put it, an approval DM only while
                        // its draft waits).
                        if again.notice.is_some()
                            || again.health.is_some()
                            || again.stale.is_some()
                            || again.offer.is_some()
                        {
                            outbox.retry(again, generation);
                        }
                    }
                }
                continue;
            };
            if !outbox.note_is_pending(token) {
                continue;
            }
            let laid = laying.laid(msg.clone());
            let is_laid = laid.is_some();
            let sent = match laid {
                Some(laid) => discord.send_laid_note(channel, laid).await,
                None => discord
                    .send_note(channel, msg.clone())
                    .await
                    .map_err(LaidError::Failed),
            };
            match sent {
                Ok(id) => {
                    let sent = id.map(|id| SentNote {
                        channel,
                        id,
                        laid: is_laid,
                    });
                    if let Some((sent, text)) = outbox.note_sent(token, sent) {
                        // In a task of its own: an edit Discord does not answer holds up no send.
                        let (discord, log) = (discord.clone(), log.clone());
                        tokio::spawn(async move {
                            if let Err(e) = sent.end(discord.as_ref(), text).await {
                                log.line(&format!("edit failed: {e}"));
                            }
                        });
                    }
                }
                // As above: its plain stand-in is queued, so that the note's work, a stop and the
                // gate are asked again before it goes.
                Err(LaidError::Refused(e)) if is_laid => {
                    log.line(&format!("a layout was refused, sent as plain text: {e}"));
                    event(kind::LAYOUT_REFUSED, &reference, "");
                    let msg = laying.stand_in(msg.buttons.clone()).unwrap_or(msg);
                    let again = Item {
                        late: None,
                        turn: None,
                        channel,
                        msg,
                        laying: Laying::StandIn,
                        note: Some(token),
                        notice: None,
                        health: None,
                        why: None,
                        stale: None,
                        answer: None,
                        offer: None,
                        unwritten: false,
                        attempts,
                        due,
                    };
                    if !outbox.requeue(again, generation) {
                        outbox.note_sent(token, None);
                    }
                }
                Err(e) => {
                    let e = e.to_string();
                    outbox.note_sent(token, None);
                    log.line(&format!("send failed: {e}"));
                    event(kind::SEND_FAILED, &reference, &e);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn health_item(source: &str, warning: bool) -> HealthDm {
        HealthDm {
            source: source.into(),
            warning,
        }
    }

    /// A send in flight when a stop cancels, and then fails, is not put back: the stop withheld
    /// it, and a resume must not send what came before the stop.
    #[tokio::test(start_paused = true)]
    async fn a_send_that_fails_after_a_stop_cancelled_is_not_retried() {
        let outbox = Outbox::new(Arc::new(Children::new()));
        let notice = Notice {
            kind: NoticeKind::PendingList,
            id: Some(5),
            reference: "pending-dm@x".into(),
        };
        assert!(outbox.enqueue_notice(1, Outgoing::fixed(Text::NoteDone), notice));
        let (item, generation) = outbox.pop().unwrap();
        outbox.cancel_all_notices();
        outbox.retry(item, generation);
        assert_eq!(outbox.len(), 0);
    }

    /// Answers that come at one moment do not mix: each stands whole, with what is beneath it.
    #[test]
    fn the_parts_of_answers_queued_at_once_stay_together() {
        let outbox = Outbox::new(Arc::new(Children::new()));
        let (threads, each, parts) = (4, 50, 20);
        let start = std::sync::Barrier::new(threads);
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    start.wait();
                    for _ in 0..each {
                        let (told, _over) = tokio::sync::oneshot::channel();
                        let dm = || Dm::from(Outgoing::fixed(Text::NoteDone));
                        let above = (1..parts).map(|_| dm()).collect();
                        let answer = Arc::new(Delivery::line(told));
                        assert!(outbox.enqueue_answer(1, above, vec![dm()], answer));
                    }
                });
            }
        });
        let queue: Vec<Item> = outbox.queue.lock().unwrap().drain(..).collect();
        assert_eq!(queue.len(), threads * each * parts);
        for one in queue.chunks(parts) {
            let part = |i: &Item| i.answer.clone().unwrap();
            let first = part(&one[0]);
            assert!(one.iter().all(|i| Arc::ptr_eq(&part(i).of, &first.of)));
            let beneath: Vec<bool> = one.iter().map(|i| part(i).beneath).collect();
            assert!(beneath[parts - 1] && !beneath[..parts - 1].contains(&true));
        }
    }

    /// A notice is held while it waits, in flight and while it waits for its retry, and no more
    /// once a stop cancelled it and its send is over.
    #[tokio::test(start_paused = true)]
    async fn a_notice_is_held_until_its_end() {
        let outbox = Outbox::new(Arc::new(Children::new()));
        let notice = Notice {
            kind: NoticeKind::Reminder,
            id: Some(5),
            reference: "reminder-dm@1#5".into(),
        };
        let held = std::collections::HashSet::from([5]);
        assert!(outbox.held().is_empty());
        assert!(outbox.enqueue_notice(1, Outgoing::fixed(Text::NoteDone), notice));
        assert_eq!(outbox.held(), held);
        let (item, generation) = outbox.pop().unwrap();
        assert_eq!(outbox.held(), held, "in flight");
        outbox.retry(item, generation);
        assert_eq!(outbox.held(), held, "waits for its retry");
        outbox.cancel_all_notices();
        outbox.flying.lock().unwrap().clear();
        assert!(outbox.held().is_empty());
    }

    /// What Discord took unmarked is kept until it is marked; one that came meanwhile stays.
    #[test]
    fn what_was_taken_unmarked_is_kept_until_it_is_marked() {
        let outbox = Outbox::new(Arc::new(Children::new()));
        let sent = |id| Sent {
            id,
            reference: format!("reminder-dm@1#{id}"),
            detail: String::new(),
            message: None,
            took: None,
        };
        outbox.unmarked.lock().unwrap().push(sent(1));
        let seen = outbox.unmarked();
        outbox.unmarked.lock().unwrap().push(sent(2));
        outbox.marked(&seen);
        assert_eq!(outbox.unmarked(), [sent(2)]);
    }

    /// A recovery DM never goes out before the warning it follows, which waits for its retry.
    #[tokio::test(start_paused = true)]
    async fn a_recovery_waits_for_the_warning_that_failed_before_it() {
        let outbox = Outbox::new(Arc::new(Children::new()));
        let warn = Outgoing::fixed(Text::NoteDone);
        let back = Outgoing::fixed(Text::NoteDone);
        assert!(outbox.enqueue_health(1, warn, health_item("s", true)));
        let (item, generation) = outbox.pop().unwrap();
        assert!(outbox.enqueue_health(1, back, health_item("s", false)));
        outbox.retry(item, generation);
        // The recovery is queued behind the waiting warning and is not taken before it.
        assert!(outbox.pop().is_none());
        tokio::time::advance(DEFAULT_RETRY_DELAY).await;
        let (first, _) = outbox.pop().unwrap();
        assert!(first.health.unwrap().warning);
        let (second, _) = outbox.pop().unwrap();
        assert!(!second.health.unwrap().warning);
    }

    /// A health DM waiting for its retry that is queued again goes now, with the new text.
    #[tokio::test(start_paused = true)]
    async fn a_requeued_health_dm_replaces_the_waiting_one_and_is_due_now() {
        let outbox = Outbox::new(Arc::new(Children::new()));
        let old = Outgoing::composed("1 pending".to_string());
        let new = Outgoing::composed("5 pending".to_string());
        assert!(outbox.enqueue_health(1, old, health_item("s", false)));
        let (item, generation) = outbox.pop().unwrap();
        outbox.retry(item, generation);
        assert!(outbox.pop().is_none());
        assert!(outbox.enqueue_health(1, new, health_item("s", false)));
        assert_eq!(outbox.len(), 1);
        let (item, _) = outbox.pop().unwrap();
        assert_eq!(item.msg.text, "5 pending");
    }

    /// A health DM queued again while the older one is in flight keeps the fresh text when the
    /// older send fails.
    #[tokio::test(start_paused = true)]
    async fn a_failed_health_dm_gives_way_to_the_fresher_one_queued_meanwhile() {
        let outbox = Outbox::new(Arc::new(Children::new()));
        let old = Outgoing::composed("1 pending".to_string());
        let new = Outgoing::composed("5 pending".to_string());
        assert!(outbox.enqueue_health(1, old, health_item("s", false)));
        let (item, generation) = outbox.pop().unwrap();
        assert!(outbox.enqueue_health(1, new, health_item("s", false)));
        outbox.retry(item, generation);
        assert_eq!(outbox.len(), 1);
        let (item, _) = outbox.pop().unwrap();
        assert_eq!(item.msg.text, "5 pending");
    }

    /// The gate closes at the start of a stop, which then waits for the model processes before
    /// it empties the queue. A notice still waiting then must be left for that cancel to count
    /// and mark dropped, not taken by the sender and thrown away unmarked.
    #[tokio::test]
    async fn a_closed_gate_leaves_a_waiting_notice_to_the_stops_cancel() {
        let gate = Arc::new(Children::new());
        let outbox = Outbox::new(gate.clone());
        let notice = Notice {
            kind: NoticeKind::PendingList,
            id: Some(5),
            reference: "pending-dm@x".into(),
        };
        assert!(outbox.enqueue_notice(1, Outgoing::fixed(Text::NoteDone), notice));
        gate.stop_all(Duration::from_secs(1)).await;
        assert!(outbox.pop().is_none());
        assert_eq!(
            outbox.cancel_all_notices(),
            (1, vec![(5, "pending-dm@x".to_string())])
        );
    }

    /// A link of a key that waits gives way to the next of that key, also one queued once the
    /// DM opened: one goes, and at once.
    #[tokio::test(start_paused = true)]
    async fn a_waiting_link_is_replaced_once_the_dm_opens() {
        let outbox = Outbox::new(Arc::new(Children::new()));
        let link = |text: &'static str| -> Build {
            Arc::new(move || Some(Outgoing::composed(text.to_string())))
        };
        let turn = Some(outbox.supersede("k"));
        assert!(outbox.enqueue_unopened(0, true, turn, 1, None, link("old")));
        assert!(outbox.pop().is_none());
        let turn = Some(outbox.supersede("k"));
        assert!(outbox.enqueue_unopened(0, false, turn, 1, None, link("new")));
        assert_eq!(outbox.len(), 1);
        let (item, _) = outbox.pop().expect("due now");
        assert_eq!((item.late.unwrap().build)().unwrap().text, "new");
    }

    /// Opens the DM channel once `release` is notified.
    #[derive(Default)]
    struct SlowOpen {
        opening: Notify,
        release: Notify,
        /// Whether the first opening fails.
        refuse: std::sync::atomic::AtomicBool,
    }

    impl Discord for SlowOpen {
        async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
            Ok(())
        }
        async fn open_dm(&self, user: u64) -> Result<u64, String> {
            self.opening.notify_one();
            self.release.notified().await;
            if self.refuse.swap(false, Ordering::SeqCst) {
                return Err("refused".to_string());
            }
            Ok(user)
        }
        async fn respond(&self, _: &crate::bot::InteractionRef, _: Outgoing) -> Result<(), String> {
            Ok(())
        }
        async fn defer(&self, _: &crate::bot::InteractionRef) -> Result<(), String> {
            Ok(())
        }
        async fn followup(
            &self,
            _: &crate::bot::InteractionRef,
            _: Outgoing,
        ) -> Result<(), String> {
            Ok(())
        }
    }

    struct Quiet;
    impl Log for Quiet {
        fn line(&self, _: &str) {}
    }

    /// A link whose DM is being opened when a newer one of its key is queued is never built,
    /// whether that opening then succeeds or fails.
    #[tokio::test(start_paused = true)]
    async fn a_link_being_opened_gives_way_to_a_newer_one() {
        for refuse in [false, true] {
            let outbox = Arc::new(Outbox::new(Arc::new(Children::new())));
            let discord = Arc::new(SlowOpen::default());
            discord.refuse.store(refuse, Ordering::SeqCst);
            spawn_sender(
                outbox.clone(),
                discord.clone(),
                Arc::new(Quiet),
                None,
                Arc::new(Mutex::new(Health::new())),
                DmChannel::default(),
            );
            let built = Arc::new(Mutex::new(Vec::new()));
            let link = |text: &'static str| -> Build {
                let built = built.clone();
                Arc::new(move || {
                    built.lock().unwrap().push(text);
                    None
                })
            };
            let turn = Some(outbox.supersede("k"));
            outbox.enqueue_unopened(0, false, turn, 1, None, link("old"));
            discord.opening.notified().await;
            let turn = Some(outbox.supersede("k"));
            outbox.enqueue_unopened(0, false, turn, 1, None, link("new"));
            discord.release.notify_one();
            tokio::time::sleep(Duration::from_secs(1)).await;
            discord.release.notify_one();
            tokio::time::sleep(Duration::from_secs(3600)).await;
            assert_eq!(*built.lock().unwrap(), ["new"], "refuse={refuse}");
            assert_eq!(outbox.len(), 0, "refuse={refuse}");
        }
    }

    struct NoModel;

    impl crate::bot::Model for NoModel {
        async fn ask(
            &self,
            _: &Arc<Children>,
            _: String,
        ) -> Result<String, crate::bot::ModelError> {
            panic!("no model is asked");
        }
    }

    /// A link handed out while the start's link still waits for the first opening of the DM
    /// drops the start's one, whether that opening then succeeds or fails.
    #[tokio::test(start_paused = true)]
    async fn a_page_word_during_the_first_opening_drops_the_starts_link() {
        for refuse in [false, true] {
            let discord = Arc::new(SlowOpen::default());
            discord.refuse.store(refuse, Ordering::SeqCst);
            let config = crate::bot::Config {
                person: 1,
                defer_after: Duration::from_secs(3),
                stop_limit: Duration::from_secs(5),
            };
            let bot = crate::bot::Bot::new(config, discord.clone(), NoModel, Arc::new(Quiet));
            let built = Arc::new(AtomicU64::new(0));
            let count = built.clone();
            let starting = bot.clone();
            let start = tokio::spawn(async move {
                let build: Build = Arc::new(move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    None
                });
                let turn = starting.outbox().supersede("screen");
                starting.send_once(Some(turn), build).await
            });
            discord.opening.notified().await;
            bot.outbox().supersede("screen");
            discord.release.notify_one();
            start.await.unwrap();
            tokio::time::sleep(Duration::from_secs(3600)).await;
            discord.release.notify_one();
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(built.load(Ordering::SeqCst), 0, "refuse={refuse}");
        }
    }

    /// Refuses a layout once `release` is notified, and keeps the plain texts it takes.
    #[derive(Default)]
    struct RefusesLate {
        asked: Notify,
        release: Notify,
        taken: Mutex<Vec<String>>,
    }

    impl Discord for RefusesLate {
        async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
            self.taken.lock().unwrap().push(msg.text);
            Ok(())
        }
        async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
            self.send(channel, msg).await.map(|()| None)
        }
        async fn send_laid(&self, _: u64, _: layout::Laid) -> Result<(), LaidError> {
            self.asked.notify_one();
            self.release.notified().await;
            Err(LaidError::Refused("Invalid Form Body".to_string()))
        }
        async fn open_dm(&self, user: u64) -> Result<u64, String> {
            Ok(user)
        }
        async fn respond(&self, _: &crate::bot::InteractionRef, _: Outgoing) -> Result<(), String> {
            Ok(())
        }
        async fn defer(&self, _: &crate::bot::InteractionRef) -> Result<(), String> {
            Ok(())
        }
        async fn followup(
            &self,
            _: &crate::bot::InteractionRef,
            _: Outgoing,
        ) -> Result<(), String> {
            Ok(())
        }
    }

    /// The stand-in of a refused link does not go once a newer link was handed out: that one
    /// ended its token.
    #[tokio::test(start_paused = true)]
    async fn a_refused_links_stand_in_gives_way_to_a_newer_link() {
        for newer in [false, true] {
            let outbox = Arc::new(Outbox::new(Arc::new(Children::new())));
            let discord = Arc::new(RefusesLate::default());
            spawn_sender(
                outbox.clone(),
                discord.clone(),
                Arc::new(Quiet),
                None,
                Arc::new(Mutex::new(Health::new())),
                DmChannel::default(),
            );
            let turn = Some(outbox.supersede("k"));
            let link = Made::dm(|| Some(said::fixed(Text::PageUnavailable)));
            assert!(outbox.enqueue_made(0, false, turn, 1, None, link));
            discord.asked.notified().await;
            // What a page word does: its own reply waits for the link that is on its way.
            let mut word = newer.then(|| {
                outbox.supersede("k");
                outbox.replies.turn()
            });
            if let Some(word) = &mut word {
                let second = Duration::from_secs(1);
                assert!(tokio::time::timeout(second, word.come()).await.is_err());
            }
            discord.release.notify_one();
            if let Some(word) = &mut word {
                let start = Instant::now();
                word.come().await;
                assert_eq!(start.elapsed().as_secs(), 0);
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            let taken = discord.taken.lock().unwrap().len();
            assert_eq!(taken, usize::from(!newer), "newer={newer}");
        }
    }

    /// A link that a stop cancelled while its DM was being opened is never built: building it
    /// issues a token, which would end the link the person asked for since (kureha#269).
    #[tokio::test(start_paused = true)]
    async fn a_cancelled_link_is_not_built() {
        let outbox = Arc::new(Outbox::new(Arc::new(Children::new())));
        let discord = Arc::new(SlowOpen::default());
        spawn_sender(
            outbox.clone(),
            discord.clone(),
            Arc::new(Quiet),
            None,
            Arc::new(Mutex::new(Health::new())),
            DmChannel::default(),
        );
        let built = Arc::new(AtomicU64::new(0));
        let count = built.clone();
        outbox.enqueue_unopened(
            outbox.cancels(),
            false,
            None,
            1,
            None,
            Arc::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
                None
            }),
        );
        discord.opening.notified().await;
        outbox.cancel_all();
        discord.release.notify_one();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(built.load(Ordering::SeqCst), 0);
    }
}
