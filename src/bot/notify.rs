//! The first job (kureha#13): when makiba has a new pending entry, DM the person the ordered
//! pending list, once per new observation.
//!
//! The message goes to the person's DM only and says how each entry is answered: with
//! `makiba answer` in the person's own shell or, where the person turned them on and the entry
//! allows it, with its yes and no buttons (kureha#9, `answer.rs`). Nothing is answered from here.
//! Its other buttons put the entries it announces off (kureha#44, `later.rs`), and only a bot
//! with an event log, which can keep that promise, shows them.

use super::calendar::Today;
use super::health::{Health, HealthDm};
use super::layout::reminders::{EVENTS_FIRST, ROWS, events_text};
use super::layout::{self, Dm, LaidError, Laying, Layout, said};
use super::mail_fetch::{Fetches, Unknown};
use super::outbox::{Hold, Notice, NoticeKind};
use super::text::{Text, pending_line, with_why};
use super::{Began, Bot, Discord, Model, ModelError, Outgoing, later, why};
use super::{awaited, needs_reply, remind, request_news};
pub use crate::makiba::screen::{MakibaSource, Source};
use crate::makiba::{mark_read, requests};
use crate::{Error, order, screen, store};
use jiff::Timestamp;
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

/// Discord refuses message content over this many characters.
const LIMIT: usize = 2000;

/// The most characters of an error text one DM carries (Discord refuses over [`LIMIT`]).
const ERROR_LIMIT: usize = 600;

/// `text` cut to [`ERROR_LIMIT`] characters, with an ellipsis when it was cut.
fn excerpt(text: &str) -> String {
    if text.chars().count() <= ERROR_LIMIT {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(ERROR_LIMIT).collect();
    cut.push('…');
    cut
}

/// The one message announcing `new` new observations: the ranked list with what each entry
/// unblocks, cut to fit one Discord message. Every fixed part comes from the text table.
pub fn message(view: &screen::View, new: usize) -> Outgoing {
    message_with(view, new, &BTreeMap::new())
}

/// As [`message`], with the model's checked "why now" under the entry whose makiba id it is
/// keyed by.
pub fn message_with(view: &screen::View, new: usize, why: &BTreeMap<i64, String>) -> Outgoing {
    let ranked = order::ranked(&order::items(view));
    // With nothing to order by, the list is in arrival order, and the heading says so.
    let ordered = ranked
        .iter()
        .any(|i| i.affects.is_some() || i.alone.is_some());
    // The list holds every current entry, so the heading counts those as well as the new ones.
    let total = ranked.len();
    let head = if ordered {
        Text::PendingHeadCounted { new, total }
    } else {
        Text::PendingHeadCountedUnordered { new, total }
    };
    Outgoing::composed(list_text(&ranked, head, why, &BTreeMap::new(), LIMIT))
}

/// The characters of the morning list kept for its awaited-replies section when it has one: the
/// entries are cut to fit what is left, so the section always has room for its heading and a line.
const AWAITED_RESERVE: usize = 500;

/// The sections of the morning list that are not makiba's: the reminders that are told and not done
/// (kureha#375), the open matters of mail that needs a reply from the person (kureha#139), the mails
/// that could not be read (kureha#150), how many threads wait for a model call (kureha#228), and the
/// threads awaiting a reply (kureha#101).
pub(super) struct AwaitedPart<'a> {
    pub reminders: &'a [remind::Open],
    pub list: &'a [awaited::Awaited],
    /// The days setting the list was made with.
    pub days: i64,
    pub zone: &'a jiff::tz::TimeZone,
    pub replies: &'a [needs_reply::Open],
    /// The mails kureha could not read and so did not judge.
    pub unread: &'a [needs_reply::Unread],
    /// How many threads are not judged because no model call is left for mail today.
    pub unjudged: usize,
}

impl AwaitedPart<'_> {
    /// How many sections [`AwaitedPart::render`] knows.
    const SECTIONS: usize = 5;

    pub(super) fn is_empty(&self) -> bool {
        self.reminders.is_empty()
            && self.list.is_empty()
            && self.replies.is_empty()
            && self.unread.is_empty()
            && self.unjudged == 0
    }

    /// Each non-empty section rendered within the given budget, in the order shown.
    fn render(&self, which: usize, budget: usize) -> Option<String> {
        match which {
            0 if !self.reminders.is_empty() => Some(remind::section(self.reminders, budget)),
            1 if !self.replies.is_empty() => {
                Some(needs_reply::section(self.replies, self.zone, budget))
            }
            2 if !self.unread.is_empty() => {
                Some(needs_reply::unread_section(self.unread, self.zone, budget))
            }
            3 if self.unjudged > 0 => Some(Text::MailUnjudged { n: self.unjudged }.render()),
            4 if !self.list.is_empty() => {
                Some(awaited::section(self.list, self.days, self.zone, budget))
            }
            _ => None,
        }
    }

    /// The characters the sections need at least: each at its smallest (heading, first line and
    /// "more" line), and a line break between them.
    fn minimum(&self) -> usize {
        let sizes: Vec<usize> = (0..Self::SECTIONS)
            .filter_map(|n| self.render(n, 0))
            .map(|s| s.chars().count())
            .collect();
        sizes.iter().sum::<usize>() + sizes.len().saturating_sub(1)
    }

    /// The sections, within `budget` characters: each shows its heading and at least one line,
    /// and a section leaves the later ones the room of their smallest form.
    fn sections(&self, budget: usize) -> String {
        let mut out = String::new();
        for n in 0..Self::SECTIONS {
            if self.render(n, 0).is_none() {
                continue;
            }
            // Room kept for the sections after this one, and the break before each.
            let keep: usize = ((n + 1)..Self::SECTIONS)
                .filter_map(|m| self.render(m, 0))
                .map(|s| s.chars().count() + 1)
                .sum();
            if !out.is_empty() {
                out.push('\n');
            }
            let left = budget.saturating_sub(out.chars().count() + keep);
            out.push_str(&self.render(n, left).unwrap_or_default());
        }
        out
    }
}

/// The morning list: the ranked entries of `view` that are not in `put_off` (the ids of the
/// entries the person put off), with its own heading, cut to fit one Discord message. `None`
/// when nothing is left to list. Also returns the ids listed in the text's order.
///
/// kureha#101: with `view` `None` (makiba could not be read) or nothing left to list from it,
/// the list is the awaited section alone; with both, the section comes after the entries and
/// before the footer, in the characters the entries leave.
///
/// Its layout (kureha#273) is made from the same entries; the text is what a Discord without
/// layouts shows.
///
/// kureha#444: the events of the day come before all else, and are enough for a list. That they are
/// not known is said in a list that goes out anyway, and makes none.
pub(super) fn morning_message(
    view: Option<&screen::View>,
    put_off: &std::collections::HashSet<i64>,
    marks: &BTreeMap<i64, String>,
    awaited: &AwaitedPart,
    today: &Today,
    now: Timestamp,
) -> Option<(String, Vec<i64>, Layout)> {
    let rest = |limit| listed(view, put_off, marks, awaited, now, limit);
    let chars = |s: &str| s.chars().count();
    let Some((whole, ids, layout)) = rest(LIMIT) else {
        if today.events.is_empty() {
            return None;
        }
        let layout = Layout::list(&[], marks, awaited, now).with_events(today);
        return Some((events_within(today, LIMIT), Vec::new(), layout));
    };
    let layout = layout.with_events(today);
    let Some(least) = events_text(today, 1) else {
        return Some((whole, ids, layout));
    };
    // The first events, as many as leave the rest the room of its smallest form.
    let need = smallest(view, put_off, marks, awaited);
    let first = (1..=EVENTS_FIRST)
        .rev()
        .filter_map(|n| events_text(today, n))
        .find(|text| chars(text) + 1 + need <= LIMIT)
        .unwrap_or(least);
    let (rest, ids, _) = rest(LIMIT - chars(&first) - 1)?;
    let events = events_within(today, LIMIT - chars(&rest) - 1);
    Some((format!("{events}\n{rest}"), ids, layout))
}

/// The day's events within `limit` characters, at least one of them.
fn events_within(today: &Today, limit: usize) -> String {
    (1..=today.events.len().clamp(1, ROWS))
        .rev()
        .filter_map(|n| events_text(today, n))
        .find(|text| text.chars().count() <= limit)
        .or_else(|| events_text(today, 1))
        .unwrap_or_default()
}

/// The entries of `view` that are not in `put_off`.
fn left_of(
    view: Option<&screen::View>,
    put_off: &std::collections::HashSet<i64>,
) -> Vec<order::Item> {
    view.map(|v| {
        order::items(v)
            .into_iter()
            .filter(|i| !put_off.contains(&i.pending.id))
            .collect()
    })
    .unwrap_or_default()
}

/// The characters [`listed`] needs to show its first entry and each of its sections.
fn smallest(
    view: Option<&screen::View>,
    put_off: &std::collections::HashSet<i64>,
    marks: &BTreeMap<i64, String>,
    awaited: &AwaitedPart,
) -> usize {
    let ranked = order::ranked(&left_of(view, put_off));
    let Some(first) = ranked.first() else {
        return awaited.minimum();
    };
    let total = ranked.len();
    let head = Text::MorningHeadUnordered { total };
    let one = std::slice::from_ref(first);
    let entry = list_text(one, head, &BTreeMap::new(), marks, LIMIT);
    let more = Text::PendingMore { n: total }.render();
    let sections = match awaited.is_empty() {
        true => 0,
        false => AWAITED_RESERVE.max(awaited.minimum() + 1),
    };
    // The two headings differ by a few characters.
    entry.chars().count() + more.chars().count() + 1 + sections + HEADS_DIFFER
}

/// More than the characters by which one heading of the list is longer than the other.
const HEADS_DIFFER: usize = 60;

/// The morning list beside the day's events, in at most `limit` characters.
fn listed(
    view: Option<&screen::View>,
    put_off: &std::collections::HashSet<i64>,
    marks: &BTreeMap<i64, String>,
    awaited: &AwaitedPart,
    now: Timestamp,
    limit: usize,
) -> Option<(String, Vec<i64>, Layout)> {
    let items = left_of(view, put_off);
    if items.is_empty() {
        if awaited.is_empty() {
            return None;
        }
        let layout = Layout::list(&[], marks, awaited, now);
        return Some((awaited.sections(limit), Vec::new(), layout));
    }
    let ranked = order::ranked(&items);
    let layout = Layout::list(&ranked, marks, awaited, now);
    let ordered = ranked
        .iter()
        .any(|i| i.affects.is_some() || i.alone.is_some());
    let total = ranked.len();
    let head = if ordered {
        Text::MorningHead { total }
    } else {
        Text::MorningHeadUnordered { total }
    };
    let ids = ranked.iter().map(|i| i.pending.id).collect();
    if awaited.is_empty() {
        return Some((
            list_text(&ranked, head, &BTreeMap::new(), marks, limit),
            ids,
            layout,
        ));
    }
    let text = list_text(
        &ranked,
        head,
        &BTreeMap::new(),
        marks,
        // The mail sections' smallest form, and the break before them, always fit (kureha#150).
        limit.saturating_sub(AWAITED_RESERVE.max(awaited.minimum() + 1)),
    );
    let foot = format!("\n{}", Text::PendingFooter.render());
    let body = text.strip_suffix(&foot).unwrap_or(&text);
    let budget = limit.saturating_sub(text.chars().count() + 1);
    let section = awaited.sections(budget);
    Some((format!("{body}\n{section}{foot}"), ids, layout))
}

/// `head`, one line per ranked entry (with its "why now" and its stalled mark when given) and
/// the footer, cut with a "more" line before it passes [`LIMIT`] characters.
fn list_text(
    ranked: &[order::Item],
    head: Text,
    why: &BTreeMap<i64, String>,
    marks: &BTreeMap<i64, String>,
    limit: usize,
) -> String {
    let total = ranked.len();
    let head = format!("{}\n", head.render());
    let foot = format!("\n{}", Text::PendingFooter.render());
    let mut text = head;
    for (n, item) in ranked.iter().enumerate() {
        let mut line = pending_line(n + 1, item);
        if let Some(why) = why.get(&item.pending.id) {
            line = with_why(line, why);
        }
        if let Some(mark) = marks.get(&item.pending.id) {
            line.push('\n');
            line.push_str(mark);
        }
        line.push('\n');
        let more = format!("{}\n", Text::PendingMore { n: total - n }.render());
        let used = text.chars().count() + foot.chars().count();
        if used + line.chars().count() + more.chars().count() > limit {
            text.push_str(&more);
            break;
        }
        text.push_str(&line);
    }
    text.push_str(&foot);
    text
}

/// Reads the screen and marks a good read in the record. A mark the record refused is tried again
/// at each later read, a failed one too: that good read may have been the only one.
fn read_and_mark(
    source: &impl Source,
    events: Option<&store::EventLog>,
    health: &Mutex<Health>,
) -> Result<(screen::View, String), Error> {
    let view = source
        .read()
        .and_then(|text| Ok((screen::read(&text)?, text)));
    if view.is_ok() {
        health.lock().unwrap().set_unmarked(true);
    }
    let unmarked = health.lock().unwrap().unmarked();
    if let Some(events) = events.filter(|_| unmarked) {
        match events.with_conn(mark_read) {
            Ok(()) => health.lock().unwrap().set_unmarked(false),
            Err(e) => eprintln!("kureha: could not write that makiba was read: {e}"),
        }
    }
    view
}

impl<D: Discord, M: Model> Bot<D, M> {
    /// Sets, before the loops start, whether makiba is connected in this run (kureha#360,
    /// `crate::makiba`). While it is not, nothing reads it and nothing is told about it.
    pub fn set_makiba_connected(&self, connected: bool) {
        self.inner.health.lock().unwrap().set_makiba(connected);
    }

    /// Whether makiba is connected in this run. The page asks it too, whose file may not hold that
    /// word (`tests/sender.rs`: it only listens).
    pub(crate) fn has_makiba(&self) -> bool {
        self.inner.health.lock().unwrap().makiba()
    }

    /// Reads makiba's screen. A good read is marked in the record in the same step, which a stop of
    /// this run's loops does not cut in two, whatever becomes of the DM after it (kureha#360). What it
    /// says of the person's requests moves their cards in that step too (kureha#381).
    pub(super) async fn read_screen<S: Source>(
        &self,
        source: &Arc<S>,
    ) -> Result<screen::View, Error> {
        let (src, inner) = (source.clone(), self.inner.clone());
        let number = inner.requests.news.number();
        tokio::task::spawn_blocking(move || {
            let events = inner.events.as_deref();
            let (view, text) = read_and_mark(&*src, events, &inner.health)?;
            if let Some((events, listed)) = events.zip(requests::read(&text)) {
                let limit = inner.health.lock().unwrap().limit();
                let now = inner.now();
                let taken = request_news::take(events, &inner.requests, number, listed, limit, now);
                if let Err(e) = taken {
                    inner
                        .log
                        .line(&format!("what became of the requests was not kept: {e}"));
                }
            }
            Ok(view)
        })
        .await
        .map_err(|e| Error::Command(e.to_string()))?
    }

    /// Reads the source once, records the observations, and when any is new queues one DM to the
    /// person with the ordered list. Returns how many observations were new. Nothing is read or
    /// recorded while the gate is closed, or with makiba not connected. When a stop came between its
    /// beginning and the end of the write, also with a resume since, nothing is recorded or queued: the
    /// next read announces the entries (kureha#483, kureha#487). A stop after the write drops the rows.
    pub async fn announce_pending<S: Source>(
        &self,
        source: &Arc<S>,
        conn: &mut Connection,
    ) -> Result<usize, Error> {
        let Some(began) = self.inner.timer_began() else {
            return Ok(0);
        };
        if !self.has_makiba() {
            return Ok(0);
        }
        let read = self.read_screen(source).await;
        // What `kureha week` counts as the time the source was unreadable: a durable event on
        // each change, beside (not instead of) the in-memory health marks below, which decide
        // when the person is told.
        if let Some(events) = self.inner.events.clone() {
            let readable = read.is_ok();
            let _ = tokio::task::spawn_blocking(move || events.source_read(readable)).await;
        }
        let view = match read {
            Ok(view) => view,
            Err(e) => {
                self.source_failed(source.name(), &e).await;
                return Err(e);
            }
        };
        self.saw(&view);
        self.source_read(source.name(), view.entries.len()).await;
        // The DM is opened before anything is recorded: when it cannot be opened nothing is
        // recorded, so the next read still sees the entries as new.
        let Some(channel) = self.dm_channel().await else {
            return Ok(0);
        };
        // A stop may have come while the read was running: record nothing then.
        if !self.inner.children.unstopped_since(began) {
            return Ok(0);
        }
        // The "why now" is asked before anything is written: the model call cannot sit inside
        // the transaction that records the observations and queues their notice.
        let why = if store::would_record(conn, &view.entries, Timestamp::now())? > 0 {
            self.why_now(source, &view, began).await
        } else {
            BTreeMap::new()
        };
        if !self.inner.children.unstopped_since(began) {
            return Ok(0);
        }
        // The observations and their notice are written in one transaction. Only a bot with an
        // event log writes the notice's row: that log is what marks it `sent` or `dropped`.
        let durable = self.inner.events.is_some();
        let at = Timestamp::now();
        let offers = self.offers(&view);
        let explains = self.explains(&view);
        let held = view.explains.iter();
        let held: Vec<(i64, Timestamp)> = held
            .filter_map(|(id, e)| Some((*id, e.explained.as_ref()?.0)))
            .collect();
        // The layouts of the notices queued below: that of the new entries, then one for each
        // explanation.
        let (mut laying, mut layings) = (Laying::Plain, Vec::new());
        let done = store::record_and_queue_explained(
            conn,
            &view.entries,
            at,
            self.inner.now(),
            durable,
            |new| format!("{new} new observation(s), to channel {channel}"),
            |new| {
                let ranked = order::ranked(&order::items(&view));
                let mut layout = Layout::pending(&ranked, new, &why);
                let cards = layout.offer_all(&offers, &explains);
                let stored = layout.stored();
                laying = Laying::Laid(Box::new(layout));
                store::NoticeBody {
                    text: message_with(&view, new.len(), &why).text,
                    layout: stored,
                    cards,
                }
            },
            &held,
            |entry| {
                let items = order::items(&view);
                let item = items.iter().find(|i| entry.is(&i.pending))?;
                let (_, text) = view.explains.get(&entry.id)?.explained.as_ref()?;
                let why = why.get(&entry.id).map(String::as_str);
                let mut layout = Layout::explained(item, text, why)?;
                let cards = layout.offer_all(&offers, &explains);
                let body = store::NoticeBody {
                    text: layout.stand_in(Vec::new()).text,
                    layout: layout.stored(),
                    cards,
                };
                layings.push(Laying::Laid(Box::new(layout)));
                Some(body)
            },
            || self.inner.children.unstopped_since(began),
        )?;
        let Some(done) = done else {
            return Ok(0);
        };
        if done.back {
            // The promises wait again: one can be due sooner than that loop would look.
            self.inner.promise_wake.notify_one();
        }
        let queued = done.announced.map(|q| (q, laying)).into_iter();
        for (q, laying) in queued.chain(done.explained.into_iter().zip(layings)) {
            // A notice with a row names its new observations: it carries the put-off buttons.
            let plain = match q.id {
                Some(id) => later::with_buttons(q.body, id),
                None => Outgoing::composed(q.body),
            };
            let msg = Dm { plain, laying };
            // A stop since the write refuses it; its row is then dropped.
            self.enqueue_or_drop_of(
                Hold::Work(Some(began)),
                channel,
                msg,
                Notice {
                    kind: NoticeKind::PendingList,
                    id: q.id,
                    reference: q.reference,
                },
            )
            .await;
        }
        // A read that recorded `gone` may have left a sent DM with nothing for its buttons.
        self.take_off_gone_buttons().await;
        self.redraw_cards().await;
        Ok(done.new)
    }

    /// Keeps `view` as the last screen read; every read of makiba that succeeds comes here, so
    /// that a returned entry is not shown in words a later read no longer holds.
    pub(super) fn saw(&self, view: &screen::View) {
        *self.inner.last_view.lock().unwrap() = Some(view.clone());
    }

    /// Edits a sent DM whose entries are all gone, in the form Discord took it: a laid-out one
    /// cannot become plain again, and a plain one stays plain. One without a layout keeps its
    /// text. Returns the words it has now, when they changed.
    async fn edit_gone(&self, d: &store::GoneButtons) -> Result<Option<String>, String> {
        let discord = &self.inner.discord;
        let (channel, id) = (d.channel, d.message_id);
        let same = Outgoing::composed(d.body.clone());
        let Some(laid) = d.laid else {
            return discord.edit(channel, id, same).await.map(|()| None);
        };
        let at = later::local(self.inner.now(), &self.inner.zone());
        let gone = d.layout.as_deref().and_then(Layout::read);
        let gone = gone.map(|l| {
            let mut l = l.gone(at);
            l.aged(self.inner.now());
            l
        });
        if !laid {
            let msg = gone.map_or_else(layout::gone_words, |l| l.stand_in(Vec::new()));
            let shown = layout::readable_text(&msg.text);
            return discord.edit(channel, id, msg).await.map(|()| Some(shown));
        }
        if let Some(gone) = &gone {
            let msg = gone.laid(same.clone());
            let shown = layout::readable(&msg.components);
            match discord.edit_laid(channel, id, msg).await {
                Ok(()) => return Ok(Some(shown)),
                Err(LaidError::Failed(e)) => return Err(e),
                Err(LaidError::Refused(e)) => {
                    let line = format!("the layout of an edit was refused: {e}");
                    self.inner.log.line(&line);
                    if let Some(events) = self.inner.events.clone() {
                        let reference = format!("notice@{}", d.notice_id);
                        let _ = tokio::task::spawn_blocking(move || {
                            events.record(store::kind::LAYOUT_REFUSED, &reference, "")
                        })
                        .await;
                    }
                }
            }
        }
        // Whatever is wrong with its layout, the buttons go.
        let msg = match &gone {
            Some(gone) => layout::least(Some(gone), true, same),
            None => layout::smallest_gone(same),
        };
        let shown = layout::readable(&msg.components);
        let edited = discord.edit_laid(channel, id, msg).await;
        edited.map(|()| Some(shown)).map_err(|e| e.to_string())
    }

    /// Edits each sent DM whose entries are all gone so that it has no buttons
    /// ([`Bot::edit_gone`]), and writes that down so that it is done once, also across a
    /// restart. An edit Discord refused stays unwritten, so the next read tries again. A bot
    /// without an event log keeps no message ids and has none to edit.
    async fn take_off_gone_buttons(&self) {
        let Some(events) = self.inner.events.clone() else {
            return;
        };
        let ev = events.clone();
        let due = match tokio::task::spawn_blocking(move || ev.gone_buttons()).await {
            Ok(Ok(due)) => due,
            Ok(Err(e)) => {
                self.inner
                    .log
                    .line(&format!("could not read the buttons to take off: {e}"));
                return;
            }
            Err(e) => {
                self.inner
                    .log
                    .line(&format!("could not read the buttons to take off: {e}"));
                return;
            }
        };
        let due = self.draw_gone(due).await;
        for d in due {
            // An edit takes time, and the next one may name a mail forgotten meanwhile: its
            // buttons stay then, as those of any emptied notice do.
            match events.with_conn(|c| store::notice_has_text(c, d.notice_id)) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    let line = format!("could not read notice {} to edit it: {e}", d.notice_id);
                    self.inner.log.line(&line);
                    continue;
                }
            }
            let shown = match self.edit_gone(&d).await {
                Ok(shown) => shown,
                Err(e) => {
                    self.inner
                        .log
                        .line(&format!("could not take the buttons off: {e}"));
                    continue;
                }
            };
            let ev = events.clone();
            let id = d.notice_id;
            let written =
                tokio::task::spawn_blocking(move || ev.buttons_taken_off(id, shown.as_deref()))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r.map_err(|e| e.to_string()));
            if let Err(e) = written {
                self.inner
                    .log
                    .line(&format!("could not write the buttons taken off: {e}"));
            }
        }
    }

    /// Hands the notices left `queued` by an earlier run to the sender, oldest first. `None`
    /// when it could not be done now (the gate is closed, or the DM cannot be opened); a bot
    /// without an event log writes no notice row and has none to send (`Some(0)`).
    ///
    /// A row is `queued` until Discord has accepted its send and the mark is written, so one
    /// whose send result is not known is sent again here: the person may get that DM twice,
    /// which is accepted (the rule that a send is never repeated is for sends to others).
    pub async fn resend_queued(&self, conn: &mut Connection) -> Result<Option<usize>, Error> {
        if self.inner.events.is_none() {
            return Ok(Some(0));
        }
        if !self.inner.children.is_open() {
            return Ok(None);
        }
        let queued = store::queued_notices(conn)?;
        if queued.is_empty() {
            return Ok(Some(0));
        }
        let Some(channel) = self.dm_channel().await else {
            return Ok(None);
        };
        let mut n = 0;
        for q in queued {
            let notice = Notice {
                // A refusal of a draft is replayed here too: it is `queued` and no loop owns it.
                kind: NoticeKind::PendingList,
                id: Some(q.id),
                reference: store::queued_ref(conn, q.id, q.created_at)?,
            };
            // Its buttons come back with it: put-off, or "no reply needed" on a draft's refusal.
            let entries = store::notice_entries(conn, q.id)?;
            let msg = if entries > 0 {
                let plain = later::with_buttons(q.body, q.id);
                match store::notice_layout(conn, q.id)? {
                    None => plain.into(),
                    Some(stored) => match Layout::read(&stored) {
                        // Whether its answer buttons go with it is asked at the send.
                        Some(layout) => Dm {
                            plain,
                            laying: Laying::Laid(Box::new(layout)),
                        },
                        None => layout::unreadable(entries, plain.buttons),
                    },
                }
            } else if let Some(msg) = super::draft::replayed(conn, q.id, &q.body)? {
                msg
            } else {
                Outgoing::composed(q.body).into()
            };
            if !self.enqueue_or_drop(channel, msg, notice).await {
                break;
            }
            n += 1;
        }
        Ok(Some(n))
    }

    /// A read of `source` failed: once it has failed since its last good read for longer than the
    /// limit, the person gets one DM with the error. No DM per failed read.
    pub(super) async fn source_failed(&self, source: &str, error: &Error) {
        let (due, limit) = {
            let mut health = self.inner.health.lock().unwrap();
            (
                health.failed(source, tokio::time::Instant::now()),
                health.limit(),
            )
        };
        if !due || !self.inner.children.is_open() {
            return;
        }
        let Some(channel) = self.dm_channel().await else {
            return;
        };
        let minutes = limit.as_secs().div_ceil(60);
        let error = excerpt(&error.to_string());
        // A mail folder's warning names its setting and the folder (the error text does), not
        // makiba.
        let text = if source == super::mail::SOURCE || super::mail::folder_of(source).is_some() {
            Text::MailUnreadable { minutes, error }
        } else {
            Text::SourceUnreadable { minutes, error }
        };
        let dm = HealthDm {
            source: source.to_string(),
            warning: true,
        };
        // Queued only: the sender marks the source once Discord takes it (`health.rs`).
        self.inner
            .outbox
            .enqueue_health(channel, said::fixed(text), dm);
    }

    /// `source` was read: when the person was told it is unreadable, one DM says how many entries
    /// are pending now.
    pub(super) async fn source_read(&self, source: &str, pending: usize) {
        let back = self
            .inner
            .health
            .lock()
            .unwrap()
            .good(source, tokio::time::Instant::now());
        if !back || !self.inner.children.is_open() {
            return;
        }
        let Some(channel) = self.dm_channel().await else {
            return;
        };
        let text = if source == super::mail::SOURCE {
            Text::MailRecovered
        } else if let Some(folder) = super::mail::folder_of(source) {
            Text::MailFolderRecovered {
                folder: folder.to_string(),
            }
        } else {
            Text::SourceRecovered { pending }
        };
        let dm = HealthDm {
            source: source.to_string(),
            warning: false,
        };
        self.inner
            .outbox
            .enqueue_health(channel, said::fixed(text), dm);
    }

    /// Marks what a fetching program's file says of `of` (kureha#361): its last good fetch, or why it
    /// gives none. True when a DM of it is due: [`Bot::tell_fetch`].
    pub(super) fn mark_fetch(&self, of: Fetches, found: Result<Timestamp, Unknown>) -> bool {
        let mut health = self.inner.health.lock().unwrap();
        let now = tokio::time::Instant::now();
        match found {
            Ok(_) => health.good(of.connector(), now),
            Err(why) => health.failed_for(of.connector(), why, now),
        }
    }

    /// Tells what [`Bot::mark_fetch`] marked: as [`Bot::source_failed`], with a DM that says the reason in
    /// words of its own, or that the file gives a good fetch again. What another read has found untrue
    /// meanwhile is dropped by the sender.
    pub(super) async fn tell_fetch(&self, of: Fetches, found: Result<Timestamp, Unknown>) {
        if !self.inner.children.is_open() {
            return;
        }
        let Some(channel) = self.dm_channel().await else {
            return;
        };
        let dm = HealthDm {
            source: of.connector().to_string(),
            warning: found.is_err(),
        };
        let outbox = &self.inner.outbox;
        match found {
            Ok(last_good) => {
                let msg = said::fetch_known(of, last_good, &self.inner.zone());
                outbox.enqueue_health(channel, msg, dm);
            }
            Err(why) => {
                let limit = self.inner.health.lock().unwrap().limit();
                let msg = said::fetch_unknown(of, why, limit.as_secs().div_ceil(60));
                outbox.enqueue_health_for(channel, msg, dm, Some(why));
            }
        }
    }

    /// The person's DM channel, opened once; `None`, logged, when it cannot be opened.
    pub(super) async fn dm_channel(&self) -> Option<u64> {
        let known = *self.inner.dm.lock().unwrap();
        if known.is_some() {
            return known;
        }
        match self.inner.discord.open_dm(self.inner.config.person).await {
            Ok(c) => {
                *self.inner.dm.lock().unwrap() = Some(c);
                Some(c)
            }
            Err(e) => {
                self.inner.log.line(&format!("could not open the DM: {e}"));
                None
            }
        }
    }

    /// Queues a DM kureha sends once, such as a page's link: now, or, when the DM cannot be
    /// opened, when it can (`Outbox::enqueue_made`, which `made` is for). False when the gate
    /// is closed, or a stop came since the call began. A link passes the `turn` it took before
    /// (`Outbox::supersede`), and is dropped when a newer one of its page came since.
    pub(super) async fn send_once(
        &self,
        turn: Option<super::outbox::Turn>,
        made: impl Into<super::outbox::Made>,
    ) -> bool {
        self.send_once_of(Hold::Gate, turn, made).await
    }

    /// [`Bot::send_once`] for a DM that `hold` may refuse too.
    pub(super) async fn send_once_of(
        &self,
        hold: Hold,
        turn: Option<super::outbox::Turn>,
        made: impl Into<super::outbox::Made>,
    ) -> bool {
        let made = made.into();
        let cancels = self.inner.outbox.cancels();
        let channel = self.dm_channel().await;
        let person = self.inner.config.person;
        self.inner.outbox.enqueue_made_of(
            hold,
            cancels,
            channel.is_none(),
            turn,
            person,
            None,
            made,
        )
    }

    /// Hands a queued notice to the outbox. One the closed gate refuses was cancelled by a stop
    /// that came after its row was written: its row is marked `dropped` at once, never left
    /// `queued` for a restart or a resume to send (kureha#166). Returns whether it was queued.
    pub(super) async fn enqueue_or_drop(
        &self,
        channel: u64,
        msg: impl Into<Dm>,
        notice: Notice,
    ) -> bool {
        self.enqueue_or_drop_of(Hold::Gate, channel, msg, notice)
            .await
    }

    /// [`Bot::enqueue_or_drop`] for a notice that `hold` may refuse.
    async fn enqueue_or_drop_of(
        &self,
        hold: Hold,
        channel: u64,
        msg: impl Into<Dm>,
        notice: Notice,
    ) -> bool {
        let (id, reference) = (notice.id, notice.reference.clone());
        let outbox = &self.inner.outbox;
        if outbox.enqueue_notice_of(hold, channel, msg, notice) {
            return true;
        }
        if let (Some(id), Some(events)) = (id, self.inner.events.clone()) {
            let dropped =
                tokio::task::spawn_blocking(move || events.notices_dropped(&[(id, reference)]))
                    .await;
            if !matches!(dropped, Ok(Ok(()))) {
                self.inner
                    .log
                    .line("could not mark a notice the closed gate refused dropped");
            }
        }
        false
    }

    /// The model's checked "why now" per entry, from one model call. Empty when the call fails,
    /// the gate is closed, the limit passes, the answer does not read through the schema, or the
    /// source cannot be read again to see which entries are still current.
    async fn why_now<S: Source>(
        &self,
        source: &Arc<S>,
        view: &screen::View,
        began: Began,
    ) -> BTreeMap<i64, String> {
        let Some(handed) = why::handed(view) else {
            return BTreeMap::new();
        };
        // The deadline ends the model's child too, not only this wait.
        let prompt = handed.prompt.clone();
        let ask = self
            .inner
            .ask_model("why_now", Some(began), prompt, Some(why::LIMIT));
        let answer = match ask.await {
            Ok(answer) => answer,
            Err(ModelError::Failed(reason)) => {
                self.inner
                    .log
                    .line(&format!("why now: model failed: {reason}"));
                return BTreeMap::new();
            }
            // Past the day's cap, or with no model, the "why now" is left out without a word to the
            // person.
            Err(
                ModelError::GateClosed
                | ModelError::Stopped
                | ModelError::CapReached(_)
                | ModelError::NoModel,
            ) => {
                return BTreeMap::new();
            }
            Err(ModelError::TimedOut) => {
                self.inner.log.line("why now: the model passed its limit");
                return BTreeMap::new();
            }
        };
        // Which entries are current is read again now: the model took time.
        let src = source.clone();
        // The read is bounded too: a stalled one must not hold the DM back.
        let read = tokio::time::timeout(
            why::REREAD_LIMIT,
            tokio::task::spawn_blocking(move || src.read()),
        )
        .await;
        let current: Option<BTreeSet<i64>> = read
            .ok()
            .and_then(Result::ok)
            .and_then(Result::ok)
            .and_then(|text| screen::read(&text).ok())
            .map(|v| {
                self.saw(&v);
                handed.current(&v)
            });
        match current {
            Some(current) => why::shown(&answer, &handed.ids, &current),
            None => BTreeMap::new(),
        }
    }

    /// Announces new pending entries every `every`, until the task is dropped. First, once, the
    /// notices an earlier run left `queued` are handed to the sender; nothing new is announced
    /// before that, so no notice is queued twice in one run.
    pub async fn announce_loop<S: Source>(
        &self,
        source: Arc<S>,
        mut conn: Connection,
        every: std::time::Duration,
    ) {
        let mut replayed = false;
        loop {
            if !replayed {
                match self.resend_queued(&mut conn).await {
                    Ok(Some(_)) => replayed = true,
                    Ok(None) => {}
                    Err(e) => self
                        .inner
                        .log
                        .line(&format!("queued notices could not be read: {e}")),
                }
            }
            if replayed && let Err(e) = self.announce_pending(&source, &mut conn).await {
                self.inner.log.line(&format!("pending read failed: {e}"));
            }
            tokio::time::sleep(every).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_error_is_cut_to_fit_one_dm_on_a_character_boundary() {
        let cut = excerpt(&"失".repeat(5000));
        assert_eq!(cut.chars().count(), ERROR_LIMIT + 1);
        assert!(cut.ends_with('…'));
        assert_eq!(excerpt("short"), "short");
    }

    /// Gives its texts one after the other, then fails.
    struct Texts(Mutex<Vec<&'static str>>);
    impl Source for Texts {
        fn read(&self) -> Result<String, Error> {
            let text = self.0.lock().unwrap().pop();
            text.map(str::to_string)
                .ok_or_else(|| Error::Command("gone".to_string()))
        }
    }

    /// kureha#360: the only good read, whose mark the record refused, is marked at the next try,
    /// though makiba is gone by then.
    #[test]
    fn a_mark_the_record_refused_is_written_at_the_next_read() {
        let name = format!("kureha-mark-{}.db", std::process::id());
        let path = std::env::temp_dir().join(name);
        let _ = std::fs::remove_file(&path);
        let events = store::EventLog::open(&path).unwrap();
        let other = Connection::open(&path).unwrap();
        let was_read = || events.with_conn(crate::makiba::was_read).unwrap();
        let source = Texts(Mutex::new(vec![r#"{"interface": 3, "model": {}}"#]));
        let health = Mutex::new(Health::new());
        other
            .execute_batch(
                "CREATE TRIGGER refuse BEFORE INSERT ON connector_read
                 BEGIN SELECT RAISE(ABORT, 'refused'); END",
            )
            .unwrap();
        assert!(read_and_mark(&source, Some(&events), &health).is_ok());
        assert!(!was_read());
        other.execute_batch("DROP TRIGGER refuse").unwrap();
        assert!(read_and_mark(&source, Some(&events), &health).is_err());
        assert!(was_read());
        // One that never read well leaves no mark.
        events
            .with_conn(|c| c.execute("DELETE FROM connector_read", []))
            .unwrap();
        let health = Mutex::new(Health::new());
        assert!(read_and_mark(&source, Some(&events), &health).is_err());
        assert!(!was_read());
        drop((events, other));
        let _ = std::fs::remove_file(&path);
    }
}
