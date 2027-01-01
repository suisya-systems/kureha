//! The layouts of the two reminders (kureha#273): the morning list, and the return of a put-off
//! entry. Both are a [`Layout`] with an [`Own`] part, so that a replay, a refused layout and the
//! edit once the entries are gone go the way of the DM of new entries.
//!
//! The morning list has a frame for the day's events (kureha#444), one for the reminders that are told
//! and not done (kureha#375), one for the pending entries and one for the mail sections. The
//! smallest form of every section (its heading, its first row and its "more" line) is set aside
//! before anything longer is laid out.

use super::*;
use crate::bot::awaited::Awaited;
use crate::bot::calendar::{Listed, Today};
use crate::bot::needs_reply::{Open, UNREAD_SHOWN, Unread};
use crate::bot::notify::AwaitedPart;
use crate::bot::remind;
use crate::bot::stalled;
use crate::screen::{Pending, Words};
use crate::store::Observation;
use jiff::Timestamp;
use jiff::tz::TimeZone;

const MAIL: u32 = 0x1A_BC9C;
const EVENTS: u32 = 0xEB_459E;
/// The most rows of a section that are kept.
pub(in crate::bot) const ROWS: usize = 20;
/// The events that get their room before the pending entries get more than one: a cut entry can be read
/// elsewhere, a cut event nowhere here.
pub(in crate::bot) const EVENTS_FIRST: usize = 5;
/// The most a subject or a sender takes, escaped, in UTF-16 units.
const MAIL_NAME: usize = 60;

/// What a layout is about, when it is not the DM of new entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Own {
    List(List),
    Returned(Returned),
    /// One entry, with the explanation of it that the person asked for (kureha#276).
    Explained,
}

/// Which entry a returned frame shows, beside its one card, which holds the id and the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Returned {
    /// makiba's version of the entry, as recorded; the words shown are of this version alone.
    version: String,
    /// Only a frame with [`Stated::Yes`] shows makiba's own words.
    stated: Stated,
}

/// Whether makiba's words of a returned entry were at hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Stated {
    Yes,
    /// makiba's screen, as last read, does not hold the entry as it was recorded.
    No,
    /// makiba's screen was not read since the bot started.
    NotRead,
    /// Two of makiba's lists hold an entry of this id, and a put-off names the id alone, so
    /// nothing tells which of them was put off.
    Shared,
}

/// What a morning list shows beside its entries, which are the layout's cards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct List {
    /// Its heading, with the day it is of.
    title: String,
    /// Why an entry is stalled, by its rank. kureha's own words.
    stalled: BTreeMap<usize, String>,
    /// The sections beside makiba's that hold anything, in their order.
    sections: Vec<Section>,
    /// In place of the events, that those of the day are not known (kureha#444).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unknown: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Kind {
    Events,
    /// The person's reminders.
    Reminders,
    Replies,
    Unread,
    Unjudged,
    Awaited,
}

/// The frame a section is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Events,
    Reminders,
    Mail,
}

impl Kind {
    fn place(self) -> Place {
        match self {
            Kind::Events => Place::Events,
            Kind::Reminders => Place::Reminders,
            Kind::Replies | Kind::Unread | Kind::Unjudged | Kind::Awaited => Place::Mail,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Section {
    kind: Kind,
    total: usize,
    /// After how many days a thread is awaited.
    days: i64,
    rows: Vec<Row>,
    /// Of events from an old file: as of when they are, in kureha's own words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    as_of: Option<String>,
}

/// One mail, one reminder or one event. The subject and the sender, or the title and the place, are
/// words from outside.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Row {
    /// The words of a reminder.
    name: Part,
    who: Part,
    /// The day it came, or was sent.
    at: String,
    /// Of a reminder: when it was told or is told again, in kureha's own words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    told: Option<String>,
    /// How many days its answer is awaited, for a mail of the person's.
    awaited: Option<i64>,
    /// Of an event: when it is, in kureha's own words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    when: Option<String>,
}

impl Row {
    fn of(thread: &str, subject: Option<&str>, who: Option<&str>, at: String) -> Row {
        let part = |s: Option<&str>| Part::of(s.map(clean_heading).as_deref(), MAIL_NAME);
        let name = part(subject);
        Row {
            name: if name.is_empty() {
                part(Some(thread))
            } else {
                name
            },
            who: part(who),
            at,
            told: None,
            awaited: None,
            when: None,
        }
    }

    /// An event: its times and title, and its place under them.
    fn event(&self, when: &str) -> Md {
        let title = if self.name.is_empty() {
            Md::word("laid_event_unnamed").0
        } else {
            fitted(&self.name, "", MAIL_NAME).text.0
        };
        let mut out = vec![Md(format!("- {when} **{title}**"))];
        if !self.who.is_empty() {
            out.push(Md(fitted(&self.who, "", MAIL_NAME).text.0).after("-# "));
        }
        Md::lines(out)
    }

    fn md(&self) -> Md {
        if let Some(when) = &self.when {
            return self.event(when);
        }
        let name = if self.name.is_empty() {
            Md::word("laid_mail_unnamed").0
        } else {
            fitted(&self.name, "", MAIL_NAME).text.0
        };
        let at = ("at", Hole::Md(Md(self.at.clone())));
        let when = match self.awaited {
            _ if self.told.is_some() => self.told.clone().map(Md),
            // The record may hold no date for a mail that came.
            None if self.at.is_empty() => None,
            None => Some(Md::fixed("laid_mail_received", vec![at])),
            Some(days) => {
                let days = Hole::Md(Md(days.to_string()));
                Some(Md::fixed("laid_mail_sent", vec![at, ("days", days)]))
            }
        };
        let who = (!self.who.is_empty()).then(|| fitted(&self.who, "", MAIL_NAME).text.0);
        let under: Vec<String> = who.into_iter().chain(when.map(|md| md.0)).collect();
        let mut out = vec![Md(format!("- **{name}**"))];
        if !under.is_empty() {
            out.push(Md(under.join(" ・ ")).after("-# "));
        }
        Md::lines(out)
    }
}

impl Section {
    fn new(kind: Kind, total: usize, days: i64, rows: Vec<Row>) -> Option<Section> {
        (total > 0).then_some(Section {
            kind,
            total,
            days,
            rows,
            as_of: None,
        })
    }

    fn events(today: &Today) -> Option<Section> {
        let row = |e: &Listed| Row {
            when: Some(e.when.clone()),
            ..Row::of("", Some(&e.title), Some(&e.place), String::new())
        };
        let rows = today.events.iter().take(ROWS).map(row).collect();
        let section = Section::new(Kind::Events, today.events.len(), 0, rows)?;
        let old = today.old.clone().map(|at| {
            let at = Hole::Md(Md(at));
            Md::fixed("laid_events_as_of", vec![("at", at)]).0
        });
        let partial = (!today.whole).then(|| Md::word("laid_events_partial").0);
        let as_of: String = old.into_iter().chain(partial).collect();
        let as_of = Some(as_of).filter(|s| !s.is_empty());
        Some(Section { as_of, ..section })
    }

    fn all(mail: &AwaitedPart) -> Vec<Section> {
        let day = |t: Timestamp| day_of(t, mail.zone);
        let reply = |o: &Open| {
            let at = o.date.map(day).unwrap_or_default();
            Row::of(&o.thread, o.subject.as_deref(), o.from.as_deref(), at)
        };
        let unread = |u: &Unread| {
            let from = Some(u.from.as_str());
            Row::of(&u.thread, u.subject.as_deref(), from, day(u.date))
        };
        let awaited = |a: &Awaited| Row {
            awaited: Some(a.days),
            ..Row::of(
                &a.thread,
                a.subject.as_deref(),
                a.other.as_deref(),
                day(a.last),
            )
        };
        let open = |o: &remind::Open| Row {
            told: Some(o.when.clone()),
            ..Row::of("", Some(&o.body), None, String::new())
        };
        let reminders = mail.reminders.iter().take(ROWS).map(open).collect();
        let replies = mail.replies.iter().take(ROWS).map(reply).collect();
        let unreads = mail.unread.iter().take(UNREAD_SHOWN).map(unread).collect();
        let waits = mail.list.iter().take(ROWS).map(awaited).collect();
        [
            Section::new(Kind::Reminders, mail.reminders.len(), 0, reminders),
            Section::new(Kind::Replies, mail.replies.len(), 0, replies),
            Section::new(Kind::Unread, mail.unread.len(), 0, unreads),
            Section::new(Kind::Unjudged, mail.unjudged, 0, Vec::new()),
            Section::new(Kind::Awaited, mail.list.len(), mail.days, waits),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// Its heading, the words under it, and its name and count in the list's first lines.
    fn names(&self) -> (&'static str, Option<&'static str>, &'static str) {
        match self.kind {
            Kind::Events => ("laid_events", None, "laid_count_events"),
            Kind::Reminders => ("laid_open", Some("laid_open_about"), "laid_count_open"),
            Kind::Replies => ("laid_mail_replies", None, "laid_count_replies"),
            Kind::Unread => (
                "laid_mail_unread",
                Some("laid_mail_unread_about"),
                "laid_count_unread",
            ),
            Kind::Unjudged => (
                "laid_mail_unjudged",
                Some("laid_mail_unjudged_about"),
                "laid_count_unjudged",
            ),
            Kind::Awaited => (
                "laid_mail_awaited",
                Some("laid_mail_awaited_about"),
                "laid_count_awaited",
            ),
        }
    }

    fn count(&self) -> Md {
        Md::fixed(self.names().2, vec![("n", Hole::N(self.total))])
    }

    /// The section with `rows`, the first of its rows as drawn.
    fn md(&self, rows: &[Md]) -> Md {
        let (head, about, _) = self.names();
        let mut out = vec![Md::fixed(head, vec![("n", Hole::N(self.total))]).after("### ")];
        if let Some(about) = about {
            let days = Hole::Md(Md(self.days.to_string()));
            out.push(Md::fixed(about, vec![("days", days)]).after("-# "));
        }
        out.extend(self.as_of.clone().map(|as_of| Md(as_of).after("-# ")));
        out.extend(rows.iter().cloned());
        let left = self.total.saturating_sub(rows.len());
        if !self.rows.is_empty() && left > 0 {
            out.push(Md::fixed("laid_mail_more", vec![("n", Hole::N(left))]).after("-# "));
        }
        Md::lines(out)
    }
}

/// That the events of the day are not known: no fetch of it went well lately, and none of today is
/// known from before.
fn unknown(today: &Today) -> Option<String> {
    if !today.events.is_empty() {
        return None;
    }
    if let Some(at) = today.old.clone() {
        let at = Hole::Md(Md(at));
        return Some(Md::fixed("laid_events_unknown_since", vec![("at", at)]).0);
    }
    (!today.whole).then(|| Md::word("laid_events_unknown").0)
}

/// What the plain morning list says of the day's events, with at most `rows` of them.
pub(in crate::bot) fn events_text(today: &Today, rows: usize) -> Option<String> {
    let Some(section) = Section::events(today) else {
        return unknown(today);
    };
    let rows: Vec<Md> = section.rows.iter().take(rows).map(Row::md).collect();
    Some(section.md(&rows).0)
}

fn day_of(t: Timestamp, zone: &TimeZone) -> String {
    zone.to_datetime(t).strftime("%-m月%-d日").to_string()
}

/// Every part of a list, drawn once: what is shown of it is tried many times.
struct Drawn {
    entries: Vec<Md>,
    /// What yes and no lead to, for each entry that states it.
    folded: Vec<Option<Folded>>,
    /// The rows of each mail section.
    rows: Vec<Vec<Md>>,
}

/// How much of a list is shown: its entries, the folds of the first of them, and the rows of each
/// mail section.
struct Shown {
    listed: usize,
    folded: usize,
    rows: Vec<usize>,
}

impl List {
    fn drawn(&self, cards: &[Card], caps: &Caps) -> Drawn {
        let rows = |s: &Section| s.rows.iter().map(Row::md).collect();
        Drawn {
            entries: cards.iter().map(|c| self.entry(c, caps)).collect(),
            folded: cards.iter().map(Card::short_fold).collect(),
            rows: self.sections.iter().map(rows).collect(),
        }
    }

    /// The sections of the frame `place`, with the rows in `shown`.
    fn sections<'a>(
        &'a self,
        drawn: &'a Drawn,
        shown: &'a Shown,
        place: Place,
    ) -> impl Iterator<Item = Md> + 'a {
        let rows = drawn.rows.iter().zip(&shown.rows);
        let sections = self.sections.iter().zip(rows);
        sections
            .filter(move |(section, _)| section.kind.place() == place)
            .map(|(section, (rows, n))| section.md(&rows[..*n]))
    }

    /// The events of the day, or that they are not known.
    fn events<'a>(&'a self, drawn: &'a Drawn, shown: &'a Shown) -> impl Iterator<Item = Md> + 'a {
        let unknown = self.unknown.iter().cloned().map(Md);
        self.sections(drawn, shown, Place::Events).chain(unknown)
    }

    /// The most that fits, as `fits` tells: the first events beside one entry, the entries, then the
    /// folds, then the further rows.
    fn most(&self, entries: usize, folds: usize, fits: impl Fn(&Shown) -> bool) -> Shown {
        let mut shown = Shown {
            listed: entries.min(1),
            folded: 0,
            rows: self.sections.iter().map(|s| s.rows.len().min(1)).collect(),
        };
        let events = self.sections.iter().position(|s| s.kind == Kind::Events);
        if let Some(n) = events {
            shown.rows[n] = self.sections[n].rows.len().min(EVENTS_FIRST);
            while shown.rows[n] > 1 && !fits(&shown) {
                shown.rows[n] -= 1;
            }
        }
        shown.listed = entries;
        while shown.listed > 0 && !fits(&shown) {
            shown.listed -= 1;
        }
        shown.folded = folds;
        while shown.folded > 0 && !fits(&shown) {
            shown.folded -= 1;
        }
        for (n, section) in self.sections.iter().enumerate() {
            while shown.rows[n] < section.rows.len() {
                shown.rows[n] += 1;
                if !fits(&shown) {
                    shown.rows[n] -= 1;
                    break;
                }
            }
        }
        shown
    }
}

impl Layout {
    /// The morning list of the entries in `ranked`, with the stalled `marks` by makiba id, and of
    /// `mail`.
    pub(in crate::bot) fn list(
        ranked: &[Item],
        marks: &BTreeMap<i64, String>,
        mail: &AwaitedPart,
        now: Timestamp,
    ) -> Layout {
        let ids: BTreeSet<i64> = ranked.iter().map(|i| i.pending.id).collect();
        let weekday = mail.zone.to_datetime(now).weekday();
        let weekday = usize::from(weekday.to_monday_zero_offset().unsigned_abs());
        let weekday = Md::word("laid_weekdays").0.chars().nth(weekday);
        let title = Md::fixed(
            "laid_list_head",
            vec![
                ("day", Hole::Md(Md(day_of(now, mail.zone)))),
                ("weekday", Hole::Md(Md(weekday.into_iter().collect()))),
            ],
        );
        let stalled = |(n, item): (usize, &Item)| {
            let mark = marks.get(&item.pending.id)?;
            Some((n + 1, stalled::reasons(mark).to_string()))
        };
        Layout {
            form: FORM,
            state: State::Waiting,
            new: 0,
            put_off: ids.len(),
            total: ranked.len(),
            ordered: ranked
                .iter()
                .any(|i| i.affects.is_some() || i.alone.is_some()),
            cards: ranked
                .iter()
                .take(OTHERS)
                .enumerate()
                .map(|(n, item)| Card::of(n + 1, item, false, false, None))
                .collect(),
            own: Some(Own::List(List {
                title: title.0,
                stalled: ranked
                    .iter()
                    .take(OTHERS)
                    .enumerate()
                    .filter_map(stalled)
                    .collect(),
                sections: Section::all(mail),
                unknown: None,
            })),
        }
    }

    /// The same list with the day's events before all else (kureha#444).
    pub(in crate::bot) fn with_events(mut self, today: &Today) -> Layout {
        if let Some(Own::List(list)) = &mut self.own {
            list.sections.splice(0..0, Section::events(today));
            list.unknown = unknown(today);
        }
        self
    }

    /// The return of the put-off entry recorded as `o`, in makiba's words of it in `held`, the
    /// entries of the last screen read.
    pub(in crate::bot) fn returned(
        o: &Observation,
        held: Option<&[Item]>,
        now: Timestamp,
    ) -> Layout {
        let same = |p: &Pending| p.part == o.part && p.version == o.version;
        let mut of_id = held
            .unwrap_or_default()
            .iter()
            .filter(|i| i.pending.id == o.source_id);
        let (stated, item) = match (of_id.next(), of_id.next()) {
            _ if held.is_none() => (Stated::NotRead, None),
            (Some(_), Some(_)) => (Stated::Shared, None),
            (Some(one), None) if same(&one.pending) => (Stated::Yes, Some(one.clone())),
            _ => (Stated::No, None),
        };
        let item = item.unwrap_or_else(|| recorded(o, now));
        let mut card = Card::of(1, &item, true, true, None);
        // The record holds no question, so such a card never shows it whole.
        card.whole &= stated == Stated::Yes;
        // The age in `held` is that of the read; a returned entry counts from the request.
        card.asked = item.pending.asked_at.or(o.asked_at).map(|t| t.as_second());
        card.age_s = card.asked.map(|at| now.as_second() - at);
        Layout {
            form: FORM,
            state: State::Waiting,
            new: 1,
            put_off: 1,
            total: 1,
            ordered: false,
            cards: vec![card],
            own: Some(Own::Returned(Returned {
                version: o.version.clone(),
                stated,
            })),
        }
    }

    /// Takes the age of a returned entry as of `now`, the time it is about to be shown.
    pub(in crate::bot) fn aged(&mut self, now: Timestamp) {
        let returned = self.is_returned();
        for card in &mut self.cards {
            match card.asked {
                Some(at) => card.age_s = Some(now.as_second() - at),
                // Stored before the time was kept: its age is that of an old read.
                None if returned => card.age_s = None,
                None => {}
            }
        }
    }

    /// Takes out the section that says the day's calls for mail are used up, which is not why a run
    /// with no model judges none (kureha#335).
    pub(in crate::bot) fn without_unjudged(mut self) -> Layout {
        if let Some(Own::List(list)) = &mut self.own {
            list.sections.retain(|s| s.kind != Kind::Unjudged);
        }
        self
    }

    /// Whether it is the DM of new pending entries, or the explanation of one.
    pub(in crate::bot) fn is_of_new_entries(&self) -> bool {
        matches!(self.own, None | Some(Own::Explained))
    }

    pub(super) fn is_returned(&self) -> bool {
        matches!(self.own, Some(Own::Returned(_)))
    }

    pub(super) fn as_list(&self) -> Option<&List> {
        match &self.own {
            Some(Own::List(list)) => Some(list),
            _ => None,
        }
    }

    /// The DM of one entry with `text`, the explanation of it that the person asked for; `why` is
    /// the model's "why now" of it. `None` when nothing of `text` can be shown.
    pub(in crate::bot) fn explained(item: &Item, text: &str, why: Option<&str>) -> Option<Layout> {
        let mut card = Card::of(1, item, true, true, why);
        card.explanation = Part::of(Some(text), EXPLANATION);
        if card.explanation.is_empty() {
            return None;
        }
        Some(Layout {
            form: FORM,
            state: State::Waiting,
            new: 1,
            put_off: 1,
            total: 1,
            ordered: false,
            cards: vec![card],
            own: Some(Own::Explained),
        })
    }

    /// The heading and the line above the put-off buttons of a DM of one entry: a returned one, or
    /// one that was explained.
    pub(super) fn returned_words(&self) -> Option<(Md, Md)> {
        let head = match self.own {
            Some(Own::Returned(_)) => "laid_returned_head",
            Some(Own::Explained) => "explain_head",
            _ => return None,
        };
        let later = Md::word("laid_returned_later").after("-# ");
        Some((Md::word(head), later))
    }

    /// The lines of a returned entry whose words were not at hand: what the record holds, and
    /// that the rest is not known. `None` for every other entry.
    pub(super) fn recorded_words(&self, card: &Card, caps: &Caps) -> Option<Vec<Md>> {
        let Some(Own::Returned(returned)) = &self.own else {
            return None;
        };
        let said = match returned.stated {
            Stated::Yes => return None,
            Stated::No => "laid_returned_unstated",
            Stated::NotRead => "laid_returned_unread",
            Stated::Shared => "laid_returned_shared",
        };
        if let State::Gone(at) = &self.state {
            return Some(vec![card.gone_top(at, caps)]);
        }
        let mut out = vec![card.state_line("laid_waiting", false, caps)];
        if !card.title.is_empty() {
            out.extend(card.question(caps));
        }
        out.push(Md::word(said));
        if let Some(answer) = card.answer(caps) {
            out.push(Md::fixed("laid_short_recommend", vec![("answer", answer)]));
        }
        Some(out)
    }

    /// The same as a frame.
    pub(super) fn frame_from_record(&self, card: &Card) -> Option<Value> {
        let colour = match self.state {
            State::Waiting => WAITING,
            State::Gone(_) => OVER,
        };
        let lines = self.recorded_words(card, &LAID)?;
        Some(frame(colour, vec![text_display(Md::lines(lines))]))
    }

    pub(super) fn list_components(&self, list: &List, buttons: &[Button]) -> Vec<Value> {
        let drawn = list.drawn(&self.cards, &LAID);
        let build = |shown: &Shown| self.list_parts(list, &drawn, buttons, shown);
        let shown = list.most(self.cards.len(), FOLD_LIMIT, |s| fits_sent(&build(s)));
        build(&shown)
    }

    fn list_parts(
        &self,
        list: &List,
        drawn: &Drawn,
        buttons: &[Button],
        shown: &Shown,
    ) -> Vec<Value> {
        let mut parts = vec![text_display(self.list_head(list))];
        let events = list.events(drawn, shown);
        parts.extend(events.map(|section| frame(EVENTS, vec![text_display(section)])));
        let own = list.sections(drawn, shown, Place::Reminders);
        parts.extend(own.map(|section| frame(WAITING, vec![text_display(section)])));
        if let State::Gone(at) = &self.state {
            parts.push(frame(OVER, vec![text_display(Self::list_gone(at))]));
        } else if self.total > 0 {
            let mut inner = vec![text_display(self.entries_head())];
            for (n, entry) in drawn.entries[..shown.listed].iter().enumerate() {
                if n > 0 {
                    inner.push(separator());
                }
                inner.push(text_display(entry.clone()));
            }
            let folded = drawn.folded[..shown.listed].iter().flatten();
            let left = folded.clone().count().saturating_sub(shown.folded);
            inner.extend(folds(folded.take(shown.folded).cloned().collect()));
            let under = self.left_out(shown.listed, left);
            if !under.is_empty() {
                inner.push(text_display(Md::lines(under)));
            }
            parts.push(frame(WAITING, inner));
        }
        let mut mail = Vec::new();
        for (n, section) in list.sections(drawn, shown, Place::Mail).enumerate() {
            if n > 0 {
                mail.push(separator());
            }
            mail.push(text_display(section));
        }
        if !mail.is_empty() {
            parts.push(frame(MAIL, mail));
        }
        if !buttons.is_empty() {
            parts.push(text_display(self.list_later()));
            parts.extend(button_rows(buttons));
        }
        if self.waits() {
            parts.push(text_display(Md::word("pending_footer").after("-# ")));
        }
        parts
    }

    /// The plain message in place of a refused list.
    pub(super) fn list_plain(&self, list: &List, buttons: &[Button]) -> String {
        let drawn = list.drawn(&self.cards, &PLAIN);
        let build = |shown: &Shown| self.list_lines(list, &drawn, buttons, shown);
        let shown = list.most(self.cards.len(), 0, |s| units(&build(s)) <= PLAIN_LIMIT);
        build(&shown)
    }

    fn list_lines(&self, list: &List, drawn: &Drawn, buttons: &[Button], shown: &Shown) -> String {
        let mut parts = vec![self.list_head(list)];
        parts.extend(list.events(drawn, shown));
        parts.extend(list.sections(drawn, shown, Place::Reminders));
        if let State::Gone(at) = &self.state {
            parts.push(Self::list_gone(at));
        } else if self.total > 0 {
            parts.push(self.entries_head());
            parts.extend(drawn.entries[..shown.listed].iter().cloned());
            let left = drawn.folded[..shown.listed].iter().flatten().count();
            parts.extend(self.left_out(shown.listed, left));
        }
        parts.extend(list.sections(drawn, shown, Place::Mail));
        if !buttons.is_empty() {
            parts.push(self.list_later());
        }
        if self.waits() {
            parts.push(Md::word("pending_footer").after("-# "));
        }
        Md::lines(parts).0
    }

    /// Whether the list still holds entries that wait.
    fn waits(&self) -> bool {
        self.total > 0 && self.state == State::Waiting
    }

    /// The list's title, and the count of each part.
    fn list_head(&self, list: &List) -> Md {
        let mut out = vec![Md(list.title.clone()).after("## ")];
        let entries = self
            .waits()
            .then(|| Md::fixed("laid_count_entries", vec![("n", Hole::N(self.total))]));
        let of_events = |s: &&Section| s.kind == Kind::Events;
        let events = list.sections.iter().filter(of_events);
        let others = list.sections.iter().filter(|s| !of_events(s));
        let counts: Vec<String> = events
            .map(Section::count)
            .chain(entries)
            .chain(others.map(Section::count))
            .map(|c| c.0)
            .collect();
        if !counts.is_empty() {
            out.push(Md(counts.join(" ・ ")));
        }
        Md::lines(out)
    }

    fn entries_head(&self) -> Md {
        let order = if self.ordered {
            "laid_list_order"
        } else {
            "laid_list_order_by_age"
        };
        Md::lines(vec![
            Md::fixed("laid_list_entries", vec![("n", Hole::N(self.total))]).after("### "),
            Md::word(order).after("-# "),
        ])
    }

    fn list_gone(at: &str) -> Md {
        let at = Hole::Md(Md(at.to_string()));
        Md::lines(vec![
            Md::word("laid_list_gone").after("### "),
            Md::fixed("laid_gone_when", vec![("at", at)]).after("-# "),
        ])
    }

    /// What of the entries is not shown: `folded` of those listed lack what yes and no lead to.
    fn left_out(&self, listed: usize, folded: usize) -> Vec<Md> {
        let mut out = Vec::new();
        if folded > 0 {
            let n = vec![("n", Hole::N(folded))];
            out.push(Md::fixed("laid_list_leads_left_out", n).after("-# "));
        }
        if self.total > listed {
            out.push(Self::more(self.total - listed));
        }
        out
    }

    fn list_later(&self) -> Md {
        Md::fixed("laid_list_later", vec![("n", Hole::N(self.put_off))]).after("-# ")
    }
}

impl List {
    /// An entry of the list: its short form, with a merge's checks and the stalled mark above its
    /// last line, and all that is counted of it in that line.
    fn entry(&self, card: &Card, caps: &Caps) -> Md {
        let short = card.short(caps).0;
        let (body, origin) = short.rsplit_once('\n').unwrap_or(("", &short));
        let mut out = vec![Md(body.to_string())];
        // Behind the quotation bar, as makiba's words are elsewhere.
        if !card.checks.is_empty() {
            out.push(quoted(&card.checks, caps.checks));
        }
        if !card.warnings.is_empty() {
            out.push(Md::word("laid_warnings"));
            out.push(quoted(&card.warnings, caps.warnings));
        }
        if let Some(reasons) = self.stalled.get(&card.rank) {
            let reasons = Hole::Md(Md(reasons.clone()));
            out.push(Md::fixed("laid_list_stalled", vec![("reasons", reasons)]));
        }
        let alone = card
            .alone
            .map(|n| Md::fixed("laid_list_alone", vec![("alone", Hole::N(n))]).0);
        out.push(Md(format!("{origin}{}", alone.unwrap_or_default())));
        Md::lines(out)
    }
}

/// The entry as the record alone knows it, with its task for a title.
fn recorded(o: &Observation, now: Timestamp) -> Item {
    Item {
        pending: Pending {
            part: match o.part.as_str() {
                "answer" => "answer",
                "merge" => "merge",
                _ => "hand_merge",
            },
            id: o.source_id,
            task_id: o.task_id.clone(),
            project: o.project.clone(),
            age_s: o.asked_at.map(|at| now.duration_since(at).as_secs()),
            version: o.version.clone(),
            asked_at: o.asked_at,
            issue_at: None,
            recommended_answer: o.recommended_answer.clone(),
            stop_kind: o.stop_kind.clone(),
            heading: o.task_id.clone(),
            issue: None,
            words: Words::default(),
        },
        affects: None,
        alone: None,
    }
}

/// Which reminder a stored notice is.
#[derive(Debug, Clone, Copy)]
pub(in crate::bot) enum Reminder {
    /// With `makiba` not connected, its words send the person nowhere (kureha#413).
    List {
        makiba: bool,
    },
    Return,
}

/// A reminder's message from its row: laid out from its stored layout, as its plain text when it
/// has none (a row of an earlier kureha), and as fixed words when the layout does not read.
pub(in crate::bot) fn from_row(plain: Outgoing, stored: Option<&str>, which: Reminder) -> Dm {
    let Some(stored) = stored else {
        return plain.into();
    };
    if let Some(layout) = Layout::read(stored) {
        return Dm {
            plain,
            laying: Laying::Laid(Box::new(layout)),
        };
    }
    let words = match which {
        Reminder::List { makiba: true } => "laid_list_unreadable",
        Reminder::List { makiba: false } => "laid_list_unreadable_alone",
        Reminder::Return => "laid_returned_unreadable",
    };
    Dm {
        plain: Outgoing {
            text: Md::word(words).0,
            buttons: plain.buttons,
        },
        laying: Laying::StandIn,
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{buttons, check, item, plain};
    use super::*;
    use crate::order;
    use proptest::prelude::*;

    fn now() -> Timestamp {
        "2026-12-24T00:00:00Z".parse().unwrap()
    }

    /// A list of `entries` entries and of `mails` rows in each mail section, all of `text`.
    fn list(entries: usize, mails: usize, text: &str) -> Layout {
        let items: Vec<Item> = (1..=entries)
            .map(|n| item(n as i64, ["answer", "merge", "hand_merge"][n % 3], text))
            .collect();
        let marks = items
            .iter()
            .map(|i| {
                (
                    i.pending.id,
                    "   ⚠ 滞留中: 99999日以上未回答、99999回先送り".to_string(),
                )
            })
            .collect();
        let some = || Some(text.to_string());
        let list = vec![
            Awaited {
                thread: text.into(),
                last: now(),
                days: i64::MAX,
                subject: some(),
                other: some(),
            };
            mails
        ];
        let replies: Vec<Open> = (0..mails)
            .map(|n| Open {
                matter: n as i64,
                thread: text.into(),
                subject: some(),
                from: some(),
                date: Some(now()),
            })
            .collect();
        let unread = vec![
            Unread {
                thread: text.into(),
                subject: some(),
                from: text.into(),
                date: now(),
            };
            mails
        ];
        let mail = AwaitedPart {
            reminders: &[],
            list: &list,
            days: i64::MAX,
            zone: &TimeZone::UTC,
            replies: &replies,
            unread: &unread,
            unjudged: mails,
        };
        Layout::list(&items, &marks, &mail, now())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(40))]

        #[test]
        fn every_list_and_its_stand_in_keep_discords_limits(
            text in "(?s).{0,200}", times in 1usize..30, entries in 0usize..25, mails in 0usize..25,
        ) {
            prop_assume!(entries + mails > 0);
            let waiting = list(entries, mails, &text.repeat(times));
            let headings = if mails > 0 { 4 } else { 0 };
            for layout in [waiting.gone("12月24日 15:10".into()), waiting] {
                let laid = layout.laid(plain()).components;
                check(&laid)?;
                let stand_in = layout.stand_in(buttons()).text;
                prop_assert!(units(&stand_in) <= PLAIN_LIMIT, "{}", units(&stand_in));
                // Every mail section is there, whatever the entries take.
                for shown in [readable(&laid), readable_text(&stand_in)] {
                    let found = ["✉️ ", "⚠️ 読めず", "🕒 ", "⏳ "]
                        .iter()
                        .filter(|sign| shown.contains(*sign))
                        .count();
                    prop_assert_eq!(found, headings, "{}", shown);
                }
                prop_assert_eq!(Layout::read(&layout.stored().unwrap()), Some(layout));
            }
        }
    }

    /// The most reminders, of the longest words each character of which is escaped, beside entries: the
    /// part stands first, with its heading, a row and how many are not shown.
    #[test]
    fn the_longest_reminders_keep_discords_limits() {
        let reminders: Vec<remind::Open> = (0..25)
            .map(|id| remind::Open {
                id,
                body: "*".repeat(300),
                when: "2027年12月31日（金）23:59 に、もう一度お知らせします".to_string(),
            })
            .collect();
        let mail = AwaitedPart {
            reminders: &reminders,
            list: &[],
            days: 3,
            zone: &TimeZone::UTC,
            replies: &[],
            unread: &[],
            unjudged: 0,
        };
        for entries in [0, 25] {
            let items: Vec<Item> = (1..=entries)
                .map(|n| item(n, "answer", &"あ".repeat(300)))
                .collect();
            let layout = Layout::list(&items, &BTreeMap::new(), &mail, now());
            let laid = layout.laid(plain()).components;
            check(&laid).unwrap();
            let stand_in = layout.stand_in(buttons()).text;
            assert!(units(&stand_in) <= PLAIN_LIMIT, "{}", units(&stand_in));
            for shown in [readable(&laid), readable_text(&stand_in)] {
                let place = |words: &str| shown.find(words).unwrap_or_else(|| panic!("{shown}"));
                assert!(place("🔔 済んでいないお知らせ 25件") < place("もう一度"));
                assert!(shown.contains("…ほか"), "{shown}");
                if entries > 0 {
                    assert!(place("もう一度") < place("#1 ・"), "{shown}");
                }
            }
            assert_eq!(Layout::read(&layout.stored().unwrap()), Some(layout));
        }
        assert!(remind::section(&reminders, 0).chars().count() < 200);
    }

    /// Events that were fetched for a part of the day alone are not shown as all there are.
    #[test]
    fn events_of_a_part_of_the_day_say_that_others_can_be_missing() {
        let mail = AwaitedPart {
            reminders: &[],
            list: &[],
            days: 3,
            zone: &TimeZone::UTC,
            replies: &[],
            unread: &[],
            unjudged: 0,
        };
        for (old, whole) in [(false, false), (false, true), (true, false), (true, true)] {
            let event = Listed {
                when: "10:00〜11:00".into(),
                title: "made-up".into(),
                place: String::new(),
            };
            let events = vec![event];
            let at = old.then(|| "1月3日 21:10".to_string());
            let today = Today {
                events,
                old: at,
                whole,
            };
            let layout = Layout::list(&[], &BTreeMap::new(), &mail, now()).with_events(&today);
            let laid = layout.laid(plain()).components;
            check(&laid).unwrap();
            let stand_in = layout.stand_in(buttons()).text;
            let text = events_text(&today, 1).unwrap();
            for shown in [readable(&laid), readable_text(&stand_in), text] {
                assert!(shown.contains("made-up"), "{shown}");
                let said = shown.contains("ほかにもあるかもしれません");
                assert_eq!(said, !whole, "{shown}");
                let said = shown.contains("1月3日 21:10 に取ってきた内容です");
                assert_eq!(said, old, "{shown}");
            }
        }
    }

    /// An id of two lists: the put-off names the id alone, so neither question is shown.
    #[test]
    fn a_returned_entry_whose_id_two_lists_share_shows_no_question() {
        let entry = |question: &str| {
            json!({"id": 1, "version": "v1", "task_id": "task-1", "project": "p", "age_s": 60,
                   "recommended_answer": "yes", "heading": null,
                   "plain": {"question": question, "if_yes": null, "if_no": null,
                             "recommend": null, "why": null, "background": null}})
        };
        let mut model = json!({"answers": {"entries": [entry("質問その一")]}});
        let view = |model: &Value| {
            let screen = json!({"interface": 3, "model": model});
            crate::screen::read(&screen.to_string()).unwrap()
        };
        let o = Observation {
            part: "answer".into(),
            source_id: 1,
            version: "v1".into(),
            project: Some("p".into()),
            task_id: Some("task-1".into()),
            asked_at: None,
            recommended_answer: None,
            stop_kind: None,
            observed_at: now(),
        };
        let shown = |model: &Value| {
            let layout = Layout::returned(&o, Some(&order::items(&view(model))), now());
            readable(&layout.laid(plain()).components)
        };
        assert!(shown(&model).contains("質問その一"));
        model["merges"] = json!([entry("質問その二")]);
        let text = shown(&model);
        assert!(text.contains("同じ番号の判断待ち"), "{text}");
        assert!(!text.contains("質問その"), "{text}");
    }

    /// The longest words leave room for the first entry, in a frame and in the stand-in.
    #[test]
    fn the_longest_list_still_shows_its_first_entry() {
        for text in ["*".repeat(9000), "あ\n".repeat(3000), "𠮷".repeat(9000)] {
            let layout = list(25, 25, &text);
            let laid = readable(&layout.laid(plain()).components);
            assert!(laid.contains("#1 ・"), "{laid}");
            let stand_in = layout.stand_in(buttons()).text;
            assert!(stand_in.contains("#1 ・"), "{stand_in}");
        }
    }
}
