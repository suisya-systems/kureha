//! The card of a request for new work (kureha#353, `gate/request.rs`), and the DMs that say what became of
//! it ([`told`]). The person's text stands in a code block, as it is handed over: whole or not at all
//! ([`fits_whole`]). Beside that block its beginning is shown escaped, on one line. Every other word is an
//! entry of the text table, with the receiver's name and sentences in its holes, or a sentence that comes
//! with the receiver's list; the words from outside that an answer holds are escaped.

use super::{
    Hole, Laid, Md, OVER, Part, SENDING, TAKEN, UNKNOWN, button_rows, clean_heading, fits, fitted,
    frame, text_display, units,
};
use crate::bot::event::{Button, Outgoing};
use crate::bot::request::{State, Step, Why, Words};
use crate::bot::request_news::{Answer, Named};
use serde_json::Value;

/// The most units of the text's beginning on one line, escaped, with its ellipsis.
const BEGINNING: usize = 120;
/// The most units of the words from outside in an answer's DM, so that it fits as plain text too.
const ANSWER: usize = 1200;
/// The most things an answer's DM names, and the most units of a name with no address.
const NAMED: usize = 10;
const NAME: usize = 200;

/// What a message about a request is drawn from.
pub(in crate::bot) struct View<'a> {
    pub(in crate::bot) id: i64,
    /// The receiver's name.
    pub(in crate::bot) who: &'a str,
    pub(in crate::bot) text: &'a str,
    pub(in crate::bot) taken_out: usize,
    pub(in crate::bot) state: State,
    /// The clock time at which it came to its state.
    pub(in crate::bot) at: String,
    /// The receiver's words, while it is the one that is set.
    pub(in crate::bot) words: Option<&'a Words>,
    /// Where to look when it is not known whether the text arrived, a sentence.
    pub(in crate::bot) look: String,
}

fn own(words: &str) -> Hole {
    Hole::Md(Md(words.to_string()))
}

impl View<'_> {
    /// The entry `name`, with the number, the receiver, the time and where to look in its holes.
    fn md(&self, name: &str) -> Md {
        let holes = vec![
            ("id", own(&self.id.to_string())),
            ("who", own(self.who)),
            ("at", own(&self.at)),
            ("look", own(&self.look)),
        ];
        Md::fixed(name, holes)
    }

    fn state_line(&self) -> (u32, Md) {
        let (colour, name) = match self.state {
            State::Offered => (SENDING, "request_open"),
            State::Calling => (UNKNOWN, "request_calling"),
            State::Held(step) => match step {
                Step::There => (TAKEN, "request_held"),
                Step::Late => (UNKNOWN, "request_late"),
                Step::Taken => (TAKEN, "request_taken"),
                Step::Ended => (TAKEN, "request_answered"),
            },
            State::Refused => (OVER, "request_refused"),
            State::Unknown => (UNKNOWN, "request_unknown"),
            State::Dismissed(why) => (
                OVER,
                match why {
                    Why::Person | Why::Layout => "request_dismissed",
                    Why::Stop => "request_stopped",
                    Why::NotStarted => "request_not_started",
                    Why::Off => "request_off",
                    Why::Erased => "request_ended_erased",
                },
            ),
        };
        (colour, self.md(name).after("-# "))
    }

    fn title(&self) -> Md {
        self.md("request_title").after("## ")
    }
}

/// The card, with the text whole; or, once that was erased, with the words that say so in its place
/// and nothing about a press.
pub(in crate::bot) fn card(view: &View, buttons: Vec<Button>) -> Laid {
    let (colour, state) = view.state_line();
    let mut lines = vec![state, view.title()];
    if view.text.is_empty() {
        lines.push(view.md(match view.state {
            State::Held(_) | State::Unknown => "request_erased_handed",
            _ => "request_erased",
        }));
    } else {
        lines.push(Md(format!("**{}**", view.md("request_whole").0)));
        lines.push(Md(format!("```\n{}\n```", view.text)));
        if view.taken_out > 0 {
            let n = vec![("n", Hole::N(view.taken_out))];
            lines.push(Md::fixed("request_taken_out", n));
        }
        if let Some(words) = view.words {
            let then = vec![("then", own(&words.then))];
            lines.push(Md::fixed("request_for_good", then).after("- "));
            lines.push(Md(words.care.clone()).after("- "));
            lines.push(view.md("request_no_approval").after("- "));
        }
    }
    let mut parts = vec![frame(colour, vec![text_display(Md::lines(lines))])];
    parts.extend(button_rows(&buttons));
    Laid {
        components: Value::Array(parts),
        plain: sentence(view),
    }
}

/// Whether `text` fits its card whole in every state it can come to.
pub(in crate::bot) fn fits_whole(words: &Words, text: &str, taken_out: usize) -> bool {
    State::ALL.into_iter().all(|state| {
        let view = View {
            id: i64::MAX,
            who: &words.name,
            text,
            taken_out,
            state,
            at: "00:00".to_string(),
            words: Some(words),
            // No card says it.
            look: String::new(),
        };
        // The buttons have no text that counts, and are fewer than there is room for.
        let laid = card(&view, Vec::new());
        laid.components.as_array().is_some_and(|parts| fits(parts))
    })
}

/// What stands in place of a card that Discord refused: nothing of the person's text, no button.
pub(in crate::bot) fn sentence(view: &View) -> Outgoing {
    let name = match view.state {
        State::Offered | State::Dismissed(Why::Layout) => "request_short_layout",
        State::Calling => "request_short_calling",
        State::Held(_) => "request_short_held",
        State::Refused => "request_short_refused",
        State::Unknown => "request_short_unknown",
        State::Dismissed(_) => "request_short_dismissed",
    };
    Outgoing::composed(view.md(name).0)
}

/// The same, laid out: a message that was laid out once takes no plain text.
pub(in crate::bot) fn least(view: &View) -> Laid {
    let plain = sentence(view);
    Laid {
        components: Value::Array(vec![text_display(Md(plain.text.clone()))]),
        plain,
    }
}

/// What a DM tells of a request beside its state.
pub(in crate::bot) enum Told {
    /// It is not known whether the text arrived; with the button that hands it over once more.
    Unknown(Option<Button>),
    /// A sentence of kureha's own.
    Fixed(String),
    Answer(Answer),
}

/// The DM that says what became of a request.
pub(in crate::bot) fn told(view: &View, told: Told) -> Laid {
    let (colour, state) = view.state_line();
    let mut lines = vec![state, view.title()];
    let mut buttons = Vec::new();
    match told {
        Told::Unknown(button) => {
            if !view.text.is_empty() {
                let flat = Part::of(Some(&clean_heading(view.text)), usize::MAX);
                let beginning = Md::quoted(fitted(&flat, "", BEGINNING).text);
                lines.push(Md(format!("「{}」", beginning.0)));
            }
            lines.push(view.md(match button {
                Some(_) => "request_unknown_again",
                None => "request_unknown_means",
            }));
            buttons.extend(button);
        }
        Told::Fixed(words) => lines.push(Md(words)),
        Told::Answer(answer) => lines.extend(answered(answer)),
    }
    let text = Md::lines(lines);
    let plain = Outgoing {
        text: text.0.clone(),
        buttons: buttons.clone(),
    };
    let mut parts = vec![frame(colour, vec![text_display(text)])];
    parts.extend(button_rows(&buttons));
    Laid {
        components: Value::Array(parts),
        plain,
    }
}

fn answered(answer: Answer) -> Vec<Md> {
    let fixed = |words: &str| Md(words.to_string());
    match answer {
        Answer::Named {
            head,
            named,
            more,
            foot,
        } => {
            let mut lines = vec![fixed(head)];
            let mut used = 0;
            for one in named.iter().take(NAMED) {
                let line = line(one);
                used += units(&line.0) + 1;
                if used > ANSWER {
                    break;
                }
                lines.push(line);
            }
            let left = named.len() - (lines.len() - 1);
            if left > 0 {
                lines.push(Md(more(left)));
            }
            lines.push(fixed(foot));
            lines
        }
        Answer::Reason {
            head,
            reason,
            cut,
            none,
        } => {
            let reason = Part::of(reason.as_deref(), usize::MAX);
            let mut lines = vec![fixed(head)];
            if reason.is_empty() {
                lines.push(fixed(none));
                return lines;
            }
            let shown = fitted(&reason, "> ", ANSWER);
            lines.push(Md::quoted(shown.text));
            if !shown.whole {
                lines.push(fixed(cut));
            }
            lines
        }
    }
}

fn line(one: &Named) -> Md {
    Md(match &one.at {
        // Only plain characters have an address; of these one alone could be formatting.
        Some(at) => format!("- [{}]({at})", one.name.replace('_', "\\_")),
        None => {
            let name = Part::of(Some(&clean_heading(&one.name)), usize::MAX);
            format!("- {}", Md::quoted(fitted(&name, "", NAME).text).0)
        }
    })
}
