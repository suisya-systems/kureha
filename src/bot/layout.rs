//! How a DM is laid out (kureha#271): Discord's message components, built here as JSON.
//!
//! A [`Layout`] is the data of one DM about pending entries. It is kept beside the notice, so
//! that a replay after a restart and a later edit are laid out too. From the same data come the
//! laid-out message, the plain stand-in for a layout Discord refuses, and the readable text the
//! page shows.
//!
//! Words from outside (makiba's texts, names, the model's "why now") reach a message only as an
//! [`Outside`], which escapes them; every other word is an entry of the text table. [`Md`] takes
//! nothing else, so words from outside make no heading, link, button or label of kureha's.
//!
//! The DMs of drafts, sends and the partner are drawn from the same pieces in `layout/sheet.rs`.
//! What kureha says itself, notices and replies, is laid out in [`said`], the card of a request for
//! new work in [`request`], the card of a look-up in [`look_up`], that of a decision in
//! [`decision`], and the list of the reminders in [`remembered`].

mod sheet;

pub(super) use sheet::{
    About, Finding, Hole as SheetHole, Kept, NoDraft, Place, Sentence, Sheet, State as SheetState,
    code, draft_hides, hidden_in, may_stay,
};

#[path = "layout_morning.rs"]
pub(super) mod reminders;

use super::event::{Button, Outgoing};
use super::{
    answer::{self, Press, State as Pressing},
    text,
};
use crate::order::Item;
use crate::screen::{Explain, Offer, Pending};
use crate::store::{AnswerCard, Observed};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) mod decision;
pub(super) mod look_up;
pub(super) mod remembered;
pub(super) mod request;
pub(super) mod said;

/// Discord's limits of one message with components.
const TEXT_LIMIT: usize = 4000;
const COMPONENT_LIMIT: usize = 40;
const LABEL_LIMIT: usize = 100;
const BUTTON_LIMIT: usize = 80;
pub(super) const ROW_LIMIT: usize = 5;
const FOLD_LIMIT: usize = 10;
/// Discord's limit of a message without components.
const PLAIN_LIMIT: usize = 2000;

/// The most new entries that get a frame of their own.
const FRAMES: usize = 3;
/// The most other entries kept for the short list; a message has no room for more.
const OTHERS: usize = 20;
/// The most characters of a background that are kept and shown.
const BACKGROUND: usize = 1500;
/// The most units of the background and of the text as asked, together, of an entry answered with
/// the PIN: its frame shows both whole, always (kureha#277).
const PIN_FOLDS: usize = 900;
/// The least of a background a frame shows beside others, unless it is shorter.
const BACKGROUND_LEAST: usize = 300;
/// The most characters of an explanation that are kept, the least of it that a frame shows unless
/// it is shorter, and the most of it in the stand-in; the last two in units (kureha#276).
const EXPLANATION: usize = 3000;
const EXPLANATION_LEAST: usize = 300;
const EXPLANATION_PLAIN: usize = 300;

const WAITING: u32 = 0x58_65F2;
const OVER: u32 = 0x80_848E;
const SENDING: u32 = 0xF1_C40F;
const TAKEN: u32 = 0x57_F287;
const UNKNOWN: u32 = 0xE6_7E22;

/// The most a text takes, escaped, in UTF-16 units (never fewer than its characters, whichever
/// of the two Discord counts).
struct Caps {
    name: usize,
    question: usize,
    /// The lines below the question, together.
    rest: usize,
    subject: usize,
    answer: usize,
    /// The recommendation's reason, and what yes and no lead to, each.
    reason: usize,
    checks: usize,
    warnings: usize,
    why: usize,
    original: usize,
    /// The question of an entry in the short list.
    short: usize,
}

const LAID: Caps = Caps {
    name: 60,
    question: 400,
    rest: 600,
    subject: 200,
    answer: 60,
    reason: 350,
    checks: 200,
    warnings: 100,
    why: 200,
    original: 600,
    short: 200,
};

/// For the stand-in, which has half the room.
const PLAIN: Caps = Caps {
    name: 60,
    question: 250,
    rest: 250,
    subject: 100,
    answer: 60,
    reason: 170,
    checks: 100,
    warnings: 60,
    why: 0,
    original: 0,
    short: 120,
};

fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

// ---- words

/// A text from outside, cleaned, and how many characters it had before it was cut to be kept.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Part {
    text: String,
    total: usize,
}

impl Part {
    /// `raw` with no control, zero-width or direction characters, each line's white space made
    /// one space and blank lines left out; at most `keep` characters of it are kept.
    fn of(raw: Option<&str>, keep: usize) -> Part {
        let clean = raw
            .unwrap_or_default()
            .lines()
            .map(clean_line)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let total = clean.chars().count();
        Part {
            text: clean.chars().take(keep).collect(),
            total,
        }
    }

    fn is_empty(&self) -> bool {
        self.total == 0
    }
}

fn clean_line(line: &str) -> String {
    let visible: String = line
        .chars()
        .filter(|c| {
            !matches!(c,
                '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
                | '\u{e0000}'..='\u{e007f}')
        })
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    visible.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether each line of every text a frame shows of `p` is drawn as makiba wrote it: no space is
/// lost and no character is there that shows nothing or changes how another looks, also not where
/// [`hidden_in`] lets one be, in an emoji or a keycap. Asked of an entry answered with the PIN: a
/// yes to a path is a yes to that very path (kureha#277).
pub(super) fn drawn_as_written(p: &Pending) -> bool {
    let w = &p.words;
    let texts = [
        &p.heading,
        &p.project,
        &p.recommended_answer,
        &w.question,
        &w.if_yes,
        &w.if_no,
        &w.recommend,
        &w.why,
        &w.background,
        &w.original,
    ];
    let as_is = |line: &str| {
        clean_line(line) == line
            && hidden_in(line, Place::Line).is_empty()
            && !line.chars().any(may_stay)
    };
    // These two are drawn on one line.
    let one_line = [&p.project, &p.recommended_answer];
    texts
        .into_iter()
        .flatten()
        .all(|text| text.split('\n').all(as_is))
        && one_line.into_iter().flatten().all(|t| !t.contains('\n'))
}

/// Words from outside with every character escaped that Discord could read as formatting, a
/// mention or a link.
struct Outside(String);

/// What fitted of a [`Part`].
struct Fitted {
    text: Outside,
    /// The characters of the source text shown.
    kept: usize,
    /// The lines shown whole.
    lines: usize,
    whole: bool,
}

/// Each character of `line` as it is written in a message.
fn escaped(line: &str) -> Vec<String> {
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    line.chars()
        .enumerate()
        .map(|(i, c)| {
            let special = "\\*_~`|>#[]()<:".contains(c)
                || (i == 0 && (c == '-' || c == '+'))
                || (digits > 0 && i == digits && c == '.');
            if special {
                format!("\\{c}")
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// `part` within `max` units, each line behind `bar`; a cut one ends in an ellipsis.
fn fitted(part: &Part, bar: &str, max: usize) -> Fitted {
    let cut = |max: usize| {
        let (mut out, mut used, mut kept, mut lines) = (String::new(), 0, 0, 0);
        for (n, line) in part.text.split('\n').enumerate() {
            let head = if n == 0 {
                bar.to_string()
            } else {
                format!("\n{bar}")
            };
            for (i, mark) in escaped(line).into_iter().enumerate() {
                let more = if i == 0 { units(&head) } else { 0 } + units(&mark);
                if used + more > max {
                    return (out, kept, lines, false);
                }
                if i == 0 {
                    out.push_str(&head);
                    kept += usize::from(n > 0);
                }
                out.push_str(&mark);
                used += more;
                kept += 1;
            }
            lines += 1;
        }
        (out, kept, lines, true)
    };
    let all_kept = part.text.chars().count() == part.total;
    let (text, kept, lines, whole) = cut(max);
    if whole && all_kept {
        return Fitted {
            text: Outside(text),
            kept,
            lines,
            whole: true,
        };
    }
    let (mut text, kept, lines, end) = cut(max.saturating_sub(1));
    if kept > 0 {
        text.push('…');
    }
    Fitted {
        text: Outside(text),
        kept,
        // The last line kept is not whole when the text was cut to be kept.
        lines: if end { lines.saturating_sub(1) } else { lines },
        whole: false,
    }
}

/// Text of a message: table entries, their holes filled with numbers, [`Outside`] or other `Md`.
#[derive(Debug, Clone, Default)]
struct Md(String);

enum Hole {
    N(usize),
    Out(Outside),
    Md(Md),
}

impl Md {
    fn fixed(name: &str, holes: Vec<(&str, Hole)>) -> Md {
        let holes: Vec<(&str, String)> = holes
            .into_iter()
            .map(|(k, v)| {
                let v = match v {
                    Hole::N(n) => n.to_string(),
                    Hole::Out(o) => o.0,
                    Hole::Md(m) => m.0,
                };
                (k, v)
            })
            .collect();
        Md(text::laid(name, &holes))
    }

    fn word(name: &str) -> Md {
        Md::fixed(name, Vec::new())
    }

    /// Behind markup of kureha's own, such as `## `.
    fn after(self, markup: &'static str) -> Md {
        Md(format!("{markup}{}", self.0))
    }

    /// Words already behind their quotation bar.
    fn quoted(words: Outside) -> Md {
        Md(words.0)
    }

    fn lines(parts: Vec<Md>) -> Md {
        Md(parts
            .into_iter()
            .map(|p| p.0)
            .collect::<Vec<_>>()
            .join("\n"))
    }
}

/// `part` behind the quotation bar, or the words that makiba states none.
fn quoted(part: &Part, max: usize) -> Md {
    if part.is_empty() {
        return Md::word("laid_unwritten").after("-# ");
    }
    Md::quoted(fitted(part, "> ", max).text)
}

/// `part` as one run of words within a line.
fn inline(part: &Part, max: usize) -> Hole {
    Hole::Out(fitted(part, "", max).text)
}

// ---- components

fn text_display(md: Md) -> Value {
    json!({"type": 10, "content": md.0})
}

fn separator() -> Value {
    json!({"type": 14, "divider": true, "spacing": 1})
}

fn frame(colour: u32, parts: Vec<Value>) -> Value {
    json!({"type": 17, "accent_color": colour, "components": parts})
}

/// A button's look, by what it does: stop, a cancel and a send over a warning are drawn as the
/// ones to be careful with, the main act of a DM as the one that goes on, the page's link as a
/// link, yes in green and no in red, a request for more explanation in blue, the rest plainly. Its
/// label says it in words too. The one place that decides it.
pub(super) fn button_style(custom_id: &str) -> u8 {
    use super::{approval, gate, notice};
    // On its way out it carries the record's life (kureha#460).
    let custom_id = super::life::own_id(custom_id);
    if let Some((yes, _)) = answer::parse(custom_id).or_else(|| answer::parse_pin(custom_id)) {
        return if yes { 3 } else { 4 };
    }
    let is = |prefixes: &[&str]| prefixes.iter().any(|p| custom_id.starts_with(p));
    if custom_id == super::STOP_ID
        || is(&[
            gate::CANCEL_PREFIX,
            gate::ANYWAY_PREFIX,
            super::job_card::CANCEL_PREFIX,
        ])
    {
        4
    } else if is(&[
        approval::APPROVE_PREFIX,
        gate::SEND_PREFIX,
        notice::USEFUL_PREFIX,
        super::request::TAKE_PREFIX,
        super::job_card::TAKE_PREFIX,
        super::decision::KEEP_PREFIX,
        super::decision::SWAP_PREFIX,
    ]) {
        3
    } else if custom_id == approval::PAGE_ID || answer::parse_explain(custom_id).is_some() {
        1
    } else {
        2
    }
}

fn button_rows(buttons: &[Button]) -> Vec<Value> {
    buttons
        .chunks(ROW_LIMIT)
        .map(|row| {
            let row: Vec<Value> = row
                .iter()
                .map(|b| {
                    json!({"type": 2, "style": button_style(&b.custom_id),
                           "label": clip(&b.label, BUTTON_LIMIT), "custom_id": b.custom_id})
                })
                .collect();
            json!({"type": 1, "components": row})
        })
        .collect()
}

/// `s` within `max` units, for the plain-text places (labels and descriptions).
fn clip(s: &str, max: usize) -> String {
    if units(s) <= max {
        return s.to_string();
    }
    let (mut out, mut used) = (String::new(), 0);
    for c in s.chars() {
        if used + c.len_utf16() > max - 1 {
            break;
        }
        used += c.len_utf16();
        out.push(c);
    }
    out.push('…');
    out
}

/// Something long that the person can open and close.
#[derive(Clone)]
struct Folded {
    label: Md,
    /// Open from the start: only what the person asked for.
    open: bool,
    /// Plain text to Discord: nothing in it is read as formatting.
    description: Option<String>,
    body: Vec<Md>,
}

/// The one place that knows how something is folded (kureha#271): Discord's collapsible, which
/// the person's own client opens, so no press reaches kureha.
fn folds(items: Vec<Folded>) -> Vec<Value> {
    let items: Vec<Value> = items
        .into_iter()
        .take(FOLD_LIMIT)
        .map(|f| {
            let body: Vec<Value> = f.body.into_iter().map(text_display).collect();
            let mut item = json!({"label": clip(&f.label.0, LABEL_LIMIT), "expanded": f.open,
                                  "components": body});
            if let Some(d) = f.description.filter(|d| !d.trim().is_empty()) {
                item["description"] = json!(clip(&d, LABEL_LIMIT));
            }
            item
        })
        .collect();
    if items.is_empty() {
        return Vec::new();
    }
    vec![json!({"type": 24, "items": items})]
}

/// How many components `parts` are, nested ones counted, and the units of their texts.
fn measure(parts: &[Value]) -> (usize, usize) {
    let (mut n, mut size) = (0, 0);
    for p in parts {
        n += 1;
        size += p["content"].as_str().map_or(0, units);
        let inner = p["components"].as_array().map_or(&[][..], Vec::as_slice);
        let mut nested = vec![measure(inner)];
        for item in p["items"].as_array().into_iter().flatten() {
            nested.push(measure(
                item["components"].as_array().map_or(&[][..], Vec::as_slice),
            ));
        }
        for (a, b) in nested {
            n += a;
            size += b;
        }
    }
    (n, size)
}

fn fits(parts: &[Value]) -> bool {
    let (n, size) = measure(parts);
    n <= COMPONENT_LIMIT && size <= TEXT_LIMIT
}

/// The most bytes of the `components` JSON that a list of pending entries is laid out to.
/// Discord documents no such limit, but refuses messages above about 10,170 bytes and refused
/// kureha's of 10,357 (kureha#395). A refusal all the same ends in the plain stand-in.
const BYTE_LIMIT: usize = 10_000;

/// [`fits`], and within [`BYTE_LIMIT`] as sent, with what each button's id grows by on its way out
/// (kureha#460).
fn fits_sent(parts: &[Value]) -> bool {
    let sent = |b: Vec<u8>| b.len() + ids(parts) * super::life::ADDED;
    fits(parts) && serde_json::to_vec(parts).is_ok_and(|b| sent(b) <= BYTE_LIMIT)
}

/// How many buttons `parts` hold: rows of them stand alone or in a frame.
fn ids(parts: &[Value]) -> usize {
    let one = |p: &Value| {
        let inner = p["components"].as_array().map_or(0, |inner| ids(inner));
        usize::from(p["custom_id"].is_string()) + inner
    };
    parts.iter().map(one).sum()
}

/// The line that stands for a DM of `n` new entries that never arrived (kureha#395).
pub(super) fn closed_line(n: usize) -> String {
    Md::fixed("pending_closed_untold", vec![("n", Hole::N(n))]).0
}

// ---- the data

/// The words above the lines under an entry's title.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Below {
    /// The title is the question's first line; these are its further lines.
    Rest,
    /// The title is makiba's heading; this is the question itself.
    Question,
}

impl Below {
    fn name(self) -> &'static str {
        match self {
            Below::Rest => "laid_question_rest",
            Below::Question => "laid_question",
        }
    }
}

/// One pending entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Card {
    rank: usize,
    /// Announced by this DM.
    new: bool,
    /// Gets a frame of its own when there is room.
    framed: bool,
    part: String,
    id: i64,
    project: Part,
    age_s: Option<i64>,
    /// When makiba asked (epoch seconds), of a returned entry: its age is taken anew each time
    /// it is shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    asked: Option<i64>,
    title: Part,
    below: Below,
    rest: Part,
    rest_lines: usize,
    /// Whether the question's first line is not in `rest` because the title, a heading, says it.
    in_title: bool,
    /// That line, where the heading says more than it: more words can turn its meaning round, so a
    /// frame with answer buttons shows the line itself (kureha#9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hidden: Option<String>,
    /// What a merge merges.
    subject: Part,
    /// Whether the laid-out frame shows the question whole. An answer may be offered only on a
    /// frame that does.
    whole: bool,
    answer: Part,
    reason: Part,
    if_yes: Part,
    if_no: Part,
    background: Part,
    original: Part,
    checks: Part,
    warnings: Part,
    affects: Option<usize>,
    alone: Option<usize>,
    /// The model's words, which nothing checked.
    why: Part,
    /// The random name its yes and no buttons carry (kureha#9); `None`: it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    button: Option<String>,
    /// They ask for the PIN (kureha#277), and the background and the original stand whole.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pin: bool,
    /// The buttons are off now: it shows none.
    #[serde(skip)]
    buttons_off: bool,
    /// The latest press on them. Never stored here: `person_action` holds it.
    #[serde(skip)]
    press: Option<Press>,
    /// The name its button for more explanation carries (kureha#276): that of its yes and no
    /// buttons, where it has them. `None`: it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    explain: Option<String>,
    /// How the request for more explanation stands. Never stored here, as `press`.
    #[serde(skip)]
    asking: Option<Asking>,
    /// The explanation the person asked for, on the DM that brings it: an AI's words.
    #[serde(default, skip_serializing_if = "Part::is_empty")]
    explanation: Part,
}

/// How the person's request for more explanation of an entry stands, as a card shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Asking {
    /// It was pressed at `at`, and no explanation came yet.
    Asked { state: Pressing, at: String },
    /// The explanation is on a newer DM, which has the buttons now.
    Newer,
    /// The explanation is on this DM or came before it: nothing is left to ask or to say.
    Over,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum State {
    Waiting,
    /// None of the entries this DM announced is at makiba any more, as read at this time.
    Gone(String),
}

/// The version of the stored form; one of another version does not read.
const FORM: u32 = 1;

/// What one DM about pending entries shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout {
    form: u32,
    state: State,
    /// How many observations it announces.
    new: usize,
    /// How many entries its put-off buttons act on: an id two lists share counts once.
    put_off: usize,
    /// How many entries were pending.
    total: usize,
    /// Whether the entries are ranked by what they unblock, not only by age.
    ordered: bool,
    cards: Vec<Card>,
    /// Set for a morning list and for a returned entry (kureha#273).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    own: Option<reminders::Own>,
}

/// A laid-out message as it goes to Discord, and what a Discord without layouts shows instead.
#[derive(Debug, Clone)]
pub struct Laid {
    pub components: Value,
    pub plain: Outgoing,
}

/// Why a laid-out message was not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaidError {
    /// Discord refused the message as it is (status 400): it took nothing, and never will.
    Refused(String),
    /// Anything else, such as no answer.
    Failed(String),
}

impl std::fmt::Display for LaidError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LaidError::Refused(e) => write!(f, "refused: {e}"),
            LaidError::Failed(e) => f.write_str(e),
        }
    }
}

/// How a queued message goes out.
#[derive(Debug, Clone, Default)]
pub(super) enum Laying {
    /// As its plain text; it has no layout.
    #[default]
    Plain,
    Laid(Box<Layout>),
    Sheet(Box<Sheet>),
    /// What kureha says itself (kureha#275).
    Said(Box<said::Said>),
    /// These components, whose plain message is the stand-in (kureha#379). Never queued.
    Drawn(Box<Value>),
    /// As the plain stand-in of a layout that Discord refused or that does not read.
    StandIn,
    /// The same, of a [`Sheet`] whose words are kept nowhere (see [`Sheet::page`]).
    StandInUnkept,
    /// The stand-in of a returned entry's refused layout: its words are made anew at each send,
    /// for the age it tells.
    Aging(Box<Layout>),
}

impl Laying {
    /// The laid-out message, with the buttons of `plain`; `None` for one without a layout.
    pub(super) fn laid(&self, plain: Outgoing) -> Option<Laid> {
        match self {
            Laying::Laid(layout) => Some(layout.laid(plain)),
            Laying::Sheet(sheet) => Some(sheet.laid(plain)),
            Laying::Said(said) => Some(said.laid(plain)),
            Laying::Drawn(components) => Some(Laid {
                components: (**components).clone(),
                plain,
            }),
            Laying::Plain | Laying::StandIn | Laying::StandInUnkept | Laying::Aging(_) => None,
        }
    }

    /// The plain message that goes in place of a layout Discord refused. `None` also for a
    /// [`Sheet`], whose stand-in can be its plain text itself, as that of [`Laying::Drawn`] is: see
    /// [`Laying::refused`].
    pub(super) fn stand_in(&self, buttons: Vec<Button>) -> Option<Outgoing> {
        match self {
            Laying::Laid(layout) => Some(layout.stand_in(buttons)),
            Laying::Said(said) => Some(said.stand_in(buttons)),
            Laying::Plain
            | Laying::Sheet(_)
            | Laying::Drawn(_)
            | Laying::StandIn
            | Laying::StandInUnkept
            | Laying::Aging(_) => None,
        }
    }

    /// What goes next once Discord refused the layout of `plain`, and how; `None` for a message
    /// without a layout.
    pub(super) fn refused(&self, plain: Outgoing) -> Option<(Outgoing, Laying)> {
        match self {
            Laying::Sheet(sheet) => {
                let next = if sheet.page() {
                    Laying::StandIn
                } else {
                    Laying::StandInUnkept
                };
                Some((sheet.stand_in(plain), next))
            }
            Laying::Laid(layout) if layout.is_returned() => Some((
                layout.stand_in(plain.buttons),
                Laying::Aging(layout.clone()),
            )),
            Laying::Drawn(_) => Some((plain, Laying::StandIn)),
            _ => Some((self.stand_in(plain.buttons)?, Laying::StandIn)),
        }
    }

    /// Whether the words of the message may be kept beside its notice, for the page.
    pub(super) fn kept(&self) -> bool {
        match self {
            Laying::Sheet(sheet) => sheet.page(),
            Laying::StandInUnkept => false,
            Laying::Plain
            | Laying::Laid(_)
            | Laying::Said(_)
            | Laying::Drawn(_)
            | Laying::StandIn
            | Laying::Aging(_) => true,
        }
    }
}

/// A message with its layout, if it has one.
#[derive(Debug, Clone)]
pub(super) struct Dm {
    pub(super) plain: Outgoing,
    pub(super) laying: Laying,
}

impl Dm {
    pub(super) fn drawn(plain: Outgoing, sheet: Sheet) -> Dm {
        Dm {
            plain,
            laying: Laying::Sheet(Box::new(sheet)),
        }
    }
}

impl From<Outgoing> for Dm {
    fn from(plain: Outgoing) -> Self {
        Dm {
            plain,
            laying: Laying::Plain,
        }
    }
}

impl Card {
    fn of(rank: usize, item: &Item, new: bool, framed: bool, why: Option<&str>) -> Card {
        let p = &item.pending;
        let w = &p.words;
        let question = w.question.as_deref().unwrap_or_default();
        let mut lines = question.lines().map(clean_line).filter(|l| !l.is_empty());
        let heading = p.heading.as_deref().map(clean_heading).unwrap_or_default();
        let (mut in_title, mut hidden) = (false, None);
        let (title, below, rest) = if !w.plain && !heading.is_empty() {
            // Only what the heading does not already say, where a frame and its stand-in show it
            // whole. The short form says itself what it cuts.
            let shown = Part::of(Some(&heading), LAID.question);
            let shown = fitted(&shown, "", PLAIN.question).whole;
            let first = lines.next();
            in_title = shown && first.as_ref().is_some_and(|l| heading.contains(l.as_str()));
            hidden = first.clone().filter(|l| in_title && *l != heading);
            let first = first.filter(|_| !in_title);
            let below = if first.is_some() {
                Below::Question
            } else {
                Below::Rest
            };
            (heading, below, first.into_iter().chain(lines).collect())
        } else {
            let title = lines.next().unwrap_or_default();
            (title, Below::Rest, lines.collect::<Vec<_>>())
        };
        let title = Part::of(Some(&title), LAID.question);
        let rest_lines = rest.len();
        let rest = Part::of(Some(&rest.join("\n")), LAID.rest);
        // A heading alone names the entry; it does not say what is asked.
        let whole = question.lines().any(|l| !clean_line(l).is_empty())
            && fitted(&title, "", LAID.question).whole
            && fitted(&rest, "> ", LAID.rest).whole
            && !title.is_empty();
        let reason = [&w.recommend, &w.why]
            .into_iter()
            .flatten()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        // A frame's texts are kept; the short list shows no background.
        let long = |text: &Option<String>, keep| Part::of(text.as_deref().filter(|_| framed), keep);
        Card {
            rank,
            new,
            framed,
            part: p.part.to_string(),
            id: p.id,
            project: Part::of(
                p.project.as_deref().map(clean_heading).as_deref(),
                LAID.name,
            ),
            age_s: p.age_s,
            asked: None,
            title,
            below,
            rest,
            rest_lines,
            in_title,
            hidden,
            subject: Part::of(
                w.subject.as_deref().map(clean_heading).as_deref(),
                LAID.subject,
            ),
            whole,
            answer: Part::of(
                p.recommended_answer
                    .as_deref()
                    .map(clean_heading)
                    .as_deref(),
                LAID.answer,
            ),
            reason: Part::of(Some(&reason), LAID.reason),
            if_yes: Part::of(w.if_yes.as_deref(), LAID.reason),
            if_no: Part::of(w.if_no.as_deref(), LAID.reason),
            background: long(&w.background, BACKGROUND),
            original: long(&w.original, LAID.original),
            checks: Part::of(w.checks.as_deref(), LAID.checks),
            warnings: Part::of(w.warnings.as_deref(), LAID.warnings),
            affects: item.affects,
            alone: item.alone,
            why: Part::of(why.map(clean_heading).as_deref(), LAID.why),
            button: None,
            pin: false,
            buttons_off: false,
            press: None,
            explain: None,
            asking: None,
            explanation: Part::default(),
        }
    }

    /// Shows the question's first line itself, below a heading that says more than it.
    fn show_hidden(&mut self) {
        let Some(first) = self.hidden.take() else {
            return;
        };
        self.rest = Part::of(Some(&format!("{first}\n{}", self.rest.text)), LAID.rest);
        self.rest_lines += 1;
        self.below = Below::Question;
        self.in_title = false;
        self.whole &= fitted(&self.rest, "> ", LAID.rest).whole;
    }

    /// Whether its frame shows all that a yes or a no is given to.
    fn shows_all(&self) -> bool {
        let line = |part: &Part| !part.is_empty() && fitted(part, "> ", LAID.reason).whole;
        self.framed
            && self.whole
            && line(&self.if_yes)
            && line(&self.if_no)
            && (!self.pin || self.rest_whole())
    }

    /// Whether its frame cuts nothing of the texts that [`Card::shows_all`] asks of no other card:
    /// the project, the recommendation with its reason, and what is folded.
    fn rest_whole(&self) -> bool {
        fitted(&self.project, "", LAID.name).whole
            && fitted(&self.answer, "", LAID.answer).whole
            && fitted(&self.reason, "> ", LAID.reason).whole
            && self.folds_whole()
    }

    /// Whether [`PIN_FOLDS`] holds the background and the text as asked, both whole.
    fn folds_whole(&self) -> bool {
        let [background, original] =
            [&self.background, &self.original].map(|part| fitted(part, "> ", PIN_FOLDS));
        background.whole
            && original.whole
            && units(&background.text.0) + units(&original.text.0) <= PIN_FOLDS
    }

    /// The name its yes and no buttons carry, while they may be shown: not once a request for more
    /// explanation found that the question has changed.
    fn open_button(&self) -> Option<&str> {
        let changed = matches!(
            self.asking,
            Some(Asking::Asked {
                state: Pressing::RefusedChanged,
                ..
            })
        );
        let off = self.buttons_off || changed || self.moved();
        self.button.as_deref().filter(|_| !off)
    }

    /// The name its button for more explanation carries, while it may be pressed.
    fn open_explain(&self) -> Option<&str> {
        let may = match &self.asking {
            None => true,
            Some(Asking::Asked { state, .. }) => state.reopens(),
            Some(Asking::Newer | Asking::Over) => false,
        };
        self.explain
            .as_deref()
            .filter(|_| may && !self.buttons_off && self.closed().is_none())
    }

    /// The latest press, when it closed the card.
    fn closed(&self) -> Option<&Press> {
        self.press.as_ref().filter(|p| !p.state.reopens())
    }

    /// Whether a newer DM has the entry, with its explanation.
    fn moved(&self) -> bool {
        self.asking == Some(Asking::Newer) && self.closed().is_none()
    }

    /// Whether nothing is left to press on it.
    fn done(&self) -> bool {
        self.closed().is_some() || self.moved()
    }

    /// Whether only its frame says what became of a press.
    fn has_news(&self) -> bool {
        self.press.is_some() || self.moved() || !self.asked().is_empty()
    }

    fn is_answer(&self) -> bool {
        self.part == "answer"
    }

    /// Whether its buttons, of either kind, carry `name`.
    fn is_named(&self, name: &str) -> bool {
        [&self.button, &self.explain].contains(&&Some(name.to_string()))
    }

    /// Kind, id, project and age.
    fn origin(&self, caps: &Caps) -> Vec<(&'static str, Hole)> {
        let project = if self.project.is_empty() {
            Hole::Md(Md::word("absent"))
        } else {
            inline(&self.project, caps.name)
        };
        let part = match self.part.as_str() {
            "answer" => "part_answer",
            "merge" => "part_merge",
            _ => "part_hand_merge",
        };
        let asked = match self.age_s {
            Some(s) => Md(text::ago(s)),
            None => Md::word("age_unknown"),
        };
        vec![
            ("part", Hole::Md(Md::word(part))),
            // An id is a number, so it goes as it is.
            ("id", Hole::Md(Md(self.id.to_string()))),
            ("project", project),
            ("asked", Hole::Md(asked)),
        ]
    }

    fn state_line(&self, state: &'static str, ranked: bool, caps: &Caps) -> Md {
        let mut holes = self.origin(caps);
        holes.push(("state", Hole::Md(Md::word(state))));
        let name = if ranked {
            holes.push(("rank", Hole::N(self.rank)));
            "laid_state_ranked"
        } else {
            "laid_state"
        };
        Md::fixed(name, holes).after("-# ")
    }

    /// The question, whole or with the words that it was cut.
    fn question(&self, caps: &Caps) -> Vec<Md> {
        let mut out = Vec::new();
        if self.title.is_empty() {
            out.push(Md::word("laid_question_none").after("## "));
        } else {
            let title = fitted(&self.title, "", caps.question);
            out.push(Md(title.text.0).after("## "));
            if !title.whole {
                out.push(Md::word("laid_question_cut").after("-# "));
            }
        }
        if !self.rest.is_empty() {
            let rest = fitted(&self.rest, "> ", caps.rest);
            out.push(Md::word(self.below.name()));
            out.push(Md::quoted(rest.text));
            if !rest.whole {
                let n = self.rest_lines.saturating_sub(rest.lines).max(1);
                out.push(Md::fixed("laid_rest_cut", vec![("n", Hole::N(n))]).after("-# "));
            }
        }
        if !self.subject.is_empty() {
            out.push(Md::word("laid_subject"));
            out.push(quoted(&self.subject, caps.subject));
        }
        out
    }

    /// The recommended answer in the person's words, when makiba states one.
    fn answer(&self, caps: &Caps) -> Option<Hole> {
        match self.answer.text.to_ascii_lowercase().as_str() {
            "" => None,
            "yes" => Some(Hole::Md(Md::word("laid_yes"))),
            "no" => Some(Hole::Md(Md::word("laid_no"))),
            _ => Some(inline(&self.answer, caps.answer)),
        }
    }

    fn recommendation(&self, caps: &Caps) -> Vec<Md> {
        let Some(answer) = self.answer(caps) else {
            // makiba states no recommendation on a merge at all.
            return if self.is_answer() {
                let mut out = vec![Md::word("laid_recommend_none").after("### ")];
                if !self.reason.is_empty() {
                    out.push(quoted(&self.reason, caps.reason));
                }
                out
            } else {
                Vec::new()
            };
        };
        let reason = if self.reason.is_empty() {
            Md::word("laid_reason_none").after("-# ")
        } else {
            quoted(&self.reason, caps.reason)
        };
        vec![
            Md::fixed("laid_recommend", vec![("answer", answer)]).after("### "),
            reason,
        ]
    }

    fn consequences(&self, caps: &Caps) -> Vec<Md> {
        vec![
            Md::word("laid_if_yes"),
            quoted(&self.if_yes, caps.reason),
            Md::word("laid_if_no"),
            quoted(&self.if_no, caps.reason),
        ]
    }

    fn checks(&self, caps: &Caps) -> Vec<Md> {
        let mut out = Vec::new();
        for (name, part, max) in [
            ("laid_checks", &self.checks, caps.checks),
            ("laid_warnings", &self.warnings, caps.warnings),
        ] {
            if !part.is_empty() {
                out.push(Md::word(name));
                out.push(quoted(part, max));
            }
        }
        out
    }

    /// The explanation, in an open fold.
    fn explanation(&self, room: Room) -> Option<Folded> {
        if self.explanation.is_empty() {
            return None;
        }
        let shown = fitted(&self.explanation, "> ", room.explanation);
        let mut holes = vec![("n", Hole::N(self.explanation.total))];
        let mut body = vec![Md::quoted(shown.text)];
        let label = if shown.whole {
            "explain_fold"
        } else {
            holes.push(("kept", Hole::N(shown.kept)));
            body.push(Md::word("explain_cut").after("-# "));
            "explain_fold_cut"
        };
        Some(Folded {
            label: Md::fixed(label, holes),
            open: true,
            // An open fold would show the same words twice.
            description: None,
            body: vec![Md::lines(body)],
        })
    }

    /// The start of the explanation, for a message without folds; empty without one.
    fn explanation_plain(&self) -> Vec<Md> {
        if self.explanation.is_empty() {
            return Vec::new();
        }
        let shown = fitted(&self.explanation, "> ", EXPLANATION_PLAIN);
        let mut out = vec![Md::word("explain_plain"), Md::quoted(shown.text)];
        if !shown.whole {
            out.push(Md::word("explain_cut").after("-# "));
        }
        out
    }

    /// The explanation, the background and the original, folded, and the words on what is not here.
    fn folded(&self, room: Room) -> (Vec<Folded>, Vec<Md>) {
        let (mut items, mut said) = (Vec::from_iter(self.explanation(room)), Vec::new());
        // Whatever room there is: with too little, another entry loses its frame.
        let (room, original) = match self.pin {
            true => (
                Room {
                    alone: true,
                    original: true,
                    background: PIN_FOLDS,
                    ..room
                },
                PIN_FOLDS,
            ),
            false => (room, LAID.original),
        };
        let cut_note = || Md::word("laid_cut").after("-# ");
        let all = self.background.total;
        if all == 0 {
            if self.is_answer() {
                said.push(Md::word("laid_background_none").after("-# "));
            }
        } else {
            let shown = fitted(&self.background, "> ", room.background);
            if shown.kept == 0 {
                said.push(self.background_left_out());
            } else {
                let mut body = vec![Md::quoted(shown.text)];
                let label = if shown.whole {
                    Md::fixed("laid_background", vec![("n", Hole::N(all))])
                } else {
                    body.push(cut_note());
                    Md::fixed(
                        "laid_background_cut",
                        vec![("n", Hole::N(all)), ("kept", Hole::N(shown.kept))],
                    )
                };
                items.push(Folded {
                    label,
                    open: false,
                    description: Some(clip(&self.background.text.replace('\n', " "), 60)),
                    body,
                });
            }
        }
        if !self.original.is_empty() {
            if room.alone && room.original {
                let shown = fitted(&self.original, "> ", original);
                let mut body = vec![Md::quoted(shown.text)];
                if !shown.whole {
                    body.push(cut_note());
                }
                items.push(Folded {
                    label: Md::word("laid_original"),
                    open: false,
                    description: Some(Md::word("laid_original_about").0),
                    body,
                });
            } else {
                said.push(Md::word("laid_original_left_out").after("-# "));
            }
        }
        (items, said)
    }

    fn background_left_out(&self) -> Md {
        Md::fixed(
            "laid_background_left_out",
            vec![("n", Hole::N(self.background.total))],
        )
        .after("-# ")
    }

    /// What kureha counted, then the model's own words, marked as such.
    fn facts(&self, room: Room) -> Vec<Md> {
        let mut out = Vec::new();
        if let (Some(affects), Some(alone)) = (self.affects, self.alone) {
            let holes = vec![("affects", Hole::N(affects)), ("alone", Hole::N(alone))];
            out.push(Md::fixed("laid_facts", holes).after("-# "));
        }
        if !self.why.is_empty() {
            out.push(if room.why {
                let holes = vec![("why", inline(&self.why, LAID.why))];
                Md::fixed("laid_why", holes).after("-# ")
            } else {
                Md::word("laid_why_left_out").after("-# ")
            });
        }
        out
    }

    /// The words on a press, its heading first.
    fn pressed(&self, press: &Press) -> Vec<Md> {
        let answer = || {
            let name = if press.yes { "laid_yes" } else { "laid_no" };
            vec![("answer", Hole::Md(Md::word(name)))]
        };
        let at = || vec![("at", Hole::Md(Md(press.at.clone())))];
        let refused = |name| {
            vec![
                Md::word("answer_refused_title").after("### "),
                Md::word(name),
            ]
        };
        match press.state {
            Pressing::Pressed | Pressing::Calling => vec![
                Md::fixed("answer_sending_title", answer()).after("### "),
                Md::word("answer_sending"),
            ],
            Pressing::Taken => {
                let mut out = vec![
                    Md::fixed("answer_taken_title", answer()).after("### "),
                    Md::fixed("answer_taken", at()),
                ];
                let next = if press.yes { &self.if_yes } else { &self.if_no };
                if !next.is_empty() {
                    out.push(Md::word("answer_next"));
                    out.push(quoted(next, LAID.reason));
                }
                out
            }
            Pressing::RefusedChanged => refused("answer_refused_changed"),
            Pressing::RefusedGone => refused("answer_refused_gone"),
            Pressing::RefusedDenied => refused("answer_refused_denied"),
            Pressing::RefusedTooOld => refused("answer_refused_too_old"),
            Pressing::NotSent => vec![Md::fixed("answer_not_sent", answer())],
            Pressing::Unknown => vec![
                Md::fixed("answer_unknown_title", answer()).after("### "),
                Md::fixed("answer_unknown", at()),
            ],
        }
    }

    /// The entry's frame once a press closed it: its question and what became of the press.
    fn answered(&self, press: &Press, room: Room) -> Value {
        let (state, colour) = match press.state {
            Pressing::Pressed | Pressing::Calling => ("answer_state_sending", SENDING),
            Pressing::Taken => ("answer_state_taken", TAKEN),
            Pressing::Unknown => ("answer_state_unknown", UNKNOWN),
            _ => ("answer_state_refused", OVER),
        };
        let mut top = vec![self.state_line(state, false, &LAID)];
        top.extend(self.question(&LAID));
        let mut parts = vec![
            text_display(Md::lines(top)),
            separator(),
            text_display(Md::lines(self.pressed(press))),
        ];
        // It comes once, so it stays; it may also come after a yes or no that failed.
        parts.extend(folds(Vec::from_iter(self.explanation(room))));
        frame(colour, parts)
    }

    /// The words on a request for more explanation that brought none yet, on a message that has the
    /// card's buttons.
    fn asked(&self) -> Vec<Md> {
        self.asked_where(self.open_explain().is_some())
    }

    /// The same; `again`: the message has the button to ask again.
    fn asked_where(&self, again: bool) -> Vec<Md> {
        let Some(Asking::Asked { state, at }) = &self.asking else {
            return Vec::new();
        };
        let at = || vec![("at", Hole::Md(Md(at.clone())))];
        vec![match state {
            Pressing::Pressed | Pressing::Calling => Md::word("explain_sending"),
            Pressing::Taken => Md::fixed("explain_asked", at()),
            Pressing::RefusedChanged => Md::word("explain_refused_changed"),
            Pressing::RefusedGone | Pressing::RefusedDenied | Pressing::RefusedTooOld => {
                Md::word("explain_refused")
            }
            Pressing::NotSent if again => Md::word("explain_not_sent"),
            Pressing::NotSent => Md::word("explain_not_sent_off"),
            Pressing::Unknown => Md::fixed("explain_unknown", at()),
        }]
    }

    /// The entry's frame once a newer DM has it.
    fn elsewhere(&self, room: Room) -> Value {
        let mut top = vec![self.state_line("explain_state_newer", false, &LAID)];
        top.extend(self.question(&LAID));
        let mut parts = vec![
            text_display(Md::lines(top)),
            separator(),
            text_display(Md::word("explain_newer")),
        ];
        // An earlier one that this DM brought: the newer DM has only its own.
        parts.extend(folds(Vec::from_iter(self.explanation(room))));
        frame(OVER, parts)
    }

    fn explain_button(name: &str) -> Button {
        Button {
            custom_id: answer::explain_button_id(name),
            label: Md::word("explain_button").0,
        }
    }

    /// The yes and no buttons, with the one for more explanation in their row, and that an earlier
    /// press on them was not sent.
    fn answer_buttons(&self, name: &str) -> Vec<Value> {
        let mut parts = Vec::new();
        if let Some(press) = &self.press {
            parts.push(text_display(Md::lines(self.pressed(press))));
        }
        let (id, yes, no): (fn(bool, &str) -> String, _, _) = if self.pin {
            parts.push(text_display(Md::word("answer_pin_needed")));
            (answer::pin_button_id, "answer_pin_yes", "answer_pin_no")
        } else {
            (answer::button_id, "laid_yes", "laid_no")
        };
        let button = |yes, label| Button {
            custom_id: id(yes, name),
            label: Md::word(label).0,
        };
        let mut row = vec![button(true, yes), button(false, no)];
        row.extend(self.open_explain().map(Self::explain_button));
        parts.extend(button_rows(&row));
        parts
    }

    /// The entry's frame while it waits.
    fn waiting(&self, ranked: bool, room: Room) -> Value {
        if let Some(press) = self.closed() {
            return self.answered(press, room);
        }
        if self.moved() {
            return self.elsewhere(room);
        }
        let mut top = vec![self.state_line("laid_waiting", ranked, &LAID)];
        top.extend(self.question(&LAID));
        top.extend(self.recommendation(&LAID));
        let mut leads = self.consequences(&LAID);
        leads.extend(self.checks(&LAID));
        let (items, mut under) = self.folded(room);
        under.extend(self.facts(room));
        let mut parts = vec![
            text_display(Md::lines(top)),
            separator(),
            text_display(Md::lines(leads)),
        ];
        match (self.open_button(), &self.press) {
            (Some(name), _) => parts.extend(self.answer_buttons(name)),
            // The buttons are off since the press; it was not sent all the same.
            (None, Some(press)) => parts.push(text_display(not_sent("answer_not_sent_off", press))),
            (None, None) if room.answers => {
                parts.push(text_display(Md::word("answer_no_buttons")));
            }
            (None, None) => {}
        }
        if let (None, Some(name)) = (self.open_button(), self.open_explain()) {
            parts.extend(button_rows(&[Self::explain_button(name)]));
        }
        let asked = self.asked();
        if !asked.is_empty() {
            parts.push(text_display(Md::lines(asked)));
        }
        parts.extend(folds(items));
        if !under.is_empty() {
            parts.push(text_display(Md::lines(under)));
        }
        frame(WAITING, parts)
    }

    fn gone_top(&self, at: &str, caps: &Caps) -> Md {
        let mut top = vec![self.state_line("laid_gone", false, caps)];
        top.extend(self.question(caps));
        top.push(Md::word("laid_gone_title").after("### "));
        top.push(
            Md::fixed("laid_gone_when", vec![("at", Hole::Md(Md(at.to_string())))]).after("-# "),
        );
        Md::lines(top)
    }

    /// The entry's frame once makiba no longer has it.
    fn gone(&self, at: &str, room: Room) -> Value {
        // What became of the person's own press says more, and stays.
        if let Some(press) = self.closed() {
            return self.answered(press, room);
        }
        let mut parts = vec![text_display(self.gone_top(at, &LAID))];
        if let Some(press) = &self.press {
            parts.push(text_display(not_sent("answer_not_sent_gone", press)));
        }
        let (items, said) = self.folded(room);
        parts.extend(folds(items));
        if !said.is_empty() {
            parts.push(text_display(Md::lines(said)));
        }
        frame(OVER, parts)
    }

    /// The entry in a few lines, for the list of the others.
    fn short(&self, caps: &Caps) -> Md {
        let title = if self.title.is_empty() {
            Hole::Md(Md::word("laid_question_none"))
        } else {
            inline(&self.title, caps.short)
        };
        let title = match title {
            Hole::Out(o) => o.0,
            Hole::Md(m) => m.0,
            Hole::N(n) => n.to_string(),
        };
        let mut out = vec![Md(format!("**{}. {title}**", self.rank))];
        if !self.subject.is_empty() {
            out.push(quoted(&self.subject, caps.subject));
        }
        // A title cut here may no longer say the question's first line.
        let lost = self.in_title && !fitted(&self.title, "", caps.short).whole;
        let left_out = self.rest_lines + usize::from(lost);
        if left_out > 0 {
            let holes = vec![("n", Hole::N(left_out))];
            out.push(Md::fixed("laid_short_rest", holes).after("-# "));
        }
        if let Some(answer) = self.answer(caps) {
            out.push(Md::fixed("laid_short_recommend", vec![("answer", answer)]));
        }
        let mut meta = Md::fixed("laid_short_origin", self.origin(caps)).0;
        if self.new {
            meta = format!("{} ・ {meta}", Md::word("laid_short_new").0);
        }
        if let Some(n) = self.affects {
            let affects = Md::fixed("laid_short_affects", vec![("affects", Hole::N(n))]);
            meta = format!("{meta} ・ {}", affects.0);
        }
        out.push(Md(meta).after("-# "));
        Md::lines(out)
    }

    /// What yes and no lead to, folded, for an entry in the short list.
    fn short_fold(&self) -> Option<Folded> {
        if self.if_yes.is_empty() && self.if_no.is_empty() {
            return None;
        }
        let label = Md::fixed(
            "laid_short_leads",
            vec![
                ("rank", Hole::N(self.rank)),
                ("id", Hole::Md(Md(self.id.to_string()))),
            ],
        );
        let mut body = self.consequences(&LAID);
        if !self.reason.is_empty() {
            body.extend(self.recommendation(&LAID));
        }
        Some(Folded {
            label,
            open: false,
            description: None,
            body: vec![Md::lines(body)],
        })
    }
}

/// The most of `low..=high` that `fits`, which `low` does.
fn most(mut low: usize, mut high: usize, fits: impl Fn(usize) -> bool) -> usize {
    while low < high {
        let middle = (low + high).div_ceil(2);
        if fits(middle) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    low
}

/// The words `name` on a press that was not sent, for a frame without its buttons.
fn not_sent(name: &'static str, press: &Press) -> Md {
    let answer = if press.yes { "laid_yes" } else { "laid_no" };
    Md::fixed(name, vec![("answer", Hole::Md(Md::word(answer)))])
}

/// `s` as one cleaned line.
fn clean_heading(s: &str) -> String {
    clean_line(&s.replace(['\n', '\r'], " "))
}

/// What a frame has room for.
#[derive(Clone, Copy)]
struct Room {
    /// It is the only entry pending: the text as it was asked is shown too.
    alone: bool,
    original: bool,
    why: bool,
    /// The units of a background.
    background: usize,
    /// The units of an explanation.
    explanation: usize,
    /// The DM has answer buttons, so a frame without them says so.
    answers: bool,
}

impl Layout {
    /// The DM announcing the `new` observations, among all pending entries in `ranked`. An id
    /// that two lists share gets no frame: nothing tells which of the two entries an answer or
    /// a later read is about. A put-off is promised once per id.
    pub(super) fn pending(
        ranked: &[Item],
        new: &[Observed],
        why: &BTreeMap<i64, String>,
    ) -> Layout {
        let announced: BTreeSet<i64> = new.iter().map(|o| o.id).collect();
        let (mut frames, mut others) = (0, 0);
        let mut cards = Vec::new();
        for (n, item) in ranked.iter().enumerate() {
            let id = item.pending.id;
            let fresh = new.iter().any(|o| o.is(&item.pending));
            let shared = ranked.iter().filter(|i| i.pending.id == id).count() > 1;
            let framed = fresh && !shared && frames < FRAMES;
            if framed {
                frames += 1;
            } else {
                others += 1;
                if others > OTHERS {
                    continue;
                }
            }
            let why = why.get(&id).map(String::as_str);
            cards.push(Card::of(n + 1, item, fresh, framed, why));
        }
        Layout {
            form: FORM,
            state: State::Waiting,
            new: new.len(),
            put_off: announced.len(),
            total: ranked.len(),
            ordered: ranked
                .iter()
                .any(|i| i.affects.is_some() || i.alone.is_some()),
            cards,
            own: None,
        }
    }

    /// Gives the answer buttons to each entry that `offers` allows them and whose frame shows the
    /// question and what yes and no lead to whole. Returns them, to be stored with the notice.
    pub(super) fn offer(&mut self, offers: &BTreeMap<i64, Offer>) -> Vec<AnswerCard> {
        let mut given = Vec::new();
        for card in &mut self.cards {
            let offer = offers.get(&card.id).filter(|o| o.by_button || o.by_pin);
            let Some((version, pin)) = offer.and_then(|o| Some((o.version.clone()?, o.by_pin)))
            else {
                continue;
            };
            let mut asked = card.clone();
            asked.pin = pin;
            asked.show_hidden();
            if !asked.is_answer() || !asked.shows_all() {
                continue;
            }
            *card = asked;
            let name = super::approval::random_hex();
            card.button = Some(name.clone());
            given.push(AnswerCard {
                name,
                entry_id: card.id,
                version,
                yes_no: true,
            });
        }
        given
    }

    /// As [`Layout::offer`], and gives the button for more explanation to each entry that has a
    /// frame and whose request makiba takes, by `explains`, with yes and no or without.
    pub(super) fn offer_all(
        &mut self,
        offers: &BTreeMap<i64, Offer>,
        explains: &BTreeMap<i64, Explain>,
    ) -> Vec<AnswerCard> {
        let mut given = self.offer(offers);
        let bare: Vec<bool> = self
            .cards
            .iter()
            .map(|c| self.recorded_words(c, &LAID).is_some())
            .collect();
        for (card, bare) in self.cards.iter_mut().zip(bare) {
            let asked = explains.get(&card.id).filter(|e| e.asked_by_button);
            let Some(explain) = asked.filter(|_| card.framed && card.is_answer() && !bare) else {
                continue;
            };
            let name = card.button.clone().unwrap_or_else(|| {
                let name = super::approval::random_hex();
                given.push(AnswerCard {
                    name: name.clone(),
                    entry_id: card.id,
                    version: explain.version.clone(),
                    yes_no: false,
                });
                name
            });
            card.explain = Some(name);
        }
        given
    }

    /// Has no button for more explanation of entry `id`: it was asked for.
    pub(super) fn take_explain_of(&mut self, id: i64) {
        for card in self.cards.iter_mut().filter(|c| c.id == id) {
            card.asking = Some(Asking::Over);
        }
    }

    /// Shows how the request for more explanation stands on the card whose buttons carry `name`.
    pub(super) fn show_asking(&mut self, name: &str, asking: Asking) {
        if let Some(card) = self.cards.iter_mut().find(|c| c.is_named(name)) {
            card.asking = Some(asking);
        }
    }

    /// Draws no answer button: they are off now.
    pub(super) fn take_buttons_off(&mut self) {
        for card in &mut self.cards {
            card.buttons_off = true;
        }
    }

    /// Has the buttons of entry `id` carry `name`, whichever they carry: a DM queued twice has two
    /// layouts, and a send of one renames the other's.
    pub(super) fn rename_buttons(&mut self, id: i64, name: &str) {
        for card in &mut self.cards {
            if card.id != id {
                continue;
            }
            for held in [&mut card.button, &mut card.explain].into_iter().flatten() {
                *held = name.to_string();
            }
        }
    }

    /// Draws no answer button of entry `id`.
    pub(super) fn take_buttons_of(&mut self, id: i64) {
        for card in self.cards.iter_mut().filter(|c| c.id == id) {
            card.buttons_off = true;
        }
    }

    /// Shows the latest press on the card whose buttons carry `name`.
    pub(super) fn show(&mut self, name: &str, press: Press) {
        if let Some(card) = self.cards.iter_mut().find(|c| c.is_named(name)) {
            card.press = Some(press);
        }
    }

    /// Whether an entry it announced still waits for the person here, as far as the DM knows.
    pub(super) fn still_waits(&self) -> bool {
        let done = self.cards.iter().filter(|c| c.done()).count();
        self.state == State::Waiting && done < self.new
    }

    /// The words on how to answer, for a DM with `framed` in frames: they name the buttons only
    /// where there are some, and say of which entries. `None` when no entry waits.
    fn how_to_answer(&self, framed: &[&Card]) -> Option<Md> {
        let closed = framed.iter().filter(|c| c.done()).count();
        let with = self.buttons_in(framed);
        let shown = |c: &&&Card| c.pin && c.open_button().is_some() && c.closed().is_none();
        let pins = framed.iter().filter(shown).count();
        let name = match (with - pins, pins, self.total - closed - with) {
            (0, 0, 0) => return None,
            (0, 0, _) if closed == 0 => "pending_footer",
            (0, 0, _) => "answer_footer_others",
            (_, 0, 0) => "answer_footer",
            (_, 0, _) => "answer_footer_mixed",
            (0, _, 0) => "answer_footer_pin",
            (0, _, _) => "answer_footer_pin_mixed",
            (_, _, 0) => "answer_footer_both",
            _ => "answer_footer_both_mixed",
        };
        Some(Md::word(name).after("-# "))
    }

    /// How many of `framed` show answer buttons.
    fn buttons_in(&self, framed: &[&Card]) -> usize {
        let shown = |c: &&&Card| c.open_button().is_some() && c.closed().is_none();
        framed.iter().filter(shown).count()
    }

    /// As it is stored.
    pub(super) fn stored(&self) -> Option<String> {
        serde_json::to_string(self).ok()
    }

    /// A stored one; `None` when it does not read, or is of another version.
    pub(super) fn read(stored: &str) -> Option<Layout> {
        serde_json::from_str(stored)
            .ok()
            .filter(|l: &Layout| l.form == FORM && l.adds_up())
    }

    /// Whether its counts fit its cards, which the drawing relies on.
    fn adds_up(&self) -> bool {
        let framed = self.cards.iter().filter(|c| c.framed).count();
        let ranks: BTreeSet<usize> = self.cards.iter().map(|c| c.rank).collect();
        framed <= FRAMES && ranks.len() == self.cards.len() && self.cards.len() <= self.total
    }

    /// The same DM once none of the entries it announced is pending, as read at `at`.
    pub(super) fn gone(&self, at: String) -> Layout {
        Layout {
            state: State::Gone(at),
            ..self.clone()
        }
    }

    /// The message as laid out. `plain` carries its buttons, and is what a Discord without
    /// layouts shows.
    pub(super) fn laid(&self, plain: Outgoing) -> Laid {
        if let Some(list) = self.as_list() {
            let components = Value::Array(self.list_components(list, &plain.buttons));
            return Laid { components, plain };
        }
        let framed: Vec<&Card> = self.cards.iter().filter(|c| c.framed).collect();
        // Only a frame says what became of a press, so a pressed card keeps its own.
        let pressed = framed.iter().filter(|c| c.has_news()).count();
        let with = |n: usize, fits: fn(&[Value]) -> bool| {
            let mut room = n - pressed;
            let mut kept = framed.clone();
            kept.retain(|c| {
                let keep = c.has_news() || room > 0;
                room -= usize::from(keep && !c.has_news());
                keep
            });
            self.with_frames(&kept, &plain.buttons, n <= pressed.max(1), fits)
        };
        // The byte limit only shrinks: it never takes the last frame away. When even that does
        // not fit, the message is built by Discord's documented limits alone.
        let fewest = pressed.max(1).min(framed.len());
        let components = (fewest..=framed.len())
            .rev()
            .find_map(|n| with(n, fits_sent))
            .or_else(|| (pressed..=framed.len()).rev().find_map(|n| with(n, fits)))
            // The bounds above leave room for one frame; words alone always fit.
            .unwrap_or_else(|| {
                if pressed > 0 {
                    let gone = self.state != State::Waiting;
                    return match least(Some(self), gone, plain.clone()).components {
                        Value::Array(parts) => parts,
                        other => vec![other],
                    };
                }
                let mut parts = vec![text_display(self.unreadable())];
                parts.extend(button_rows(&plain.buttons));
                parts
            });
        Laid {
            components: Value::Array(components),
            plain,
        }
    }

    fn unreadable(&self) -> Md {
        match self.state {
            State::Waiting => Md::fixed("laid_unreadable", vec![("n", Hole::N(self.new))]),
            State::Gone(_) => Md::word("laid_gone_all"),
        }
    }

    /// The message with `framed` in frames, the most of everything else that fits; `None` when
    /// not even the least does. Only the `last` try leaves out parts of a frame.
    fn with_frames(
        &self,
        framed: &[&Card],
        buttons: &[Button],
        last: bool,
        fits: fn(&[Value]) -> bool,
    ) -> Option<Vec<Value>> {
        let build = |room, others, leads| self.components(framed, buttons, room, others, leads);
        let room = |original, why, background| Room {
            alone: self.total == 1,
            original,
            why,
            background,
            explanation: EXPLANATION_LEAST,
            answers: self.buttons_in(framed) > 0,
        };
        let mut tries = vec![room(true, true, BACKGROUND_LEAST)];
        if last {
            tries.push(room(false, true, BACKGROUND_LEAST));
            tries.push(room(false, false, BACKGROUND_LEAST));
            tries.push(room(false, false, 0));
        }
        let mut room = tries.into_iter().find(|r| fits(&build(*r, 0, false)))?;
        let others = self.others(framed).len();
        let mut listed = (0..=others)
            .rev()
            .find(|n| fits(&build(room, *n, false)))
            .unwrap_or(0);
        let mut leads = fits(&build(room, listed, true));
        if matches!(self.state, State::Gone(_)) {
            (listed, leads) = (0, false);
        }
        // An explanation was asked for, so it comes before a background.
        if framed.iter().any(|c| !c.explanation.is_empty()) {
            room.explanation = most(room.explanation, 3 * EXPLANATION, |explanation| {
                let room = Room {
                    explanation,
                    ..room
                };
                fits(&build(room, listed, leads))
            });
        }
        // Then the backgrounds, evenly, get what is left. Escaping at most doubles a text.
        if room.background > 0 {
            room.background = most(room.background, 3 * BACKGROUND, |background| {
                fits(&build(Room { background, ..room }, listed, leads))
            });
        }
        Some(build(room, listed, leads))
    }

    /// The entries that are not in `framed`, in their order.
    fn others(&self, framed: &[&Card]) -> Vec<&Card> {
        self.cards
            .iter()
            .filter(|c| !framed.iter().any(|f| f.rank == c.rank))
            .collect()
    }

    /// How many entries are new and in all, and their order; `framed`: new ones are in frames.
    fn head(&self, framed: bool) -> Md {
        if let Some((head, _)) = self.returned_words() {
            return head;
        }
        let mut head = vec![Md::fixed(
            "laid_head",
            vec![("new", Hole::N(self.new)), ("total", Hole::N(self.total))],
        )];
        if self.total > 1 {
            let order = if self.ordered {
                "laid_order"
            } else {
                "laid_order_by_age"
            };
            let framed = if framed {
                Md::word("laid_framed")
            } else {
                Md::default()
            };
            head.push(Md::fixed(order, vec![("framed", Hole::Md(framed))]).after("-# "));
        }
        Md::lines(head)
    }

    /// The heading of the list of `n` entries without a frame.
    fn others_head(&self, others: &[&Card], n: usize) -> Md {
        // An entry kept out of `cards` may be a new one too.
        let told = others.iter().all(|c| !c.new) && self.new <= self.total - n;
        let name = if told {
            "laid_others_told"
        } else {
            "laid_others"
        };
        Md::fixed(name, vec![("n", Hole::N(n))]).after("### ")
    }

    fn more(n: usize) -> Md {
        Md::fixed("pending_more", vec![("n", Hole::N(n))]).after("-# ")
    }

    fn later(&self) -> Md {
        if let Some((_, later)) = self.returned_words() {
            return later;
        }
        Md::fixed("laid_later", vec![("n", Hole::N(self.put_off))]).after("-# ")
    }

    /// The words on the entries this DM announced that have no frame.
    fn gone_rest(&self, frames: usize) -> Option<Md> {
        let n = self.new.saturating_sub(frames);
        if frames == 0 {
            return Some(Md::word("laid_gone_all"));
        }
        (n > 0).then(|| Md::fixed("laid_gone_rest", vec![("n", Hole::N(n))]).after("-# "))
    }

    fn components(
        &self,
        framed: &[&Card],
        buttons: &[Button],
        room: Room,
        listed: usize,
        leads: bool,
    ) -> Vec<Value> {
        if let State::Gone(at) = &self.state {
            let gone = |c: &&Card| {
                self.frame_from_record(c)
                    .unwrap_or_else(|| c.gone(at, room))
            };
            let mut parts: Vec<Value> = framed.iter().map(gone).collect();
            parts.extend(self.gone_rest(framed.len()).map(text_display));
            return parts;
        }
        let mut parts = vec![text_display(self.head(!framed.is_empty()))];
        parts.extend(framed.iter().map(|c| {
            self.frame_from_record(c)
                .unwrap_or_else(|| c.waiting(self.total > 1, room))
        }));
        let others = self.others(framed);
        let count = self.total - framed.len();
        if count > 0 {
            let mut inner = vec![text_display(self.others_head(&others, count))];
            for (n, card) in others.iter().take(listed).enumerate() {
                if n > 0 {
                    inner.push(separator());
                }
                inner.push(text_display(card.short(&LAID)));
            }
            if leads {
                let items: Vec<Folded> = others
                    .iter()
                    .take(listed)
                    .filter_map(|c| c.short_fold())
                    .collect();
                // All or none: a list that names some consequences must not hide others.
                if items.len() <= FOLD_LIMIT {
                    inner.extend(folds(items));
                }
            }
            if count > listed {
                inner.push(text_display(Self::more(count - listed)));
            }
            parts.push(frame(OVER, inner));
        }
        if !buttons.is_empty() {
            parts.push(text_display(self.later()));
            parts.extend(button_rows(buttons));
        }
        match self.how_to_answer(framed) {
            Some(how) => parts.push(text_display(how)),
            // Nothing in it waits: the "new" and "now" of its head are no longer so.
            None => {
                parts.remove(0);
            }
        }
        parts
    }

    /// The plain message that goes out in place of a layout Discord refused: the same words,
    /// escaped the same way, without frames and folds.
    pub(super) fn stand_in(&self, buttons: Vec<Button>) -> Outgoing {
        if let Some(list) = self.as_list() {
            let text = self.list_plain(list, &buttons);
            return Outgoing { text, buttons };
        }
        let framed: Vec<&Card> = self.cards.iter().filter(|c| c.framed).collect();
        let most = self.cards.len();
        let text = (0..=framed.len())
            .rev()
            .flat_map(|n| (0..=most).rev().map(move |listed| (n, listed)))
            .map(|(n, listed)| self.plain_text(&framed[..n], listed, !buttons.is_empty()))
            .find(|t| units(t) <= PLAIN_LIMIT)
            .unwrap_or_else(|| self.unreadable().0);
        Outgoing { text, buttons }
    }

    fn plain_text(&self, framed: &[&Card], listed: usize, later: bool) -> String {
        let mut parts = Vec::new();
        if let State::Gone(at) = &self.state {
            for c in framed {
                parts.push(c.gone_top(at, &PLAIN));
                parts.extend(c.explanation_plain());
            }
            parts.extend(self.gone_rest(framed.len()));
            return Md::lines(parts).0;
        }
        parts.push(self.head(false));
        for c in framed {
            if let Some(lines) = self.recorded_words(c, &PLAIN) {
                parts.extend(lines);
                continue;
            }
            parts.push(c.state_line("laid_waiting", self.total > 1, &PLAIN));
            parts.extend(c.question(&PLAIN));
            parts.extend(c.recommendation(&PLAIN));
            parts.extend(c.consequences(&PLAIN));
            parts.extend(c.checks(&PLAIN));
            parts.extend(c.explanation_plain());
            if !c.background.is_empty() {
                parts.push(c.background_left_out());
            }
            if !c.original.is_empty() {
                parts.push(Md::word("laid_original_left_out").after("-# "));
            }
            if !c.why.is_empty() {
                parts.push(Md::word("laid_why_left_out").after("-# "));
            }
        }
        let others = self.others(framed);
        let count = self.total - framed.len();
        let listed = listed.min(others.len());
        if count > 0 {
            parts.push(self.others_head(&others, count));
            parts.extend(others.iter().take(listed).map(|c| c.short(&PLAIN)));
            if count > listed {
                parts.push(Self::more(count - listed));
            }
        }
        if later {
            parts.push(self.later());
        }
        parts.push(Md::word("pending_footer").after("-# "));
        Md::lines(parts).0
    }
}

/// The stand-in for a stored layout that does not read: how many entries the DM announces.
pub(super) fn unreadable(n: usize, buttons: Vec<Button>) -> Dm {
    Dm {
        plain: Outgoing {
            text: Md::fixed("laid_unreadable", vec![("n", Hole::N(n))]).0,
            buttons,
        },
        laying: Laying::StandIn,
    }
}

/// The words, in one line, that nothing this DM announced is pending any more.
pub(super) fn gone_words() -> Outgoing {
    Outgoing::composed(Md::word("laid_gone_all").0)
}

/// The smallest laid-out message that says so: what a laid-out message is edited to when its
/// own layout cannot be used, since Discord takes no plain text on it.
pub(super) fn smallest_gone(plain: Outgoing) -> Laid {
    Laid {
        components: json!([text_display(Md::word("laid_gone_all"))]),
        plain,
    }
}

/// What a DM with answer buttons is edited to when its own layout cannot be used: what became of
/// each press, how many entries still wait and how to answer them, and no buttons.
pub(super) fn least(layout: Option<&Layout>, gone: bool, plain: Outgoing) -> Laid {
    let cards = layout.map_or(&[][..], |l| &l.cards);
    let closed: Vec<(&Card, &Press)> = cards
        .iter()
        .filter_map(|c| Some((c, c.closed()?)))
        .collect();
    let not_sent = |c: &Card| c.press.is_some() && c.closed().is_none();
    let unsent = cards.iter().any(not_sent);
    // The explanation comes once, so no edit takes it off.
    let explained: Vec<Md> = cards.iter().flat_map(Card::explanation_plain).collect();
    let all_gone = closed.is_empty() && gone;
    if layout.is_some() && all_gone && !unsent && explained.is_empty() {
        return smallest_gone(plain);
    }
    let mut parts: Vec<Md> = closed
        .iter()
        .flat_map(|(c, press)| {
            let mut lines = vec![c.state_line("answer_state_pressed", false, &PLAIN)];
            lines.extend(c.pressed(press));
            lines
        })
        .collect();
    if unsent {
        parts.push(Md::word("answer_least_not_sent"));
    }
    for card in cards.iter().filter(|c| c.closed().is_none() && !gone) {
        let words = match card.moved() {
            true => vec![Md::word("explain_newer")],
            false => card.asked_where(false),
        };
        if !words.is_empty() {
            parts.push(card.state_line("explain_state", false, &PLAIN));
            parts.extend(words);
        }
    }
    parts.extend(explained);
    let done = cards.iter().filter(|c| c.done()).count();
    let waiting = layout.map(|l| l.new.saturating_sub(done));
    match waiting {
        Some(_) if all_gone || (gone && unsent) => parts.push(Md::word("laid_gone_all")),
        Some(n) if n > 0 && !gone => {
            parts.push(Md::fixed("answer_least_waiting", vec![("n", Hole::N(n))]));
            parts.push(Md::word("pending_footer").after("-# "));
        }
        Some(_) => {}
        // Also when the entries are gone: a press may have had a result that nothing shows now.
        None => {
            parts.push(Md::word("answer_least_unreadable"));
            parts.push(Md::word("pending_footer").after("-# "));
        }
    }
    Laid {
        components: json!([text_display(Md::lines(parts))]),
        plain: Outgoing::composed(plain.text),
    }
}

// ---- the readable text

/// The words of laid-out components as the person reads them, without markup; folded ones too.
pub(super) fn readable(components: &Value) -> String {
    fn walk(parts: &Value, out: &mut Vec<String>) {
        for p in parts.as_array().into_iter().flatten() {
            if let Some(text) = p["content"].as_str() {
                out.push(readable_text(text));
            }
            walk(&p["components"], out);
            for item in p["items"].as_array().into_iter().flatten() {
                out.extend(item["label"].as_str().map(str::to_string));
                let mut body = Vec::new();
                walk(&item["components"], &mut body);
                // A description that is only the first words of the text is not said twice.
                let text = body.join(" ").replace('\n', " ");
                if let Some(d) = item["description"].as_str()
                    && !text.starts_with(d.trim_end_matches('…'))
                {
                    out.push(d.to_string());
                }
                out.append(&mut body);
            }
        }
    }
    let mut out = Vec::new();
    walk(components, &mut out);
    out.join("\n")
}

/// The words of one text of this module, without its markup.
pub(super) fn readable_text(md: &str) -> String {
    md.lines()
        .map(|line| {
            let line = ["### ", "## ", "-# ", "> "]
                .iter()
                .find_map(|m| line.strip_prefix(m))
                .unwrap_or(line);
            let (mut out, mut chars) = (String::new(), line.chars().peekable());
            while let Some(c) = chars.next() {
                match c {
                    '\\' => out.extend(chars.next()),
                    '*' if chars.peek() == Some(&'*') => {
                        chars.next();
                    }
                    c => out.push(c),
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::{Pending, Words};
    use proptest::prelude::*;

    #[test]
    fn every_text_of_a_card_is_drawn_as_written_or_the_card_has_no_pin_buttons() {
        let plain = item(1, "answer", "/a を読ませますか？").pending;
        assert!(drawn_as_written(&plain));
        let texts: [fn(&mut Pending) -> &mut Option<String>; 10] = [
            |p| &mut p.heading,
            |p| &mut p.project,
            |p| &mut p.recommended_answer,
            |p| &mut p.words.question,
            |p| &mut p.words.if_yes,
            |p| &mut p.words.if_no,
            |p| &mut p.words.recommend,
            |p| &mut p.words.why,
            |p| &mut p.words.background,
            |p| &mut p.words.original,
        ];
        for (n, text) in texts.into_iter().enumerate() {
            for bad in ["/a  b", "/a\u{200b}b", "/❤\u{fe0f}"] {
                let mut p = plain.clone();
                *text(&mut p) = Some(bad.into());
                assert!(!drawn_as_written(&p), "text {n}: {bad:?}");
            }
        }
        // These two are drawn on one line.
        for text in &texts[1..3] {
            let mut p = plain.clone();
            *text(&mut p) = Some("a\nb".into());
            assert!(!drawn_as_written(&p));
        }
    }

    pub(super) fn item(id: i64, part: &'static str, text: &str) -> Item {
        let t = || Some(text.to_string());
        let answer = part == "answer";
        Item {
            pending: Pending {
                part,
                id,
                task_id: t(),
                project: t(),
                age_s: Some(60),
                version: "v".into(),
                asked_at: None,
                issue_at: None,
                recommended_answer: t().filter(|_| answer),
                stop_kind: None,
                heading: t().filter(|_| answer),
                issue: None,
                words: Words {
                    plain: answer,
                    question: t(),
                    subject: t().filter(|_| !answer),
                    if_yes: t(),
                    if_no: t(),
                    recommend: t().filter(|_| answer),
                    why: t().filter(|_| answer),
                    background: t().filter(|_| answer),
                    original: t().filter(|_| answer),
                    checks: t().filter(|_| !answer),
                    warnings: t().filter(|_| !answer),
                },
            },
            affects: Some(usize::MAX),
            alone: Some(usize::MAX),
        }
    }

    /// The observations of `items`, all new.
    fn seen(items: &[Item]) -> Vec<Observed> {
        let of = |i: &Item| Observed {
            id: i.pending.id,
            part: i.pending.part.into(),
            version: i.pending.version.clone(),
        };
        items.iter().map(of).collect()
    }

    fn alone(item: Item, why: &BTreeMap<i64, String>) -> Layout {
        let new = seen(std::slice::from_ref(&item));
        Layout::pending(&[item], &new, why)
    }

    pub(super) fn buttons() -> Vec<Button> {
        super::super::later::buttons(i64::MAX)
    }

    pub(super) fn plain() -> Outgoing {
        Outgoing {
            text: "plain".into(),
            buttons: buttons(),
        }
    }

    /// Discord's limits, on every part of the message.
    pub(super) fn check(components: &Value) -> Result<(), TestCaseError> {
        let parts = components.as_array().unwrap();
        prop_assert!(fits(parts), "{:?}", measure(parts));
        let mut left: Vec<&Value> = parts.iter().collect();
        while let Some(p) = left.pop() {
            if p["type"] == 10 {
                prop_assert!(!p["content"].as_str().unwrap().is_empty());
            }
            left.extend(p["components"].as_array().into_iter().flatten());
            for item in p["items"].as_array().into_iter().flatten() {
                for key in ["label", "description"] {
                    if let Some(s) = item[key].as_str() {
                        prop_assert!((1..=LABEL_LIMIT).contains(&units(s)), "{s}");
                    }
                }
                left.extend(item["components"].as_array().unwrap());
            }
        }
        Ok(())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(60))]

        #[test]
        fn every_layout_and_its_stand_in_keep_discords_limits(
            text in "(?s).{0,200}", times in 1usize..30, count in 1i64..9, new in 1i64..9,
        ) {
            let text = text.repeat(times);
            let items: Vec<Item> = (1..=count)
                .map(|id| item(id, ["answer", "merge", "hand_merge"][id as usize % 3], &text))
                .collect();
            let new = seen(&items[..new.min(count) as usize]);
            let why = new.iter().map(|o| (o.id, text.clone())).collect();
            let waiting = Layout::pending(&items, &new, &why);
            for layout in [waiting.gone("12月24日 15:10".into()), waiting] {
                check(&layout.laid(plain()).components)?;
                prop_assert!(units(&layout.stand_in(buttons()).text) <= PLAIN_LIMIT);
                let stored = layout.stored().unwrap();
                prop_assert_eq!(Layout::read(&stored), Some(layout));
            }
        }

        /// With the answer buttons, in each state of a press; a card that was closed keeps its
        /// frame, or nothing would say what became of the press.
        #[test]
        fn a_dm_with_answer_buttons_keeps_discords_limits(
            text in "(?s).{0,120}", times in 1usize..4, count in 1i64..6, state in 0usize..9,
            pressed in 0usize..8, switched_off in any::<bool>(), by_pin in 0u8..64,
        ) {
            let text = text.repeat(times);
            let items: Vec<Item> = (1..=count).map(|id| item(id, "answer", &text)).collect();
            let offer = |i: &Item| {
                // Some by a press, some with the PIN, by the bit of the entry.
                let by_pin = by_pin >> i.pending.id & 1 == 1;
                let version = Some("v".into());
                (i.pending.id, Offer { version, by_button: !by_pin, by_pin })
            };
            let mut layout = Layout::pending(&items, &seen(&items), &BTreeMap::new());
            let cards = layout.offer(&items.iter().map(offer).collect());
            let read = Layout::read(&layout.stored().unwrap());
            prop_assert_eq!(read.as_ref(), Some(&layout));
            let state = Pressing::ALL[state];
            // Any of them, by its bit: one may be pressed on another DM.
            for (_, card) in cards.iter().enumerate().filter(|(n, _)| pressed >> n & 1 == 1) {
                let at = "12月24日 14:05".into();
                layout.show(&card.name, Press { state, yes: true, at });
            }
            if switched_off {
                layout.take_buttons_off();
            }
            let closed = layout.cards.iter().filter(|c| c.closed().is_some()).count();
            for drawn in [layout.gone("12月24日 15:10".into()), layout] {
                let components = drawn.laid(plain()).components;
                check(&components)?;
                let said = readable(&components);
                // A card with PIN buttons has nothing cut or left out.
                for frame in components.as_array().unwrap() {
                    let json = frame.to_string();
                    if json.contains("kureha:answer-pin:") {
                        for cut in ["laid_cut", "laid_question_cut", "laid_original_left_out"] {
                            prop_assert!(!json.contains(&Md::word(cut).0), "{cut}: {json}");
                        }
                    }
                }
                // One line of these in each frame of a closed card.
                let heads = ["回答済み：", "に送っています", "は記録していません", "されたかどうか"];
                let told = said.lines().filter(|l| heads.iter().any(|h| l.contains(h))).count();
                prop_assert_eq!(told, closed, "{}", said);
                let least = least(Some(&drawn), drawn.state != State::Waiting, plain());
                check(&least.components)?;
            }
        }

        #[test]
        fn escaped_words_read_back_and_hold_no_bare_mark(text in "[ -~あ𠮷]{0,80}") {
            let part = Part::of(Some(&text), 1000);
            let shown = fitted(&part, "", 1000).text.0;
            prop_assert_eq!(readable_text(&shown), part.text);
            let mut chars = shown.chars();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    chars.next();
                } else {
                    prop_assert!(!"*_~`|>#[]()<:".contains(c), "{shown}");
                }
            }
        }
    }

    /// With the record's life on each button, sent and edited (kureha#460).
    #[test]
    fn a_list_keeps_the_byte_limit_with_what_its_buttons_grow_by() {
        use super::super::life::signed;
        let laid_out = |size: usize| {
            let text = "あ".repeat(size);
            let items: Vec<Item> = (1..=6).map(|id| item(id, "answer", &text)).collect();
            let offer = |i: &Item| {
                let (version, by_pin) = (Some("v".into()), i.pending.id % 2 == 0);
                let by_button = !by_pin;
                let offer = Offer {
                    version,
                    by_button,
                    by_pin,
                };
                (i.pending.id, offer)
            };
            let mut layout = Layout::pending(&items, &seen(&items), &BTreeMap::new());
            layout.offer(&items.iter().map(offer).collect());
            layout
        };
        let bytes = |laid: &Laid| serde_json::to_vec(&laid.components).unwrap().len();
        let both = |list: &Laid| [None, Some(1)].map(|id| signed(id, list.clone()));
        let mut uncounted = 0;
        for size in (100..400).step_by(20) {
            let list = laid_out(size).laid(plain());
            for sent in both(&list) {
                assert!(bytes(&sent) > bytes(&list), "{size}: no button");
                assert!(bytes(&sent) <= BYTE_LIMIT, "{size}");
            }
            let grows = ids(list.components.as_array().unwrap()) * super::super::life::ADDED;
            assert_eq!(bytes(&signed(None, list.clone())), bytes(&list) + grows);
            uncounted = uncounted.max(bytes(&list) + 2 * grows);
        }
        // So near the limit that the count matters.
        assert!(uncounted > BYTE_LIMIT, "{uncounted}");

        // Where the last frame does not fit, only what Discord documents holds. No entry tried here
        // gets there, so it is laid out that way directly.
        let layout = laid_out(300);
        let one: Vec<&Card> = layout.cards.iter().take(1).collect();
        let components = layout.with_frames(&one, &buttons(), true, fits).unwrap();
        let list = Laid {
            components: Value::Array(components),
            plain: plain(),
        };
        assert!(bytes(&list) > BYTE_LIMIT);
        for sent in both(&list) {
            check(&sent.components).unwrap();
        }
    }

    /// The longest single entry of each kind: the frame stands, whole but for its long parts.
    #[test]
    fn the_longest_entry_still_has_its_frame() {
        for part in ["answer", "merge", "hand_merge"] {
            for text in ["*".repeat(9000), "あ\n".repeat(3000), "𠮷".repeat(9000)] {
                let why = BTreeMap::from([(1, text.clone())]);
                let layout = alone(item(1, part, &text), &why);
                assert!(!layout.cards[0].whole);
                let laid = layout.laid(plain()).components;
                assert_eq!(laid[1]["type"], 17, "{part}");
                let stand_in = layout.stand_in(buttons()).text;
                assert!(stand_in.contains("「いいえ」なら"), "{part}: {stand_in}");
                let gone = layout.gone("12月24日 15:10".into());
                assert_eq!(gone.laid(plain()).components[0]["type"], 17, "{part}");
                assert!(gone.stand_in(Vec::new()).text.contains("残っていません"));
            }
        }
    }

    /// It is brought once, so no edit of its message takes it off: not with the result of a yes or
    /// no, not once a newer DM has the entry or makiba has it no longer, and not in the forms that
    /// go when Discord refuses a layout (kureha#276).
    #[test]
    fn an_explanation_stays_on_its_card_whatever_became_of_the_entry() {
        let text = "理由は二つあります。";
        let entry = item(1, "answer", "x");
        assert_eq!(Layout::explained(&entry, "\u{202e}\u{200b} \n", None), None);
        let mut fresh = Layout::explained(&entry, text, None).unwrap();
        let offer = Offer {
            version: Some("v".into()),
            by_button: true,
            by_pin: false,
        };
        let name = &fresh.offer(&BTreeMap::from([(1, offer)]))[0].name;
        let mut moved = fresh.clone();
        moved.show_asking(name, Asking::Newer);
        assert!(moved.cards[0].moved());
        let mut layouts = vec![moved];
        layouts.extend(Pressing::ALL.map(|state| {
            let mut layout = fresh.clone();
            let at = "12月24日 14:05".into();
            let yes = true;
            layout.show(name, Press { state, yes, at });
            layout
        }));
        layouts.push(fresh);
        for waiting in layouts {
            for drawn in [waiting.gone("12月24日 15:10".into()), waiting] {
                let gone = drawn.state != State::Waiting;
                let least = least(Some(&drawn), gone, plain()).components;
                check(&least).unwrap();
                let nothing_left = Md::word("laid_gone_all").0;
                let untouched = drawn.cards[0].closed().is_none();
                assert_eq!(
                    least.to_string().contains(&nothing_left),
                    gone && untouched,
                    "{least}"
                );
                let forms = [
                    readable(&drawn.laid(plain()).components),
                    drawn.stand_in(Vec::new()).text,
                    readable(&least),
                ];
                for form in forms {
                    assert!(form.contains(text), "{drawn:?}: {form}");
                }
            }
        }
    }

    /// The smallest edit has no buttons, so it names none to press again.
    #[test]
    fn the_smallest_edit_asks_for_no_second_press_for_an_explanation() {
        let mut layout = alone(item(1, "answer", "x"), &BTreeMap::new());
        layout.cards[0].explain = Some("5f0c".into());
        let asking = Asking::Asked {
            state: Pressing::NotSent,
            at: "12月24日 14:05".into(),
        };
        layout.show_asking("5f0c", asking);
        let said = |components: &Value| components.to_string();
        let whole = said(&layout.laid(plain()).components);
        assert!(whole.contains(&Md::word("explain_not_sent").0), "{whole}");
        let least = said(&least(Some(&layout), false, plain()).components);
        assert!(!least.contains(&Md::word("explain_not_sent").0), "{least}");
        assert!(
            least.contains(&Md::word("explain_not_sent_off").0),
            "{least}"
        );
    }

    #[test]
    fn a_cut_names_what_is_shown_and_what_is_missing() {
        let part = Part::of(Some("一二三\n\n 四五 \n六"), 100);
        assert_eq!((part.text.as_str(), part.total), ("一二三\n四五\n六", 8));
        let all = fitted(&part, "> ", 100);
        assert_eq!(all.text.0, "> 一二三\n> 四五\n> 六");
        assert_eq!((all.kept, all.lines, all.whole), (8, 3, true));
        let some = fitted(&part, "> ", 10);
        assert_eq!(some.text.0, "> 一二三\n> 四…");
        assert_eq!((some.kept, some.lines, some.whole), (5, 1, false));
        // Cut when it was kept: its end is not the text's end.
        let kept = fitted(&Part::of(Some("一二三四"), 2), "", 100);
        assert_eq!((kept.text.0.as_str(), kept.whole), ("一二…", false));
    }

    #[test]
    fn a_stored_layout_of_another_version_does_not_read() {
        let mut layout = alone(item(1, "answer", "x"), &BTreeMap::new());
        layout.form = FORM + 1;
        assert_eq!(Layout::read(&layout.stored().unwrap()), None);
        assert_eq!(Layout::read("{"), None);
    }

    /// One whose counts do not fit its cards would end the one sender task when drawn.
    #[test]
    fn a_stored_layout_whose_counts_do_not_add_up_does_not_read() {
        let good = alone(item(1, "answer", "x"), &BTreeMap::new());
        assert_eq!(Layout::read(&good.stored().unwrap()).as_ref(), Some(&good));
        let mut fewer = good.clone();
        fewer.total = 0;
        let mut twice = good.clone();
        twice.total = 2;
        twice.cards.push(good.cards[0].clone());
        for bad in [fewer, twice] {
            assert_eq!(Layout::read(&bad.stored().unwrap()), None);
        }
    }

    fn drawn(item: Item, why: &str) -> (String, String) {
        let why = BTreeMap::from([(1, why.to_string())]);
        let layout = alone(item, &why);
        let laid = readable(&layout.laid(plain()).components);
        (laid, layout.stand_in(buttons()).text)
    }

    #[test]
    fn a_merge_keeps_every_line_of_its_question_and_its_subject() {
        let mut merge = item(1, "merge", "x");
        merge.pending.words.question = Some("よいですか？\n対象： a.py".into());
        merge.pending.words.subject = Some("送料の計算".into());
        let (laid, stand_in) = drawn(merge.clone(), "");
        for text in [&laid, &stand_in] {
            for part in ["よいですか？", "a.py", "送料の計算"] {
                assert!(text.contains(part), "{part}: {text}");
            }
        }
        merge.pending.words.question = None;
        let (laid, stand_in) = drawn(merge, "");
        assert!(laid.contains("送料の計算") && stand_in.contains("送料の計算"));
    }

    /// The question is left out only where the heading says it in sight.
    #[test]
    fn a_heading_that_is_cut_does_not_stand_for_the_question() {
        let mut asked = item(1, "answer", "x");
        asked.pending.words.plain = false;
        asked.pending.words.question = Some("消してよいですか？".into());
        for (before, times) in [(0, 1), (300, 2), (500, 1)] {
            let heading = format!("{}消してよいですか？", "あ".repeat(before));
            asked.pending.heading = Some(heading);
            let (laid, stand_in) = drawn(asked.clone(), "");
            assert_eq!(
                laid.matches("消してよいですか？").count(),
                times,
                "{before}"
            );
            assert_eq!(stand_in.matches("消してよいですか？").count(), 1);
        }
    }

    #[test]
    fn the_stand_in_says_what_it_leaves_out_and_the_page_text_keeps_the_folds_words() {
        let mut asked = item(1, "answer", "x");
        asked.pending.words.background = Some("背景の文".into());
        let (laid, stand_in) = drawn(asked, "今夜までです");
        for part in ["背景（4文字）", "元の質問と背景", "AI の見立ては"] {
            assert!(stand_in.contains(part), "{part}: {stand_in}");
        }
        assert!(laid.contains("回答は、この元の質問への回答になります"));
        assert_eq!(laid.matches("背景の文").count(), 1, "{laid}");
    }

    #[test]
    fn with_several_entries_each_frame_says_that_the_original_is_not_here() {
        let items = [item(1, "answer", "x"), item(2, "answer", "x")];
        let layout = Layout::pending(&items, &seen(&items), &BTreeMap::new());
        let laid = readable(&layout.laid(plain()).components);
        let said = "元の質問と背景（原文）は、ここに出していません";
        assert_eq!(laid.matches(said).count(), 2, "{laid}");
    }

    /// makiba's lists can share an id: only the entry that was not there before is new.
    #[test]
    fn a_new_entry_that_shares_the_id_of_an_old_one_is_the_only_new_one() {
        let items = [item(7, "answer", "x"), item(7, "merge", "x")];
        let layout = Layout::pending(&items, &seen(&items[1..]), &BTreeMap::new());
        let new: Vec<bool> = layout.cards.iter().map(|c| c.new).collect();
        assert_eq!(new, [false, true]);
        assert_eq!((layout.new, layout.put_off), (1, 1));
    }

    /// In the short form a heading is cut sooner, so it may lose the question it stood for.
    #[test]
    fn the_short_form_says_when_its_cut_title_lost_the_question() {
        let mut asked = item(1, "answer", "x");
        asked.pending.words.plain = false;
        asked.pending.words.question = Some("消してよいですか？".into());
        let said = "ここに出していない行が1行";
        for (before, laid, plain) in [(0, false, false), (150, false, true), (220, true, true)] {
            let heading = format!("{}消してよいですか？", "あ".repeat(before));
            asked.pending.heading = Some(heading);
            let card = Card::of(1, &asked, false, false, None);
            assert_eq!(card.short(&LAID).0.contains(said), laid, "{before}");
            assert_eq!(card.short(&PLAIN).0.contains(said), plain, "{before}");
        }
    }
}
