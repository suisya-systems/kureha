//! The card of a look-up (kureha#319, `gate/job_card.rs`). The person's text stands in a code block, as
//! it is handed over: whole, in both forms of the DM and in every state of the card, or there is no
//! card ([`fits_whole`]). Every other word is an entry of the text table; the numbers are the row's.

use super::{
    Hole, Laid, Md, OVER, PLAIN_LIMIT, SENDING, TAKEN, UNKNOWN, button_rows, fits, frame,
    text_display, units,
};
use crate::bot::event::{Button, Outgoing};
use crate::bot::job::{Room, Shown, Stage};
use crate::bot::money::format_micros;
use serde_json::Value;

/// What a card is drawn from.
pub(in crate::bot) struct View<'a> {
    pub(in crate::bot) card: &'a Shown,
    pub(in crate::bot) room: Room,
    /// Why the last press handed nothing over, as a whole line.
    pub(in crate::bot) pressed: Option<&'a str>,
}

fn own(words: String) -> Hole {
    Hole::Md(Md(words))
}

/// An amount with its currency.
pub(in crate::bot) fn money(micros: i64, currency: &str) -> String {
    format!("{} {currency}", format_micros(micros))
}

fn state_line(card: &Shown) -> (u32, Md) {
    let (colour, name) = match card.stage {
        Stage::Offered if card.cancelled => (OVER, "look_up_dismissed"),
        Stage::Offered => (SENDING, "look_up_open"),
        Stage::Dismissed => (OVER, "look_up_dismissed"),
        Stage::Calling => (UNKNOWN, "look_up_calling"),
        Stage::Unknown => (UNKNOWN, "look_up_unknown"),
        Stage::Cancelled if card.missing => (OVER, "look_up_missing"),
        Stage::Open | Stage::Done | Stage::Failed | Stage::Cancelled => (TAKEN, "look_up_taken"),
        Stage::NotTaken => (OVER, "look_up_not_taken"),
        Stage::Refused => (
            OVER,
            match card.reason.as_deref() {
                Some("limit") => "look_up_refused_limit",
                Some("desk") => "look_up_refused_desk",
                Some("busy") => "look_up_refused_busy",
                _ => "look_up_refused",
            },
        ),
    };
    let rest = vec![("rest", Hole::Md(Md::word("look_up_refused_rest")))];
    (colour, Md::fixed(name, rest))
}

fn words(view: &View) -> (u32, Md) {
    let card = view.card;
    let (colour, state) = state_line(card);
    let bold = |md: Md| Md(format!("**{}**", md.0));
    let id = vec![("id", own(card.id.to_string()))];
    let limits = vec![
        ("minutes", own(card.minutes.to_string())),
        ("cost", own(money(card.cost_micros, &card.currency))),
        ("hours", own(card.wait_hours.to_string())),
    ];
    let mut lines = vec![
        state,
        bold(Md::fixed("look_up_title", id)),
        bold(Md::word("look_up_whole")),
        Md(format!("```\n{}\n```", card.text)),
        Md::fixed("look_up_limits", limits).after("- "),
        Md::word("look_up_for_good").after("- "),
        Md::word("look_up_care").after("- "),
    ];
    if card.waits() {
        match view.room {
            Room::Fits | Room::NotAsked => {}
            Room::TooLarge => lines.push(Md::word("look_up_month_too_large").after("- ")),
            Room::Full { sum, month } => {
                let amounts = vec![
                    ("sum", own(money(sum, &card.currency))),
                    ("month", own(money(month, &card.currency))),
                ];
                lines.push(Md::fixed("look_up_month_full", amounts).after("- "));
            }
        }
        if let Some(pressed) = view.pressed {
            lines.push(Md(pressed.to_string()).after("- "));
        }
    }
    (colour, Md::lines(lines))
}

/// The card laid out, with the same words and buttons as its plain message.
pub(in crate::bot) fn card(view: &View, buttons: Vec<Button>) -> Laid {
    let (colour, words) = words(view);
    let plain = Outgoing {
        text: words.0.clone(),
        buttons: buttons.clone(),
    };
    let mut parts = vec![frame(colour, vec![text_display(words)])];
    parts.extend(button_rows(&buttons));
    Laid {
        components: Value::Array(parts),
        plain,
    }
}

/// Whether the text of `offered`, a card as it is about to be made, is shown whole in both forms of
/// the DM, in every state it can come to and with each of the lines `pressed`.
pub(in crate::bot) fn fits_whole(offered: &Shown, pressed: &[String]) -> bool {
    let fit = |card: &Shown, room, pressed: Option<&str>| {
        let view = View {
            card,
            room,
            pressed,
        };
        // The buttons have no text that counts, and are fewer than there is room for.
        let laid = self::card(&view, Vec::new());
        let whole = laid.components.as_array().is_some_and(|parts| fits(parts));
        whole && units(&laid.plain.text) <= PLAIN_LIMIT
    };
    let (sum, month) = (i64::MAX, i64::MAX);
    let rooms = [Room::Full { sum, month }, Room::TooLarge];
    let waits = pressed.iter().map(|p| Some(p.as_str())).chain([None]);
    let mut waits = waits.flat_map(|p| rooms.map(|room| (room, p)));
    let ends = Stage::ALL.into_iter().flat_map(|stage| {
        [None, Some("limit"), Some("desk"), Some("busy")].map(|reason| (stage, reason))
    });
    let mut ends = ends.flat_map(|end| [false, true].map(|missing| (end, missing)));
    waits.all(|(room, pressed)| fit(offered, room, pressed))
        && ends.all(|((stage, reason), missing)| {
            let card = Shown {
                stage,
                reason: reason.map(String::from),
                missing,
                ..offered.clone()
            };
            fit(&card, Room::NotAsked, None)
        })
}
