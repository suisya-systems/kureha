//! The DMs of drafts, sends and the partner's notices, laid out (kureha#274).
//!
//! A [`Sheet`] is one such DM without its buttons: a frame whose first line says the state in
//! words. That line's mark gives the frame its colour, so the two never tell different states.
//! Its sentences are the ones of the plain text ([`Sentence`]); words from outside go in escaped,
//! as in every layout.
//!
//! Only what a restart or a later edit draws again is stored, as [`Kept`]: a refusal to draft and
//! a partner's notice. A sheet of the send gate is never stored, nor are its words: a warning
//! quotes the reasons of the checks, which can quote any mail (kureha#205).

use super::{
    COMPONENT_LIMIT, FORM, Laid, Md, OVER, Outside, PLAIN_LIMIT, Part, ROW_LIMIT, TEXT_LIMIT,
    WAITING, escaped, fitted, frame, measure, separator, text_display, units,
};
use crate::bot::event::Outgoing;
use crate::bot::text;
use crate::proposal::Proposal;
use jiff::civil::Time;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const WARNED: u32 = 0xE6_7E22;
const DONE: u32 = 0x2D_9D5C;
const ACCEPTED: u32 = 0xF1_C40F;
const PARTNER: u32 = 0x9B_59B6;

/// The most characters of recipients, a subject and a check's reason that are shown where they
/// need not be whole, as in the plain texts.
const TO: usize = 300;
const SUBJECT: usize = 200;
const REASON: usize = 200;

/// The most of a partner's notice that is kept: items, and characters of each of their texts.
const ITEMS: usize = 20;
const DECIDE: usize = 300;
const WHY: usize = 400;
/// The most characters of a partner's plain text shown when its stored form does not read.
const BODY: usize = 1500;

// ---- sentences

/// A value kureha itself puts into a sentence; words from outside are none.
pub(in crate::bot) enum Hole {
    N(i64),
    /// Send numbers.
    Numbers(Vec<i64>),
    At(Time),
    Word(&'static str),
    /// The codes of characters, each once.
    Codes(Vec<char>),
}

/// The code of `c`, as a person can look it up.
pub(in crate::bot) fn code(c: char) -> String {
    format!("U+{:04X}", u32::from(c))
}

/// Fixed text with values of kureha's own, the same in a plain text and in a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::bot) struct Sentence(String);

impl Sentence {
    pub(in crate::bot) fn of(ja: &'static str, holes: Vec<(&str, Hole)>) -> Sentence {
        let holes: Vec<(&str, String)> = holes
            .into_iter()
            .map(|(name, hole)| {
                let value = match hole {
                    Hole::N(n) => n.to_string(),
                    Hole::Numbers(all) => all
                        .iter()
                        .map(|n| format!("#{n}"))
                        .collect::<Vec<_>>()
                        .join("、"),
                    Hole::At(t) => t.strftime("%H:%M").to_string(),
                    Hole::Word(w) => w.to_string(),
                    Hole::Codes(all) => {
                        let mut codes: Vec<String> = Vec::new();
                        for code in all.into_iter().map(code) {
                            if !codes.contains(&code) {
                                codes.push(code);
                            }
                        }
                        codes.join("、")
                    }
                };
                (name, value)
            })
            .collect();
        Sentence(text::filled(ja, &holes))
    }

    pub(in crate::bot) fn word(ja: &'static str) -> Sentence {
        Sentence(ja.to_string())
    }

    /// This one and `next`, each on lines of its own.
    pub(in crate::bot) fn then(self, next: Sentence) -> Sentence {
        Sentence(format!("{}\n{}", self.0, next.0))
    }

    /// This one with `next` right behind it.
    pub(in crate::bot) fn with(self, next: &'static str) -> Sentence {
        Sentence(format!("{}{next}", self.0))
    }

    pub(in crate::bot) fn plain(&self) -> String {
        self.0.clone()
    }

    fn md(self) -> Md {
        Md(self.0)
    }
}

// ---- what a person would not see

/// Where a text stands.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::bot) enum Place {
    /// On one line: a subject, recipients.
    Line,
    /// In the code block of a draft's body.
    Body,
}

/// Whether `c` is a sign that is drawn as text until U+FE0F makes it an emoji (Unicode's `Emoji`
/// without `Emoji_Presentation`). Behind any other sign that selector changes nothing.
fn takes_emoji_selector(c: char) -> bool {
    matches!(c, '\u{a9}' | '\u{ae}' | '\u{203c}' | '\u{2049}' | '\u{2122}' | '\u{2139}'
        | '\u{2194}'..='\u{2199}' | '\u{21a9}' | '\u{21aa}' | '\u{2328}' | '\u{23cf}'
        | '\u{23ed}'..='\u{23ef}' | '\u{23f1}' | '\u{23f2}' | '\u{23f8}'..='\u{23fa}'
        | '\u{24c2}' | '\u{25aa}' | '\u{25ab}' | '\u{25b6}' | '\u{25c0}' | '\u{25fb}'
        | '\u{25fc}' | '\u{2600}'..='\u{2604}' | '\u{260e}' | '\u{2611}' | '\u{2618}'
        | '\u{261d}' | '\u{2620}' | '\u{2622}' | '\u{2623}' | '\u{2626}' | '\u{262a}'
        | '\u{262e}' | '\u{262f}' | '\u{2638}'..='\u{263a}' | '\u{2640}' | '\u{2642}'
        | '\u{265f}' | '\u{2660}' | '\u{2663}' | '\u{2665}' | '\u{2666}' | '\u{2668}'
        | '\u{267b}' | '\u{267e}' | '\u{2692}' | '\u{2694}'..='\u{2697}' | '\u{2699}'
        | '\u{269b}' | '\u{269c}' | '\u{26a0}' | '\u{26a7}' | '\u{26b0}' | '\u{26b1}'
        | '\u{26c8}' | '\u{26cf}' | '\u{26d1}' | '\u{26d3}' | '\u{26e9}' | '\u{26f0}'
        | '\u{26f1}' | '\u{26f4}' | '\u{26f7}'..='\u{26f9}' | '\u{2702}' | '\u{2708}'
        | '\u{2709}' | '\u{270c}' | '\u{270d}' | '\u{270f}' | '\u{2712}' | '\u{2714}'
        | '\u{2716}' | '\u{271d}' | '\u{2721}' | '\u{2733}' | '\u{2734}' | '\u{2744}'
        | '\u{2747}' | '\u{2763}' | '\u{2764}' | '\u{27a1}' | '\u{2934}' | '\u{2935}'
        | '\u{2b05}'..='\u{2b07}' | '\u{3030}' | '\u{303d}' | '\u{3297}' | '\u{3299}'
        | '\u{1f170}' | '\u{1f171}' | '\u{1f17e}' | '\u{1f17f}' | '\u{1f202}' | '\u{1f237}'
        | '\u{1f321}' | '\u{1f324}'..='\u{1f32c}' | '\u{1f336}' | '\u{1f37d}' | '\u{1f396}'
        | '\u{1f397}' | '\u{1f399}'..='\u{1f39b}' | '\u{1f39e}' | '\u{1f39f}'
        | '\u{1f3cb}'..='\u{1f3ce}' | '\u{1f3d4}'..='\u{1f3df}' | '\u{1f3f3}' | '\u{1f3f5}'
        | '\u{1f3f7}' | '\u{1f43f}' | '\u{1f441}' | '\u{1f4fd}' | '\u{1f549}' | '\u{1f54a}'
        | '\u{1f56f}' | '\u{1f570}' | '\u{1f573}'..='\u{1f579}' | '\u{1f587}'
        | '\u{1f58a}'..='\u{1f58d}' | '\u{1f590}' | '\u{1f5a5}' | '\u{1f5a8}' | '\u{1f5b1}'
        | '\u{1f5b2}' | '\u{1f5bc}' | '\u{1f5c2}'..='\u{1f5c4}' | '\u{1f5d1}'..='\u{1f5d3}'
        | '\u{1f5dc}'..='\u{1f5de}' | '\u{1f5e1}' | '\u{1f5e3}' | '\u{1f5e8}' | '\u{1f5ef}'
        | '\u{1f5f3}' | '\u{1f5fa}' | '\u{1f6cb}' | '\u{1f6cd}'..='\u{1f6cf}'
        | '\u{1f6e0}'..='\u{1f6e5}' | '\u{1f6e9}' | '\u{1f6f0}' | '\u{1f6f3}')
}

/// The joined emoji that are taken as seen, each complete as Unicode has it; `+` stands for
/// U+200D. A closed list of common ones, with those that [`joined_emoji`] makes of the lists
/// below: what is not on it counts as hidden, and such a draft is approved on the page.
const JOINED: &[&str] = &[
    "❤\u{fe0f}+🔥",
    "❤\u{fe0f}+🩹",
    "🏳\u{fe0f}+🌈",
    "🏳\u{fe0f}+⚧\u{fe0f}",
    "🏴+☠\u{fe0f}",
    "👁\u{fe0f}+🗨\u{fe0f}",
    "😶+🌫\u{fe0f}",
    "😮+💨",
    "😵+💫",
    "🐕+🦺",
    "🐈+⬛",
    "🐻+❄\u{fe0f}",
    "🧑+🤝+🧑",
    "👩+❤\u{fe0f}+👨",
    "👨+❤\u{fe0f}+👨",
    "👩+❤\u{fe0f}+👩",
    "👩+❤\u{fe0f}+💋+👨",
    "👨+❤\u{fe0f}+💋+👨",
    "👩+❤\u{fe0f}+💋+👩",
    "👨+👦",
    "👨+👧",
    "👨+👦+👦",
    "👨+👧+👦",
    "👨+👧+👧",
    "👩+👦",
    "👩+👧",
    "👩+👦+👦",
    "👩+👧+👦",
    "👩+👧+👧",
    "👨+👩+👦",
    "👨+👩+👧",
    "👨+👩+👦+👦",
    "👨+👩+👧+👦",
    "👨+👩+👧+👧",
    "👨+👨+👦",
    "👨+👨+👧",
    "👨+👨+👦+👦",
    "👨+👨+👧+👦",
    "👨+👨+👧+👧",
    "👩+👩+👦",
    "👩+👩+👧",
    "👩+👩+👦+👦",
    "👩+👩+👧+👦",
    "👩+👩+👧+👧",
];

/// A grown person, of any skin tone, joined with one of [`THINGS`]: at work, or with their hair.
const GROWN: &[&str] = &["👨", "👩", "🧑"];
const THINGS: &[&str] = &[
    "⚕\u{fe0f}",
    "⚖\u{fe0f}",
    "✈\u{fe0f}",
    "🌾",
    "🍳",
    "🍼",
    "🎓",
    "🎤",
    "🎨",
    "🏫",
    "🏭",
    "💻",
    "💼",
    "🔧",
    "🔬",
    "🚀",
    "🚒",
    "🦯",
    "🦼",
    "🦽",
    "🦰",
    "🦱",
    "🦲",
    "🦳",
];

/// A person who does something, of any skin tone, joined with one of [`SIGNS`].
const ACTING: &[&str] = &[
    "🏃", "🏄", "🏊", "👮", "👱", "👳", "👷", "💁", "💂", "💆", "💇", "🙅", "🙆", "🙇", "🙋", "🙍",
    "🙎", "🚣", "🚴", "🚵", "🚶", "🤦", "🤷", "🤸", "🤹",
];
const SIGNS: &[&str] = &["♀\u{fe0f}", "♂\u{fe0f}"];

/// How many characters the joined emoji at the start of `text` has, if one of the lists is there
/// as a whole. A joiner before it or behind it is no part of it; a skin tone right behind it is
/// its last person's, and makes it another emoji, which is on no list.
fn joined_emoji(text: &[char]) -> Option<usize> {
    let tone = |i: usize| matches!(text.get(i), Some('\u{1f3fb}'..='\u{1f3ff}'));
    listed_emoji(text).filter(|length| !tone(*length))
}

/// The listed emoji that `text` starts with, whatever stands behind it.
fn listed_emoji(text: &[char]) -> Option<usize> {
    let starts = |text: &[char], entry: &str| {
        let entry = entry.chars().map(|c| if c == '+' { '\u{200d}' } else { c });
        let length = entry.clone().count();
        (text.len() >= length && entry.eq(text[..length].iter().copied())).then_some(length)
    };
    // The longest: a family's list entry may start another's.
    if let Some(length) = JOINED.iter().filter_map(|e| starts(text, e)).max() {
        return Some(length);
    }
    let toned = matches!(text.get(1), Some('\u{1f3fb}'..='\u{1f3ff}'));
    let joiner = 1 + usize::from(toned);
    if text.get(joiner) != Some(&'\u{200d}') {
        return None;
    }
    let rest = &text[joiner + 1..];
    [(GROWN, THINGS), (ACTING, SIGNS)]
        .iter()
        .filter(|(first, _)| first.iter().any(|f| starts(text, f).is_some()))
        .find_map(|(_, second)| second.iter().find_map(|s| starts(rest, s)))
        .map(|length| joiner + 1 + length)
}

/// The characters of `s` that show nothing, or that turn the order of others, so that what is
/// read is not what is recorded, each with the byte it starts at. Line breaks and tabs are none in
/// a body. A joiner is none only inside a whole [`joined_emoji`], U+FE0F also behind a sign that
/// [`takes_emoji_selector`] and in a keycap. Every other joiner or selector counts as hidden, also
/// where it may change what is drawn (between letters, the variant of an ideograph): whether the
/// person would see that is not known here.
///
/// Held against Unicode 18.0.0: every `Default_Ignorable_Code_Point` is found. Unicode names no
/// wider property of what shows nothing, so the rest is chosen one by one: the Egyptian hieroglyph
/// controls and their mirroring mark, the Khitan filler, the null notehead, the Brahmi number
/// joiner. Left out on purpose: the spaces (a gap the person sees), the signs that span the digits
/// after them (drawn), and the invisible stackers (ordinary spelling in Khmer, Burmese and others).
pub(in crate::bot) fn hidden_in(s: &str, place: Place) -> Vec<(usize, char)> {
    let (starts, chars): (Vec<usize>, Vec<char>) = s.char_indices().unzip();
    let mut found = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if let Some(length) = joined_emoji(&chars[i..]) {
            i += length;
            continue;
        }
        if unseen(&chars, i, place) {
            found.push((starts[i], chars[i]));
        }
        i += 1;
    }
    found
}

/// Whether `s` has a character that [`hidden_in`] finds.
fn hides(s: &str, place: Place) -> bool {
    !hidden_in(s, place).is_empty()
}

/// Whether `c`, a character that [`hidden_in`] found, is a joiner or a variant selector: some
/// languages and names use these rightly, so the page may approve a draft with one it marked
/// (kureha#281). A draft with any other is approved nowhere. The one list of the two kinds.
pub(in crate::bot) fn may_stay(c: char) -> bool {
    matches!(c, '\u{200c}' | '\u{200d}'
        // Unicode's `Variation_Selector`.
        | '\u{180b}'..='\u{180d}' | '\u{180f}' | '\u{fe00}'..='\u{fe0f}'
        | '\u{e0100}'..='\u{e01ef}')
}

/// Whether the character at `i`, in no joined emoji, is one that [`hidden_in`] looks for.
fn unseen(chars: &[char], i: usize, place: Place) -> bool {
    match chars[i] {
        '\n' | '\t' => place == Place::Line,
        '\r' => place == Place::Line || chars.get(i + 1) != Some(&'\n'),
        '\u{fe0f}' => {
            let keycap = chars.get(i + 1) == Some(&'\u{20e3}');
            let shaped =
                |c: char| takes_emoji_selector(c) || (keycap && matches!(c, '0'..='9' | '#' | '*'));
            i == 0 || !shaped(chars[i - 1])
        }
        '\u{ad}'
        | '\u{34f}'
        | '\u{61c}'
        | '\u{115f}'
        | '\u{1160}'
        | '\u{17b4}'
        | '\u{17b5}'
        | '\u{180b}'..='\u{180f}'
        | '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}'
        | '\u{2800}'
        | '\u{3164}'
        | '\u{fe00}'..='\u{fe0e}'
        | '\u{feff}'
        | '\u{ffa0}'
        | '\u{fff0}'..='\u{fffb}'
        | '\u{1107f}'
        | '\u{13430}'..='\u{13440}'
        | '\u{16fe4}'
        | '\u{1bca0}'..='\u{1bca3}'
        | '\u{1d159}'
        | '\u{1d173}'..='\u{1d17a}'
        | '\u{e0000}'..='\u{e0fff}' => true,
        c => c.is_control(),
    }
}

/// Whether a draft shows its reader something else than what an approval would record.
pub(in crate::bot) fn draft_hides(subject: Option<&str>, to: &str, body: &str) -> bool {
    hides(subject.unwrap_or_default(), Place::Line)
        || hides(to, Place::Line)
        || hides(body, Place::Body)
}

// ---- drawing

/// The colour of a frame whose state line starts with this mark.
fn colour(state: &Md) -> u32 {
    match state.0.chars().next() {
        Some('🔵') => WAITING,
        Some('🟡') => ACCEPTED,
        Some('🟢') => DONE,
        Some('🟠') => WARNED,
        Some('🟣') => PARTNER,
        _ => OVER,
    }
}

/// The frame of a DM: its state line and the lines of `head` in one text, then `rest`.
fn framed(state: Md, head: Vec<Md>, rest: Vec<Value>) -> Vec<Value> {
    let colour = colour(&state);
    let mut first = vec![state.after("-# ")];
    first.extend(head);
    let mut parts = vec![text_display(Md::lines(first))];
    parts.extend(rest);
    vec![frame(colour, parts)]
}

/// Whether `parts` are within Discord's limits, with a row of `buttons` below them.
fn fits(parts: &[Value], buttons: usize) -> bool {
    let (n, size) = measure(parts);
    n + 1 + buttons <= COMPONENT_LIMIT && size <= TEXT_LIMIT
}

/// `part` on one line, at most `max` units of it; the words for none when it is blank.
fn line(part: &Part, max: usize) -> Md {
    if part.is_empty() {
        return Md::word("sheet_none");
    }
    let one = Part {
        text: part.text.replace('\n', " "),
        total: part.total,
    };
    Md(fitted(&one, "", max).text.0)
}

/// `raw` as it is, neither cleaned nor cut.
fn whole(raw: &str) -> Part {
    if raw.trim().is_empty() {
        return Part::default();
    }
    Part {
        text: raw.to_string(),
        total: raw.chars().count(),
    }
}

fn labelled(name: &str, hole: &str, md: Md) -> Md {
    Md::fixed(name, vec![(hole, super::Hole::Md(md))])
}

/// Whom a send goes to, and its subject.
pub(in crate::bot) struct About {
    to: Part,
    subject: Part,
}

impl About {
    pub(in crate::bot) fn of(to: &str, subject: Option<&str>) -> About {
        About {
            to: Part::of(Some(to), TO),
            subject: Part::of(subject, SUBJECT),
        }
    }

    // Escaping at most doubles a text.
    fn lines(&self) -> [Md; 2] {
        [
            labelled("sheet_to", "to", line(&self.to, 2 * TO)),
            labelled("sheet_subject", "subject", line(&self.subject, 2 * SUBJECT)),
        ]
    }
}

/// What a check found.
pub(in crate::bot) struct Finding<'a> {
    pub(in crate::bot) check: &'a str,
    pub(in crate::bot) reason: &'a str,
}

/// The findings, every check named whole and at most `room` units of each reason.
fn findings(all: &[Finding], room: usize) -> Value {
    let mut lines = vec![Md::word("sheet_findings")];
    for f in all {
        let name = Outside(escaped(f.check).concat());
        lines.push(Md::fixed(
            "sheet_check",
            vec![("check", super::Hole::Out(name))],
        ));
        let reason = f.reason.split_whitespace().collect::<Vec<_>>().join(" ");
        let reason = Part::of(Some(&reason), REASON);
        if room > 0 && !reason.is_empty() {
            lines.push(Md::quoted(fitted(&reason, "> ", room).text));
        }
    }
    text_display(Md::lines(lines))
}

/// How an act of the person's, or a send, stands.
#[derive(Debug, Clone, Copy)]
pub(in crate::bot) enum State {
    Approved,
    NotApproved,
    NoPage,
    Queued(i64),
    Cancelled(i64),
    /// Whether it was recorded is not known.
    Unknown(i64),
    Sent(i64),
    NotSent,
    NotCancelled,
    Dismissed,
    NotDismissed,
    Answered,
    NotAnswered,
}

impl State {
    fn line(self) -> Md {
        let (name, n) = match self {
            State::Approved => ("sheet_approved", None),
            State::NotApproved => ("sheet_not_approved", None),
            State::NoPage => ("sheet_no_page", None),
            State::Queued(n) => ("sheet_queued", Some(n)),
            State::Cancelled(n) => ("sheet_cancelled", Some(n)),
            State::Unknown(n) => ("sheet_unknown", Some(n)),
            State::Sent(n) => ("sheet_sent", Some(n)),
            State::NotSent => ("sheet_not_sent", None),
            State::NotCancelled => ("sheet_not_cancelled", None),
            State::Dismissed => ("sheet_dismissed", None),
            State::NotDismissed => ("sheet_not_dismissed", None),
            State::Answered => ("sheet_answered", None),
            State::NotAnswered => ("sheet_not_answered", None),
        };
        let n = n.map(|n| ("n", super::Hole::Md(Md(n.to_string()))));
        Md::fixed(name, n.into_iter().collect())
    }
}

/// One DM, drawn, without its buttons.
#[derive(Debug, Clone)]
pub(in crate::bot) struct Sheet {
    parts: Vec<Value>,
    /// What goes out when Discord refuses the layout, where that is not the plain text as it is.
    stand_in: Option<String>,
    page: bool,
}

impl Sheet {
    fn of(parts: Vec<Value>) -> Sheet {
        Sheet {
            parts,
            stand_in: None,
            page: false,
        }
    }

    /// Whether its words may be kept beside the notice, for the page. Only the partner's are.
    pub(in crate::bot) fn page(&self) -> bool {
        self.page
    }

    /// The message as laid out. `plain` carries its buttons, and is what a Discord without
    /// layouts shows.
    pub(in crate::bot) fn laid(&self, plain: Outgoing) -> Laid {
        let mut parts = self.parts.clone();
        parts.extend(super::button_rows(&plain.buttons));
        Laid {
            components: Value::Array(parts),
            plain,
        }
    }

    /// The plain message that goes out once Discord refused the layout of `plain`.
    pub(in crate::bot) fn stand_in(&self, plain: Outgoing) -> Outgoing {
        match &self.stand_in {
            Some(text) => Outgoing {
                text: text.clone(),
                ..plain
            },
            None => plain,
        }
    }

    /// A draft with its whole body, as an approval records it. `None` when a frame cannot show
    /// the subject, the recipients and the body whole: then no DM of it may approve.
    pub(in crate::bot) fn draft(subject: Option<&str>, to: &str, body: &str) -> Option<Sheet> {
        // Discord drops the first line breaks of a code block, and an empty one is none.
        let blank = body.trim().is_empty() || body.starts_with(['\n', '\r']);
        if blank || body.contains("```") || draft_hides(subject, to, body) {
            return None;
        }
        let subject = line(&whole(subject.unwrap_or_default()), usize::MAX);
        let to = line(&whole(to), usize::MAX);
        let parts = framed(
            Md::word("sheet_draft"),
            vec![subject.after("## "), labelled("sheet_to", "to", to)],
            vec![
                separator(),
                text_display(Md::lines(vec![
                    Md::word("sheet_body"),
                    Md(format!("```\n{body}\n```")),
                ])),
                text_display(Md::word("sheet_draft_footer").after("-# ")),
            ],
        );
        fits(&parts, ROW_LIMIT).then(|| Sheet::of(parts))
    }

    /// A draft a DM cannot show whole: `why`, and no body.
    pub(in crate::bot) fn draft_left_out(about: &About, why: Sentence) -> Sheet {
        let [to, _] = about.lines();
        Sheet::of(framed(
            Md::word("sheet_draft"),
            vec![line(&about.subject, 2 * SUBJECT).after("## "), to],
            vec![
                separator(),
                text_display(why.md()),
                text_display(Md::word("sheet_draft_footer").after("-# ")),
            ],
        ))
    }

    fn send(state: &str, title: &str, about: &About, rest: Vec<Value>) -> Sheet {
        let mut head = vec![Md::word(title).after("## ")];
        head.extend(about.lines());
        let mut parts = vec![separator()];
        parts.extend(rest);
        Sheet::of(framed(Md::word(state), head, parts))
    }

    /// The offer to send an approved reply; `how` says what the button does.
    pub(in crate::bot) fn offer(about: &About, how: Sentence) -> Sheet {
        Self::send(
            "sheet_offer",
            "sheet_offer_title",
            about,
            vec![text_display(how.md())],
        )
    }

    /// The most of the checks' reasons `draw` has room for, every check named; `None` when not
    /// even the names fit.
    fn with_findings(all: &[Finding], draw: impl Fn(Value) -> Sheet) -> Option<Sheet> {
        [2 * REASON, REASON, REASON / 2, REASON / 4, 0]
            .into_iter()
            .map(|room| draw(findings(all, room)))
            .find(|s| fits(&s.parts, ROW_LIMIT))
    }

    /// The warning of the checks over an approved reply. What they found stands in a part of its
    /// own, apart from kureha's sentences `what` and `how`. `None` when it cannot name each
    /// check.
    pub(in crate::bot) fn warning(
        about: &About,
        all: &[Finding],
        what: Sentence,
        how: Sentence,
    ) -> Option<Sheet> {
        Self::with_findings(all, |found| {
            Self::send(
                "sheet_warning",
                "sheet_warning_title",
                about,
                vec![
                    found,
                    separator(),
                    text_display(what.clone().then(how.clone()).md()),
                ],
            )
        })
    }

    /// An approved reply that cannot be sent, `why`, and what the checks found, if any did.
    pub(in crate::bot) fn refused(about: &About, all: &[Finding], why: Sentence) -> Sheet {
        let draw = |found: Option<Value>| {
            let mut rest = vec![text_display(why.clone().md())];
            if let Some(found) = found {
                rest.extend([separator(), found]);
            }
            Self::send("sheet_refused", "sheet_refused_title", about, rest)
        };
        if all.is_empty() {
            return draw(None);
        }
        Self::with_findings(all, |found| draw(Some(found))).unwrap_or_else(|| draw(None))
    }

    /// What became of a press or a send, in one sentence below its state.
    pub(in crate::bot) fn said(state: State, sentence: Sentence) -> Sheet {
        Sheet::of(framed(state.line(), vec![sentence.md()], Vec::new()))
    }

    /// The link to a page at `addr`. It alone goes in as it is, so that it can be opened: the
    /// program built it.
    pub(in crate::bot) fn link(sentence: Sentence, addr: &str, token: &str) -> (String, Sheet) {
        let text = format!("{}http://{addr}/?t={token}", sentence.0);
        let sheet = Sheet::of(framed(
            Md::word("sheet_page"),
            vec![Md(text.clone())],
            Vec::new(),
        ));
        (text, sheet)
    }

    /// A partner's message whose stored form does not read, from its plain text.
    pub(in crate::bot) fn partner_unread(body: &str) -> Sheet {
        let body = Part::of(Some(body), BODY);
        let words = |max| {
            if body.is_empty() {
                Md::word("sheet_none")
            } else {
                Md::quoted(fitted(&body, "> ", max).text)
            }
        };
        let state = || Md::word("sheet_partner");
        let head = units(&state().0) + 4;
        Sheet {
            parts: framed(state(), vec![words(2 * BODY)], Vec::new()),
            stand_in: Some(Md::lines(vec![state().after("-# "), words(PLAIN_LIMIT - head)]).0),
            page: true,
        }
    }

    /// The smallest form of a partner's message once the person answered it: what it is edited
    /// to when Discord refuses its own layout, so that its buttons go in any case.
    pub(in crate::bot) fn partner_answered() -> Sheet {
        Sheet {
            page: true,
            ..Sheet::of(framed(
                Md::word("sheet_partner"),
                vec![Md::word("sheet_partner_answered")],
                Vec::new(),
            ))
        }
    }
}

// ---- what is stored

/// Why no draft could be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::bot) enum NoDraft {
    NoSource,
    Expired,
    Model,
    Unreadable,
    MethodForgotten,
    SourceForgotten,
    Store,
}

impl NoDraft {
    pub(in crate::bot) fn sentence(self, matter: i64) -> Sentence {
        let ja = match self {
            NoDraft::NoSource => const { text::fixed("draft_no_source") },
            NoDraft::Expired => const { text::fixed("draft_expired") },
            NoDraft::Model => const { text::fixed("draft_model") },
            NoDraft::Unreadable => const { text::fixed("draft_unreadable") },
            NoDraft::MethodForgotten => const { text::fixed("draft_method_forgotten") },
            NoDraft::SourceForgotten => const { text::fixed("draft_source_forgotten") },
            NoDraft::Store => const { text::fixed("draft_store") },
        };
        Sentence::of(ja, vec![("n", Hole::N(matter))])
    }
}

/// One thing the partner puts in front of the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Item {
    decide: Part,
    why: Part,
}

/// The data of a sheet that is drawn again later, as `notice.layout` holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::bot) struct Kept(Data);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Data {
    NoDraft {
        why: NoDraft,
        matter: i64,
        subject: Part,
    },
    /// `total` counts the items that are not kept too.
    Partner { items: Vec<Item>, total: usize },
}

#[derive(Serialize, Deserialize)]
struct Stored {
    form: u32,
    sheet: Kept,
}

impl Kept {
    pub(in crate::bot) fn no_draft(why: NoDraft, matter: i64, subject: &str) -> Kept {
        Kept(Data::NoDraft {
            why,
            matter,
            subject: Part::of(Some(subject), SUBJECT),
        })
    }

    pub(in crate::bot) fn partner(kept: &[Proposal]) -> Kept {
        Kept(Data::Partner {
            items: kept
                .iter()
                .take(ITEMS)
                .map(|p| Item {
                    decide: Part::of(Some(&p.decide), DECIDE),
                    why: Part::of(Some(&p.why_now), WHY),
                })
                .collect(),
            total: kept.len(),
        })
    }

    pub(in crate::bot) fn stored(&self) -> Option<String> {
        serde_json::to_string(&Stored {
            form: FORM,
            sheet: self.clone(),
        })
        .ok()
    }

    /// A stored one; `None` when it does not read, or is of another version.
    pub(in crate::bot) fn read(stored: &str) -> Option<Kept> {
        let stored: Stored = serde_json::from_str(stored).ok()?;
        let adds_up = match &stored.sheet.0 {
            Data::NoDraft { .. } => true,
            Data::Partner { items, total } => !items.is_empty() && items.len() <= *total,
        };
        (stored.form == FORM && adds_up).then_some(stored.sheet)
    }

    pub(in crate::bot) fn sheet(&self) -> Sheet {
        match &self.0 {
            Data::NoDraft {
                why,
                matter,
                subject,
            } => {
                let subject = line(subject, 2 * SUBJECT);
                Sheet::of(framed(
                    Md::word("sheet_no_draft"),
                    vec![
                        Md::word("sheet_no_draft_title").after("## "),
                        labelled("sheet_subject", "subject", subject),
                    ],
                    vec![separator(), text_display(why.sentence(*matter).md())],
                ))
            }
            Data::Partner { items, total } => partner(items, *total),
        }
    }
}

/// The partner's message: marked as the AI's words, as many items as fit, whole or cut with a
/// mark, and how many are left out.
fn partner(items: &[Item], total: usize) -> Sheet {
    let item = |i: &Item, room: usize| {
        let mut lines = vec![Md(format!("**{}**", line(&i.decide, room).0))];
        if !i.why.is_empty() {
            lines.push(Md::quoted(fitted(&i.why, "> ", room).text));
        }
        Md::lines(lines)
    };
    let more = |n: usize| {
        (total > n).then(|| {
            Md::fixed("sheet_partner_more", vec![("n", super::Hole::N(total - n))]).after("-# ")
        })
    };
    let drawn = |n: usize| {
        let mut rest = Vec::new();
        for (k, i) in items.iter().take(n).enumerate() {
            if k > 0 {
                rest.push(separator());
            }
            rest.push(text_display(item(i, 2 * WHY)));
        }
        if let Some(more) = more(n) {
            rest.extend([separator(), text_display(more)]);
        }
        framed(Md::word("sheet_partner"), Vec::new(), rest)
    };
    let plain = |n: usize| {
        let mut lines = vec![Md::word("sheet_partner").after("-# ")];
        lines.extend(items.iter().take(n).map(|i| item(i, WHY)));
        lines.extend(more(n));
        Md::lines(lines).0
    };
    let most = |fits: &dyn Fn(usize) -> bool| (0..=items.len()).rev().find(|n| fits(*n));
    // "Useful" and "not needed" stand below it.
    let laid = most(&|n| fits(&drawn(n), 2)).unwrap_or(0);
    let bare = most(&|n| units(&plain(n)) <= PLAIN_LIMIT).unwrap_or(0);
    Sheet {
        parts: drawn(laid),
        stand_in: Some(plain(bare)),
        page: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The state line's text and the colour of the one frame of `sheet`.
    fn state_of(sheet: &Sheet) -> (String, u64) {
        let frame = &sheet.parts[0];
        let text = frame["components"][0]["content"].as_str().unwrap();
        let line = text.lines().next().unwrap().to_string();
        (line, frame["accent_color"].as_u64().unwrap())
    }

    #[test]
    fn the_colour_of_a_frame_and_the_mark_of_its_state_belong_together() {
        let word = || Sentence::word(text::fixed("send_check"));
        let about = About::of("ann@example.com", Some("s"));
        let found = [Finding {
            check: "c",
            reason: "r",
        }];
        let states = [
            State::Approved,
            State::NotApproved,
            State::NoPage,
            State::Queued(1),
            State::Cancelled(1),
            State::Unknown(1),
            State::Sent(1),
            State::NotSent,
            State::NotCancelled,
            State::Dismissed,
            State::NotDismissed,
            State::Answered,
            State::NotAnswered,
        ];
        let mut sheets: Vec<Sheet> = states.into_iter().map(|s| Sheet::said(s, word())).collect();
        sheets.extend([
            Sheet::draft(Some("s"), "ann@example.com", "b").unwrap(),
            Sheet::draft_left_out(&about, word()),
            Sheet::offer(&about, word()),
            Sheet::warning(&about, &found, word(), word()).unwrap(),
            Sheet::refused(&about, &found, word()),
            Sheet::link(word(), "127.0.0.1:1", "t").1,
            Kept::no_draft(NoDraft::Model, 1, "s").sheet(),
            Sheet::partner_unread("b"),
            Sheet::partner_answered(),
        ]);
        for sheet in &sheets {
            let (line, colour) = state_of(sheet);
            let want = match line.trim_start_matches("-# ").chars().next().unwrap() {
                '🔵' => 0x58_65F2,
                '🟡' => 0xF1_C40F,
                '🟢' => 0x2D_9D5C,
                '🟠' => 0xE6_7E22,
                '🟣' => 0x9B_59B6,
                '⚪' => 0x80_848E,
                other => panic!("no colour for {other:?} of {line:?}"),
            };
            assert_eq!(colour, want, "{line}");
        }
    }

    #[test]
    fn a_draft_over_the_frames_limit_has_no_frame() {
        assert!(Sheet::draft(None, "ann@example.com", &"あ".repeat(3800)).is_some());
        assert!(Sheet::draft(None, "ann@example.com", &"あ".repeat(4000)).is_none());
    }

    #[test]
    fn a_character_that_is_not_seen_is_found_and_emoji_and_letters_are_not() {
        for shown in [
            "一行目\n二行目\r\n\t三行目",
            "👩\u{200d}👩\u{200d}👧 と ❤\u{fe0f}\u{200d}🔥",
            "1\u{fe0f}\u{20e3} 葛 می خواهم क्ष",
            "👩🏽\u{200d}⚕\u{fe0f} 🏳\u{fe0f}\u{200d}🌈 🤷🏻\u{200d}♂\u{fe0f} 👨\u{200d}💻",
            "👩\u{200d}❤\u{fe0f}\u{200d}💋\u{200d}👨 👁\u{fe0f}\u{200d}🗨\u{fe0f}",
            "👨\u{200d}👩\u{200d}👧\u{200d}👦👨\u{200d}👩\u{200d}👧",
        ] {
            assert!(!hides(shown, Place::Body), "{shown:?}");
        }
        for shown in ["👩\u{200d}👧", "👩🏽\u{200d}💻 ❤\u{fe0f}"] {
            assert!(!hides(shown, Place::Line), "{shown:?}");
        }
        let unseen = [
            "a\u{202e}b",
            "a\u{200b}b",
            "a\u{200d}b",
            "a\u{ad}b",
            "a\rb",
            "a\u{0}b",
            "a\u{feff}",
            "a\u{e0041}",
            "a\u{2028}b",
            "a\u{fe0f}",
            // Selectors that change nothing where they stand, and a second one.
            "a\u{e0100}b",
            "あ\u{e0100}",
            "葛\u{e0100}\u{e0101}",
            "1\u{fe0f}2",
            "─\u{fe0f}",
            "→\u{200d}→",
            "a\u{e01f0}",
            "a\u{e0080}",
            "a\u{1bca0}",
            // No emoji, one that a selector does not change, and two that do not join.
            "\u{1f322}\u{fe0f}",
            "😀\u{fe0f}",
            "❤\u{fe0e}",
            "😀\u{200d}😀",
            // Joined emoji that are reversed, not finished, or go on behind their end.
            "👦\u{200d}👨",
            "👩\u{200d}❤\u{fe0f}",
            "👩\u{200d}❤\u{fe0f} 👨",
            "👩\u{200d}",
            "\u{200d}👩",
            "👩\u{200d}👩\u{200d}💻",
            "👩\u{200d}💻\u{200d}👩",
            "👩\u{200d}👩\u{200d}👧\u{200d}",
            "👩\u{200d}\u{200d}💻",
            "👩\u{200c}💻",
            "👩🏽🏽\u{200d}💻",
            "👩\u{200d}⚕",
            // A skin tone behind a listed one makes another, which is not on the list.
            "👩\u{200d}❤\u{fe0f}\u{200d}👨🏻",
            "👨\u{200d}👩\u{200d}👧🏽",
            "🧑\u{200d}🤝\u{200d}🧑🏿",
            "👩🏽\u{200d}💻🏽",
            // A joiner between letters, whether it changes them or not.
            "١\u{200c}٢",
            "د\u{200c}ه",
            "م\u{200d}ن",
            "क\u{200c}ष",
            "می\u{200c}خواهم",
            "क्\u{200d}ष",
            "क्\u{200c}A",
            // The selector of an ideograph's variant, registered or not.
            "葛\u{e0100}",
            "葛\u{e01ef}",
            "\u{2ffff}\u{e0100}",
        ];
        for place in [Place::Body, Place::Line] {
            let passed: Vec<_> = unseen.iter().filter(|s| !hides(s, place)).collect();
            assert!(passed.is_empty(), "taken as seen: {passed:?}");
        }
        assert!(hides("a\nb", Place::Line));
        // The subject and the recipients are held to it as the body is.
        let unseen = "葛\u{e0100}";
        assert!(!draft_hides(Some("葛"), "葛", "葛"));
        assert!(draft_hides(Some(unseen), "葛", "葛"));
        assert!(draft_hides(Some("葛"), unseen, "葛"));
        assert!(draft_hides(Some("葛"), "葛", unseen));
    }

    #[test]
    fn each_joined_emoji_of_the_lists_is_found_whole() {
        let whole = |s: &str| {
            let chars: Vec<char> = s.chars().collect();
            assert_eq!(joined_emoji(&chars), Some(chars.len()), "{s:?}");
            assert!(!hides(s, Place::Line), "{s:?}");
        };
        for entry in JOINED {
            whole(&entry.replace('+', "\u{200d}"));
        }
        for tone in ["", "🏻", "🏿"] {
            for (persons, seconds) in [(GROWN, THINGS), (ACTING, SIGNS)] {
                for person in persons {
                    for second in seconds {
                        whole(&format!("{person}{tone}\u{200d}{second}"));
                    }
                }
            }
        }
    }

    #[test]
    fn a_partners_items_fill_the_frame_beside_its_two_buttons() {
        let item = |n: usize| Item {
            decide: Part::of(Some(&format!("{n}番")), DECIDE),
            why: Part::default(),
        };
        let shown = |total: usize| {
            let items: Vec<Item> = (0..total).map(item).collect();
            let sheet = partner(&items, total);
            // A row and two buttons go below it.
            assert!(measure(&sheet.parts).0 + 3 <= COMPONENT_LIMIT);
            let text = super::super::readable(&Value::Array(sheet.parts));
            (text.matches('番').count(), text.contains("ほか"))
        };
        assert_eq!(shown(18), (18, false));
        assert_eq!(shown(19), (17, true));
    }

    #[test]
    fn a_warning_names_every_check_or_has_no_frame() {
        let about = About::of("ann@example.com", Some("s"));
        let word = || Sentence::word(text::fixed("send_check"));
        let names: Vec<String> = (0..40).map(|n| format!("{n}{}", "検".repeat(40))).collect();
        let reason = "理".repeat(500);
        let of = |n: usize| -> Vec<Finding> {
            let names = names.iter().take(n);
            names
                .map(|check| Finding {
                    check,
                    reason: &reason,
                })
                .collect()
        };
        let sheet = Sheet::warning(&about, &of(40), word(), word()).unwrap();
        let text = super::super::readable(&Value::Array(sheet.parts));
        assert!(names.iter().all(|n| text.contains(n)));
        let many: Vec<Finding> = of(40).into_iter().chain(of(40)).chain(of(40)).collect();
        assert!(Sheet::warning(&about, &many, word(), word()).is_none());
    }

    #[test]
    fn what_is_stored_of_a_sheet_and_of_a_layout_do_not_read_as_each_other() {
        let stored = Kept::no_draft(NoDraft::Model, 1, "s").stored().unwrap();
        assert!(Kept::read(&stored).is_some());
        assert!(super::super::Layout::read(&stored).is_none());
        for other in [
            "",
            "{}",
            r#"{"form":2,"sheet":{"Partner":{"items":[],"total":0}}}"#,
        ] {
            assert!(Kept::read(other).is_none(), "{other}");
        }
    }
}
