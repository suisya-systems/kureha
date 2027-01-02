//! Stop: no model call, and no lock held while a model runs. It closes the gate, kills every
//! model process group, cancels every waiting send and aborts the work in flight, then replies
//! directly, past the closed gate. The closed gate is written down, so that a restart keeps it
//! closed until the person's resume word (`resume.rs`). In the same write every look-up under way
//! outside is ended; its `cancel` is called beside the stop. Nothing of this waits for Discord: a
//! button press is acknowledged beside it (kureha#288). The presses that cancel a send or dismiss a
//! mail acknowledge and reply the same way (kureha#305): [`acknowledge`] and [`answer_press`]. A
//! press that sends waits for the acknowledgement no longer than that (kureha#309).
//!
//! The person is told of each question that a stop left unanswered ([`Question`], kureha#488).
//!
//! At each new session with Discord the DM is read back for a stop word that was not taken in
//! ([`look_back`]).

use super::layout::{Dm, Sheet, said};
use super::text::{Text, is_resume_word, is_stop_word, laid, stop_reply_naming};
use super::{Began, Bot, Children, Discord, Inner, InteractionRef, Model, Outgoing, PAST_PAGE};
use super::{job_card, pin};
use crate::store::{Dropped, kind};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::{MutexGuard, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};

pub(super) enum Origin {
    Channel(u64),
    /// A button press, and the DM it was pressed in.
    Interaction(InteractionRef, u64),
}

/// Discord takes an acknowledgement for 3 seconds after the press.
const ACK_WAIT: Duration = Duration::from_secs(3);

/// How long the reply to a press holds the line, so that it comes before the ones after it: the
/// acknowledgement, a layout for each of two presses in a row, and the plain sends.
const PRESS_REPLY: Duration = ACK_WAIT
    .saturating_add(super::LAID_WAIT.saturating_mul(2))
    .saturating_add(Duration::from_secs(2));

/// What became of a press's acknowledgement.
#[derive(PartialEq, Eq)]
pub(super) enum Ack {
    Taken,
    Refused,
    /// No answer within [`ACK_WAIT`]: Discord may have taken it or not.
    TimedOut,
}

/// How long the followup to a press whose acknowledgement ran out of time may take.
const LATE_WAIT: Duration = super::LAID_WAIT;

/// The one followup to such a press, laid out when it can be: nothing is tried after it.
pub(super) async fn answer_late<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    press: &InteractionRef,
    msg: Dm,
) {
    let Dm { plain, laying } = msg;
    let followup = async {
        match laying.laid(plain.clone()) {
            Some(laid) => {
                let sent = inner.discord.followup_laid(press, laid).await;
                sent.map_err(|e| e.to_string())
            }
            None => inner.discord.followup(press, plain).await,
        }
    };
    let failed = match tokio::time::timeout(LATE_WAIT, followup).await {
        Ok(sent) => sent.err(),
        Err(_) => Some("no answer in time".to_string()),
    };
    if let Some(e) = failed {
        inner.log.line(&format!("reply to the press failed: {e}"));
    }
}

/// How long the DM in place of an answer to a press may take: its layout and the plain send.
const DM_WAIT: Duration = super::LAID_WAIT.saturating_mul(2);

/// [`reply_press`], for a press that was acted on while it was acknowledged.
pub(super) async fn answer_press<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    press: &InteractionRef,
    channel: u64,
    ack: JoinHandle<Ack>,
    plain: Outgoing,
    sheet: Sheet,
) {
    let ack = ack.await.unwrap_or(Ack::Refused);
    reply_press(inner, press, channel, ack, plain, sheet).await;
}

/// Replies to a press: in the place of the acknowledgement when Discord took it, else in the DM. A
/// press whose acknowledgement ran out of time may have been taken all the same, so it is answered
/// too, after the DM.
pub(super) async fn reply_press<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    press: &InteractionRef,
    channel: u64,
    ack: Ack,
    plain: Outgoing,
    sheet: Sheet,
) {
    if ack == Ack::Taken {
        if let Err(e) = inner.answer(press, plain, &sheet).await {
            inner.log.line(&format!("followup failed: {e}"));
        }
        return;
    }
    let to = Origin::Channel(channel);
    let dm = super::answer_past_stop(inner, &to, Dm::drawn(plain.clone(), sheet.clone()));
    // The plain send has no limit of its own.
    let failed = match tokio::time::timeout(DM_WAIT, dm).await {
        Ok(sent) => sent.err(),
        Err(_) => Some("no answer in time".to_string()),
    };
    if let Some(e) = failed {
        inner
            .log
            .line(&format!("reply to the press in the DM failed: {e}"));
    }
    if ack == Ack::TimedOut {
        answer_late(inner, press, Dm::drawn(plain, sheet)).await;
    }
}

/// Acknowledges a press; the reason goes to the log when it was not taken.
pub(super) async fn acknowledge<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    press: &InteractionRef,
) -> Ack {
    let (ack, why) = match tokio::time::timeout(ACK_WAIT, inner.discord.defer(press)).await {
        Ok(Ok(())) => return Ack::Taken,
        Ok(Err(e)) => (Ack::Refused, e),
        Err(_) => (Ack::TimedOut, "no answer in time".to_string()),
    };
    inner.log.line(&format!("defer failed: {why}"));
    ack
}

/// The stops asked for and those that have closed the gate. An answer to makiba cannot be taken
/// back, so a press on its buttons ends with the stop's arrival, before Discord takes the stop's
/// acknowledgement (kureha#9).
pub(super) struct Stops {
    /// Shared with the registry of the model processes, which asks it where a child would start
    /// (kureha#483).
    asked: Arc<AtomicU64>,
    closed: watch::Sender<u64>,
    /// When the latest stop was made ([`made_at`]). A start with a closed gate counts as one: what closed
    /// the gate came before it. 0 with none.
    latest: AtomicU64,
    /// When the latest resume of this run that found the gate open, or opened it, was made. Written
    /// under `gate_op`; only a stop word that was read back is held against it. 0 with none. A resume
    /// that left the gate closed does not move it, nor does one that was read back.
    resumed: AtomicU64,
    /// The ids of the stop words that this run read back and carried out: a few at most. Locked while a
    /// stop is counted, across no wait, so that a word that is read back and arrives too is counted once.
    read_back: Mutex<HashSet<u64>>,
    /// How many sessions with Discord began.
    sessions: AtomicU64,
    /// The id of the latest resume that opened the closed gate; 0 with none in this run. A resume at an
    /// open gate does not move it: what was sent before that one is wanted. Nor does any stop, or anything
    /// that was read back.
    reopened: AtomicU64,
}

/// How far the clocks that Discord's ids are made by may be apart, in milliseconds.
const CLOCKS_APART: u64 = 1_000;

/// The first moment of 2015, which Discord's ids count from, in milliseconds since 1970.
const DISCORD_EPOCH: u64 = 1_420_070_400_000;

/// When Discord made `id`, in milliseconds since 1970: an id of a message and one of a press hold it
/// alike.
fn made_at(id: u64) -> u64 {
    (id >> 22) + DISCORD_EPOCH
}

impl Stops {
    /// For a start at `now`, once `children` has the gate as the record holds it.
    pub(super) fn of(children: &Children, now: jiff::Timestamp) -> Self {
        let latest = match children.is_open() {
            true => 0,
            false => now.as_millisecond().max(0) as u64,
        };
        Stops {
            asked: children.stops_asked(),
            closed: watch::Sender::new(0),
            latest: AtomicU64::new(latest),
            resumed: AtomicU64::new(0),
            read_back: Mutex::default(),
            sessions: AtomicU64::new(0),
            reopened: AtomicU64::new(0),
        }
    }

    /// Counts a stop that arrives, with Discord's `id` of it; false for a message that was read back and
    /// carried out already.
    fn count(&self, id: Option<u64>) -> bool {
        let read_back = self.read_back.lock().unwrap();
        if id.is_some_and(|id| read_back.contains(&id)) {
            return false;
        }
        self.asked.fetch_add(1, Ordering::SeqCst);
        if let Some(id) = id {
            self.note(id);
        }
        true
    }

    /// Counts the stop `id` that was read back; false, only noting it, while one that arrived is on its
    /// way, maybe the same: that one closes the gate. To be called under `gate_op`.
    fn count_read_back(&self, id: u64) -> bool {
        let mut read_back = self.read_back.lock().unwrap();
        self.note(id);
        if self.on_the_way() {
            return false;
        }
        self.asked.fetch_add(1, Ordering::SeqCst);
        read_back.insert(id);
        true
    }

    /// A session with Discord began; its number.
    pub(super) fn new_session(&self) -> u64 {
        self.sessions.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Notes when the stop `id` was made.
    fn note(&self, id: u64) {
        self.latest.fetch_max(made_at(id), Ordering::SeqCst);
    }

    /// The resume `id` holds: the gate is open. To be called under `gate_op`.
    pub(super) fn resumed_by(&self, id: Option<u64>) {
        if let Some(id) = id {
            self.resumed.fetch_max(made_at(id), Ordering::SeqCst);
        }
    }

    /// Whether a resume is later than the stop `stop` that was read back, as [`Stops::all_before`] has it:
    /// `resume`, which was read back too, or one that was taken in.
    fn is_over(&self, stop: u64, resume: Option<u64>) -> bool {
        let resumed = self.resumed.load(Ordering::SeqCst);
        resumed.max(resume.map_or(0, made_at)) > made_at(stop) + CLOCKS_APART
    }

    /// Whether the resume with the id `resume` is later than every stop, by more than the clocks may be
    /// apart. Discord gives every message an id; for one handed in without (`Bot::handle`, as the tests
    /// do), the order in which it and the stops were taken in decides, which the caller looks at.
    pub(super) fn all_before(&self, resume: Option<u64>) -> bool {
        let latest = self.latest.load(Ordering::SeqCst);
        resume.is_none_or(|id| made_at(id) > latest + CLOCKS_APART)
    }

    /// The resume with the id `resume` opens the closed gate. To be called before the gate is open, so
    /// that whoever finds it open finds the id too.
    pub(super) fn reopens(&self, resume: Option<u64>) {
        self.reopened
            .fetch_max(resume.unwrap_or(0), Ordering::SeqCst);
    }

    /// `counts`, what a stop holds the act with the id `act` by, as read when it arrived; `None` when the
    /// act was sent before the resume that opened the gate last, so before a stop or while stopped. An
    /// act handed in without an id goes by its arrival alone.
    pub(super) fn unless_late<T>(&self, act: Option<u64>, counts: Option<T>) -> Option<T> {
        // After the look at the gate, which `counts` is from.
        let reopened = self.reopened.load(Ordering::SeqCst);
        counts.filter(|_| act.is_none_or(|id| id >= reopened))
    }

    pub(super) fn asked(&self) -> u64 {
        self.asked.load(Ordering::SeqCst)
    }

    /// The process ends: a stop that is never over, so that a resume, which can open the gate
    /// again meanwhile, lets no press through.
    pub(super) fn shut_down(&self) {
        self.asked.fetch_add(1, Ordering::SeqCst);
    }

    /// Whether a stop was asked for that has not closed the gate yet.
    pub(super) fn on_the_way(&self) -> bool {
        *self.closed.borrow() != self.asked()
    }

    /// Waits until every stop asked for by now has closed the gate; for good once the process ends.
    pub(super) async fn all_closed(&self) {
        self.closed_by(self.asked()).await;
    }

    /// The same for the first `asked` stops.
    pub(super) async fn closed_by(&self, asked: u64) {
        let mut closed = self.closed.subscribe();
        // The sender is `self`, so it is there.
        let _ = closed.wait_for(|closed| *closed >= asked).await;
    }
}

/// A question of the person's in the DM, from its arrival until something said to it has reached
/// Discord (kureha#488). It goes along with the work on it, and then with the reply in the outbox.
/// Dropped before that, wherever a stop met it, the person is told that it was not answered: once, as
/// there is one of it.
pub(super) struct Question {
    pub(super) channel: u64,
    /// The stops as it arrived; `None` when one was on its way or over by then.
    pub(super) began: Option<Began>,
    /// Its text reads as a PIN typed in the wrong place, which nobody is to send again.
    may_be_pin: bool,
    children: Arc<Children>,
    tell: Option<Tell>,
}

/// Who says that a question was not answered.
enum Tell {
    Line(Unanswered),
    /// Who waits for what became of it, and may have said so in other words (`remind::hear`).
    Asker(oneshot::Sender<()>),
}

impl Question {
    /// To be made before anything of the work on it can wait or be aborted.
    pub(super) fn new<D, M>(
        inner: &Inner<D, M>,
        channel: u64,
        text: &str,
        began: Option<Began>,
    ) -> Self {
        Question {
            channel,
            began,
            may_be_pin: pin::may_be_one(text),
            children: inner.children.clone(),
            tell: Some(Tell::Line(inner.unanswered.clone())),
        }
    }

    /// The same, of which the receiver hears in place of the person when a stop leaves it unanswered.
    pub(super) fn heard(mut self) -> (Self, oneshot::Receiver<()>) {
        let (asker, left) = oneshot::channel();
        self.tell = Some(Tell::Asker(asker));
        (self, left)
    }

    /// It has its answer, or needs none.
    pub(super) fn settled(mut self) {
        self.tell = None;
    }

    /// Whether a stop came since it arrived, also when a resume followed.
    pub(super) fn stopped(&self) -> bool {
        self.began
            .is_none_or(|began| !self.children.unstopped_since(began))
    }
}

impl Drop for Question {
    fn drop(&mut self) {
        // What fails with no stop is no matter of a stop's.
        if self.tell.is_none() || !self.stopped() {
            return;
        }
        match self.tell.take() {
            Some(Tell::Line(line)) => line.tell(self.channel, self.may_be_pin),
            Some(Tell::Asker(asker)) => drop(asker.send(())),
            None => {}
        }
    }
}

/// The way to the DM for the word on a question that a stop left unanswered (kureha#488). It goes past
/// the outbox, which a stop empties and closes, and stands in the line of those replies.
#[derive(Clone)]
pub(super) struct Unanswered(mpsc::UnboundedSender<(u64, bool)>);

impl Unanswered {
    /// To be handed to [`tell_unanswered`].
    pub(super) fn new() -> (Self, mpsc::UnboundedReceiver<(u64, bool)>) {
        let (line, questions) = mpsc::unbounded_channel();
        (Unanswered(line), questions)
    }

    /// A question from `channel` was left unanswered; `may_be_pin` as in [`Question`].
    pub(super) fn tell(&self, channel: u64, may_be_pin: bool) {
        let _ = self.0.send((channel, may_be_pin));
    }
}

/// Tells the person of each question that a stop left unanswered, one DM each in the order in which
/// they were given up, and none before the reply of the stop: that one takes its place in the line
/// before it lets go of `gate_op`. Ends with the bot.
pub(super) async fn tell_unanswered<D: Discord, M: Model>(
    bot: Weak<Inner<D, M>>,
    mut questions: mpsc::UnboundedReceiver<(u64, bool)>,
) {
    while let Some((channel, may_be_pin)) = questions.recv().await {
        let Some(inner) = bot.upgrade() else {
            return;
        };
        // Asked here, as a stop can end the work before it asks.
        if may_be_pin && pin::may_be_set(&inner).await {
            continue;
        }
        inner.stops.all_closed().await;
        let op = inner.gate_op.lock().await;
        let turn = inner.outbox.replies.turn();
        drop(op);
        // A task of its own: one that Discord does not answer for holds up no other for good.
        tokio::spawn(async move {
            let said = Outgoing::composed(laid("talk_stopped", &[]));
            super::send_direct(&inner, turn, channel, said.into()).await;
        });
    }
}

/// Counts the stop at once, then carries it out in a task of its own. `id` is Discord's, of its message
/// or its press. A message that was read back and carried out already is no second stop.
pub(super) fn start<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    origin: Origin,
    id: Option<u64>,
) -> JoinHandle<()> {
    if !inner.stops.count(id) {
        return tokio::spawn(async {});
    }
    tokio::spawn(run(inner, origin))
}

/// How long opening the DM, and each page of it, may take.
const READ_WAIT: Duration = Duration::from_secs(30);

/// The wait after a try that failed; it doubles up to [`LONGEST_BREAK`].
const FIRST_BREAK: Duration = Duration::from_secs(5);
const LONGEST_BREAK: Duration = Duration::from_secs(60);

/// The most pages of [`PAST_PAGE`] messages one look reads: 1,000 messages.
const PAGES: usize = 10;

/// A stop word of the person's in the DM, and the newest resume word after it.
struct Found {
    channel: u64,
    stop: u64,
    resume: Option<u64>,
}

/// Looks back at the DM once a new session with Discord began: what the person sent while there was none
/// is not delivered. With an open gate and no later resume, a stop word there was not carried out, so it is
/// now. It opens no gate, and what else it reads goes nowhere. A DM that cannot be read is tried until it
/// can, and the person is told once, after the limit (`KUREHA_UNREADABLE_MINUTES`). `session` is the
/// number of the session.
pub(super) async fn look_back<D: Discord, M: Model>(bot: Bot<D, M>, session: u64) {
    let inner = &bot.inner;
    let limit = inner.health.lock().unwrap().limit();
    let (began, mut told, mut pause) = (Instant::now(), false, FIRST_BREAK);
    let found = loop {
        match read_back(&bot).await {
            Ok(found) => break found,
            Err(e) => inner.log.line(&format!("the DM could not be read: {e}")),
        }
        // Here and not in the outbox, where it could wait until it is untrue.
        let unread = began.elapsed();
        if !told && unread >= limit {
            told = tell_unread(inner, unread.as_secs() / 60).await;
        }
        tokio::time::sleep(pause).await;
        pause = pause.saturating_mul(2).min(LONGEST_BREAK);
    };
    if let Some(found) = found {
        // In a task of its own: the next session ends this look, and no stop half way.
        let _ = tokio::spawn(carry_out(inner.clone(), found, session)).await;
    }
}

/// The newest stop word of the person's in the DM, if it can matter. Each page is asked for by the oldest
/// message of the one before, so that none is missed or read twice when new ones come meanwhile.
async fn read_back<D: Discord, M: Model>(bot: &Bot<D, M>) -> Result<Option<Found>, String> {
    let inner = &bot.inner;
    let late = |_| "no answer in time".to_string();
    let channel = timeout(READ_WAIT, bot.dm_channel()).await.map_err(late)?;
    let channel = channel.ok_or("it could not be opened")?;
    let (mut resume, mut before) = (None, None);
    for _ in 0..PAGES {
        let page = inner.discord.newest_messages(channel, before);
        let mut page = timeout(READ_WAIT, page).await.map_err(late)??;
        page.sort_unstable_by_key(|m| Reverse(m.id));
        for m in page.iter().filter(|m| m.author == inner.config.person) {
            if is_stop_word(&m.text) {
                return Ok(Some(Found {
                    channel,
                    stop: m.id,
                    resume,
                }));
            }
            // One edited into a resume word was taken in as what it said before.
            if resume.is_none() && !m.edited && is_resume_word(&m.text) {
                resume = Some(m.id);
            }
        }
        let Some(oldest) = page.last().map(|m| m.id) else {
            break;
        };
        // No stop from before this is later than the resume. With a closed gate its time counts all the
        // same (`carry_out`).
        let over = resume.is_some_and(|r| made_at(r) > made_at(oldest) + CLOCKS_APART);
        if page.len() < usize::from(PAST_PAGE) || over && inner.children.is_open() {
            break;
        }
        before = Some(oldest);
    }
    Ok(None)
}

/// Carries out a stop word that was read back, unless it is over. That is decided before it is counted,
/// as a count ends work and presses on their way. Once a newer session than `session` began, its look
/// decides: it reads what was sent before it, which this one may lack.
async fn carry_out<D: Discord, M: Model>(inner: Arc<Inner<D, M>>, found: Found, session: u64) {
    let op = inner.gate_op.lock().await;
    if inner.stops.sessions.load(Ordering::SeqCst) != session {
        return;
    }
    if !inner.children.is_open() {
        // A resume from before it that is still on its way does not open the gate.
        return inner.stops.note(found.stop);
    }
    if inner.stops.is_over(found.stop, found.resume) || !inner.stops.count_read_back(found.stop) {
        return;
    }
    let origin = Origin::Channel(found.channel);
    close(&inner, op, origin, None, Some(found.stop)).await;
}

/// Tells the person that the DM cannot be read back; false when Discord did not take it, or the gate is
/// closed.
async fn tell_unread<D: Discord, M: Model>(inner: &Inner<D, M>, minutes: u64) -> bool {
    let open = || inner.children.is_open();
    let Some(channel) = *inner.dm.lock().unwrap() else {
        return false;
    };
    let said = || open().then(|| said::dm_unread(minutes));
    let Some((mut turn, dm)) = inner.outbox.replies.turn_for(said) else {
        return false;
    };
    turn.come().await;
    if !open() {
        return false;
    }
    let to = Origin::Channel(channel);
    let sent = super::answer_while(inner, &to, dm, open);
    let sent = timeout(DM_WAIT, sent).await;
    match sent.unwrap_or_else(|_| Err("no answer in time".to_string())) {
        Ok(sent) => sent,
        Err(e) => {
            inner.log.line(&format!("send failed: {e}"));
            false
        }
    }
}

async fn run<D: Discord, M: Model>(inner: Arc<Inner<D, M>>, origin: Origin) {
    // A button press is acknowledged in a task of its own, inside Discord's 3 seconds: the stop
    // does not wait for Discord. Only the replies do, as followups come after it.
    let ack = match &origin {
        Origin::Interaction(press, _) => {
            let (inner, press) = (inner.clone(), press.clone());
            Some(tokio::spawn(
                async move { acknowledge(&inner, &press).await },
            ))
        }
        Origin::Channel(_) => None,
    };
    // A resume cannot write the gate between this stop's writes. It is held for the gate's
    // writes and the kill only, never across a Discord call: a resume holds it for one write,
    // and a second stop waits at most for the first one's kill.
    let op = inner.gate_op.lock().await;
    close(&inner, op, origin, ack, None).await;
}

/// The stop itself, once it is counted and holds `gate_op`. `read_back`: the id of its message, when that
/// was read back and not taken in; its reply then says so first.
async fn close<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    op: MutexGuard<'_, ()>,
    origin: Origin,
    ack: Option<JoinHandle<Ack>>,
    read_back: Option<u64>,
) {
    // The closed gate is written down while the processes are stopped, off the async runtime,
    // so the write never delays the kill.
    // With it every look-up under way outside is marked as ended (kureha#324).
    let closing = inner.events.clone().map(|events| {
        let inner = inner.clone();
        tokio::task::spawn_blocking(move || job_card::close_gate(&inner, &events))
    });
    let stopped = inner.children.stop_all(inner.config.stop_limit).await;
    let unconfirmed = if stopped.left > 0 {
        inner.children.pids()
    } else {
        Vec::new()
    };
    // The notices being sent now are noted with the cancel, under the queue's lock, and kept
    // through the sweep below, whatever Discord answers meanwhile.
    let (cancelled, notices, sending) = inner.outbox.cancel_noting_in_flight();
    inner.stops.closed.send_modify(|closed| *closed += 1);
    for work in inner.work.lock().unwrap().drain(..) {
        work.abort();
    }
    // The sends that waited in their undo window, cancelled in the record with the closed gate
    // and counted there for the resume reply (kureha#105).
    let mut record_cancelled = 0;
    let (mut jobs, mut jobs_written) = (0, true);
    let gate_unsaved = match closing {
        None => false,
        Some(task) => {
            let gate = task.await.map(|closed| {
                (jobs, jobs_written) = (closed.jobs, closed.written);
                closed.gate
            });
            let failed = match gate {
                Ok(Ok(n)) => {
                    record_cancelled = n;
                    None
                }
                Ok(Err(e)) => Some(e.to_string()),
                Err(e) => Some(e.to_string()),
            };
            if let Some(e) = &failed {
                inner
                    .log
                    .line(&format!("could not write the gate closed: {e}"));
            }
            failed.is_some()
        }
    };

    // The cancelled notices are marked `dropped` before the reply says they were cancelled, so
    // that neither a restart nor a resume sends them. When that cannot be written they stay
    // `queued`, and the person is told after the reply that they may be sent later.
    let mut unsaved = 0;
    let n_notices = notices.len();
    if !notices.is_empty()
        && let Some(events) = inner.events.clone()
    {
        let n = notices.len();
        let written = tokio::task::spawn_blocking(move || events.notices_dropped(&notices)).await;
        let failed = match written {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(e.to_string()),
            Err(e) => Some(e.to_string()),
        };
        if let Some(e) = failed {
            inner.log.line(&format!(
                "could not mark {n} cancelled notice(s) dropped: {e}"
            ));
            unsaved = n;
        }
    }

    // Then every notice row still `queued` that the outbox never held (kureha#166): neither a
    // restart nor a resume sends it. A row that is queued after this, while the gate is closed,
    // is dropped by the one that wrote it, as the outbox refused it.
    let marked = n_notices - unsaved;
    let mut swept = 0;
    if let Some(events) = inner.events.clone() {
        match tokio::task::spawn_blocking(move || events.queued_notices_dropped(&sending)).await {
            Ok(Ok(n)) => {
                swept = n;
                // The ones the first write could not mark are dropped now, and counted here.
                unsaved = 0;
            }
            Ok(Err(e)) => inner
                .log
                .line(&format!("could not drop the queued notices: {e}")),
            Err(e) => inner
                .log
                .line(&format!("could not drop the queued notices: {e}")),
        }
    }

    // What this stop dropped, for the resume reply.
    let dropped = Dropped {
        sends: cancelled as u64,
        notices: (marked + swept) as u64,
        calls: stopped.asked as u64,
    };
    // Counts that cannot be written to the gate row are kept in memory, where a resume in this
    // run adds them to the row's: the resume reply never leaves out what this run dropped.
    let counted = match inner.events.clone() {
        Some(events) if !gate_unsaved => {
            let written =
                tokio::task::spawn_blocking(move || events.gate_add_dropped(dropped)).await;
            let failed = match written {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(e.to_string()),
                Err(e) => Some(e.to_string()),
            };
            if let Some(e) = &failed {
                inner
                    .log
                    .line(&format!("could not count what the stop dropped: {e}"));
            }
            failed.is_none()
        }
        _ => false,
    };
    // The person is told when the gate row was written but its counts were not: a restart would
    // lose them, and the resume reply would then count too few.
    let count_unsaved = inner.events.is_some() && !gate_unsaved && !counted;
    if !counted {
        let mut d = inner.dropped.lock().unwrap();
        d.sends += dropped.sends;
        d.notices += dropped.notices;
        d.calls += dropped.calls;
    }
    // The aborted work cannot edit its note: no note keeps a stop button for work that is gone.
    // The notes are taken while the lock is held, so none belongs to work begun after a resume.
    let ended = inner.outbox.end_all_notes(Text::NoteStopped);
    // Under the lock too: the replies come in the order in which the gate moved.
    let mut turn = match origin {
        Origin::Interaction(..) => inner.outbox.replies.turn_held(PRESS_REPLY),
        Origin::Channel(_) => inner.outbox.replies.turn(),
    };
    drop(op);

    let first = stop_reply_naming(&stopped, cancelled + record_cancelled, &unconfirmed);
    let sent_at = read_back.and_then(|id| {
        let at = jiff::Timestamp::from_millisecond(made_at(id) as i64).ok()?;
        Some(super::later::local(at, &inner.zone()))
    });
    let first = match sent_at {
        Some(at) => said::stopped_late(&at, first),
        None => said::fixed(first),
    };
    let mut replies = vec![job_card::with_stopped(first, jobs, jobs_written)];
    if unsaved > 0 {
        replies.push(said::fixed(Text::StopDropUnsaved { n: unsaved }));
    }
    if gate_unsaved {
        replies.push(said::fixed(Text::StopGateUnsaved));
    }
    if count_unsaved {
        replies.push(said::fixed(Text::StopCountUnsaved));
    }
    // Each in a task of its own: an edit that Discord does not answer holds back neither the
    // other notes' edits, nor a reply, nor the record of the stop.
    let edits: Vec<_> = ended
        .into_iter()
        .map(|note| {
            let inner = inner.clone();
            tokio::spawn(async move { super::edit_ended(&inner, note, Text::NoteStopped).await })
        })
        .collect();
    // So that the edits are asked for first.
    tokio::task::yield_now().await;
    turn.come().await;
    let ack = match ack {
        Some(task) => task.await.unwrap_or(Ack::Refused),
        None => Ack::Taken,
    };
    let how = match (&origin, read_back) {
        (_, Some(_)) => "stop word read back",
        (Origin::Channel(_), None) => "stop word",
        (Origin::Interaction(..), None) => "stop button",
    };
    // A press whose acknowledgement was not taken gets no followup in the reply line: the reply
    // goes to the DM, as a stop word's does. One that ran out of time may have been taken all the
    // same, so its press is answered too, after the line is given up.
    let (to, late) = match origin {
        Origin::Interaction(press, channel) if ack != Ack::Taken => {
            let late = (ack == Ack::TimedOut).then(|| (press, replies[0].clone()));
            (Origin::Channel(channel), late)
        }
        origin => (origin, None),
    };
    for reply in replies {
        let sent = super::answer_past_stop(inner, &to, reply).await;
        if let Err(e) = sent {
            inner.log.line(&format!("stop reply failed: {e}"));
        }
    }
    drop(turn);

    // Written after the reply and off the async runtime, so a slow or contended log delays
    // neither the stop nor its reply.
    if let Some(events) = inner.events.clone() {
        let _ = tokio::task::spawn_blocking(move || events.record(kind::STOP, "bot", how)).await;
    }
    if let Some((press, reply)) = late {
        answer_late(inner, &press, reply).await;
    }
    for edit in edits {
        let _ = edit.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::{Config, Incoming, ModelError, Past, StderrLog};

    /// The DM as Discord keeps it, and what was sent there.
    #[derive(Default)]
    struct Idle(Mutex<Vec<Past>>, Mutex<Vec<String>>);

    impl Discord for Idle {
        async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
            self.1.lock().unwrap().push(msg.text);
            Ok(())
        }
        async fn open_dm(&self, _: u64) -> Result<u64, String> {
            Ok(1)
        }
        async fn newest_messages(&self, _: u64, _: Option<u64>) -> Result<Vec<Past>, String> {
            Ok(self.0.lock().unwrap().clone())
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

    fn id(seconds: u64) -> u64 {
        (1_000_000 + seconds * 1_000) << 22
    }

    fn says(bot: &Bot<Idle, Idle>, seconds: u64, text: &str) -> JoinHandle<()> {
        let message = Incoming::Message {
            author: 1,
            guild: None,
            channel: 1,
            text: text.into(),
        };
        bot.handle_message(id(seconds), message)
    }

    /// Lets every task run until it waits.
    async fn settle() {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }

    fn past(seconds: u64, text: &str) -> Past {
        Past {
            id: id(seconds),
            author: 1,
            text: text.into(),
            edited: false,
        }
    }

    /// A bot with `dm` in the DM.
    fn rig(dm: Vec<Past>) -> (Bot<Idle, Idle>, Arc<Idle>) {
        let config = Config {
            person: 1,
            defer_after: Duration::from_secs(60),
            stop_limit: Duration::from_secs(5),
        };
        let discord = Arc::new(Idle(Mutex::new(dm), Mutex::default()));
        let log = Arc::new(StderrLog);
        let bot = Bot::new(config, discord.clone(), Idle::default(), log);
        (bot, discord)
    }

    /// Whether the gate is open once a stop word of second 10 was read back and a resume of second
    /// `resume` taken in, which both waited for `gate_op`.
    async fn ends_open(open: bool, resume_first: bool, resume: u64) -> bool {
        let (bot, _) = rig(Vec::new());
        if !open {
            says(&bot, 1, "停止").await.unwrap();
        }
        let op = bot.inner.gate_op.lock().await;
        let found = Found {
            channel: 1,
            stop: id(10),
            resume: None,
        };
        let read_back = carry_out(bot.inner.clone(), found, 0);
        // The lock goes to who asked first.
        let (one, other) = if resume_first {
            let resumed = says(&bot, resume, "再開");
            settle().await;
            (resumed, tokio::spawn(read_back))
        } else {
            let read_back = tokio::spawn(read_back);
            settle().await;
            (read_back, says(&bot, resume, "再開"))
        };
        settle().await;
        drop(op);
        one.await.unwrap();
        other.await.unwrap();
        bot.children().is_open()
    }

    #[tokio::test]
    async fn a_stop_read_back_and_a_resume_go_by_who_holds_the_gate_first() {
        for (open, resume_first, resume, ends) in [
            (true, true, 20, true),
            (true, true, 5, false),
            // The stop was counted since the resume arrived.
            (true, false, 20, false),
            (true, false, 5, false),
            (false, true, 20, true),
            (false, false, 20, true),
            (false, false, 5, false),
        ] {
            let case = format!("open {open}, resume first {resume_first}, at {resume}");
            assert_eq!(ends_open(open, resume_first, resume).await, ends, "{case}");
        }
    }

    /// The look of an older session read no resume, which the newer one reads.
    #[tokio::test]
    async fn only_the_latest_session_decides() {
        let (bot, discord) = rig(vec![past(10, "停止")]);
        let op = bot.inner.gate_op.lock().await;
        bot.new_session();
        settle().await;
        discord.0.lock().unwrap().push(past(20, "再開"));
        let look = bot.new_session();
        settle().await;
        drop(op);
        look.await.unwrap();
        settle().await;
        assert!(bot.children().is_open());
        assert_eq!(*discord.1.lock().unwrap(), [""; 0]);
    }

    /// A stop word that the look reads and that arrives too is one stop, whichever comes first.
    #[tokio::test]
    async fn a_stop_read_back_and_taken_in_is_one() {
        let counted = |bot: &Bot<Idle, Idle>| {
            let stops = &bot.inner.stops;
            assert!(!stops.on_the_way());
            stops.asked()
        };
        for arrives_first in [false, true] {
            let (bot, discord) = rig(vec![past(10, "停止")]);
            let op = bot.inner.gate_op.lock().await;
            let (one, other) = if arrives_first {
                // It is counted as it arrives, and behind the look for the gate.
                let look = bot.new_session();
                settle().await;
                (look, says(&bot, 10, "停止"))
            } else {
                (bot.new_session(), tokio::spawn(async {}))
            };
            settle().await;
            drop(op);
            one.await.unwrap();
            other.await.unwrap();
            if !arrives_first {
                says(&bot, 10, "停止").await.unwrap();
            }
            assert!(!bot.children().is_open());
            assert_eq!(counted(&bot), 1, "arrives first: {arrives_first}");
            let sent = discord.1.lock().unwrap().clone();
            assert_eq!(sent.len(), 1, "{sent:?}");
        }

        // Nor does it close the gate again once a resume opened it, also when another was read back
        // since. A stop that was not does.
        let (bot, discord) = rig(Vec::new());
        for at in [10, 30] {
            discord.0.lock().unwrap().push(past(at, "停止"));
            bot.new_session().await.unwrap();
            assert!(!bot.children().is_open());
            says(&bot, at + 10, "再開").await.unwrap();
            assert!(bot.children().is_open());
        }
        for at in [10, 30] {
            says(&bot, at, "停止").await.unwrap();
            assert!(bot.children().is_open(), "{at}");
        }
        says(&bot, 11, "停止").await.unwrap();
        assert!(!bot.children().is_open());
    }

    /// A stop that was read back holds the acts from before its resume, as one that arrived does.
    #[tokio::test]
    async fn an_act_from_before_the_resume_of_a_stop_read_back_is_held() {
        let (bot, _) = rig(vec![past(10, "停止")]);
        let held = |at| {
            let counts = crate::bot::answer::stops_on_arrival(&bot.inner);
            assert!(counts.is_some(), "the gate is open and no stop on its way");
            (bot.inner.stops)
                .unless_late(Some(id(at)), counts)
                .is_none()
        };
        // At an open gate that no resume opened, nothing is held, and the look changes none of that.
        assert!(!held(5));
        bot.new_session().await.unwrap();
        assert!(!bot.children().is_open());
        assert_eq!(bot.inner.stops.reopened.load(Ordering::SeqCst), 0);
        says(&bot, 20, "再開").await.unwrap();
        assert!(bot.children().is_open());
        assert_eq!([5, 15, 21].map(held), [true, true, false]);
        // A resume at the open gate, and a look after it, divide nothing.
        says(&bot, 30, "再開").await.unwrap();
        bot.new_session().await.unwrap();
        assert!(bot.children().is_open());
        assert_eq!([15, 21].map(held), [true, false]);
    }
}
