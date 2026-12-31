//! The card of a decision (kureha#355, `gate/decision.rs`). Every part of the decision stands on it
//! whole or there is no card ([`fits_whole`]), escaped; every other word is an entry of the text table.
//! A draft that may take the place of an older decision shows that one whole too, or does not ask
//! (kureha#455).

use super::{
    Hole, Laid, Md, OVER, Part, SENDING, TAKEN, button_rows, fits, fits_sent, frame, inline,
    quoted, text_display,
};
use crate::bot::decision::State;
use crate::bot::event::{Button, Outgoing};
use serde_json::Value;

/// What a card is drawn from. The texts are as [`tidy`] left them.
#[derive(Clone, Copy)]
pub(in crate::bot) struct View<'a> {
    pub(in crate::bot) id: i64,
    pub(in crate::bot) state: State,
    pub(in crate::bot) title: &'a str,
    pub(in crate::bot) what: &'a str,
    /// Empty: no reason was given.
    pub(in crate::bot) why: &'a str,
    pub(in crate::bot) words: &'a [String],
    pub(in crate::bot) decided_on: &'a str,
    pub(in crate::bot) until: Option<&'a str>,
    /// The number of the one it replaced.
    pub(in crate::bot) replaced: Option<i64>,
    /// The number of the one that replaced it.
    pub(in crate::bot) replaced_by: Option<i64>,
    /// The number of the one that it may take the place of, when both do not fit on one card.
    pub(in crate::bot) unasked: Option<i64>,
}

/// `text` as a card shows it: no line without words, no white space beyond one space.
pub(in crate::bot) fn tidy(text: &str) -> String {
    whole(text).text
}

fn whole(text: &str) -> Part {
    Part::of(Some(text), usize::MAX)
}

/// `text` escaped, on one line.
fn one(text: &str) -> Hole {
    inline(&whole(text), usize::MAX)
}

fn number(id: i64) -> Hole {
    Hole::Md(Md(id.to_string()))
}

fn state_line(view: &View) -> (u32, Md) {
    let (colour, words) = match view.state {
        State::Draft => (SENDING, Md::word("decision_draft")),
        State::Confirmed => (TAKEN, Md::word("decision_confirmed")),
        State::Replaced => (OVER, replaced_line(view.replaced_by)),
        State::Declined => (OVER, Md::word("decision_declined")),
        State::Forgotten => (OVER, Md::word("decision_forgotten")),
    };
    (colour, words.after("-# "))
}

fn replaced_line(by: Option<i64>) -> Md {
    match by {
        Some(by) => Md::fixed("decision_replaced_by", vec![("by", number(by))]),
        None => Md::word("decision_replaced"),
    }
}

/// `state`, then every part of the decision.
fn parts(view: &View, state: Md) -> Vec<Md> {
    let title = vec![("id", number(view.id)), ("title", one(view.title))];
    vec![
        state,
        Md::fixed("decision_title", title).after("## "),
        Md::word("decision_what"),
        quoted(&whole(view.what), usize::MAX),
        Md::word("decision_why"),
        match view.why {
            "" => Md::word("decision_no_why"),
            why => quoted(&whole(why), usize::MAX),
        },
        Md::fixed("decision_day", vec![("day", one(view.decided_on))]),
        match view.until {
            Some(day) => Md::fixed("decision_until", vec![("day", one(day))]),
            None => Md::word("decision_no_until"),
        },
        match view.words {
            [] => Md::word("decision_no_words"),
            words => Md::fixed("decision_words", vec![("words", one(&words.join("、")))]),
        },
    ]
}

/// The card; of a decision whose texts are gone, its number and state.
pub(in crate::bot) fn card(view: &View, buttons: Vec<Button>) -> Laid {
    let mut parts = vec![framed(view)];
    parts.extend(button_rows(&buttons));
    laid(view, parts)
}

fn laid(view: &View, parts: Vec<Value>) -> Laid {
    Laid {
        components: Value::Array(parts),
        plain: Outgoing::composed(sentence(view.id, view.state)),
    }
}

fn framed(view: &View) -> Value {
    let (colour, state) = state_line(view);
    let mut lines;
    if view.state.has_text() {
        lines = parts(view, state);
        if let Some(old) = view.replaced {
            let line = Md::fixed("decision_replaces", vec![("old", number(old))]);
            lines.push(line.after("-# "));
        }
        if view.state == State::Draft {
            lines.push(Md::word("decision_look").after("-# "));
            if let Some(old) = view.unasked {
                lines.push(Md::fixed("decision_unasked", vec![("old", number(old))]));
            }
        }
    } else {
        let id = vec![("id", number(view.id))];
        lines = vec![state, Md::fixed("decision_number", id).after("## ")];
    }
    frame(colour, vec![text_display(Md::lines(lines))])
}

/// The card of the draft `view` that asks whether it takes the place of `old`, both whole; `None` when
/// Discord would not take that in one message.
pub(in crate::bot) fn asking(view: &View, old: &View, buttons: &[Button]) -> Option<Laid> {
    let was = Md::word("decision_before").after("-# ");
    let was = frame(TAKEN, vec![text_display(Md::lines(parts(old, was)))]);
    let both = || vec![("id", number(view.id)), ("old", number(old.id))];
    let mut lines: Vec<Md> = [
        "decision_asks",
        "decision_asks_swap",
        "decision_asks_keep",
        "decision_asks_drop",
    ]
    .into_iter()
    .map(|name| Md::fixed(name, both()))
    .collect();
    if let Some(day) = view.until {
        let mut holes = both();
        holes.push(("day", one(day)));
        lines.push(Md::fixed("decision_asks_end", holes));
    }
    let mut parts = vec![framed(view), was, text_display(Md::lines(lines))];
    parts.extend(button_rows(buttons));
    fits_sent(&parts).then(|| laid(view, parts))
}

/// Whether the card shows all of `view` in every state it can come to.
pub(in crate::bot) fn fits_whole(view: &View) -> bool {
    State::ALL.into_iter().all(|state| {
        let view = View { state, ..*view };
        // The buttons have no text that counts, and are fewer than there is room for.
        let laid = card(&view, Vec::new());
        laid.components.as_array().is_some_and(|parts| fits(parts))
    })
}

/// The number and the state in one sentence, with no word of the decision.
pub(in crate::bot) fn sentence(id: i64, state: State) -> String {
    let name = match state {
        State::Draft => "decision_short_draft",
        State::Confirmed => "decision_short_confirmed",
        State::Replaced => "decision_short_replaced",
        State::Declined => "decision_short_declined",
        State::Forgotten => "decision_short_forgotten",
    };
    Md::fixed(name, vec![("id", number(id))]).0
}

/// [`sentence`], laid out: what stands in place of a card whose edit Discord refused.
pub(in crate::bot) fn least(id: i64, state: State) -> Laid {
    let text = sentence(id, state);
    Laid {
        components: Value::Array(vec![text_display(Md(text.clone()))]),
        plain: Outgoing::composed(text),
    }
}
