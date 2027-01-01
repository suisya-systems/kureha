//! The card of a look-up (kureha#319, `gate/job_card.rs`). The person's text stands in a code block, as
//! it is handed over: whole, in both forms of the DM and in every state of the card, or there is no
//! card ([`fits_whole`]). Every other word is an entry of the text table; the numbers are the row's.
//!
//! Here is also the message of a job's end (kureha#320, `gate/job_page.rs`): [`ended`] is kureha's own
//! frame, [`page_parts`] the page below it, which has none.

use super::said::links_written_out;
use super::{
    Hole, Laid, Md, OVER, PLAIN_LIMIT, SENDING, TAKEN, UNKNOWN, button_rows, fits, frame,
    text_display, units,
};
use crate::bot::desk::Settings;
use crate::bot::event::{Button, Outgoing};
use crate::bot::job::{Ending, Room, Shown, Stage, Used};
use crate::bot::money::format_micros;
use serde_json::Value;

/// The most characters of a page that are shown, and in how many messages.
const PAGE: usize = 3000;
const PAGE_PARTS: usize = 2;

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

/// Why a job that ended as `stage` brought no page.
fn no_page(stage: Stage, reason: Option<&str>) -> Md {
    Md::word(match (stage, reason) {
        (Stage::Cancelled, _) => "look_up_end_cancelled",
        (_, Some("time")) => "look_up_end_time",
        (_, Some("cost")) => "look_up_end_cost",
        (_, Some("provider_limit")) => "look_up_end_provider_limit",
        (_, Some("interrupted")) => "look_up_end_interrupted",
        (_, Some("no_answer")) => "look_up_end_no_answer",
        (_, Some("gone")) => "look_up_end_gone",
        _ => "look_up_end_error",
    })
}

fn state_line(card: &Shown) -> (u32, Md) {
    let (colour, name) = match card.stage {
        Stage::Offered if card.cancelled => (OVER, "look_up_dismissed"),
        Stage::Offered => (SENDING, "look_up_open"),
        Stage::Dismissed => (OVER, "look_up_dismissed"),
        Stage::Calling | Stage::Unknown | Stage::Open if card.by_person => {
            (UNKNOWN, "look_up_cancelling")
        }
        Stage::Cancelled if card.by_person => (OVER, "look_up_cancelled"),
        Stage::NotTaken if card.by_person => (OVER, "look_up_cancelled_not_taken"),
        Stage::Done if card.withheld => (OVER, "look_up_withheld"),
        Stage::Calling => (UNKNOWN, "look_up_calling"),
        Stage::Unknown => (UNKNOWN, "look_up_unknown"),
        Stage::Cancelled if card.missing => (OVER, "look_up_missing"),
        // A mark of kureha's own: what the desk said before it is over.
        Stage::Open | Stage::Cancelled if card.cancelled => (TAKEN, "look_up_taken"),
        Stage::Open => match card.progress.as_deref() {
            Some("waiting") => (TAKEN, "look_up_waiting"),
            Some("working") => (TAKEN, "look_up_working"),
            Some("question") => (UNKNOWN, "look_up_question"),
            _ => (TAKEN, "look_up_taken"),
        },
        Stage::Done if card.told => (TAKEN, "look_up_done"),
        Stage::Done => (TAKEN, "look_up_done_untold"),
        Stage::Failed | Stage::Cancelled => (OVER, "look_up_no_page"),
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
    let holes = vec![
        ("rest", Hole::Md(Md::word("look_up_refused_rest"))),
        ("hours", own(card.wait_hours.to_string())),
        ("why", Hole::Md(no_page(card.stage, card.reason.as_deref()))),
    ];
    (colour, Md::fixed(name, holes))
}

/// What a job cost: `open` names the words while its real cost is not known.
fn cost(micros: i64, currency: &str, is_final: bool, open: &str) -> Md {
    let cost = vec![("cost", own(money(micros, currency)))];
    Md::fixed(if is_final { "look_up_cost" } else { open }, cost)
}

/// The lines at the end of a card whose job was taken and has ended. One that the desk did not know at
/// first and that cost nothing has none.
fn cost_lines(card: &Shown) -> Vec<Md> {
    let ended = matches!(card.stage, Stage::Done | Stage::Failed | Stage::Cancelled);
    let (spent, is_final) = (card.spent_micros, card.cost_final);
    if !ended || (card.missing && is_final && spent == 0) {
        return Vec::new();
    }
    let mut lines = vec![cost(spent, &card.currency, is_final, "look_up_cost_open")];
    if let Some((sum, month)) = card.passed {
        let holes = vec![
            ("sum", own(format_micros(sum))),
            ("month", own(money(month, &card.currency))),
        ];
        lines.push(Md::fixed("look_up_cost_passed", holes));
    }
    lines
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
    lines.extend(cost_lines(card).into_iter().map(|l| l.after("- ")));
    let taken = matches!(
        card.stage,
        Stage::Calling | Stage::Unknown | Stage::Open | Stage::Cancelled
    );
    if (card.by_person && taken) || card.withheld {
        lines.push(Md::word("look_up_cancel_for_good").after("- "));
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
    // Each word a first line depends on, tried with every stage.
    let words = [
        "",
        "limit",
        "desk",
        "busy",
        "time",
        "cost",
        "provider_limit",
        "interrupted",
        "no_answer",
        "error",
        "gone",
        "waiting",
        "working",
        "question",
    ];
    let ends = Stage::ALL
        .into_iter()
        .flat_map(|stage| words.map(|word| (stage, word)));
    let mut ends = ends.flat_map(|end| {
        let each = [(false, false), (false, true), (true, false), (true, true)];
        each.map(|flags| (end, flags))
    });
    waits.all(|(room, pressed)| fit(offered, room, pressed))
        && ends.all(|((stage, word), (missing, is_final))| {
            let card = Shown {
                stage,
                reason: Some(word.to_string()),
                progress: Some(word.to_string()),
                missing,
                spent_micros: i64::MAX,
                cost_final: is_final,
                passed: is_final.then_some((sum, month)),
                ..offered.clone()
            };
            let told = Shown {
                told: true,
                ..card.clone()
            };
            let ended = Shown {
                by_person: true,
                withheld: true,
                cancelled: true,
                ..card.clone()
            };
            [card, told, ended]
                .iter()
                .all(|card| fit(card, Room::NotAsked, None))
        })
}

// ---- the end of a job, in a message of its own

/// The page as it is shown: with every link's address written out, in at most [`PAGE_PARTS`] messages,
/// none of them blank; and whether some of it was left out.
pub(in crate::bot) fn page_parts(page: &str) -> (Vec<String>, bool) {
    let page = page.trim();
    let mut kept: String = page.chars().take(PAGE).collect();
    let mut cut = kept.len() < page.len();
    kept = links_written_out(&kept);
    let (mut parts, mut rest) = (Vec::new(), kept.as_str());
    while !rest.is_empty() {
        if parts.len() == PAGE_PARTS {
            cut = true;
            break;
        }
        let (part, after) = split(rest);
        parts.push(part.to_string());
        rest = after;
    }
    parts.retain(|part| !part.trim().is_empty());
    (parts, cut)
}

/// What of `text` goes into one message, and what is left: at a line's end where the rest then fits in
/// the next.
fn split(text: &str) -> (&str, &str) {
    let mut used = 0;
    let too_far = text.char_indices().find(|(_, c)| {
        used += c.len_utf16();
        used > PLAIN_LIMIT
    });
    let Some((most, _)) = too_far else {
        return (text, "");
    };
    // The line may end right behind the last character that fits.
    let line = match text[most..].starts_with('\n') {
        true => Some(most),
        false => text[..most].rfind('\n'),
    };
    match line.filter(|at| *at > 0 && units(&text[at + 1..]) <= PLAIN_LIMIT) {
        Some(at) => (&text[..at], &text[at + 1..]),
        None => text.split_at(most),
    }
}

/// The message of a job's end. `parts` and `cut` are [`page_parts`]'; `used` is `None` where the rows of
/// the month do not all read; `settings` say how one asks again.
pub(in crate::bot) fn ended(
    end: &Ending,
    (parts, cut): (usize, bool),
    used: Option<Used>,
    settings: &Settings,
) -> Laid {
    let id = vec![("id", own(end.id.to_string()))];
    let done = end.stage == Stage::Done;
    let (colour, state) = match done {
        true => (TAKEN, "look_up_page_came"),
        false => (OVER, "look_up_ended"),
    };
    let mut lines = Vec::new();
    if done {
        lines.push(Md::word("look_up_page_care"));
    } else {
        let again = Md::word(match settings {
            Settings::On { .. } => "look_up_again_on",
            Settings::Off { .. } => "look_up_again_off",
            Settings::Unset => "look_up_again_unset",
        });
        lines.push(no_page(end.stage, end.reason.as_deref()));
        lines.push(Md::fixed(
            "look_up_ended_again",
            vec![("again", Hole::Md(again))],
        ));
    }
    let currency = &end.currency;
    let open = "look_up_cost_open_told";
    lines.push(cost(end.spent_micros, currency, end.cost_final, open));
    lines.extend(month_lines(used, currency));
    if done && cut {
        lines.push(Md::word("look_up_page_cut"));
    }
    if done && parts == 0 {
        lines.push(Md::word("look_up_page_empty"));
    }
    let lines = lines.into_iter().map(|line| line.after("- "));
    let words = Md::lines([Md::fixed(state, id)].into_iter().chain(lines).collect());
    Laid {
        components: Value::Array(vec![frame(colour, vec![text_display(words.clone())])]),
        plain: Outgoing::composed(words.0),
    }
}

/// How much of the month is used.
fn month_lines(used: Option<Used>, currency: &str) -> Vec<Md> {
    let Some(used) = used else {
        return vec![Md::word("look_up_used_unread")];
    };
    let Some(sum) = used.sum else {
        return vec![Md::word("look_up_month_too_large")];
    };
    let open = Hole::Md(match used.open {
        true => Md::word("look_up_used_open"),
        false => Md::default(),
    });
    let Some(month) = used.month else {
        let holes = vec![("sum", own(money(sum, currency))), ("open", open)];
        return vec![Md::fixed("look_up_used_alone", holes)];
    };
    let holes = vec![
        ("sum", own(format_micros(sum))),
        ("month", own(money(month, currency))),
        ("open", open),
    ];
    let mut lines = vec![Md::fixed("look_up_used", holes)];
    if used.passed().is_some() {
        lines.push(Md::word("look_up_used_passed"));
    }
    lines
}
