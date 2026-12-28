//! The card of a decision (kureha#355, `gate/decision.rs`). Every part of the decision stands on it
//! whole or there is no card ([`fits_whole`]), escaped; every other word is an entry of the text table.

use super::{
    Hole, Laid, Md, OVER, Part, SENDING, TAKEN, button_rows, fits, frame, inline, quoted,
    text_display,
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

fn state_line(state: State) -> (u32, Md) {
    let (colour, name) = match state {
        State::Draft => (SENDING, "decision_draft"),
        State::Confirmed => (TAKEN, "decision_confirmed"),
        State::Declined => (OVER, "decision_declined"),
        State::Forgotten => (OVER, "decision_forgotten"),
    };
    (colour, Md::word(name).after("-# "))
}

/// The card; of a decision whose texts are gone, its number and state.
pub(in crate::bot) fn card(view: &View, buttons: Vec<Button>) -> Laid {
    let (colour, state) = state_line(view.state);
    let id = ("id", Hole::Md(Md(view.id.to_string())));
    let mut lines = vec![state];
    if view.state.has_text() {
        let title = vec![id, ("title", one(view.title))];
        lines.push(Md::fixed("decision_title", title).after("## "));
        lines.push(Md::word("decision_what"));
        lines.push(quoted(&whole(view.what), usize::MAX));
        lines.push(Md::word("decision_why"));
        lines.push(match view.why {
            "" => Md::word("decision_no_why"),
            why => quoted(&whole(why), usize::MAX),
        });
        lines.push(Md::fixed(
            "decision_day",
            vec![("day", one(view.decided_on))],
        ));
        lines.push(match view.until {
            Some(day) => Md::fixed("decision_until", vec![("day", one(day))]),
            None => Md::word("decision_no_until"),
        });
        lines.push(match view.words {
            [] => Md::word("decision_no_words"),
            words => Md::fixed("decision_words", vec![("words", one(&words.join("、")))]),
        });
        if view.state == State::Draft {
            lines.push(Md::word("decision_look").after("-# "));
        }
    } else {
        lines.push(Md::fixed("decision_number", vec![id]).after("## "));
    }
    let mut parts = vec![frame(colour, vec![text_display(Md::lines(lines))])];
    parts.extend(button_rows(&buttons));
    Laid {
        components: Value::Array(parts),
        plain: Outgoing::composed(sentence(view.id, view.state)),
    }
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
        State::Declined => "decision_short_declined",
        State::Forgotten => "decision_short_forgotten",
    };
    Md::fixed(name, vec![("id", Hole::Md(Md(id.to_string())))]).0
}

/// [`sentence`], laid out: what stands in place of a card whose edit Discord refused.
pub(in crate::bot) fn least(id: i64, state: State) -> Laid {
    let text = sentence(id, state);
    Laid {
        components: Value::Array(vec![text_display(Md(text.clone()))]),
        plain: Outgoing::composed(text),
    }
}
