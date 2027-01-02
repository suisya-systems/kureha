//! A look-up the person asks for in the DM (kureha#319, `docs/outside-job.md`, section 5): a message that
//! begins with `調べて：` becomes one row of `job` and one card, and only a press on that card hands the
//! row's text to the outside program.
//!
//! `job.rs` keeps the jobs and alone starts that program; here are the word, the card and the press.
//! This file alone writes the table `job_card`. Its rules:
//!
//! - **A press counts for a card that Discord is known to have**: it is found by the card's name, which
//!   is new for each send, and only while the card's message is known and not to be given up. So a copy
//!   of a card that kureha lost sight of has buttons that find nothing.
//! - **A card stays until it is pressed or dismissed.** Unlike a request (`request.rs`) it takes another
//!   press when one handed nothing over, also after a stop and a restart. A message and a press are
//!   held to the stops counted as they arrived, compared under `gate_op`.
//! - **"Nothing was handed over" is said of this press alone, or of a row that was read.** The look at the
//!   row, [`Jobs::begin`] and the look after an error are one hold of `gate_op`.
//! - **`中止` is written at once** (kureha#322): it waits for no lock, no acknowledgement and no message on its
//!   way, and asks for no setting, desk, gate or stop. The card's name alone is enough for it, also
//!   while the message is to be given up: ending a job is never the unsafe side.
//! - **One loop sends and edits the cards** ([`Bot::look_up_loop`]). `job_card.drawn` is taken away
//!   before each call to Discord and written after it. An edit without a clear answer may still arrive
//!   later, so its message is given up and the card goes anew.
//!
//! No model sees such a message. Its text is in `job.request` alone: in no event, log line, `utterance`
//! or prompt.

use super::answer::{self, StopCount};
use super::approval::random_hex;
use super::card::{
    Made, WAKE, Waits, acknowledged, after_word, begin, blocking, put, say, thousands,
};
use super::desk::{self, Limits, Most, Settings, Who};
use super::job::{Cancel, Closed, Held, Jobs, Room, Shown, Stage, Stopped};
use super::job_page::Tellings;
use super::layout::look_up::{self as drawn, View, money};
use super::layout::{Dm, LaidError, Place, hidden_in, said};
use super::no_model::Why;
use super::stop::Origin;
use super::text::laid;
use super::{Bot, Button, Discord, Incoming, Inner, InteractionRef, Model, Outgoing, pin};
use crate::Error;
use crate::store::{self, Dropped, EventLog, parse_time};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The one account there is.
const ACCOUNT: i64 = 1;

/// What a message that asks for a look-up begins with.
const WORD: &str = "調べて";

pub(super) const TAKE_PREFIX: &str = "kureha:lookup:take:";
const NO_PREFIX: &str = "kureha:lookup:no:";
pub(super) const CANCEL_PREFIX: &str = "kureha:lookup:cancel:";

/// How `job_card.drawn` begins for a card that never changes again. A change of the card's words gives
/// both of these a new name, so that each card there is is drawn once more; one of the cards that go on
/// alone (kureha#322, their new button) gives the second one a new name. The first ones (kureha#319)
/// were `end:` and nothing.
const ENDED: &str = "over2:";
const GOES_ON: &str = "3:";

/// What the bot keeps for look-ups.
#[derive(Default)]
pub(super) struct LookUps {
    jobs: Mutex<Option<Arc<Jobs>>>,
    wake: tokio::sync::Notify,
    to_give_up: Mutex<ToGiveUp>,
    /// The new cards with `中止` that Discord took and whose write failed: the message, and what it shows.
    /// Written down before anything else is done with the card, so that no second one goes out for it: its
    /// name would end a button that works. A card that waits for its first press goes anew instead, as no
    /// press on a message that is not known counts there.
    sent: Mutex<HashMap<i64, (u64, String)>>,
}

/// The messages that are to be given up and are not yet: a write that failed is tried again before
/// anything else is done with the card, and until then no press on it counts.
#[derive(Default)]
struct ToGiveUp {
    /// The edits that an earlier run left without an answer were given up.
    began: bool,
    /// The cards of this run, and whether they go on as a plain message.
    lost: HashMap<i64, bool>,
}

impl LookUps {
    pub(super) fn jobs(&self) -> Option<Arc<Jobs>> {
        self.jobs.lock().unwrap().clone()
    }

    /// Whether card `id`, whose message is known, is to go anew. `drawn`: what it shows is known.
    fn goes_anew(&self, id: i64, drawn: bool) -> bool {
        let all = self.to_give_up.lock().unwrap();
        all.lost.contains_key(&id) || (!all.began && !drawn)
    }
}

// ---- a stop and a resume (kureha#324)

/// How many of the jobs that stops ended the reply to a resume names.
const NAMED: usize = 3;

/// Writes the gate closed for a stop, and with it that the look-ups under way end.
pub(super) fn close_gate<D, M>(inner: &Inner<D, M>, events: &EventLog) -> Closed {
    let Some(jobs) = inner.look_ups.jobs() else {
        return Closed {
            gate: events.gate_closed(),
            jobs: 0,
            written: true,
        };
    };
    let closed = jobs.stop(|at| events.gate_closed_with(at));
    if closed.jobs > 0 {
        inner.look_ups.wake.notify_one();
    }
    closed
}

/// Writes the gate open, and gives the look-ups that stops ended since the last resume.
pub(super) fn open_gate<D, M>(
    inner: &Inner<D, M>,
    events: &EventLog,
) -> Result<(Dropped, Vec<Stopped>), Error> {
    match inner.look_ups.jobs() {
        Some(jobs) => jobs.resume(|owed| events.gate_opened_with(owed)),
        None => Ok((events.gate_opened()?, Vec::new())),
    }
}

/// The reply to a stop, with what it ends outside.
pub(super) fn with_stopped(reply: Dm, jobs: usize, written: bool) -> Dm {
    if jobs == 0 {
        return reply;
    }
    let n = [("n", jobs.to_string())];
    let reply = said::with_line(reply, "look_up_stop_ends", &n);
    if written {
        return reply;
    }
    said::with_line(reply, "look_up_stop_unsaved", &[])
}

/// The reply to a resume, with what became of the look-ups `stopped`: the newest ones by name.
pub(super) fn with_resumed(reply: Dm, stopped: &[Stopped]) -> Dm {
    let rest = stopped.len().saturating_sub(NAMED);
    let reply = stopped[rest..].iter().fold(reply, |reply, job| {
        let name = match job.stage {
            _ if job.unwritten => "look_up_resumed_unwritten",
            Some(Stage::NotTaken | Stage::Refused) => "look_up_resumed_not_taken",
            None | Some(Stage::Calling | Stage::Unknown | Stage::Open) => "look_up_resumed_asking",
            Some(_) => "look_up_resumed_ended",
        };
        said::with_line(reply, name, &[("id", job.id.to_string())])
    });
    if rest == 0 {
        return reply;
    }
    said::with_line(reply, "look_up_resumed_rest", &[("n", rest.to_string())])
}

// ---- the event as it arrives

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Press {
    Take,
    No,
    Cancel,
}

enum What {
    /// What follows the word.
    Message(String),
    Press(InteractionRef, Press, String),
}

/// A message that asks for a look-up, or a press on a card.
pub(super) struct Arrived {
    channel: u64,
    jobs: Arc<Jobs>,
    stops: Option<StopCount>,
    what: What,
}

/// What follows the word: it stands before a colon, or alone on the first line.
fn asked(text: &str) -> Option<&str> {
    after_word(text, WORD).or_else(|| {
        let text = text.trim_start();
        let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
        (first.trim_end() == WORD).then_some(rest)
    })
}

/// What of a look-up's `ev` is; `None` for any other event. `stops` are a message's, counted as it
/// arrived (kureha#373); a press's are read here, before anything that can wait. With `KUREHA_DESK`
/// unset the word is ordinary talk, while the cards there are still answer.
pub(super) fn at_arrival<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    ev: &Incoming,
    stops: Option<StopCount>,
) -> Option<Arrived> {
    let jobs = inner.look_ups.jobs()?;
    let (what, stops) = match ev {
        Incoming::Message { text, .. } => {
            if *jobs.settings() == Settings::Unset {
                return None;
            }
            (What::Message(asked(text)?.to_string()), stops)
        }
        Incoming::Button {
            interaction,
            custom_id,
            ..
        } => {
            let (press, name) = [
                (Press::Take, TAKE_PREFIX),
                (Press::No, NO_PREFIX),
                (Press::Cancel, CANCEL_PREFIX),
            ]
            .into_iter()
            .find_map(|(press, prefix)| Some((press, custom_id.strip_prefix(prefix)?)))?;
            let what = What::Press(interaction.clone(), press, name.to_string());
            let (sent, stops) = (Some(interaction.id), answer::stops_on_arrival(inner));
            (what, inner.stops.unless_late(sent, stops))
        }
        Incoming::Form { .. } | Incoming::Words { .. } => return None,
    };
    Some(Arrived {
        channel: ev.channel(),
        jobs,
        stops,
        what,
    })
}

/// The step of a message or a press. Its task is not in `inner.work`: a stop does not abort it, so the
/// hold of `gate_op` lasts as long as what is done under it.
pub(super) async fn run<D: Discord, M: Model>(inner: Arc<Inner<D, M>>, arrived: Arrived) {
    let Arrived {
        channel,
        jobs,
        stops,
        what,
    } = arrived;
    let (interaction, press, name) = match what {
        What::Message(body) => {
            if let Some(words) = message(&inner, jobs, channel, body.trim(), stops).await {
                say(&inner, channel, words).await;
            }
            return;
        }
        What::Press(interaction, press, name) => (interaction, press, name),
    };
    let (words, known) = if press == Press::Cancel {
        // Neither waits for the other.
        let (words, known) = tokio::join!(
            cancel(&inner, jobs, name),
            acknowledged(&inner, &interaction)
        );
        if let Err(e) = &known {
            inner
                .log
                .line(&format!("a look-up's card: a cancel, and then: {e}"));
        }
        (words, known.is_ok())
    } else {
        if let Err(e) = acknowledged(&inner, &interaction).await {
            return inner.log.line(&format!("a look-up's card: no press: {e}"));
        }
        let words = match press {
            Press::Take => take(&inner, jobs, name, stops).await,
            _ => dismiss(&inner, jobs, name).await,
        };
        inner.look_ups.wake.notify_one();
        (words, true)
    };
    if let Some(words) = words {
        // Discord takes no reply to a press that it did not hear of in time.
        let to = match known {
            true => Origin::Interaction(interaction, channel),
            false => Origin::Channel(channel),
        };
        let dm = Outgoing::composed(words).into();
        if let Err(e) = super::answer_past_stop(&inner, &to, dm).await {
            inner.log.line(&format!("reply to the press failed: {e}"));
        }
    }
}

// ---- the words

fn word(name: &str) -> String {
    laid(name, &[])
}

/// The entry `name` with why this run has no model.
fn no_model(name: &str, why: Why) -> String {
    let (found, todo) = (why.found().to_string(), why.todo().to_string());
    laid(name, &[("found", found), ("todo", todo)])
}

/// Four values of a look-up, as a card or the settings have them.
struct Values<'a> {
    minutes: i64,
    cost_micros: i64,
    currency: &'a str,
    wait_hours: i64,
}

impl<'a> Values<'a> {
    fn of(card: &'a Shown) -> Values<'a> {
        Values {
            minutes: card.minutes,
            cost_micros: card.cost_micros,
            currency: &card.currency,
            wait_hours: card.wait_hours,
        }
    }

    /// Which value is above its ceiling in `most`: the name of its words, its setting, the value and
    /// the ceiling. `None` when `held` is about none of the three.
    fn above(
        &self,
        held: &Held,
        most: &Most,
    ) -> Option<(&'static str, &'static str, String, String)> {
        let n = |name, n: i64| laid(name, &[("n", n.to_string())]);
        Some(match held {
            Held::CeilingMinutes => (
                "look_up_what_minutes",
                desk::JOB_MINUTES,
                n("look_up_minutes", self.minutes),
                n("look_up_minutes", most.minutes),
            ),
            Held::CeilingCost => (
                "look_up_what_cost",
                desk::JOB_COST,
                money(self.cost_micros, self.currency),
                money(most.cost_micros, &most.currency),
            ),
            Held::CeilingWaitHours => (
                "look_up_what_hours",
                desk::WAIT_HOURS,
                n("look_up_hours", self.wait_hours),
                n("look_up_hours", most.wait_hours),
            ),
            _ => return None,
        })
    }
}

/// The reply when the settings are above what the desk allows.
fn above(over: &[Held], limits: &Limits, most: &Most) -> String {
    let set = Values {
        minutes: limits.job_minutes,
        cost_micros: limits.job_cost_micros,
        currency: &limits.currency,
        wait_hours: limits.wait_hours,
    };
    let mut lines = vec![word("look_up_above")];
    for held in over {
        lines.push(match set.above(held, most) {
            Some((what, setting, value, ceiling)) => laid(
                "look_up_above_one",
                &[
                    ("what", word(what)),
                    ("setting", setting.to_string()),
                    ("value", value),
                    ("ceiling", ceiling),
                ],
            ),
            None => laid(
                "look_up_above_currency",
                &[
                    ("setting", desk::CURRENCY.to_string()),
                    ("value", limits.currency.clone()),
                    ("ceiling", most.currency.clone()),
                ],
            ),
        });
    }
    lines.join("\n")
}

/// Why a press on `card` handed nothing over. `most` is what the desk allows, where it said so;
/// `currency` is the one set now.
fn why(held: &Held, card: &Shown, room: Room, most: Option<&Most>, currency: &str) -> String {
    let above = most.and_then(|most| Values::of(card).above(held, most));
    if let Some((what, _, value, ceiling)) = above {
        let holes = [("what", word(what)), ("value", value), ("ceiling", ceiling)];
        return laid("look_up_why_above", &holes);
    }
    let with = |name, currency: &str| laid(name, &[("currency", currency.to_string())]);
    match held {
        Held::Closed | Held::Stopped => word("look_up_why_stop"),
        Held::NoAnswer => word("look_up_why_no_answer"),
        Held::OtherDesk => word("look_up_why_desk"),
        Held::OtherFolder => word("look_up_why_folder"),
        Held::FolderNotKept => word("look_up_why_folder_not_kept"),
        Held::CeilingCurrency => with(
            "look_up_why_desk_currency",
            most.map_or("", |most| &most.currency),
        ),
        Held::Busy => word("look_up_why_busy"),
        Held::OtherCurrency => with("look_up_why_currency", currency),
        Held::Month if room == Room::TooLarge => word("look_up_why_month_too_large"),
        Held::Month => word("look_up_why_month"),
        Held::NotStarted => word("look_up_why_not_started"),
        // The ceilings were told above, and the others are answered by a reply.
        _ => word("look_up_why_record"),
    }
}

/// A press's line on the card. `at` is the day and time as the person reads them.
fn pressed_line(at: &str, why: &str) -> String {
    let holes = [("at", at.to_string()), ("why", why.to_string())];
    laid("look_up_pressed", &holes)
}

/// Each line a press can leave on `card`, at its longest.
fn longest_lines(card: &Shown) -> Vec<String> {
    let most = Most {
        minutes: i64::MAX,
        cost_micros: i64::MAX,
        currency: card.currency.clone(),
        wait_hours: i64::MAX,
    };
    let month = [Room::Fits, Room::TooLarge].map(|room| (Held::Month, room));
    [
        Held::Stopped,
        Held::NoAnswer,
        Held::OtherDesk,
        Held::OtherFolder,
        Held::FolderNotKept,
        Held::CeilingMinutes,
        Held::CeilingCost,
        Held::CeilingWaitHours,
        Held::CeilingCurrency,
        Held::Busy,
        Held::OtherCurrency,
        Held::NotStarted,
        Held::Record(String::new()),
    ]
    .map(|held| (held, Room::Fits))
    .iter()
    .chain(&month)
    .map(|(held, room)| why(held, card, *room, Some(&most), &card.currency))
    .map(|why| pressed_line("12/31 23:59", &why))
    .collect()
}

// ---- the message

/// Makes the card, or gives the reply that says why there is none.
async fn message<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    jobs: Arc<Jobs>,
    channel: u64,
    text: &str,
    stops: Option<StopCount>,
) -> Option<String> {
    // As any message at a closed gate.
    if super::tell_closed(inner, channel).await {
        return None;
    }
    // Stopped as it arrived, and open again by now.
    if answer::stopped_since(inner, stops) {
        return Some(word("look_up_stopped"));
    }
    let limits = match jobs.settings() {
        Settings::On { limits, .. } => limits,
        Settings::Off { causes, .. } => {
            let causes = desk::told(causes, true);
            return Some(laid("look_up_off", &[("causes", causes)]));
        }
        Settings::Unset => return None,
    };
    if let Some(why) = inner.children.no_model() {
        return Some(no_model("look_up_no_model", why));
    }
    if text.is_empty() {
        return Some(word("look_up_empty"));
    }
    if pin::may_be_one(text) && pin::may_be_set(inner).await {
        return Some(word("look_up_pin"));
    }
    let hidden = hidden_in(text, Place::Body).len();
    if hidden > 0 {
        return Some(laid("look_up_hidden", &[("n", hidden.to_string())]));
    }
    if text.contains("```") {
        return Some(word("look_up_fence"));
    }
    let card = Shown {
        id: i64::MAX,
        text: text.to_string(),
        stage: Stage::Offered,
        minutes: limits.job_minutes,
        cost_micros: limits.job_cost_micros,
        currency: limits.currency.clone(),
        wait_hours: limits.wait_hours,
        reason: None,
        missing: false,
        cancelled: false,
        by_person: false,
        withheld: false,
        forgotten: false,
        progress: None,
        spent_micros: 0,
        cost_final: false,
        told: false,
        passed: None,
    };
    if !drawn::fits_whole(&card, &longest_lines(&card)) {
        let n = thousands(text.chars().count());
        return Some(laid("look_up_too_long", &[("n", n)]));
    }
    let Ok(who) = ask_who(&jobs).await else {
        return Some(word("look_up_no_answer"));
    };
    match jobs.above(&who) {
        Ok(over) if over.is_empty() => {}
        Ok(over) => return Some(above(&over, limits, &who.most)),
        Err(_) => return Some(word("look_up_no_answer")),
    }
    match offer(inner, jobs.clone(), channel, card.text, who, stops).await {
        Ok(_) => {
            inner.look_ups.wake.notify_one();
            None
        }
        Err(Held::Stopped) => Some(word("look_up_stopped")),
        Err(e) => {
            inner
                .log
                .line(&format!("a look-up could not be written down: {e:?}"));
            Some(word("look_up_unwritten"))
        }
    }
}

/// The desk as it is now. Up to 30 s, with no lock.
async fn ask_who(jobs: &Arc<Jobs>) -> Result<Who, Held> {
    let jobs = jobs.clone();
    tokio::task::spawn_blocking(move || jobs.who())
        .await
        .unwrap_or(Err(Held::NoAnswer))
}

/// Writes the job and its card down, unless a stop came with or since the message.
async fn offer<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    jobs: Arc<Jobs>,
    channel: u64,
    text: String,
    who: Who,
    stops: Option<StopCount>,
) -> Result<i64, Held> {
    // A stop is counted before it waits for this lock, so one that arrives meanwhile is seen.
    let _op = inner.gate_op.lock().await;
    let inner = inner.clone();
    let made = tokio::task::spawn_blocking(move || {
        jobs.make_with(&text, &who, |tx, id| {
            tx.execute(
                "INSERT INTO job_card
                     (job_id, account, name, channel, message_id, form, drawn, note, note_at)
                 VALUES (?1, ?2, ?3, ?4, NULL, 'laid', NULL, NULL, NULL)",
                params![id, ACCOUNT, random_hex(), channel as i64],
            )?;
            match answer::stopped_since(&inner, stops) {
                true => Err(Held::Stopped),
                false => Ok(()),
            }
        })
    });
    made.await
        .unwrap_or_else(|e| Err(Held::Record(e.to_string())))
}

// ---- the press

/// The card that a press by `name` counts for, while it waits for one; else what to say.
fn may_press(
    look_ups: &LookUps,
    events: &EventLog,
    jobs: &Jobs,
    name: &str,
) -> Result<Shown, String> {
    let old = || word("look_up_press_old");
    let unread = |_: Error| word("look_up_press_unread");
    let found: Option<(i64, bool)> = events
        .with_conn(|c| {
            let found = c.query_row(
                "SELECT job_id, drawn IS NOT NULL FROM job_card
                 WHERE account = ?1 AND name = ?2 AND message_id IS NOT NULL",
                params![ACCOUNT, name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            );
            Ok::<_, Error>(found.optional()?)
        })
        .map_err(unread)?;
    let (id, drawn) = found.ok_or_else(old)?;
    if look_ups.goes_anew(id, drawn) {
        return Err(old());
    }
    let card = jobs.shown(id).map_err(unread)?;
    let card = card.filter(|c| !c.forgotten).ok_or_else(old)?;
    match card.stage {
        _ if card.waits() => Ok(card),
        Stage::Offered | Stage::Dismissed => Err(word("look_up_press_dismissed")),
        _ => Err(word("look_up_press_already")),
    }
}

/// Runs `f`, a look at or a write to the record, off the runtime; `None` when it broke off.
async fn aside<D: Discord, M: Model, T: Send + 'static>(
    inner: &Arc<Inner<D, M>>,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    match tokio::task::spawn_blocking(f).await {
        Ok(done) => Some(done),
        Err(e) => {
            inner
                .log
                .line(&format!("a press on a look-up's card broke off: {e}"));
            None
        }
    }
}

/// Carries `この内容で渡す` out. Gives what to reply; `None` when the card says what became of it.
async fn take<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    jobs: Arc<Jobs>,
    name: String,
    stops: Option<StopCount>,
) -> Option<String> {
    // Of a press that broke off it is not known how far it came: the card says it.
    let broke = || Some(word("look_up_press_already"));
    let Some(events) = inner.events.clone() else {
        return Some(word("look_up_press_unread"));
    };
    let first = {
        let (events, jobs, name) = (events.clone(), jobs.clone(), name.clone());
        let inner_ = inner.clone();
        aside(inner, move || {
            may_press(&inner_.look_ups, &events, &jobs, &name)
        })
        .await
    };
    match first {
        Some(Ok(_)) => {}
        Some(Err(words)) => return Some(words),
        None => return broke(),
    }
    // What holds for the whole run is asked before the stop, whose words say that a press after the
    // resume hands over.
    let who = if !matches!(jobs.settings(), Settings::On { .. }) {
        Err(Held::Off)
    } else if inner.children.no_model().is_some() {
        Err(Held::NoModel)
    } else if answer::stopped_since(inner, stops) {
        Err(Held::Stopped)
    } else {
        ask_who(&jobs).await
    };
    let done = {
        // A stop holds this lock while it closes the gate: it comes before the start, and ends the
        // press, or after it.
        let _op = inner.gate_op.lock().await;
        let (inner_, jobs) = (inner.clone(), jobs.clone());
        aside(inner, move || {
            under_lock(&inner_, &events, &jobs, &name, who, stops)
        })
        .await
    };
    match done {
        Some(Pressed::Over(over)) => {
            inner.look_ups.wake.notify_one();
            // Up to 30 s. What cannot be written is found by the thread that follows the jobs.
            match aside(inner, move || jobs.finish(*over)).await {
                Some(Ok(_)) => None,
                Some(Err(e)) => {
                    inner
                        .log
                        .line(&format!("the end of a hand-over could not be written: {e}"));
                    None
                }
                None => broke(),
            }
        }
        Some(Pressed::Reply(words)) => Some(words),
        Some(Pressed::OnTheCard) => None,
        None => broke(),
    }
}

/// What a press came to under the lock.
enum Pressed {
    /// The text is on its way.
    Over(Box<super::job::HandOver>),
    Reply(String),
    /// Nothing was handed over, and the card says why.
    OnTheCard,
}

/// Everything of a press that is done in one hold of `gate_op`: the look at the card, the hand-over, and
/// after an error the look at what the row is now. Nothing else takes a card that waits further, so
/// that is this press's own doing.
fn under_lock<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    events: &EventLog,
    jobs: &Jobs,
    name: &str,
    who: Result<Who, Held>,
    stops: Option<StopCount>,
) -> Pressed {
    let card = match may_press(&inner.look_ups, events, jobs, name) {
        Ok(card) => card,
        Err(words) => return Pressed::Reply(words),
    };
    let mut stopped = || answer::stopped_since(inner, stops);
    let (held, most) = match who {
        Ok(who) => match jobs.begin(&inner.children, card.id, &who, &mut stopped) {
            Ok(over) => return Pressed::Over(Box::new(over)),
            Err(held) => (held, Some(who.most)),
        },
        Err(held) => (held, None),
    };
    match (&held, jobs.settings(), inner.children.no_model()) {
        (Held::Off, Settings::Off { causes, .. }, _) => {
            let causes = desk::told(causes, true);
            return Pressed::Reply(laid("look_up_press_off", &[("causes", causes)]));
        }
        (Held::Off, ..) => return Pressed::Reply(word("look_up_press_unset")),
        (Held::NoModel, _, Some(why)) => {
            return Pressed::Reply(no_model("look_up_press_no_model", why));
        }
        // Another process marked the row since the look above.
        (Held::NotOffered | Held::Cancelled | Held::Forgotten, ..) => {
            let now = may_press(&inner.look_ups, events, jobs, name).err();
            return Pressed::Reply(now.unwrap_or_else(|| word("look_up_press_old")));
        }
        _ => {}
    }
    if let Held::Record(e) = &held {
        inner
            .log
            .line(&format!("look-up {}: not handed over: {e}", card.id));
    }
    match jobs.shown(card.id) {
        Ok(Some(now)) if now.stage == Stage::Offered => {}
        // Its card says that the text did not arrive.
        Ok(Some(now)) if now.stage == Stage::NotTaken => return Pressed::OnTheCard,
        _ => return Pressed::Reply(word("look_up_press_no_way_back")),
    }
    let currency = match jobs.settings() {
        Settings::On { limits, .. } => limits.currency.as_str(),
        _ => "",
    };
    let room = jobs.room(&card).unwrap_or(Room::NotAsked);
    let why = why(&held, &card, room, most.as_ref(), currency);
    let now = inner.now();
    let written = events.with_conn(|c| {
        c.execute(
            "UPDATE job_card SET note = ?2, note_at = ?3 WHERE job_id = ?1",
            params![card.id, why, now.to_string()],
        )?;
        Ok::<_, Error>(())
    });
    match written {
        Ok(()) => Pressed::OnTheCard,
        Err(e) => {
            inner
                .log
                .line(&format!("look-up {}: no line on the card: {e}", card.id));
            Pressed::Reply(pressed_line(&inner.day_and_time(now), &why))
        }
    }
}

/// Carries `やめる` out. It asks for no setting, no desk, no gate and no stop.
async fn dismiss<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    jobs: Arc<Jobs>,
    name: String,
) -> Option<String> {
    let Some(events) = inner.events.clone() else {
        return Some(word("look_up_press_unread"));
    };
    let _op = inner.gate_op.lock().await;
    let inner_ = inner.clone();
    let done = aside(inner, move || {
        let look_ups = &inner_.look_ups;
        let card = match may_press(look_ups, &events, &jobs, &name) {
            Ok(card) => card,
            Err(words) => return Some(words),
        };
        match jobs.dismiss(card.id) {
            Ok(true) => None,
            Ok(false) => may_press(look_ups, &events, &jobs, &name).err(),
            Err(e) => {
                inner_
                    .log
                    .line(&format!("look-up {}: not dismissed: {e}", card.id));
                Some(word("look_up_press_not_dismissed"))
            }
        }
    });
    done.await
        .unwrap_or_else(|| Some(word("look_up_press_not_dismissed")))
}

/// Carries `中止` out, and wakes the loop as soon as it is written. Gives what to reply; `None` when the
/// card says what became of it.
async fn cancel<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    jobs: Arc<Jobs>,
    name: String,
) -> Option<String> {
    let Some(events) = inner.events.clone() else {
        return Some(word("look_up_press_unread"));
    };
    let inner_ = inner.clone();
    let done = aside(inner, move || {
        let found: Result<Option<i64>, Error> = events.with_conn(|c| {
            let found = c.query_row(
                "SELECT job_id FROM job_card WHERE account = ?1 AND name = ?2",
                params![ACCOUNT, name],
                |r| r.get(0),
            );
            Ok(found.optional()?)
        });
        let id = match found {
            Ok(Some(id)) => id,
            Ok(None) => return Some("look_up_press_old"),
            Err(_) => return Some("look_up_press_unread"),
        };
        match jobs.cancel(id) {
            Ok(Cancel::Written) => None,
            Ok(Cancel::Already) => Some("look_up_press_cancelled"),
            Ok(Cancel::Dismissed) => Some("look_up_press_dismissed"),
            Ok(Cancel::Over) => Some("look_up_press_over"),
            Ok(Cancel::Gone) => Some("look_up_press_old"),
            Err(e) => {
                inner_
                    .log
                    .line(&format!("look-up {id}: not cancelled: {e}"));
                Some("look_up_press_not_cancelled")
            }
        }
    });
    let said = done.await.unwrap_or(Some("look_up_press_not_cancelled"));
    inner.look_ups.wake.notify_one();
    said.map(word)
}

// ---- the loop

/// One row of `job_card`, without what it was drawn from.
struct Card {
    name: String,
    channel: u64,
    message: Option<u64>,
    plain: bool,
    drawn: Option<String>,
    note: Option<(String, Timestamp)>,
}

fn card(conn: &Connection, id: i64) -> Result<Option<Card>, Error> {
    let read = conn
        .query_row(
            "SELECT name, channel, message_id, form, drawn, note, note_at FROM job_card
             WHERE job_id = ?1",
            [id],
            |r| {
                let card = Card {
                    name: r.get(0)?,
                    channel: r.get::<_, i64>(1)? as u64,
                    message: r.get::<_, Option<i64>>(2)?.map(|m| m as u64),
                    plain: r.get::<_, String>(3)? == "plain",
                    drawn: r.get(4)?,
                    note: None,
                };
                let note: (Option<String>, Option<String>) = (r.get(5)?, r.get(6)?);
                Ok((card, note))
            },
        )
        .optional()?;
    let Some((mut card, note)) = read else {
        return Ok(None);
    };
    if let (Some(why), Some(at)) = note {
        card.note = Some((why, parse_time(&at)?));
    }
    Ok(Some(card))
}

/// What a card shows, as `job_card.drawn` holds it: everything that can change on it.
fn look(card: &Shown, room: Room, pressed: Option<&str>) -> String {
    let begin = if card.over() { ENDED } else { GOES_ON };
    let (stage, missing) = (card.stage.name(), card.missing);
    let reason = card.reason.as_deref().unwrap_or("");
    let (by_person, withheld) = (card.by_person, card.withheld);
    let mut look = format!("{begin}{stage}:{reason}:{missing}:{by_person}:{withheld}");
    match card.stage {
        Stage::Open => look += &format!(":{}", card.progress.as_deref().unwrap_or("")),
        Stage::Done | Stage::Failed | Stage::Cancelled => {
            let (told, spent, real) = (card.told, card.spent_micros, card.cost_final);
            look += &format!(":{told}:{spent}:{real}");
            if let Some((sum, month)) = card.passed {
                look += &format!(":{sum}:{month}");
            }
        }
        _ => {}
    }
    if card.waits() {
        look += &match room {
            Room::Fits | Room::NotAsked => String::new(),
            Room::TooLarge => ":too_large".to_string(),
            Room::Full { sum, month } => format!(":full:{sum}:{month}"),
        };
        look += &pressed.map(|p| format!(":{p}")).unwrap_or_default();
    }
    look
}

/// Whether a card of a job that was handed over is known to have the button `中止`, by what
/// `job_card.drawn` holds.
fn shows_cancel(drawn: Option<&str>) -> bool {
    drawn
        .and_then(|look| look.strip_prefix(GOES_ON))
        .is_some_and(|look| !look.starts_with(Stage::Offered.name()))
}

fn buttons(card: &Shown, room: Room, name: &str) -> Vec<Button> {
    let button = |prefix, label| Button {
        custom_id: format!("{prefix}{name}"),
        label: word(label),
    };
    if card.may_cancel() {
        return vec![button(CANCEL_PREFIX, "look_up_cancel_label")];
    }
    if !card.waits() {
        return Vec::new();
    }
    let take = matches!(room, Room::Fits | Room::NotAsked)
        .then(|| button(TAKE_PREFIX, "look_up_take_label"));
    let no = button(NO_PREFIX, "look_up_no_label");
    take.into_iter().chain([no]).collect()
}

/// What became of one look at a card.
enum Went {
    /// Discord shows what the row says, or nothing can be done now.
    Well,
    /// To be tried again, ever later: what it was to show, and why it does not.
    Badly(String, String),
    /// The same, but it is the record that did not take what was to be written.
    Unwritten(String, String),
    /// Its message is to be given up, and whether the next one is plain.
    Lost(bool, String),
}

impl<D: Discord, M: Model> Inner<D, M> {
    fn day_and_time(&self, at: Timestamp) -> String {
        let at = self.zone().to_datetime(at);
        at.strftime("%-m/%-d %H:%M").to_string()
    }
}

impl<D: Discord, M: Model> Bot<D, M> {
    /// Sets the jobs that the word `調べて` makes; to be set before [`Bot::look_up_loop`] runs.
    pub fn set_look_ups(&self, jobs: Arc<Jobs>) {
        *self.inner.look_ups.jobs.lock().unwrap() = Some(jobs);
    }

    /// Tells each look-up's end (`job_page.rs`) and keeps the cards as the record says; the only sender
    /// and editor of both.
    pub async fn look_up_loop(&self) {
        let (mut waits, mut tellings) = (Waits::default(), Tellings::default());
        loop {
            if let Some(jobs) = self.inner.look_ups.jobs() {
                let ready = self.edits_cut_off().await;
                // First, so that the card says at once that the page came.
                self.tell_ends(&jobs, &mut tellings).await;
                if ready {
                    self.show_look_ups(&jobs, &mut waits, &mut tellings).await;
                }
            }
            let _ = tokio::time::timeout(WAKE, self.inner.look_ups.wake.notified()).await;
        }
    }

    /// Gives up, once in a run, the known messages of which nothing is known of what they show: an edit was
    /// cut off by the end of that run, and may have been taken, or arrive yet. Whether that is done: no
    /// card is sent or edited before.
    async fn edits_cut_off(&self) -> bool {
        let inner = &self.inner;
        if inner.events.is_none() {
            return false;
        }
        let to_give_up = &inner.look_ups.to_give_up;
        if to_give_up.lock().unwrap().began {
            return true;
        }
        let given_up = self.give_up("message_id IS NOT NULL AND drawn IS NULL", None, false);
        if let Err(e) = given_up.await {
            inner
                .log
                .line(&format!("the look-ups could not be looked at: {e}"));
            return false;
        }
        to_give_up.lock().unwrap().began = true;
        true
    }

    /// Before the first message of the end of job `id`: where its page can still be held back and its
    /// card is not known to have the button for it, that card is drawn first. One that Discord does not
    /// take holds no page back. An error, when the record stands in the way: the page is to wait.
    pub(super) async fn button_first(
        &self,
        jobs: &Arc<Jobs>,
        id: i64,
        tellings: &mut Tellings,
    ) -> Result<(), String> {
        let inner = &self.inner;
        if inner.events.is_none() {
            return Ok(());
        }
        // Not the waits of the cards: one that waits after the record failed would look done here. How
        // often this is tried is for the telling.
        let mut waits = Waits::default();
        // A message given up, one refused as a layout, and the plain one.
        for _ in 0..3 {
            let jobs_ = jobs.clone();
            let shown = tokio::task::spawn_blocking(move || jobs_.shown(id)).await;
            let shown = shown.map_err(|e| e.to_string())?;
            let shown = shown.map_err(|e| e.to_string())?;
            if !shown.is_some_and(|shown| shown.may_cancel()) {
                return Ok(());
            }
            let card = blocking(inner, move |c| card(c, id)).await?;
            if card.is_none_or(|card| shows_cancel(card.drawn.as_deref())) {
                return Ok(());
            }
            if !inner.look_ups.to_give_up.lock().unwrap().began {
                return Err("its card could not be looked at".to_string());
            }
            if !self.bring_up(jobs, id, &mut waits, tellings).await? {
                return Ok(());
            }
        }
        Ok(())
    }

    async fn show_look_ups(&self, jobs: &Arc<Jobs>, waits: &mut Waits, tellings: &mut Tellings) {
        let inner = &self.inner;
        let cards = blocking(inner, |c| {
            let mut stmt = c.prepare(
                "SELECT job_id FROM job_card WHERE drawn IS NULL OR drawn NOT LIKE ?1 || '%'
                 ORDER BY job_id",
            )?;
            let ids = stmt.query_map([ENDED], |r| r.get(0))?;
            Ok(ids.collect::<Result<Vec<i64>, _>>()?)
        });
        let cards = match cards.await {
            Ok(ids) => ids,
            Err(e) => {
                return inner
                    .log
                    .line(&format!("the look-ups could not be looked at: {e}"));
            }
        };
        waits.keep(&cards);
        for id in cards {
            // What failed is in the log, and is tried again.
            let _ = self.bring_up(jobs, id, waits, tellings).await;
        }
    }

    /// Brings the card of job `id` up to its row, or gives its message up where that is due; whether it
    /// was given up, so that the card is now to be sent anew. An error, when the record did not give or
    /// take what it was asked; what Discord did not take is none.
    async fn bring_up(
        &self,
        jobs: &Arc<Jobs>,
        id: i64,
        waits: &mut Waits,
        tellings: &mut Tellings,
    ) -> Result<bool, String> {
        let inner = &self.inner;
        let to_give_up = &inner.look_ups.to_give_up;
        let lost = to_give_up.lock().unwrap().lost.contains_key(&id);
        if !lost {
            match self.show_look_up(jobs, id, waits, tellings).await {
                Ok(Went::Well) => return Ok(false),
                Ok(Went::Badly(look, e)) => {
                    inner.log.line(&format!("look-up {id}: not shown yet: {e}"));
                    waits.failed(id, &look);
                    return Ok(false);
                }
                Ok(Went::Unwritten(look, e)) => {
                    inner.log.line(&format!("look-up {id}: not shown yet: {e}"));
                    waits.failed(id, &look);
                    return Err(e);
                }
                Ok(Went::Lost(plain, e)) => {
                    to_give_up.lock().unwrap().lost.insert(id, plain);
                    let line = format!("look-up {id}: its card goes anew: {e}");
                    inner.log.line(&line);
                }
                // The record does not read; the look it should have is not known.
                Err(e) => {
                    if !waits.waits(id, "") {
                        inner.log.line(&format!("look-up {id}: not shown yet: {e}"));
                        waits.failed(id, "");
                    }
                    return Err(e);
                }
            }
        }
        let plain = to_give_up.lock().unwrap().lost.get(&id).copied();
        let plain = plain.unwrap_or(false);
        match self.give_up("job_id = ?1", Some(id), plain).await {
            Ok(()) => {
                to_give_up.lock().unwrap().lost.remove(&id);
                waits.done(id);
                inner.look_ups.wake.notify_one();
                Ok(true)
            }
            Err(e) => {
                let line = format!("look-up {id}: its message is not given up yet: {e}");
                inner.log.line(&line);
                Err(e)
            }
        }
    }

    /// Takes the message back of the cards `which` names, so that a press on it finds nothing and the
    /// card is sent anew. Under `gate_op`, as the look at a card and its hand-over are.
    async fn give_up(
        &self,
        which: &'static str,
        id: Option<i64>,
        plain: bool,
    ) -> Result<(), String> {
        let _op = self.inner.gate_op.lock().await;
        let now = self.inner.now();
        blocking(&self.inner, move |c| {
            let tx = begin(c)?;
            let set = match plain {
                true => "message_id = NULL, drawn = NULL, form = 'plain'",
                false => "message_id = NULL, drawn = NULL",
            };
            let sql = format!("UPDATE job_card SET {set} WHERE {which}");
            match id {
                Some(id) => tx.execute(&sql, [id])?,
                None => tx.execute(&sql, [])?,
            };
            if let Some(id) = id.filter(|_| plain) {
                let reference = format!("job@{id}");
                store::append(&tx, now, store::kind::LAYOUT_REFUSED, &reference, "")?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Brings the card of job `id` up to its row.
    async fn show_look_up(
        &self,
        jobs: &Arc<Jobs>,
        id: i64,
        waits: &mut Waits,
        tellings: &mut Tellings,
    ) -> Result<Went, String> {
        let inner = &self.inner;
        // One after the other: the jobs and the events each have a lock of their own, and neither is
        // waited for under the other.
        let of = jobs.clone();
        let job = tokio::task::spawn_blocking(move || {
            let Some(shown) = of.shown(id)?.filter(|s| !s.forgotten) else {
                return Ok::<_, Error>(None);
            };
            let room = match shown.waits() {
                true => of.room(&shown)?,
                false => Room::NotAsked,
            };
            Ok(Some((shown, room)))
        });
        let job = job.await.map_err(|e| e.to_string())?;
        let Some((shown, room)) = job.map_err(|e| e.to_string())? else {
            return Ok(Went::Well);
        };
        let Some(mut card) = blocking(inner, move |c| card(c, id)).await? else {
            return Ok(Went::Well);
        };
        let pressed = card
            .note
            .as_ref()
            .map(|(why, at)| pressed_line(&inner.day_and_time(*at), why));
        let look = look(&shown, room, pressed.as_deref());
        if card.drawn.as_ref() == Some(&look) {
            waits.done(id);
            return Ok(Went::Well);
        }
        if waits.waits(id, &look) {
            return Ok(Went::Well);
        }
        let sent = inner.look_ups.sent.lock().unwrap().get(&id).cloned();
        if let Some((message, shows)) = sent {
            if let Err(e) = self.write_shown(id, message, shows.clone()).await {
                return Ok(Went::Unwritten(look, e));
            }
            inner.look_ups.sent.lock().unwrap().remove(&id);
            if shows == look {
                waits.done(id);
                return Ok(Went::Well);
            }
            card.message = Some(message);
        }
        if card.message.is_none() && !inner.may_send() {
            return Ok(Went::Well);
        }
        // Written before Discord is called: what the card shows is not known from here on, and a new
        // message has a name of its own. A row that is forgotten by now is neither sent nor edited.
        let name = match card.message {
            Some(_) => card.name.clone(),
            None => random_hex(),
        };
        let fresh = name.clone();
        let ready = blocking(inner, move |c| {
            let tx = begin(c)?;
            tx.execute(
                "UPDATE job_card SET drawn = NULL, name = ?2 WHERE job_id = ?1",
                params![id, fresh],
            )?;
            let there: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM job WHERE id = ?1 AND forgotten_at IS NULL)",
                [id],
                |r| r.get(0),
            )?;
            tx.commit()?;
            Ok(there)
        });
        match ready.await {
            Ok(true) if card.message.is_some() || inner.may_send() => {}
            Ok(_) => return Ok(Went::Well),
            Err(e) => return Ok(Went::Unwritten(look, e)),
        }
        let view = View {
            card: &shown,
            room,
            pressed: pressed.as_deref(),
        };
        let laid = drawn::card(&view, buttons(&shown, room, &name));
        let made = match card.plain {
            true => Made::Plain(laid.plain),
            false => Made::Laid(laid),
        };
        let edits = card.message.is_some();
        if !edits {
            tellings.new_card();
        }
        let message = match put(inner, card.channel, card.message, made).await {
            Ok(Some(message)) => message,
            // Without its id no press on it counts.
            Ok(None) => return Ok(Went::Badly(look, "no id came".to_string())),
            Err(LaidError::Refused(e)) if !card.plain => return Ok(Went::Lost(true, e)),
            Err(LaidError::Refused(e) | LaidError::Failed(e)) => {
                return Ok(match edits {
                    true => Went::Lost(false, e),
                    false => Went::Badly(look, e),
                });
            }
        };
        Ok(match self.write_shown(id, message, look.clone()).await {
            Ok(()) => {
                waits.done(id);
                Went::Well
            }
            Err(e) => {
                if !edits && shown.may_cancel() {
                    let sent = (message, look.clone());
                    inner.look_ups.sent.lock().unwrap().insert(id, sent);
                }
                Went::Unwritten(look, e)
            }
        })
    }

    /// Writes down that the card of job `id` is the message `message`, and what it shows.
    async fn write_shown(&self, id: i64, message: u64, shows: String) -> Result<(), String> {
        blocking(&self.inner, move |c| {
            c.execute(
                "UPDATE job_card SET message_id = ?2, drawn = ?3 WHERE job_id = ?1",
                params![id, message as i64, shows],
            )?;
            Ok(())
        })
        .await
    }
}
