//! The list of what the person asked to be told of (kureha#379, `bot/remind.rs`), a page at a time:
//! each reminder with its number, its time and its words, and its buttons under it. The words are whole
//! where Discord takes them so; a page of long ones cuts each at the same length, and the plain form
//! cuts them shorter. Every other word is an entry of the text table.

use super::{
    BUTTON_LIMIT, Dm, Hole, Laying, Md, PLAIN_LIMIT, Part, WAITING, button_rows, fits_sent, frame,
    quoted, text_display, units,
};
use crate::bot::awaited::escape_cut;
use crate::bot::event::{Button, Outgoing};
use serde_json::Value;

/// The most units of one reminder's words: 300 characters, each escaped or of two units.
const WHOLE: usize = 1200;
/// The least a cut leaves of them, and the characters the plain form shows.
const LEAST: usize = 60;
/// By how much each try to fit cuts them further.
const STEP: usize = 20;

/// A reminder as the list shows it.
pub(in crate::bot) struct Entry {
    pub(in crate::bot) number: usize,
    /// When it is told or was, in words of the text table.
    pub(in crate::bot) when: String,
    /// The person's own words.
    pub(in crate::bot) body: String,
    pub(in crate::bot) buttons: Vec<Button>,
}

/// One page of the `total` reminders; `pages` lead to the page before and after it.
pub(in crate::bot) fn list(total: usize, entries: &[Entry], pages: Vec<Button>) -> Dm {
    list_with(total, 0, entries, pages)
}

/// The same, where `gone` deleted reminders that can still be taken back stand behind them (kureha#493).
pub(in crate::bot) fn list_with(
    total: usize,
    gone: usize,
    entries: &[Entry],
    pages: Vec<Button>,
) -> Dm {
    let title = match (total, gone) {
        (0, 0) => Md::word("remind_list_none"),
        (n, 0) => Md::fixed("remind_list", vec![("n", Hole::N(n))]),
        (0, n) => Md::fixed("remind_list_gone", vec![("n", Hole::N(n))]),
        (n, gone) => Md::fixed(
            "remind_list_both",
            vec![("n", Hole::N(n)), ("gone", Hole::N(gone))],
        ),
    };
    let numbered = |e: &Entry| format!("**{}.** {}", e.number, e.when);
    let parts = |most: usize| {
        let mut parts = vec![text_display(title.clone().after("### "))];
        for e in entries {
            let body = quoted(&Part::of(Some(&e.body), WHOLE), most);
            parts.push(text_display(Md::lines(vec![Md(numbered(e)), body])));
            parts.extend(button_rows(&e.buttons));
        }
        if entries.is_empty() {
            parts.push(text_display(Md::word("remind_example")));
        }
        parts.extend(button_rows(&pages));
        vec![frame(WAITING, parts)]
    };
    let mut most = WHOLE;
    let mut laid = parts(most);
    while !fits_sent(&laid) && most > LEAST {
        most = (most - STEP).max(LEAST);
        laid = parts(most);
    }

    let mut lines = vec![title.0];
    for e in entries {
        lines.push(format!("{} — {}", numbered(e), escape_cut(&e.body, LEAST)));
    }
    if entries.is_empty() {
        lines.push(Md::word("remind_example").0);
    }
    let text = lines.join("\n");
    debug_assert!(units(&text) <= PLAIN_LIMIT, "{text}");
    let mut buttons: Vec<Button> = entries.iter().flat_map(|e| e.buttons.clone()).collect();
    buttons.extend(pages);
    debug_assert!(buttons.iter().all(|b| units(&b.label) <= BUTTON_LIMIT));
    Dm {
        plain: Outgoing { text, buttons },
        laying: Laying::Drawn(Box::new(Value::Array(laid))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A full page of the longest words, whatever they are made of, goes out in both forms, with the
    /// life on each button.
    #[test]
    fn a_full_page_of_the_longest_words_fits() {
        let button = |n: usize| Button {
            custom_id: format!("kureha:remind:list:delete:{n}:{}", "f".repeat(32)),
            label: format!("{n} 済んだ"),
        };
        let page = |body: &str| {
            let entry = |n: usize| Entry {
                number: 1000 + n,
                when: "2027年12月31日（金）23:59 に、もう一度お知らせします".into(),
                body: body.into(),
                buttons: vec![button(n), button(n), button(n)],
            };
            let entries: Vec<Entry> = (0..5).map(entry).collect();
            list(1005, &entries, vec![button(1), button(2)])
        };
        for body in ["*", "あ", "\"", "𝟘", "x"] {
            let dm = page(&body.repeat(300));
            assert_eq!(dm.plain.buttons.len(), 17);
            assert!(units(&dm.plain.text) <= PLAIN_LIMIT);
            let laid = dm.laying.laid(dm.plain).unwrap();
            assert!(fits_sent(laid.components.as_array().unwrap()), "{body}");
        }
        // Ordinary words stand whole.
        let whole = "あ".repeat(100);
        let dm = page(&whole);
        let laid = dm.laying.laid(dm.plain).unwrap().components.to_string();
        assert_eq!(laid.matches(&whole).count(), 5);
        assert!(!laid.contains('…'));
    }
}
