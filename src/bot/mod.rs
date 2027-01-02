//! The Discord bot: it answers the person's DM only, replies within 3 seconds (a "working" note
//! when the model is slower), and stops everything at once on a stop word (`text::STOP_WORDS`) or the stop button,
//! without asking the model. The closed gate outlives a restart; a resume word
//! (`text::RESUME_WORDS`) opens it again, also without the model. The pending DM's two put-off
//! buttons and the loop that brings put-off entries back are in `later.rs`.
//!
//! This module is the transport-free core, driven by [`Incoming`] values and talking to Discord
//! through the [`Discord`] trait; [`discord`] adapts it to serenity.

#[path = "../about_you.rs"]
pub mod about_you;
pub mod about_you_ask;
#[path = "../gate/amounts.rs"]
pub mod amounts;
pub mod answer;
pub mod approval;
pub mod awaited;
pub mod bound;
pub mod calendar;
mod cap;
#[path = "../gate/card.rs"]
mod card;
#[path = "../gate/checked.rs"]
pub mod checked;
#[path = "../gate/checks.rs"]
pub mod checks;
#[path = "../gate/claims.rs"]
pub mod claims;
pub mod config;
pub mod connector;
#[path = "../gate/deadline_run.rs"]
pub(crate) mod deadline_run;
#[path = "../gate/decision.rs"]
pub mod decision;
#[path = "../gate/decision_answer.rs"]
pub mod decision_answer;
#[path = "../gate/desk.rs"]
pub mod desk;
pub(crate) mod desk_folder;
#[path = "../gate/desk_watch.rs"]
mod desk_watch;
pub mod discord;
pub mod dismiss;
pub mod draft;
pub mod egress;
mod event;
pub mod expire;
mod filter;
#[path = "../forget.rs"]
pub mod forget;
#[path = "../gate/gate.rs"]
pub mod gate;
mod health;
mod history;
#[cfg(target_os = "linux")]
pub mod isolate;
#[cfg(target_os = "macos")]
#[path = "isolate_macos.rs"]
pub mod isolate;
#[path = "../gate/job.rs"]
pub mod job;
#[path = "../gate/job_card.rs"]
mod job_card;
#[path = "../gate/job_page.rs"]
mod job_page;
#[path = "../gate/kind.rs"]
pub mod kind;
pub mod ladder;
mod later;
mod layout;
#[path = "../gate/life.rs"]
pub mod life;
pub mod mail;
pub mod mail_fetch;
pub mod mail_text;
pub mod makiba_keys;
#[path = "../gate/mark.rs"]
mod mark;
pub mod methods;
mod model;
pub mod money;
mod morning;
pub mod needs_reply;
#[cfg(target_os = "linux")]
pub mod netns;
#[cfg(target_os = "macos")]
#[path = "netns_macos.rs"]
pub mod netns;
pub mod no_model;
mod notice;
mod notify;
mod outbox;
#[path = "../page.rs"]
pub mod page;
#[path = "../gate/path_walk.rs"]
pub(crate) mod path_walk;
pub mod pin;
#[path = "../gate/put_back.rs"]
mod put_back;
pub mod readiness;
pub(crate) mod remind;
mod remind_read;
mod replies;
#[path = "../gate/request.rs"]
pub mod request;
#[path = "../gate/request_news.rs"]
pub(crate) mod request_news;
mod resume;
pub mod seatbelt;
pub mod sender;
pub mod slots;
mod stalled;
#[path = "../gate/stdin_run.rs"]
pub mod stdin_run;
mod stop;
#[path = "../gate/talk_permission.rs"]
pub mod talk_permission;
pub mod text;
#[path = "../gate/to_makiba.rs"]
pub mod to_makiba;
pub mod track;
pub mod weekly;
pub mod why;
mod workroot;

pub use desk_folder::{ForBot, folders};
pub use event::{Button, Field, Form, Incoming, InteractionRef, Outgoing, WordsForm};
pub use filter::{Ignored, filter};
pub use later::{Clock, SystemClock};
pub use layout::{Laid, LaidError};
use model::Began;
pub use model::{ChildModel, Children, Model, ModelError, Stopped};
pub use notify::{MakibaSource, Source, message as pending_message};
pub use outbox::{AtStart, NoticeKind, Outbox};

use crate::store::{self, EventLog};
use layout::said;
use text::{Text, is_resume_word, is_stop_word};

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::{AbortHandle, JoinHandle};

/// The custom id of the stop button.
pub const STOP_ID: &str = "kureha:stop";

/// The most messages one call of [`Discord::newest_messages`] gives: Discord's own limit.
pub const PAST_PAGE: u8 = 100;

/// A message as Discord keeps it, read back. Its text goes to no log, record or model.
#[derive(Clone, PartialEq, Eq)]
pub struct Past {
    pub id: u64,
    pub author: u64,
    pub text: String,
    /// Whether it was edited since it was sent.
    pub edited: bool,
}

/// The outward calls the bot makes to Discord.
pub trait Discord: Send + Sync + 'static {
    /// Sends a message to a channel.
    fn send(&self, channel: u64, msg: Outgoing) -> impl Future<Output = Result<(), String>> + Send;
    /// Opens (or finds) the DM channel with a user and returns its channel id. Only the
    /// announcer of new pending entries uses it, and only for the person.
    fn open_dm(&self, _user: u64) -> impl Future<Output = Result<u64, String>> + Send {
        async { Err("this Discord cannot open a DM".to_string()) }
    }
    /// A page of a channel's messages: the newest [`PAST_PAGE`] there are, or those before the message
    /// `before`. Fewer are the last page. The default, for a transport that keeps none, has none.
    fn newest_messages(
        &self,
        _channel: u64,
        _before: Option<u64>,
    ) -> impl Future<Output = Result<Vec<Past>, String>> + Send {
        async { Ok(Vec::new()) }
    }
    /// Sends a message that is edited later, and returns its id when the transport has one.
    /// The default sends it plainly and knows no id, so it is never edited.
    fn send_note(
        &self,
        channel: u64,
        msg: Outgoing,
    ) -> impl Future<Output = Result<Option<u64>, String>> + Send {
        async move { self.send(channel, msg).await.map(|()| None) }
    }
    /// Replaces a sent message's text and buttons; a message with no buttons loses its component.
    fn edit(
        &self,
        _channel: u64,
        _id: u64,
        _msg: Outgoing,
    ) -> impl Future<Output = Result<(), String>> + Send {
        async { Ok(()) }
    }
    /// Sends a laid-out message. The default, for a transport without layouts, sends its plain
    /// text.
    fn send_laid(
        &self,
        channel: u64,
        msg: Laid,
    ) -> impl Future<Output = Result<(), LaidError>> + Send {
        async move {
            let sent = self.send(channel, msg.plain).await;
            sent.map_err(LaidError::Failed)
        }
    }
    /// As [`Discord::send_note`], for a laid-out message.
    fn send_laid_note(
        &self,
        channel: u64,
        msg: Laid,
    ) -> impl Future<Output = Result<Option<u64>, LaidError>> + Send {
        async move {
            let sent = self.send_note(channel, msg.plain).await;
            sent.map_err(LaidError::Failed)
        }
    }
    /// Replaces a laid-out message with another; it can never become a plain one again.
    fn edit_laid(
        &self,
        channel: u64,
        id: u64,
        msg: Laid,
    ) -> impl Future<Output = Result<(), LaidError>> + Send {
        async move {
            let edited = self.edit(channel, id, msg.plain).await;
            edited.map_err(LaidError::Failed)
        }
    }
    /// Answers an interaction (a button press) with a message.
    fn respond(
        &self,
        interaction: &InteractionRef,
        msg: Outgoing,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// Acknowledges an interaction now; the answer follows with [`Discord::followup`].
    fn defer(
        &self,
        interaction: &InteractionRef,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// Acknowledges a button press with nothing new to see: its message is edited later. The
    /// default is [`Discord::defer`].
    fn acknowledge(
        &self,
        interaction: &InteractionRef,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.defer(interaction)
    }
    /// Answers a button press with a form (kureha#277), which comes back as [`Incoming::Form`].
    /// Only the first answer to a press can be one.
    fn ask_pin(
        &self,
        _interaction: &InteractionRef,
        _form: Form,
    ) -> impl Future<Output = Result<(), String>> + Send {
        async { Err("this Discord cannot open a form".to_string()) }
    }
    /// As [`Discord::ask_pin`], with a form for words, which comes back as [`Incoming::Words`]
    /// (kureha#379).
    fn ask_words(
        &self,
        _interaction: &InteractionRef,
        _form: WordsForm,
    ) -> impl Future<Output = Result<(), String>> + Send {
        async { Err("this Discord cannot open a form".to_string()) }
    }
    /// Sends the answer to an interaction acknowledged with [`Discord::defer`] or
    /// [`Discord::acknowledge`].
    fn followup(
        &self,
        interaction: &InteractionRef,
        msg: Outgoing,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// Lays the answer to an acknowledged interaction out, in the place of the acknowledgement.
    /// The default, for a transport without layouts, sends its plain text as a followup.
    fn answer_deferred(
        &self,
        interaction: &InteractionRef,
        msg: Laid,
    ) -> impl Future<Output = Result<(), LaidError>> + Send {
        async move {
            let sent = self.followup(interaction, msg.plain).await;
            sent.map_err(LaidError::Failed)
        }
    }
    /// As [`Discord::followup`], for a laid-out message. The default sends its plain text.
    fn followup_laid(
        &self,
        interaction: &InteractionRef,
        msg: Laid,
    ) -> impl Future<Output = Result<(), LaidError>> + Send {
        async move {
            let sent = self.followup(interaction, msg.plain).await;
            sent.map_err(LaidError::Failed)
        }
    }
}

/// Where the bot writes what it ignored or could not send.
pub trait Log: Send + Sync {
    fn line(&self, line: &str);
}

/// Writes log lines to stderr.
pub struct StderrLog;

impl Log for StderrLog {
    fn line(&self, line: &str) {
        eprintln!("kureha bot: {line}");
    }
}

/// What the bot is configured with.
#[derive(Debug, Clone)]
pub struct Config {
    /// The person's Discord user id: the only author answered.
    pub person: u64,
    /// How long work may run before the "working" note goes out.
    pub defer_after: Duration,
    /// How long stop waits for the model processes to be reaped.
    pub stop_limit: Duration,
}

/// The bot. Cloning it gives another handle on the same bot.
pub struct Bot<D: Discord, M: Model> {
    inner: Arc<Inner<D, M>>,
}

impl<D: Discord, M: Model> Clone for Bot<D, M> {
    fn clone(&self) -> Self {
        Bot {
            inner: self.inner.clone(),
        }
    }
}

struct Inner<D, M> {
    config: Config,
    discord: Arc<bound::Bounded<life::Lived<D>>>,
    model: M,
    log: Arc<dyn Log>,
    children: Arc<Children>,
    outbox: Arc<Outbox>,
    /// The work tasks in flight; stop aborts them. Finished ones are dropped as new ones come.
    work: Mutex<Vec<AbortHandle>>,
    /// The person's DM channel, once opened.
    dm: outbox::DmChannel,
    /// Where the notice sends, failures and stops are written down, when kureha keeps a log.
    events: Option<Arc<EventLog>>,
    /// The day's cap of model calls and how many were taken today.
    cap: Arc<Mutex<cap::DailyCap>>,
    /// Held by a stop and by a resume while they write the gate (a stop also while it kills,
    /// cancels and takes its notes), never across a Discord call, so that one never writes the
    /// gate between the other's writes.
    gate_op: tokio::sync::Mutex<()>,
    /// What this run's stops dropped and could not count in the gate row (always, for a bot
    /// without an event log); the next resume adds it to the row's counts.
    dropped: Mutex<store::Dropped>,
    /// Whether each source of pending entries can be read, and whether the person was told. The
    /// outbox's sender shares it: it alone writes the told mark (`health.rs`).
    health: Arc<Mutex<health::Health>>,
    /// Where "now" is read for put-offs and their returns.
    clock: Mutex<Arc<dyn Clock>>,
    /// The person's time zone, in which "tomorrow 9:00" is read.
    zone: Mutex<jiff::tz::TimeZone>,
    /// Wakes the promise loop: a press made a promise, or a resume opened the gate.
    promise_wake: tokio::sync::Notify,
    /// How much of the earlier conversation a DM's prompt carries.
    history: Mutex<history::Limits>,
    /// How many of the person's decisions it carries.
    decision_limits: Mutex<decision_answer::Limits>,
    /// The times of day the morning list goes out at, in the person's zone.
    list_times: Mutex<Vec<jiff::civil::Time>>,
    /// What 朝, 昼, 夕方 and 夜 mean in a request to be reminded (kureha#359).
    time_words: Mutex<config::TimeWords>,
    /// How many non-urgent notices may be queued a day.
    non_urgent_cap: Mutex<u32>,
    /// The mail folder, the person's addresses and the days of the awaited replies (kureha#101).
    awaited: Mutex<awaited::Settings>,
    /// When the mail folder was last read and whether a timer reads it (see `awaited.rs`).
    mail_read: Mutex<awaited::MailRead>,
    /// Held across a read of the mail folder, so the timer and the morning list never overlap.
    mail_gate: tokio::sync::Mutex<()>,
    /// The file with the events (kureha#444).
    calendar: calendar::State,
    /// The model's name `handover` records for the mail handed to it (kureha#139).
    handover_model: Mutex<Option<String>>,
    /// Where the pages listen (`KUREHA_PAGE_PORT`, kureha#261).
    page_port: Mutex<config::PagePort>,
    /// makiba's person key, when the start protected it from the model children (kureha#272).
    person_key: Mutex<Option<std::path::PathBuf>>,
    /// makiba's screen as last read well in this run, for the words of a returned entry
    /// (kureha#273).
    last_view: Mutex<Option<crate::screen::View>>,
    /// Where the localhost page listens and the tokens it hands out, once it runs (kureha#133).
    page: Mutex<Option<page::Link>>,
    /// Where the about-you page listens, once it runs, so a page word can issue a link to it
    /// (kureha#180).
    about_you: Mutex<Option<about_you::Link>>,
    /// The checks the send gate runs on each path (kureha#176).
    checks: Mutex<checks::Checks>,
    /// The makiba the answer buttons answer at; `None` while they are off (kureha#9).
    answers: Mutex<Option<Arc<dyn answer::Makiba>>>,
    /// Held across the edit of a DM with answer buttons, so that its edits go out one by one.
    drawing: tokio::sync::Mutex<()>,
    /// Set while every such DM that is behind is drawn; `true` when it is to be done once more.
    redrawing: Mutex<Option<bool>>,
    /// Whether the presses an earlier run left on their way were ended; none is taken before.
    answers_ended: tokio::sync::Mutex<bool>,
    /// The forms for the PIN that are open, oldest first (kureha#277).
    pin_forms: Mutex<std::collections::VecDeque<answer::Opened>>,
    /// The forms that correct a reminder that are open, oldest first (kureha#379).
    remind_forms: Mutex<std::collections::VecDeque<remind::Opened>>,
    /// Held while a list of the reminders is read and drawn in its place.
    remind_drawing: tokio::sync::Mutex<()>,
    /// Held while one PIN is tried, so that each try is counted and answered before the next.
    pin_try: tokio::sync::Mutex<()>,
    /// A fifth wrong PIN may be on disk without its lock, which could not be written; no press is
    /// taken before it is looked at again.
    pin_left: std::sync::atomic::AtomicBool,
    /// Wakes the loop that follows the lock: a wrong PIN turned the answer buttons off.
    pin_wake: tokio::sync::Notify,
    stops: stop::Stops,
    /// The look back at the DM that the latest session began (`stop::look_back`).
    look_back: Mutex<Option<AbortHandle>>,
    /// Where the questions that a stop left unanswered are told (kureha#488).
    unanswered: stop::Unanswered,
    /// The person's requests for new work (kureha#353).
    requests: request::Requests,
    /// The look-ups the person asks for (kureha#319).
    look_ups: job_card::LookUps,
    /// What the person decided (kureha#355).
    decisions: decision::Decisions,
    /// The highest number of a draft from before this run, as [`start`] read it (kureha#475).
    last_draft: std::sync::OnceLock<i64>,
}

impl<D, M> Inner<D, M> {
    fn now(&self) -> jiff::Timestamp {
        self.clock.lock().unwrap().now()
    }

    fn zone(&self) -> jiff::tz::TimeZone {
        self.zone.lock().unwrap().clone()
    }
}

impl<D: Discord, M: Model> Inner<D, M> {
    /// Answers an acknowledged press with `plain`, laid out as `sheet`. A layout Discord refuses
    /// (it took nothing of it) is answered once more as plain text; the error of an answer that
    /// may or may not have arrived is the caller's.
    async fn answer(
        &self,
        interaction: &InteractionRef,
        plain: Outgoing,
        sheet: &layout::Sheet,
    ) -> Result<(), String> {
        let laid = sheet.laid(plain.clone());
        match self.discord.answer_deferred(interaction, laid).await {
            Ok(()) => Ok(()),
            Err(LaidError::Failed(e)) => Err(e),
            Err(LaidError::Refused(e)) => {
                self.log.line(&format!(
                    "the layout of an answer was refused, sent as plain text: {e}"
                ));
                if let Some(events) = &self.events {
                    events.record(store::kind::LAYOUT_REFUSED, "answer", "");
                }
                let stand_in = sheet.stand_in(plain);
                self.discord.followup(interaction, stand_in).await
            }
        }
    }

    /// Whether a call about mail can start now: neither mail's share of the day's calls nor the
    /// day's cap is used up (kureha#228).
    fn mail_calls_left(&self) -> bool {
        self.cap.lock().unwrap().mail_left(cap::today())
    }

    /// Takes a call about mail before the mail is handed over; `None` when none is left for mail
    /// today (kureha#228), and in a run with no model (kureha#335).
    fn take_mail_call(&self) -> Option<cap::MailCall> {
        if self.children.no_model().is_some() {
            return None;
        }
        cap::MailCall::take(&self.cap)
    }

    /// A model call about mail, with the call taken for it by [`Inner::take_mail_call`]; else as
    /// [`Inner::ask_model`].
    async fn ask_about_mail(
        &self,
        what: &'static str,
        began: Option<Began>,
        call: cap::MailCall,
        prompt: String,
        deadline: Duration,
    ) -> Result<String, ModelError> {
        if self.children.no_model().is_some() {
            return Err(ModelError::NoModel);
        }
        let children = self.children.held_to(began)?;
        call.start(self.events.as_deref(), jiff::Timestamp::now())?;
        self.run_call(what, &children, prompt, Some(deadline)).await
    }

    /// The stops as a timer's work begins, in place of a look at the gate; `None` while it is closed
    /// or a stop is on its way. For the start of a timer's pass alone: a message's work began as it
    /// arrived, and is held to the count that [`Bot::handle`] made then (kureha#470, kureha#483).
    fn timer_began(&self) -> Option<Began> {
        // In the order of `answer::stops_on_arrival`: a stop that comes during the look at the gate,
        // which can wait, reads as a change to every later comparison.
        let asked = self.stops.asked();
        if self.stops.on_the_way() {
            return None;
        }
        let closings = self.children.open_since()?;
        Some(Began { closings, asked })
    }

    /// Every model call goes through here, or [`Inner::ask_about_mail`] when it is about mail:
    /// in a run with no model nothing is counted, past the day's cap no child is started, and each
    /// call is written to the event log with its duration. `what` says what it is for, and `began` is
    /// the beginning of the work it is part of: no child starts once a stop came since, also when a
    /// resume followed (kureha#483).
    async fn ask_model(
        &self,
        what: &'static str,
        began: Option<Began>,
        prompt: String,
        deadline: Option<Duration>,
    ) -> Result<String, ModelError> {
        if self.children.no_model().is_some() {
            return Err(ModelError::NoModel);
        }
        let children = self.children.held_to(began)?;
        let cap = {
            let mut cap = self.cap.lock().unwrap();
            if cap.take(cap::today()) {
                None
            } else {
                Some(cap.limit())
            }
        };
        if let Some(limit) = cap {
            if let Some(events) = &self.events {
                events.record(
                    store::kind::MODEL_CAP_REACHED,
                    what,
                    &format!("cap={limit}"),
                );
            }
            return Err(ModelError::CapReached(limit));
        }
        // Written down before the child starts, so a kill and a restart cannot hand the call back.
        // When it cannot be written down, no child starts: the count would not hold.
        if let Some(events) = &self.events
            && let Err(e) = events.reserve_call(jiff::Timestamp::now())
        {
            return Err(ModelError::Failed(format!("could not count the call: {e}")));
        }
        self.run_call(what, &children, prompt, deadline).await
    }

    /// Runs a call already taken from the day's cap and written down; `children` is the handle that
    /// holds it to the beginning of its work ([`Children::held_to`]).
    async fn run_call(
        &self,
        what: &'static str,
        children: &Arc<Children>,
        prompt: String,
        deadline: Option<Duration>,
    ) -> Result<String, ModelError> {
        let mut record = cap::CallRecord::start(self.events.clone(), what);
        let result = match deadline {
            Some(d) => self.model.ask_within(children, prompt, d).await,
            None => self.model.ask(children, prompt).await,
        };
        record.finish(match &result {
            Ok(_) => "ok",
            Err(ModelError::Failed(_)) => "failed",
            Err(ModelError::TimedOut) => "timed_out",
            Err(ModelError::Stopped) => "stopped",
            Err(ModelError::GateClosed | ModelError::CapReached(_) | ModelError::NoModel) => {
                "refused"
            }
        });
        result
    }
}

impl<D: Discord, M: Model> Bot<D, M> {
    /// Sets the day's cap of model calls (default [`cap::DEFAULT_DAILY_CAP`]).
    pub fn set_daily_cap(&self, cap: u32) {
        self.inner.cap.lock().unwrap().set_limit(cap);
    }

    /// Sets how many of the day's calls judging mail and writing drafts may take together;
    /// `None` is the default ([`cap::DEFAULT_MAIL_SHARE`], at most three fifths of the day's cap).
    pub fn set_mail_share(&self, share: Option<u32>) {
        self.inner.cap.lock().unwrap().set_mail_share(share);
    }

    /// Sets how many earlier turns, and how many characters of them at most, a DM's prompt
    /// carries (default [`history::DEFAULT_TURNS`] turns within [`history::DEFAULT_CHARS`]).
    pub fn set_history(&self, turns: usize, chars: usize) {
        *self.inner.history.lock().unwrap() = history::Limits { turns, chars };
    }

    /// Sets how many of the person's decisions, and how many characters of them, a DM's prompt carries at
    /// most ([`config::decision_limits`]).
    pub fn set_decision_limits(&self, found: usize, chars: usize) {
        *self.inner.decision_limits.lock().unwrap() = decision_answer::Limits { found, chars };
    }

    /// Sets how long a source may stay unreadable before the person is told (default 10
    /// minutes).
    pub fn set_unreadable_limit(&self, limit: Duration) {
        self.inner.health.lock().unwrap().set_limit(limit);
    }

    /// Sets the checks the send gate runs (default [`checks::Checks::program`]).
    pub fn set_checks(&self, checks: checks::Checks) {
        *self.inner.checks.lock().unwrap() = checks;
    }

    /// Sets where the pages listen (default: ports the system picks). To be set before they run.
    pub fn set_page_port(&self, port: config::PagePort) {
        *self.inner.page_port.lock().unwrap() = port;
    }

    /// Sets makiba's person key as this start's isolation protected it (kureha#272).
    pub fn set_protected_person_key(&self, path: Option<std::path::PathBuf>) {
        *self.inner.person_key.lock().unwrap() = path;
        self.tell_sender();
    }

    /// makiba's person key, when no model child of this run can read it; `None` when that was not
    /// held at the start. What uses the key uses it at this path.
    pub fn protected_person_key(&self) -> Option<std::path::PathBuf> {
        self.inner.person_key.lock().unwrap().clone()
    }

    /// Makes the bot and starts its outbox sender. Must be called inside a tokio runtime.
    pub fn new(config: Config, discord: Arc<D>, model: M, log: Arc<dyn Log>) -> Self {
        Self::build(config, discord, model, log, None, None)
    }

    /// As [`Bot::new`], also writing the sends, their failures and each stop to the event log.
    pub fn with_events(
        config: Config,
        discord: Arc<D>,
        model: M,
        log: Arc<dyn Log>,
        events: Arc<EventLog>,
    ) -> Self {
        Self::build(config, discord, model, log, Some(events), None)
    }

    /// With `life`, each button carries it and a press is asked for it (kureha#460).
    fn build(
        config: Config,
        discord: Arc<D>,
        model: M,
        log: Arc<dyn Log>,
        events: Option<Arc<EventLog>>,
        life: Option<life::Life>,
    ) -> Self {
        let mut daily = cap::DailyCap::new(cap::DEFAULT_DAILY_CAP);
        if let Some(events) = &events {
            daily.seed(cap::today(), cap::calls_today(events));
            daily.seed_mail(cap::mail_calls_today(events));
        }
        let children = Arc::new(Children::new());
        let (mut answers_ended, mut pin_left) = (true, false);
        // The gate a stop closed stays closed across a restart, until the person's resume word.
        // A gate row that cannot be read is taken as closed.
        if let Some(events) = &events {
            match events.gate_is_open() {
                Ok(true) => {}
                Ok(false) => {
                    children.set_open(false);
                }
                Err(e) => {
                    log.line(&format!(
                        "the gate could not be read, so it starts closed: {e}"
                    ));
                    children.set_open(false);
                }
            }
            // Before any press: what is still on its way was left by an earlier run.
            let left = events.with_conn(|c| answer::on_start(c, jiff::Timestamp::now()));
            answers_ended = left.is_ok();
            if let Err(e) = left {
                log.line(&format!(
                    "could not end the answer presses of an earlier run: {e}"
                ));
            }
            // Before any press, too: a fifth wrong try it left is the lock.
            if let Err(e) = events.with_conn(|c| pin::settle_left(c, jiff::Timestamp::now())) {
                log.line(&format!("could not look for an unfinished PIN try: {e}"));
                pin_left = true;
            }
        }
        // Every send of the bot, its outbox's too, goes through the one bound on length.
        let discord = Arc::new(life::Lived::new(discord, life));
        let discord = Arc::new(bound::Bounded(discord));
        let outbox = Arc::new(Outbox::new(children.clone()));
        let health = Arc::new(Mutex::new(health::Health::new()));
        let dm = outbox::DmChannel::default();
        let stops = stop::Stops::of(&children, jiff::Timestamp::now());
        outbox::spawn_sender(
            outbox.clone(),
            discord.clone(),
            log.clone(),
            events.clone(),
            health.clone(),
            dm.clone(),
        );
        let (unanswered, questions) = stop::Unanswered::new();
        let bot = Bot {
            inner: Arc::new(Inner {
                config,
                discord,
                model,
                log,
                children,
                outbox,
                work: Mutex::new(Vec::new()),
                dm,
                events,
                cap: Arc::new(Mutex::new(daily)),
                gate_op: tokio::sync::Mutex::new(()),
                dropped: Mutex::new(store::Dropped::default()),
                health,
                clock: Mutex::new(Arc::new(SystemClock)),
                zone: Mutex::new(jiff::tz::TimeZone::system()),
                promise_wake: tokio::sync::Notify::new(),
                history: Mutex::new(history::Limits::default()),
                decision_limits: Mutex::default(),
                list_times: Mutex::new(morning::default_list_times()),
                time_words: Mutex::default(),
                non_urgent_cap: Mutex::new(morning::DEFAULT_NON_URGENT_CAP),
                awaited: Mutex::new(awaited::Settings::default()),
                mail_read: Mutex::new(awaited::MailRead::default()),
                mail_gate: tokio::sync::Mutex::new(()),
                calendar: calendar::State::default(),
                handover_model: Mutex::new(None),
                page_port: Mutex::new(config::PagePort::Unset),
                person_key: Mutex::new(None),
                last_view: Mutex::new(None),
                page: Mutex::new(None),
                about_you: Mutex::new(None),
                checks: Mutex::new(checks::Checks::program()),
                answers: Mutex::new(None),
                drawing: tokio::sync::Mutex::new(()),
                redrawing: Mutex::new(None),
                answers_ended: tokio::sync::Mutex::new(answers_ended),
                pin_forms: Mutex::default(),
                remind_forms: Mutex::default(),
                remind_drawing: tokio::sync::Mutex::new(()),
                pin_try: tokio::sync::Mutex::new(()),
                pin_left: pin_left.into(),
                pin_wake: tokio::sync::Notify::new(),
                stops,
                look_back: Mutex::default(),
                unanswered,
                requests: request::Requests::default(),
                look_ups: job_card::LookUps::default(),
                decisions: decision::Decisions::default(),
                last_draft: std::sync::OnceLock::new(),
            }),
        };
        let told = stop::tell_unanswered(Arc::downgrade(&bot.inner), questions);
        tokio::spawn(told);
        if bot.inner.events.is_some() {
            tokio::spawn(talk_permission::tell(Arc::downgrade(&bot.inner)));
        }
        bot
    }

    /// The registry of model processes, which also holds the gate.
    pub fn children(&self) -> &Arc<Children> {
        &self.inner.children
    }

    /// Tells the person, once per target in this run, what a model child's relay refused
    /// (kureha#155), naming the allowed `hosts`, so that a host the model needs (its sign-in
    /// renewal, say) shows at once rather than as calls that keep failing. The DM is a notice
    /// without a row: the outbox sends it again until Discord takes it, and waits for the DM
    /// channel when it cannot be opened. A target refused while the gate is closed is not told in
    /// this run.
    pub async fn egress_loop(&self, hosts: Vec<String>) {
        let mut refused = self.inner.children.watch_refused();
        let mut told = 0usize;
        loop {
            let list = refused.borrow_and_update().clone();
            if list.len() > told {
                let cancels = self.inner.outbox.cancels();
                // Opened once for all of them: not one try for each target.
                let waits = self.dm_channel().await.is_none();
                for target in list.iter().skip(told) {
                    // The model names the host, and may put its call's word there (kureha#373).
                    let target = target.as_deref().map(mark::blotted);
                    let reference = format!("egress@{}", target.as_deref().unwrap_or("unreadable"));
                    let plain =
                        Outgoing::composed(egress::refused_words(target.as_deref(), &hosts));
                    let msg = said::refused_host(target.as_deref(), &hosts, plain);
                    let notice = outbox::Notice {
                        kind: NoticeKind::RefusedHost,
                        id: None,
                        reference,
                    };
                    // Refused, like the others, when a stop came since `cancels` was read.
                    self.inner.outbox.enqueue_made(
                        cancels,
                        waits,
                        None,
                        self.inner.config.person,
                        Some(notice),
                        outbox::Made::dm(move || Some(msg.clone())),
                    );
                }
            }
            told = list.len();
            if refused.changed().await.is_err() {
                return;
            }
        }
    }

    /// The queue every work send goes through.
    pub fn outbox(&self) -> &Outbox {
        &self.inner.outbox
    }

    /// A new session with Discord began: looks back at the DM for a stop word that was not taken in
    /// (`stop::look_back`), in a task that is returned. It ends the look of the session before.
    pub fn new_session(&self) -> JoinHandle<()> {
        let mut latest = self.inner.look_back.lock().unwrap();
        if let Some(older) = latest.take() {
            older.abort();
        }
        let session = self.inner.stops.new_session();
        let look = tokio::spawn(stop::look_back(self.clone(), session));
        *latest = Some(look.abort_handle());
        look
    }

    /// [`Bot::handle`] for a message, with the id that Discord gave it: a stop and a resume go by it.
    pub fn handle_message(&self, id: u64, ev: Incoming) -> JoinHandle<()> {
        let message = Some(id);
        self.handle(event::Taken { ev, message })
    }

    /// Handles one event in a task of its own and returns that task.
    pub fn handle(&self, ev: impl Into<event::Taken>) -> JoinHandle<()> {
        let event::Taken { ev, message } = ev.into();
        if let Err(ignored) = filter(self.inner.config.person, &ev) {
            self.inner.log.line(&ignored.to_string());
            return tokio::spawn(async {});
        }
        let inner = self.inner.clone();
        // Before any module sees it: a button from before an older record was put back does nothing
        // (kureha#460).
        let ev = match inner.discord.0.life().map(|life| life.admit(ev.clone())) {
            None => ev,
            Some(Ok(ev)) => ev,
            Some(Err(interaction)) => {
                inner
                    .log
                    .line("a button from before an older record was put back was refused");
                if let Some(events) = &inner.events {
                    weekly::acted(events.clone(), "button", inner.now());
                }
                return tokio::spawn(async move {
                    let said = inner.discord.respond(&interaction, life::refused()).await;
                    if let Err(e) = said {
                        inner.log.line(&format!("respond failed: {e}"));
                    }
                });
            }
        };
        // A stop comes first: it is counted before the clock or anything else that can wait is asked,
        // so that no work from before it starts a model child meanwhile (kureha#483).
        let stop = match &ev {
            Incoming::Message { channel, text, .. } if is_stop_word(text) => {
                Some((stop::Origin::Channel(*channel), message))
            }
            Incoming::Button {
                interaction,
                custom_id,
                channel,
                ..
            } if custom_id == STOP_ID => {
                let origin = stop::Origin::Interaction(interaction.clone(), *channel);
                Some((origin, Some(interaction.id)))
            }
            _ => None,
        };
        if let Some((origin, id)) = stop {
            let task = stop::start(inner.clone(), origin, id);
            acted(&inner, &ev);
            return task;
        }
        let asked = inner.stops.asked();
        // Before anything else, and whatever the gate: a withdrawal of the permission to ask outside waits
        // for nothing (kureha#354).
        if let Incoming::Message { channel, text, .. } = &ev
            && let Some(word) = talk_permission::word(text)
        {
            acted(&inner, &ev);
            return tokio::spawn(talk_permission::answer(inner, *channel, word));
        }
        // What a stop holds a send or an answer press by is read as the press arrives, before
        // anything that can wait: a resume there would pass a press made while stopped
        // (kureha#330). At most one of the two reads anything. The presses' tasks start below,
        // after the person's act.
        let held = gate::held_at_press(&inner, &ev);
        let stops = answer::stops_at_press(&inner, &ev);
        // The same for a message, once: it may be a request to be reminded, or its answer may bring a
        // card (kureha#373). And for a form that corrects a reminder (kureha#379).
        let sent = match &ev {
            Incoming::Words { interaction, .. } => Some(interaction.id),
            _ => message,
        };
        let talk_stops = match held_to_stops(&ev) {
            true => (inner.stops).unless_late(sent, answer::stops_on_arrival(&inner)),
            false => None,
        };
        // The same for a request for new work and a press on its card (kureha#353). It comes before
        // the reminders: what follows its word is for its receiver, whatever it says.
        let request = request::at_arrival(&inner, &ev, talk_stops);
        // The same for a look-up and a press on its card (kureha#319), before the reminders too: what
        // follows its word is for the outside program.
        let look_up = match request {
            Some(_) => None,
            None => job_card::at_arrival(&inner, &ev, talk_stops),
        };
        // The same for what the person decided and a press on its card (kureha#355), before the
        // reminders too: a time in a decision asks for no reminder.
        let decision = match (&request, &look_up) {
            (None, None) => decision::at_arrival(&inner, &ev, talk_stops),
            _ => None,
        };
        // The same for a request to be reminded and a press on its card (kureha#359).
        let reminder = match (&request, &look_up) {
            (None, None) => remind::at_arrival(&inner, &ev, talk_stops),
            _ => None,
        };
        acted(&inner, &ev);
        if let Some(arrived) = request {
            return tokio::spawn(request::run(inner, arrived));
        }
        if let Some(arrived) = look_up {
            return tokio::spawn(job_card::run(inner, arrived));
        }
        if let Some(arrived) = decision {
            return decision::start(inner, arrived);
        }
        if let Some(arrived) = reminder {
            return tokio::spawn(remind::run(inner, arrived));
        }
        if let Some(task) = notice::press(&inner, &ev)
            .or_else(|| approval::press(&inner, &ev))
            .or_else(|| gate::press(&inner, &ev, held))
            .or_else(|| dismiss::press(&inner, &ev))
            .or_else(|| answer::press(&inner, &ev, stops))
        {
            return task;
        }
        match ev {
            Incoming::Message { channel, text, .. } if is_resume_word(&text) => {
                let arrived = resume::Arrived {
                    id: message,
                    stops: asked,
                };
                tokio::spawn(resume::run(inner, channel, arrived))
            }
            Incoming::Message { channel, text, .. } if text::is_page_word(&text) => {
                tokio::spawn(async move {
                    page::send_link(inner.clone(), channel).await;
                    about_you::send_link(&inner, channel).await;
                    methods::send_link(&inner, channel).await;
                })
            }
            Incoming::Button {
                interaction,
                custom_id,
                ..
            } if later::parse(&custom_id).is_some() => {
                let (when, notice) = later::parse(&custom_id).expect("checked by the guard");
                tokio::spawn(later::run(inner, interaction, when, notice))
            }
            Incoming::Button { interaction, .. }
            | Incoming::Form { interaction, .. }
            | Incoming::Words { interaction, .. } => tokio::spawn(async move {
                if let Err(e) = inner
                    .discord
                    .respond(&interaction, Outgoing::fixed(Text::UnknownButton))
                    .await
                {
                    inner.log.line(&format!("respond failed: {e}"));
                }
            }),
            Incoming::Message { channel, text, .. } => {
                let offer = if inner.events.is_some() {
                    let (told, heard) = tokio::sync::oneshot::channel();
                    // Beside the work, which a stop aborts: it writes the card, once.
                    tokio::spawn(remind::hear(
                        inner.clone(),
                        channel,
                        None,
                        talk_stops,
                        heard,
                    ));
                    remind::Offer::Mark(told)
                } else {
                    remind::Offer::Nothing
                };
                let began = talk_stops.map(Began::from);
                let question = stop::Question::new(&inner, channel, &text, began);
                // Compared under the lock that a stop aborts the work under, after it was counted, as
                // `remind::message` does. What a stop ended before it began is not answered, and the
                // question, given up here, has the person told so. One that arrived while kureha was
                // stopped is told that it is, unless it no longer is.
                let mut work = self.inner.work.lock().unwrap();
                if answer::stopped_since(&inner, talk_stops) {
                    return tokio::spawn(async move {
                        if began.is_none() && tell_closed(&inner, channel).await {
                            question.settled();
                        }
                    });
                }
                work.retain(|h| !h.is_finished());
                let task = tokio::spawn(run_work(inner, text, offer, question, talk_stops));
                work.push(task.abort_handle());
                task
            }
        }
    }

    /// Stops every model process and closes the gate; for the process's own shutdown.
    pub async fn shutdown(&self) -> Stopped {
        self.inner.stops.shut_down();
        self.inner
            .children
            .stop_all(self.inner.config.stop_limit)
            .await
    }
}

/// Whether the stops are counted as `ev` arrives, for its work and a card it may bring. Never for a stop itself: that
/// look can wait for a model process that is starting, and a stop is counted before anything waits.
fn held_to_stops(ev: &Incoming) -> bool {
    match ev {
        Incoming::Message { text, .. } => !is_stop_word(text),
        // Its count is made here too: a form is no press, which counts for itself.
        Incoming::Words { .. } => true,
        Incoming::Button { .. } | Incoming::Form { .. } => false,
    }
}

/// Records that the person used kureha, whatever becomes of `ev` (a closed gate, an old button).
fn acted<D, M>(inner: &Inner<D, M>, ev: &Incoming) {
    if let Some(events) = &inner.events {
        let what = match ev {
            Incoming::Message { .. } => "message",
            Incoming::Button { .. } | Incoming::Form { .. } | Incoming::Words { .. } => "button",
        };
        weekly::acted(events.clone(), what, inner.now());
    }
}

/// Answers a message with the model. `offer` is what the model is told of reminders; what it hands in
/// of one goes there, once the answer is queued. Ended by a stop, this task tells nothing there. What it
/// hands in of a request for new work goes to `request::hear`, held to `stops` (kureha#377).
/// `question` is the message as it arrived: it goes along with what is said to it, and wherever a stop
/// drops it the person is told that it was not answered (kureha#488). Once a stop came since, nothing
/// is queued, the answer is recorded as stopped and the reminder's side is told nothing, as when a stop
/// aborts this task (kureha#487).
async fn run_work<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    text: String,
    offer: remind::Offer,
    question: stop::Question,
    stops: Option<answer::StopCount>,
) {
    let channel = question.channel;
    let answered = matches!(offer, remind::Offer::Answered(_));
    let (told, card) = match offer {
        remind::Offer::Mark(told) => (Some(told), None),
        remind::Offer::Nothing => (None, None),
        remind::Offer::Answered(card) => (None, card),
    };
    let reminds = told.is_some();
    // The message, when the model was told how to ask for a request's card.
    let mut may_ask = None;
    let word = mark::Word::new();
    // The kinds of marks that the call is offered.
    let mut kinds = Vec::new();
    let tell = |heard| {
        if let Some(told) = told {
            let _ = told.send(heard);
        }
    };
    // A message that a stop ended by now is refused before any record: it is not part of a
    // conversation kureha takes part in.
    if question.stopped() {
        return;
    }
    // It may be the PIN, typed in the wrong place: it is neither recorded nor handed on, and nothing
    // asks for it again.
    if pin::may_be_one(&text) && pin::may_be_set(&inner).await {
        question.settled();
        let said = Outgoing::composed(text::laid("pin_in_dm", &[]));
        inner.outbox.enqueue_dm(channel, said.into());
        return tell(remind::Heard::NotAsked);
    }
    let hold = outbox::Hold::Work(question.began);
    // What the program says in place of an answer, and with it how the work ended. A stop that cancels
    // it, or refuses it here, leaves the question unanswered, as with an answer.
    let reply = |question, dm| {
        let reply = Arc::new(history::Delivery::reply(question));
        let outbox = &inner.outbox;
        match outbox.enqueue_answer_of(hold, channel, vec![dm], Vec::new(), reply) {
            true => (Some(remind::Heard::NoAnswer), Text::NoteFailed),
            false => (None, Text::NoteStopped),
        }
    };
    // kureha#335: neither recorded nor handed on either. The answer asks for it again.
    if let Some(why) = inner.children.no_model() {
        if let (Some(heard), _) = reply(question, said::no_model_answer(why)) {
            tell(heard);
        }
        return;
    }
    // What the person said is recorded and the prompt built from the turns before it, by the
    // program; a bot with no event log has no record and asks with the message alone. The answer
    // is recorded as stopped when this task is dropped before it is given (a stop aborts it).
    let mut turns = Vec::new();
    // What the person decided, as far as the call is handed it (kureha#453).
    let mut given = None;
    let names = |given: &Option<decision_answer::Given>| {
        given.as_ref().map_or(Vec::new(), |g| g.names().to_vec())
    };
    let (mut prompt, pending) = match &inner.events {
        Some(events) => {
            let limits = *inner.history.lock().unwrap();
            let search = decision_answer::Search {
                limits: *inner.decision_limits.lock().unwrap(),
                today: inner.zone().to_datetime(inner.now()).date(),
            };
            let model = inner.handover_model.lock().unwrap().clone();
            // None: the message was forgotten before it was handed over; nothing is asked or sent.
            let Some(recorded) = history::record_person(
                events,
                limits,
                &search,
                model.as_deref(),
                &text,
                &|| inner.now(),
                inner.log.as_ref(),
            ) else {
                question.settled();
                return tell(remind::Heard::NotAsked);
            };
            turns = recorded.turns;
            given = recorded.decisions;
            // The program's note stands before the conversation, so that the message stays last.
            let mut prompt = recorded.prompt;
            let mut about = Vec::new();
            if reminds {
                let words = *inner.time_words.lock().unwrap();
                about.push(remind::offered(&word, inner.now(), &inner.zone(), &words));
                kinds.push(remind::KIND);
            }
            if let Some(asked) = recorded.asked
                && let Some(offered) = request::offered(&inner.requests, &word)
            {
                about.push(offered);
                kinds.push(request::KIND);
                may_ask = Some((asked, text.clone()));
            }
            // Behind the others: its line is the last of the answer.
            if let Some(given) = &given {
                about.push(decision_answer::offered(&word, given, &inner.zone()));
                kinds.push(decision_answer::KIND);
            }
            if !about.is_empty() {
                prompt.insert_str(0, &mark::Word::note(&about.join("\n")));
            }
            // kureha#142: the rows the person confirmed go first; no other row reaches it.
            (
                about_you_ask::with_confirmed(
                    events,
                    model.as_deref(),
                    inner.now(),
                    prompt,
                    inner.log.as_ref(),
                ),
                history::Pending::new(
                    recorded.asked.map(|asked| (events.clone(), asked)),
                    names(&given),
                    inner.log.clone(),
                ),
            )
        }
        None => (
            text,
            history::Pending::new(None, Vec::new(), inner.log.clone()),
        ),
    };
    if answered {
        prompt.push_str(remind::PROMPT_NOTE);
    }
    let ask = inner.ask_model("dm", question.began, prompt, None);
    tokio::pin!(ask);
    let mut note = None;
    let result = tokio::select! {
        r = &mut ask => r,
        _ = tokio::time::sleep(inner.config.defer_after) => {
            let working = said::fixed(Text::Working);
            note = inner.outbox.enqueue_note(hold, channel, working);
            ask.await
        }
    };
    // `heard` is told once what the person reads is queued.
    let (heard, end) = match result {
        Ok(answer) => {
            // From here on nothing sees the lines that the model handed in (kureha#373).
            let empty = answer.trim().is_empty();
            let taken = match kinds.as_slice() {
                [] => mark::Taken {
                    answer,
                    ..Default::default()
                },
                kinds => word.take(&answer, kinds),
            };
            if !reminds {
                // `hear` writes them otherwise.
                for dropped in &taken.dropped {
                    inner.log.line(&remind::dropped_line(dropped));
                }
            }
            let wanted = may_ask.and_then(|(asked, text)| {
                request::read(&taken).map(|read| request::Wanted {
                    channel,
                    text,
                    asked,
                    stops,
                    read,
                })
            });
            // Hands it on; who waits for the number of the reminder that the model marked, if anybody.
            let ask_for = |wanted, over, question| {
                let beside = request::hear(inner.clone(), wanted, over, question);
                match card {
                    Some(card) => {
                        let _ = beside.send(card);
                        None
                    }
                    None => Some(beside),
                }
            };
            if !taken.answer.is_empty() || empty {
                // The program's own word on the decisions is the last part (kureha#453).
                let beneath = match (&inner.events, &given) {
                    (Some(events), Some(given)) => {
                        let log = inner.log.as_ref();
                        decision_answer::beneath(events, given, &taken, &inner.zone(), log)
                    }
                    _ => Vec::new(),
                };
                // The answer is recorded by the outbox's sender once Discord took every part; a
                // stop that cancels a queued part, or refuses them all, records it as stopped.
                let parts = answer_parts(&taken.answer);
                let count = parts.len() + beneath.len();
                let (ending, over) = tokio::sync::oneshot::channel();
                let delivery = history::Delivery::new(pending, &taken.answer, count, question);
                let delivery = Arc::new(delivery.ending_with(ending));
                let parts = parts.into_iter().map(layout::Dm::from).collect();
                let outbox = &inner.outbox;
                match outbox.enqueue_answer_looked(hold, channel, parts, beneath, delivery) {
                    true => {
                        let beside = wanted.and_then(|w| ask_for(w, Some(over), None));
                        let names = names(&given);
                        let heard = remind::Heard::Answer(taken, turns, names, None, beside);
                        (Some(heard), Text::NoteDone)
                    }
                    false => (None, Text::NoteStopped),
                }
            } else if decision_answer::is_all(&taken) {
                // Nothing for the person, and no reminder: as a call that failed.
                pending.none();
                inner
                    .log
                    .line("the model gave no answer but its line on the decisions");
                reply(question, said::fixed(Text::ModelFailed))
            } else {
                // It was such lines alone: there is no answer to send or to record. What comes of them
                // is all that is said to the question.
                pending.none();
                let names = names(&given);
                let (question, beside) = match wanted {
                    Some(wanted) => (None, ask_for(wanted, None, Some(question))),
                    None => (Some(Box::new(question)), None),
                };
                let heard = remind::Heard::Answer(taken, turns, names, question, beside);
                (Some(heard), Text::NoteDone)
            }
        }
        Err(ModelError::NoModel) => {
            // The mark is set before the first message, which was answered above.
            pending.none();
            match inner.children.no_model() {
                Some(why) => reply(question, said::no_model_answer(why)),
                None => (Some(remind::Heard::NoAnswer), Text::NoteFailed),
            }
        }
        // The gate was open as the message arrived, so a closed one is a stop too.
        Err(ModelError::Stopped | ModelError::GateClosed) => {
            // Dropping `pending` records the answer as stopped, and dropping the question has the
            // person told.
            drop(pending);
            drop(question);
            (None, Text::NoteStopped)
        }
        Err(ModelError::CapReached(cap)) => {
            pending.none();
            reply(question, said::fixed(Text::CapReached { cap }))
        }
        Err(ModelError::TimedOut) => {
            // No deadline is set on this call; it is told the same as a failure.
            pending.none();
            inner.log.line("model timed out");
            reply(question, said::fixed(Text::ModelFailed))
        }
        Err(ModelError::Failed(reason)) => {
            // The reason is English process detail: it goes to the log, the person reads the
            // fixed Japanese text.
            pending.none();
            let reason = mark::blotted(&reason);
            inner.log.line(&format!("model failed: {reason}"));
            reply(question, said::fixed(Text::ModelFailed))
        }
    };
    match heard {
        Some(heard) => tell(heard),
        // Unsaid, as when a stop aborts this task.
        None => drop(tell),
    }
    if let Some(note) = note
        && let Some(sent) = inner.outbox.end_note(note, end.clone())
    {
        // Its own task: stop aborts this work task, and the edit that removes the button, already
        // taken off the outbox's list, must still be made.
        let inner = inner.clone();
        let _ = tokio::spawn(async move { edit_ended(&inner, sent, end).await }).await;
    }
}

/// Edits a sent note to show the end of its work, without any button.
async fn edit_ended<D: Discord, M: Model>(inner: &Inner<D, M>, note: outbox::SentNote, text: Text) {
    if let Err(e) = note.end(inner.discord.as_ref(), text).await {
        inner.log.line(&format!("edit failed: {e}"));
    }
}

/// The model of `kureha bot`: none in a run with no model (kureha#335).
pub type StartedModel = money::Priced<Option<ChildModel>>;

/// From what came of the isolation to the bot, for `kureha bot`: its model with the money caps,
/// which `child` makes out of the isolation, or none, with the mark that this run has none. What
/// kind of start it was is written down last, when nothing but the connection to Discord is left to
/// do; a start that cannot write that ends. Must be called inside a tokio runtime.
pub fn start<D: Discord>(
    isolated: ForBot,
    child: impl FnOnce(isolate::Isolation) -> Result<ChildModel, crate::Error>,
    config: Config,
    discord: Arc<D>,
    db: &std::path::Path,
    log: Arc<dyn Log>,
    events: Arc<EventLog>,
) -> Result<Bot<D, StartedModel>, crate::Error> {
    let (model, why, person_key) = match isolated {
        ForBot::Model(isolation) => {
            let key = isolation.protected_person_key().map(Into::into);
            (Some(child(isolation)?), None, key)
        }
        ForBot::NoModel {
            why,
            said,
            person_key,
        } => {
            // The one line that may name the folder.
            log.line(&format!(
                "モデルに読ませないフォルダをモデルの子プロセスから守れないため、この起動ではモデルを動かしません：{said}"
            ));
            (None, Some(why), person_key)
        }
    };
    let priced = money::Priced::from_env(model, db)?;
    // Before the bot, and so before the connection to Discord: whether an older record was put back
    // (kureha#460).
    let started = events.started();
    let renew = |c: &rusqlite::Connection, now| put_back::renew(c, db, started, now);
    let life = events.with_conn(|c| life::settle(c, db, jiff::Timestamp::now(), renew))?;
    let last_draft = events.with_conn(approval::last_draft)?;
    let bot = Bot::build(
        config,
        discord,
        priced,
        log,
        Some(events.clone()),
        Some(life),
    );
    let _ = bot.inner.last_draft.set(last_draft);
    if let Some(why) = why {
        bot.children().set_no_model(why);
    }
    bot.set_protected_person_key(person_key);
    events.with_conn(|c| no_model::on_start(c, why, jiff::Timestamp::now()))?;
    Ok(bot)
}

/// Discord refuses message content over this many characters.
const MESSAGE_LIMIT: usize = 2000;

/// The messages an answer goes out as, in order: parts of at most [`MESSAGE_LIMIT`] characters,
/// none carrying a button: an answer is finished work. They have no frame, and a link in them that
/// hides its address shows it.
fn answer_parts(answer: &str) -> Vec<Outgoing> {
    let chars: Vec<char> = said::links_written_out(answer).chars().collect();
    let mut parts: Vec<Outgoing> = chars
        .chunks(MESSAGE_LIMIT)
        .map(|c| Outgoing::model_answer(c.iter().collect::<String>()))
        .collect();
    if parts.is_empty() {
        parts.push(Outgoing::model_answer(answer));
    }
    parts
}

/// How long an answer sent past the outbox waits for Discord to take its layout.
const LAID_WAIT: Duration = Duration::from_secs(3);

/// Sends a stop's answer, and any other that a stop must not hold back: past the outbox, the gate
/// and any retry. A layout that Discord refuses, fails to
/// take or does not answer for in [`LAID_WAIT`] goes at once as its plain stand-in, so that a stop
/// is answered whatever is wrong with the layout. Discord may have taken a layout it did not
/// answer for; the person then gets the same words twice.
async fn answer_past_stop<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    to: &stop::Origin,
    msg: layout::Dm,
) -> Result<(), String> {
    answer_while(inner, to, msg, || true).await.map(|_| ())
}

/// The same for words that can become untrue meanwhile: `holds` is asked right before the plain stand-in
/// goes. False when it did not go for that; the caller asks for itself before it calls.
async fn answer_while<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    to: &stop::Origin,
    msg: layout::Dm,
    holds: impl Fn() -> bool,
) -> Result<bool, String> {
    let layout::Dm { mut plain, laying } = msg;
    if let Some(laid) = laying.laid(plain.clone()) {
        let send = async {
            match to {
                stop::Origin::Channel(channel) => inner.discord.send_laid(*channel, laid).await,
                stop::Origin::Interaction(i, _) => inner.discord.followup_laid(i, laid).await,
            }
        };
        let why = match tokio::time::timeout(LAID_WAIT, send).await {
            Ok(Ok(())) => return Ok(true),
            Ok(Err(e)) => e.to_string(),
            Err(_) => "no answer in time".to_string(),
        };
        inner.log.line(&format!(
            "a layout was not taken, to be sent as plain text: {why}"
        ));
        // A sheet's stand-in is its plain message, buttons and all: a warning keeps its "send
        // anyway" button (kureha#309).
        if let layout::Laying::Sheet(sheet) = &laying {
            plain = sheet.stand_in(plain);
        } else if let Some(stand_in) = laying.stand_in(plain.buttons.clone()) {
            plain = stand_in;
        }
        // Last: writing the log line can take a while too.
        if !holds() {
            return Ok(false);
        }
    }
    match to {
        stop::Origin::Channel(channel) => inner.discord.send(*channel, plain).await,
        stop::Origin::Interaction(i, _) => inner.discord.followup(i, plain).await,
    }
    .map(|()| true)
}

/// Tells the person that the gate is closed; false, saying nothing, when it is not, or no longer:
/// after a resume the words would be untrue.
async fn tell_closed<D: Discord, M: Model>(inner: &Inner<D, M>, channel: u64) -> bool {
    let closed = || (!inner.children.is_open()).then(|| said::fixed(Text::Closed));
    let Some((turn, dm)) = inner.outbox.replies.turn_for(closed) else {
        return false;
    };
    send_direct(inner, turn, channel, dm).await;
    true
}

/// One reply past the outbox, once its `turn` comes.
async fn send_direct<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    mut turn: replies::Turn,
    channel: u64,
    msg: layout::Dm,
) {
    turn.come().await;
    if let Err(e) = answer_past_stop(inner, &stop::Origin::Channel(channel), msg).await {
        inner.log.line(&format!("send failed: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// kureha#373.
    #[test]
    fn a_stop_waits_for_no_look_at_the_stops() {
        let held = |text: &str| {
            held_to_stops(&Incoming::Message {
                channel: 1,
                guild: None,
                author: 1,
                text: text.into(),
            })
        };
        for stop in ["stop", " STOP ", "停止"] {
            assert!(is_stop_word(stop) && !held(stop), "{stop}");
        }
        assert!(held("週末に、振り込みのこと言って"));
    }

    struct Idle;

    impl Discord for Idle {
        async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
            Ok(())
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

    impl request::Receiver for Idle {
        fn words(&self) -> request::Words {
            let word = |w: &str| w.to_string();
            request::Words {
                word: word("desk"),
                name: word("机"),
                then: word("読みます。"),
                care: word("見てください。"),
            }
        }
        fn start(
            &self,
            _: &str,
            _: &str,
            _: &mut dyn FnMut() -> bool,
        ) -> Result<Box<dyn request::Waiting>, request::NotStarted> {
            unreachable!("nothing is pressed here")
        }
    }

    /// kureha#373: the look at the stops can wait, and a stop and a resume can pass meanwhile. The later
    /// looks count from that one on, not afresh.
    #[tokio::test]
    async fn new_work_is_held_to_the_stops_that_were_counted_first() {
        let config = Config {
            person: 1,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        };
        let bot = Bot::new(config, Arc::new(Idle), Idle, Arc::new(StderrLog));
        bot.set_receiver(Some(Arc::new(Idle)));
        let ev = Incoming::Message {
            channel: 1,
            guild: None,
            author: 1,
            text: "desk: look into it".into(),
        };
        let stopped = |first| {
            let request = request::at_arrival(&bot.inner, &ev, first);
            let Some(request::Arrived::Message { stops, .. }) = request else {
                panic!("it asks for new work");
            };
            answer::stopped_since(&bot.inner, stops)
        };
        let first = answer::stops_on_arrival(&bot.inner);
        assert!(!stopped(first));
        bot.children().set_open(false);
        bot.children().set_open(true);
        assert!(stopped(first), "a stop came since");
        assert!(stopped(None), "a stop was on its way");
    }

    #[test]
    fn a_long_answer_is_split_with_no_button_on_any_part() {
        // Multi-byte characters: the limit counts characters, not bytes.
        let answer: String = "abcdé\n".chars().cycle().take(4500).collect();
        let parts = answer_parts(&answer);
        assert_eq!(parts.len(), 3);
        for part in &parts {
            assert!(part.text.chars().count() <= MESSAGE_LIMIT);
            assert!(!part.text.is_empty());
        }
        let joined: String = parts.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(joined, answer);
        assert!(parts.iter().all(|p| p.buttons.is_empty()));
    }

    #[test]
    fn a_short_answer_is_one_message_with_no_button() {
        let parts = answer_parts("short");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].text, "short");
        assert!(parts[0].buttons.is_empty());
    }
}
