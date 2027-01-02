//! The layout of what kureha says itself (kureha#275): notices, the replies to stop and resume,
//! the "working" note and the page links. Each is one frame whose first line says its state in
//! words, with a mark of the frame's colour. An answer of the model gets no frame, so that a frame
//! always means kureha's own word; [`links_written_out`] is what is done to it.
//!
//! As in the parent module, words from outside come in only escaped or through [`code`], and
//! every other word is an entry of the text table (`say_*`). Nothing here is stored: a notice
//! with a row is laid out again from the row's text.

use super::{
    Dm, Hole, Laid, Laying, Md, OVER, PLAIN_LIMIT, Part, Place, WAITING, button_rows, clip, fitted,
    frame, hidden_in, inline, quoted, text_display, units,
};
use crate::bot::connector::{Silence, Stale};
use crate::bot::decision_answer::Found;
use crate::bot::event::{Button, Outgoing};
use crate::bot::mail_fetch::{Failing, Fetches, Unknown};
use crate::bot::no_model::Why;
use crate::bot::talk_permission::Bounds;
use crate::bot::text::{self, Text};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::Value;

/// The most units an error text, a host's name, and a stored notice's text take.
const ERROR: usize = 1200;
const NAME: usize = 200;
const BODY: usize = 1200;
/// The most units of a list of names (the allowed hosts, the pids).
const NAMES: usize = 400;

/// A name, the same in every language.
const MAKIBA: &str = "makiba";

/// What a frame's colour stands for; its state line says it in words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Trouble,
    Caution,
    Good,
    Now,
    Over,
}

impl Tone {
    fn colour(self) -> u32 {
        match self {
            Tone::Trouble => 0xDA_373C,
            Tone::Caution => 0xF0_B232,
            Tone::Good => 0x23_A55A,
            Tone::Now => WAITING,
            Tone::Over => OVER,
        }
    }
}

/// One DM of kureha's own words, in a frame.
#[derive(Debug, Clone)]
pub(in crate::bot) struct Said {
    tone: Tone,
    lines: Vec<Md>,
}

impl Said {
    fn new(tone: Tone, state: Md) -> Said {
        Said {
            tone,
            lines: vec![state.after("-# ")],
        }
    }

    fn title(self, title: Md) -> Said {
        self.line(title.after("## "))
    }

    fn line(mut self, line: Md) -> Said {
        self.lines.push(line);
        self
    }

    fn word(self, name: &str) -> Said {
        self.line(Md::word(name))
    }

    fn small(self, line: Md) -> Said {
        self.line(line.after("-# "))
    }

    fn item(self, line: Md) -> Said {
        self.line(line.after("- "))
    }

    /// A heading within the message.
    fn head(self, name: &str) -> Said {
        self.line(Md(format!("**{}**", Md::word(name).0)))
    }

    /// The message as laid out; `plain` carries its buttons.
    pub(super) fn laid(&self, plain: Outgoing) -> Laid {
        let text = text_display(Md::lines(self.lines.clone()));
        let mut parts = vec![frame(self.tone.colour(), vec![text])];
        parts.extend(button_rows(&plain.buttons));
        Laid {
            components: Value::Array(parts),
            plain,
        }
    }

    /// The same without the frame and the buttons: what a laid-out note is edited to when Discord
    /// refuses the edit, since it takes no plain text on it.
    pub(in crate::bot) fn bare(&self, plain: Outgoing) -> Laid {
        let text = text_display(Md::lines(self.lines.clone()));
        Laid {
            components: Value::Array(vec![text]),
            plain,
        }
    }

    /// The same lines without the frame, for a Discord that did not take it.
    pub(super) fn stand_in(&self, buttons: Vec<Button>) -> Outgoing {
        let text = Md::lines(self.lines.clone()).0;
        debug_assert!(units(&text) <= PLAIN_LIMIT, "{text}");
        Outgoing { text, buttons }
    }

    fn dm(self, plain: Outgoing) -> Dm {
        Dm {
            plain,
            laying: Laying::Said(Box::new(self)),
        }
    }

    /// The message whose plain text is the same lines, with no button.
    fn alone(self) -> Dm {
        let plain = self.stand_in(Vec::new());
        self.dm(plain)
    }
}

/// `raw` in a code block it cannot leave: nothing is read as formatting there but the three
/// backticks that end it, so no three stand together in it.
fn code(raw: &str, max: usize) -> Md {
    let part = Part::of(Some(raw), max);
    if part.is_empty() {
        return Md::word("say_nothing").after("-# ");
    }
    let mut text = part.text.replace("```", "'''");
    if part.total > part.text.chars().count() {
        text.push('…');
    }
    Md(format!("```\n{}\n```", clip(&text, max)))
}

/// `raw` as one run of escaped words.
fn name(raw: &str, max: usize) -> Hole {
    inline(&Part::of(Some(&super::clean_heading(raw)), max), max)
}

fn md(name: &str) -> Hole {
    Hole::Md(Md::word(name))
}

fn n(n: impl ToString) -> Hole {
    Hole::Md(Md(n.to_string()))
}

/// The state line about `what`.
fn about(state: &str, what: Hole) -> Md {
    Md::fixed(state, vec![("what", what)])
}

fn resume_words() -> Hole {
    Hole::Md(Md(text::resume_words_quoted()))
}

/// A fixed text with its layout; one that has none here goes as it is.
pub(in crate::bot) fn fixed(text: Text) -> Dm {
    let plain = match text {
        Text::Working => Outgoing::fixed_with_stop(text.clone()),
        _ => Outgoing::fixed(text.clone()),
    };
    match of(&text) {
        Some(said) => said.dm(plain),
        None => plain.into(),
    }
}

/// `dm` with the entry `name` as one line more, in its frame and in its plain text.
pub(in crate::bot) fn with_line(mut dm: Dm, name: &str, holes: &[(&str, String)]) -> Dm {
    let line = text::laid(name, holes);
    dm.plain.text = format!("{}\n{line}", dm.plain.text);
    if let Laying::Said(said) = &mut dm.laying {
        said.lines.push(Md(line));
    }
    dm
}

/// The reply to a stop word that was read back from the DM, sent there at `when`: that comes first.
pub(in crate::bot) fn stopped_late(when: &str, reply: Text) -> Dm {
    let late = Md::fixed("stopped_late", vec![("when", n(when))]);
    let mut dm = fixed(reply);
    dm.plain.text = format!("{}\n{}", late.0, dm.plain.text);
    if let Laying::Said(said) = &mut dm.laying {
        // Behind the line of the state.
        said.lines.insert(1, late);
    }
    dm
}

/// The DM could not be read back for `minutes`.
pub(in crate::bot) fn dm_unread(minutes: u64) -> Dm {
    let stop_words = Hole::Md(Md(text::stop_words_quoted()));
    let words = Md::fixed(
        "dm_unread",
        vec![("minutes", n(minutes)), ("stop_words", stop_words)],
    );
    let plain = Outgoing::composed(words.0.clone());
    Said::new(Tone::Trouble, about("say_unread", n("Discord")))
        .line(words)
        .dm(plain)
}

fn unread(minutes: u64, error: &str, what: Hole, title: &str, means: &str) -> Said {
    Said::new(Tone::Trouble, about("say_unread", what))
        .title(Md::fixed(title, vec![("minutes", n(minutes))]))
        .word(means)
        .word("say_error")
        .line(code(error, ERROR))
        .small(Md::word("say_unread_next"))
}

fn port(page: &str, port: u16, until: Option<&str>) -> Said {
    let said = Said::new(Tone::Trouble, about("say_closed_page", name(page, NAME)))
        .title(Md::fixed("say_port", vec![("page", name(page, NAME))]))
        .line(Md::fixed("say_port_taken", vec![("port", n(port))]))
        .word("say_port_fix")
        .small(Md::word("say_port_forward"));
    match until {
        Some(until) => said.word(until),
        None => said,
    }
}

/// The counts of a stop, as a list.
fn stopped(cancelled: usize, asked: usize, left: usize) -> Said {
    let said = Said::new(Tone::Trouble, Md::word("say_stopped"))
        .title(Md::word("note_stopped"))
        .item(Md::fixed(
            "say_stop_cancelled",
            vec![("n", Hole::N(cancelled))],
        ))
        .item(Md::fixed("say_stop_asked", vec![("n", Hole::N(asked))]));
    let said = if left > 0 {
        said.item(Md::fixed("say_stop_left", vec![("n", Hole::N(left))]))
    } else {
        said
    };
    said.line(Md::fixed(
        "say_reopen",
        vec![("resume_words", resume_words())],
    ))
}

/// What a stop could not write down.
fn unsaved(text: &Text) -> Said {
    Said::new(Tone::Caution, Md::word("say_unsaved")).line(Md(text.render()))
}

fn of(text: &Text) -> Option<Said> {
    let cap = |cap: &u32| vec![("cap", n(cap))];
    Some(match text {
        Text::Working => Said::new(Tone::Now, Md::word("say_working"))
            .word("say_working_on")
            .small(Md::fixed(
                "say_working_stop",
                vec![("stop_words", Hole::Md(Md(text::stop_words_quoted())))],
            )),
        Text::NoteDone => Said::new(Tone::Over, Md::word("say_over")).word("note_done"),
        Text::NoteFailed => Said::new(Tone::Trouble, Md::word("say_failed")).word("note_failed"),
        Text::NoteStopped => Said::new(Tone::Over, Md::word("say_over")).word("note_stopped"),
        Text::Closed => Said::new(Tone::Trouble, Md::word("say_stopped"))
            .title(Md::word("say_closed"))
            .line(Md::fixed(
                "say_reopen",
                vec![("resume_words", resume_words())],
            )),
        Text::Stopped { cancelled, asked } => stopped(*cancelled, *asked, 0),
        Text::StoppedLeft {
            cancelled,
            asked,
            left,
        } => stopped(*cancelled, *asked, *left),
        Text::AlreadyStopped => Said::new(Tone::Trouble, Md::word("say_stopped"))
            .title(Md::word("already_stopped"))
            .line(Md::fixed(
                "say_reopen",
                vec![("resume_words", resume_words())],
            )),
        Text::AlreadyStoppedLeft { left, pids } => {
            let pids: Vec<String> = pids.iter().map(i32::to_string).collect();
            Said::new(Tone::Trouble, Md::word("say_stopped"))
                .title(Md::word("already_stopped"))
                .item(Md::fixed("say_stop_left", vec![("n", Hole::N(*left))]))
                .item(Md::fixed(
                    "say_pids",
                    vec![("pids", name(&pids.join(", "), NAMES))],
                ))
                .line(Md::fixed(
                    "say_reopen",
                    vec![("resume_words", resume_words())],
                ))
        }
        Text::StopDropUnsaved { .. } | Text::StopGateUnsaved | Text::StopCountUnsaved => {
            unsaved(text)
        }
        Text::AlreadyOpen => {
            Said::new(Tone::Good, Md::word("say_open")).title(Md::word("already_open"))
        }
        Text::Resumed {
            sends,
            notices,
            calls,
        }
        | Text::ResumedReminders {
            sends,
            notices,
            calls,
        } => Said::new(Tone::Good, Md::word("say_open"))
            .title(Md::word("say_resumed"))
            .word("say_resumed_head")
            .item(Md::fixed(
                "say_resumed_sends",
                vec![("sends", n(sends)), ("notices", n(notices))],
            ))
            .item(Md::fixed("say_stop_asked", vec![("n", n(calls))]))
            .small(Md::word(match text {
                Text::ResumedReminders { .. } => "say_resumed_never_but",
                _ => "say_resumed_never",
            })),
        Text::ResumeFailed => Said::new(Tone::Trouble, Md::word("say_stopped"))
            .title(Md::word("say_resume_failed"))
            .word("resume_failed"),
        Text::ModelFailed => Said::new(Tone::Trouble, about("say_failed_what", md("say_model")))
            .title(Md::word("say_no_answer"))
            .word("model_failed"),
        Text::CapReached { cap: c } => {
            Said::new(Tone::Caution, about("say_cap", md("say_model_calls")))
                .title(Md::word("say_cap_title"))
                .line(Md::fixed("say_cap_calls", cap(c)))
                .small(Md::word("say_cap_reset"))
        }
        Text::SourceUnreadable { minutes, error } => unread(
            *minutes,
            error,
            n(MAKIBA),
            "say_unread_makiba",
            "say_unread_makiba_means",
        ),
        Text::MailUnreadable { minutes, error } => unread(
            *minutes,
            error,
            md("say_mail"),
            "say_unread_mail",
            "say_unread_mail_means",
        ),
        Text::SourceRecovered { pending } => Said::new(Tone::Good, about("say_back", n(MAKIBA)))
            .title(Md::word("say_back_makiba"))
            .line(Md::fixed(
                "say_back_pending",
                vec![("n", Hole::N(*pending))],
            )),
        Text::MailRecovered => Said::new(Tone::Good, about("say_back", md("say_mail")))
            .title(Md::word("mail_recovered")),
        Text::MailFolderRecovered { folder } => {
            Said::new(Tone::Good, about("say_back", md("say_mail")))
                .title(Md::word("mail_recovered"))
                .line(quoted(
                    &Part::of(Some(&super::clean_heading(folder)), NAMES),
                    NAMES,
                ))
        }
        Text::PageUnavailable => {
            Said::new(Tone::Trouble, about("say_closed_page", md("say_screen")))
                .title(Md::word("page_unavailable"))
        }
        Text::PagePortTaken { page, port: p } => port(page, *p, None),
        Text::PagePortTakenApproval { page, port: p } => {
            port(page, *p, Some("say_port_until_drafts"))
        }
        Text::PagePortTakenProposals { page, port: p } => {
            port(page, *p, Some("say_port_until_proposals"))
        }
        Text::PagePortWrong => Said::new(Tone::Trouble, about("say_closed_page", md("say_screen")))
            .title(Md::word("say_port_wrong"))
            .word("say_port_wrong_fix")
            .word("say_port_until_drafts")
            .word("say_port_until_proposals"),
        _ => return None,
    })
}

/// What a start on an older record that was put back did, and what the person is to look at; `pin`: one is
/// set (kureha#475). `deleted`: the deletions of reminders that can still be taken back (kureha#493).
pub(in crate::bot) fn put_back(sends: usize, approvals: usize, pin: bool, deleted: usize) -> Dm {
    let counts = vec![("sends", Hole::N(sends)), ("approvals", Hole::N(approvals))];
    let said = Said::new(Tone::Caution, about("say_check", n("kureha")))
        .title(Md::word("say_put_back"))
        .word("say_put_back_why")
        .line(Md::fixed("say_put_back_held", counts))
        .word("say_put_back_since")
        .item(Md::word("say_put_back_sent"))
        .item(Md::word("say_put_back_edited"))
        .item(Md::word("say_put_back_forgotten"));
    let said = match pin {
        true => said.item(Md::word("say_put_back_pin")),
        false => said,
    };
    let said = match deleted {
        0 => said,
        n => said.line(Md::fixed("say_put_back_deleted", vec![("n", Hole::N(n))])),
    };
    said.word("say_put_back_next").alone()
}

/// A connector not read for too long.
pub(in crate::bot) fn stale(stale: &Stale, zone: &TimeZone, plain: Outgoing) -> Dm {
    let connector = || name(&stale.connector, NAME);
    let at = crate::bot::later::local(stale.last_read_at, zone);
    Said::new(Tone::Trouble, about("say_unread", connector()))
        .title(Md::fixed("say_stale", vec![("connector", connector())]))
        .line(Md::fixed("say_stale_at", vec![("at", n(at))]))
        .dm(plain)
}

/// The names of what is said of the fetches of one thing, in the text table.
struct FetchWords {
    what: &'static str,
    stale: &'static str,
    stale_at: &'static str,
    /// Why a fetch failed: with no word known, then in the order of [`Failing::ALL`].
    why: [&'static str; 7],
    never: &'static str,
    unread: &'static str,
    unread_means: &'static str,
    missing: &'static str,
    content: &'static str,
    ahead: &'static str,
    place: &'static str,
    known: &'static str,
}

const MAIL_WORDS: FetchWords = FetchWords {
    what: "say_mail",
    stale: "say_fetch_stale",
    stale_at: "say_fetch_stale_at",
    why: [
        "say_fetch_why_none",
        "say_fetch_why_signed_out",
        "say_fetch_why_permission",
        "say_fetch_why_limit",
        "say_fetch_why_unreachable",
        "say_fetch_why_format",
        "say_fetch_why_other",
    ],
    never: "say_fetch_never",
    unread: "say_fetch_unread",
    unread_means: "say_fetch_unread_means",
    missing: "say_fetch_missing",
    content: "say_fetch_content",
    ahead: "say_fetch_ahead",
    // Never said of the mail's file, which may be a link.
    place: "say_fetch_missing",
    known: "say_fetch_known",
};

const CALENDAR_WORDS: FetchWords = FetchWords {
    what: "say_calendar",
    stale: "say_events_stale",
    stale_at: "say_events_stale_at",
    why: [
        "say_events_why_none",
        "say_events_why_signed_out",
        "say_events_why_permission",
        "say_events_why_limit",
        "say_events_why_unreachable",
        "say_events_why_format",
        "say_events_why_other",
    ],
    never: "say_events_never",
    unread: "say_events_unread",
    unread_means: "say_events_unread_means",
    missing: "say_events_missing",
    content: "say_events_content",
    ahead: "say_events_ahead",
    place: "say_events_place",
    known: "say_events_known",
};

impl FetchWords {
    fn of(fetches: Fetches) -> &'static FetchWords {
        match fetches {
            Fetches::Mail => &MAIL_WORDS,
            Fetches::Calendar => &CALENDAR_WORDS,
        }
    }

    /// The sentence for why a fetch failed, as the program that fetches says.
    fn why(&self, failing: Option<Failing>) -> &'static str {
        let at = failing.and_then(|f| Failing::ALL.iter().position(|g| *g == f));
        self.why[at.map_or(0, |n| n + 1)]
    }
}

/// `of` was last fetched well too long ago, at `at` (kureha#361).
pub(in crate::bot) fn fetch_stale(
    of: Fetches,
    at: Timestamp,
    failing: Option<Failing>,
    zone: &TimeZone,
) -> Dm {
    let words = FetchWords::of(of);
    let at = crate::bot::later::local(at, zone);
    Said::new(Tone::Trouble, about("say_unfetched", md(words.what)))
        .title(Md::word(words.stale))
        .line(Md::fixed(words.stale_at, vec![("at", n(at))]))
        .word(words.why(failing))
        .alone()
}

/// The fetching program's file has given no good fetch of `of` for `minutes`.
pub(in crate::bot) fn fetch_unknown(of: Fetches, why: Unknown, minutes: u64) -> Dm {
    let words = FetchWords::of(of);
    let unread = |wrong: &str| {
        Said::new(Tone::Trouble, about("say_unread", md(words.what)))
            .title(Md::fixed(words.unread, vec![("minutes", n(minutes))]))
            .word(words.unread_means)
            .word(wrong)
    };
    match why {
        Unknown::Never(failing) => Said::new(Tone::Trouble, about("say_unfetched", md(words.what)))
            .title(Md::word(words.never))
            .line(Md::fixed(
                "say_fetch_never_since",
                vec![("minutes", n(minutes))],
            ))
            .word(words.why(failing)),
        Unknown::Missing => unread(words.missing),
        Unknown::Content => unread(words.content),
        Unknown::Ahead => unread(words.ahead),
        Unknown::Place => unread(words.place),
    }
    .small(Md::word("say_fetch_next"))
    .alone()
}

/// The file gives its last good fetch of `of` again, or for the first time.
pub(in crate::bot) fn fetch_known(of: Fetches, at: Timestamp, zone: &TimeZone) -> Dm {
    let words = FetchWords::of(of);
    let at = crate::bot::later::local(at, zone);
    Said::new(Tone::Good, about("say_known", md(words.what)))
        .title(Md::word(words.known))
        .line(Md::fixed("say_fetch_known_at", vec![("at", n(at))]))
        .alone()
}

/// No new mail arrives, or it arrives again.
pub(in crate::bot) fn silence(silence: &Silence, zone: &TimeZone, plain: Outgoing) -> Dm {
    match silence {
        Silence::Silent { since } => {
            let at = crate::bot::later::local(*since, zone);
            Said::new(Tone::Caution, about("say_check", md("say_mail")))
                .title(Md::word("say_silent"))
                .line(Md::fixed("say_silent_since", vec![("at", n(at))]))
                .word("say_silent_check")
        }
        Silence::Back { .. } => Said::new(Tone::Good, about("say_back", md("say_mail")))
            .title(Md::word("say_silent_back")),
    }
    .dm(plain)
}

/// A host the model child's relay refused; `None` for a target that did not read as a name.
pub(in crate::bot) fn refused_host(target: Option<&str>, hosts: &[String], plain: Outgoing) -> Dm {
    let said = Said::new(Tone::Caution, Md::word("say_refused_host"))
        .title(Md::word("say_host_title"))
        .word("say_host_tried");
    let said = match target {
        Some(target) => said.line(code(target, NAMES)),
        None => said.small(Md::word("say_host_unnamed")),
    };
    said.word("say_host_add")
        .small(Md::fixed(
            "say_hosts",
            vec![("hosts", name(&hosts.join(", "), NAMES))],
        ))
        .dm(plain)
}

/// The text of a notice's row, under kureha's own state and title.
fn told(said: Said, plain: Outgoing) -> Dm {
    let body = fitted(&Part::of(Some(&plain.text), BODY), "", BODY).text;
    said.line(Md(body.0)).dm(plain)
}

/// Wrong PINs turned the answer buttons off (kureha#277).
pub(in crate::bot) fn locked(plain: Outgoing) -> Dm {
    Said::new(Tone::Trouble, Md::word("answer_locked_state"))
        .title(Md::word("answer_locked_title"))
        .word("answer_locked")
        .dm(plain)
}

/// A money cap; the row's text names the period and the cap.
pub(in crate::bot) fn money_cap(plain: Outgoing) -> Dm {
    let said = Said::new(Tone::Caution, about("say_cap", md("say_money")))
        .title(Md::word("say_money_title"));
    told(said, plain)
}

/// `md`, a sentence of the table without its full stop.
fn full(md: Md) -> Md {
    Md(format!("{}。", md.0))
}

fn found(why: Why) -> Md {
    full(Md(why.found().to_string()))
}

/// How to repair `why`, in numbered steps; `last` is the one with the restart.
fn repair(said: Said, why: Why, last: &str) -> Said {
    let key = why.key().map(|key| Md(key.to_string()));
    let todo = full(Md(why.todo().to_string()));
    let steps = key.into_iter().chain([todo, Md::word(last)]);
    let said = said.head("no_model_repair");
    ["1. ", "2. ", "3. "]
        .into_iter()
        .zip(steps)
        .fold(said, |said, (n, step)| said.line(step.after(n)))
        .line(Md::default())
}

/// This run has no model, and what that means (kureha#335). Its plain text is its stand-in. What
/// is of a system that is not connected is left out (kureha#413); the sends and the morning list
/// go on from the record whatever is connected.
pub(in crate::bot) fn no_model(why: Why, makiba: bool, mail: bool) -> Dm {
    let said = Said::new(Tone::Trouble, Md::word("no_model_state"))
        .title(Md::word("no_model_title"))
        .line(found(why))
        .word("no_model_run");
    let list = |said: Said, head: &str, items: &[(&str, bool)]| {
        let said = said.head(head);
        let there = items.iter().filter(|(_, there)| *there);
        let said = there.fold(said, |said, (i, _)| said.item(Md::word(i)));
        said.line(Md::default())
    };
    let said = repair(said, why, "no_model_restart");
    let said = list(
        said,
        "no_model_stops",
        &[
            ("no_model_stops_answers", true),
            ("no_model_stops_mail", mail),
            ("no_model_stops_drafts", mail),
        ],
    );
    let said = list(
        said,
        "no_model_goes_on",
        &[
            ("no_model_on_mail", mail),
            ("no_model_on_pending", makiba),
            ("no_model_on_list", true),
            ("no_model_on_put_off", makiba),
            ("no_model_on_sends", true),
            ("no_model_on_buttons", makiba),
            ("no_model_on_pages", true),
            ("no_model_on_backups", true),
            ("no_model_on_stop", true),
        ],
    );
    let said = if mail {
        list(
            said,
            "no_model_meanwhile",
            &[("no_model_mail_later", true), ("no_model_mail_old", true)],
        )
    } else {
        said
    };
    said.word("no_model_log").alone()
}

/// The answer to a message in such a run.
pub(in crate::bot) fn no_model_answer(why: Why) -> Dm {
    let said = Said::new(Tone::Trouble, Md::word("no_model_state"))
        .title(Md::word("no_model_answer_title"))
        .word("no_model_answer")
        .line(found(why));
    repair(said, why, "no_model_answer_again")
        .word("no_model_answer_unrecorded")
        .alone()
}

/// The most units of the person's own words in a DM of a reminder (kureha#359). The reader takes
/// 300 characters at most.
const REMINDED: usize = 1200;

/// How a card asks whether to remember a reminder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::bot) enum Asks<'a> {
    One,
    /// One of several times.
    Many,
    /// The time the person named is over.
    Past(&'a str),
    /// It can also have been a question, which is answered on its own.
    Maybe,
    /// The AI read it (kureha#373): one time, or one of several (`many`).
    Ai {
        many: bool,
    },
    /// Whether one that is there gets this time (kureha#379): one of several (`many`), or the next one
    /// of a time that is over.
    Fix {
        past: Option<&'a str>,
        many: bool,
    },
}

/// `raw` as the DMs of a reminder show it, on one line. `None` when it is not one line, or when it
/// still has a character that shows nothing or turns the order of others: what is stored must be what
/// the person reads.
pub(in crate::bot) fn reminder_words(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.contains(['\n', '\r']) {
        return None;
    }
    let shown = super::clean_line(raw);
    // The controls and blanks of hieroglyphs (their whole block), a filler and an empty note. Of these
    // the list of `hidden_in` lacks U+13441 to U+1345F alone.
    let unlisted = |c| matches!(c, '\u{13430}'..='\u{1345f}' | '\u{16fe4}' | '\u{1d159}');
    (hidden_in(&shown, Place::Line).is_empty() && !shown.contains(unlisted)).then_some(shown)
}

impl Said {
    /// The message with `buttons`, whose plain text is the same lines.
    fn with(self, buttons: Vec<Button>) -> Dm {
        let plain = self.stand_in(buttons);
        self.dm(plain)
    }

    /// The person's own words, quoted.
    fn reminded(self, body: &str) -> Said {
        self.line(quoted(&Part::of(Some(body), REMINDED), REMINDED))
    }
}

/// What the person asked for was remembered; `at` here and below is a time as they read it.
pub(in crate::bot) fn remembered(at: &str, body: &str, buttons: Vec<Button>) -> Dm {
    Said::new(Tone::Now, Md::word("remind_kept"))
        .title(Md::fixed("remind_kept_at", vec![("at", n(at))]))
        .reminded(body)
        .word("remind_kept_where")
        .with(buttons)
}

/// The card that asks; nothing is remembered before one of its buttons is pressed.
pub(in crate::bot) fn reminder_card(asks: Asks, body: &str, buttons: Vec<Button>) -> Dm {
    let ask = |title| Said::new(Tone::Caution, Md::word("remind_ask")).title(title);
    let (said, means) = match asks {
        Asks::One => (ask(Md::word("remind_ask_one")), "remind_ask_means"),
        Asks::Many => (ask(Md::word("remind_ask_many")), "remind_ask_means"),
        Asks::Past(at) => (
            ask(Md::fixed("remind_ask_past", vec![("at", n(at))])),
            "remind_ask_means",
        ),
        Asks::Maybe => (
            Said::new(Tone::Over, Md::word("remind_maybe")).title(Md::word("remind_maybe_title")),
            "remind_maybe_means",
        ),
        Asks::Ai { many } => {
            let title = if many {
                "remind_ask_many"
            } else {
                "remind_ask_one"
            };
            (ask(Md::word(title)), "remind_ask_ai_means")
        }
        Asks::Fix { past, many } => {
            let title = match past {
                Some(at) => Md::fixed("remind_ask_past", vec![("at", n(at))]),
                None if many => Md::word("remind_ask_many"),
                None => Md::word("remind_ask_one"),
            };
            (ask(title), "remind_fix_means")
        }
    };
    said.reminded(body).word(means).with(buttons)
}

/// The time of a reminder, asked for on the day `asked`, has come.
pub(in crate::bot) fn reminder_due(body: &str, asked: &str, at: &str, late: bool) -> Dm {
    let state = if late {
        "remind_due_late"
    } else {
        "remind_due"
    };
    due(state, body, asked, at, late)
}

/// The DM of [`reminder_due`] sent once more for a reminder that is still open: its heading says so,
/// and the rest stays.
pub(in crate::bot) fn reminder_still_open(body: &str, asked: &str, at: &str, late: bool) -> Dm {
    due("remind_due_open", body, asked, at, late)
}

fn due(state: &'static str, body: &str, asked: &str, at: &str, late: bool) -> Dm {
    let title = Md(fitted(
        &Part::of(Some(&super::clean_heading(body)), REMINDED),
        "",
        REMINDED,
    )
    .text
    .0);
    let said = Said::new(Tone::Now, Md::word(state))
        .title(title)
        .line(Md::fixed(
            "remind_due_for",
            vec![("asked", n(asked)), ("at", n(at))],
        ));
    match late {
        true => said.word("remind_due_missed"),
        false => said,
    }
    .alone()
}

/// A request that lacks its words, or whose date does not exist (`no_date`).
pub(in crate::bot) fn reminder_lacks(no_date: bool) -> Dm {
    let (title, line) = if no_date {
        ("remind_ask_many", "remind_no_date")
    } else {
        ("remind_no_words", "remind_send")
    };
    Said::new(Tone::Caution, Md::word("remind_open"))
        .title(Md::word(title))
        .word(line)
        .word("remind_example")
        .alone()
}

/// A request in a way that is not read.
pub(in crate::bot) fn reminder_unread() -> Dm {
    Said::new(Tone::Over, Md::word("remind_unread"))
        .title(Md::word("remind_unread_title"))
        .word("remind_unread_how")
        .word("remind_example")
        .alone()
}

/// The same reminder waits already.
pub(in crate::bot) fn reminder_there(at: &str) -> Dm {
    Said::new(Tone::Now, Md::word("remind_there"))
        .title(Md::fixed("remind_there_at", vec![("at", n(at))]))
        .alone()
}

pub(in crate::bot) fn reminder_unwritten() -> Dm {
    Said::new(Tone::Trouble, Md::word("remind_unwritten"))
        .title(Md::word("remind_unwritten_title"))
        .word("remind_unwritten_how")
        .alone()
}

/// What stands above the decisions beneath an answer (kureha#453).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::bot) enum About {
    /// The record holds none for the question.
    Absent,
    /// The model did not say what the answer rests on: these are all that it was handed.
    NotSaid,
    /// The decisions could not be read again: none is named.
    Unread,
}

/// The most decisions that one message names, each with a title of any form.
pub(in crate::bot) const NAMED: usize = 5;

/// The program's word on the decisions of an answer: `shown`, each whole, in as many messages as they
/// need. `gone`: the text of one left the record meanwhile.
pub(in crate::bot) fn decisions(
    about: Option<About>,
    gone: bool,
    shown: &[Found],
    zone: &TimeZone,
) -> Vec<Dm> {
    let first = || Said::new(Tone::Now, Md::word("beneath_state"));
    let mut said = first();
    if gone {
        said = said.word("beneath_gone");
    }
    said = match about {
        Some(About::Absent) => said.word("beneath_absent"),
        Some(About::NotSaid) => said.word("beneath_not_said"),
        Some(About::Unread) => said.word("beneath_unread"),
        None => said,
    };
    let mut out = Vec::new();
    for (n, d) in shown.iter().enumerate() {
        if n > 0 && n % NAMED == 0 {
            out.push(std::mem::replace(&mut said, first()).alone());
        }
        said = named(said, d, zone);
    }
    out.push(said.alone());
    out
}

fn named(said: Said, d: &Found, zone: &TimeZone) -> Said {
    let title = Part::of(Some(&d.title), usize::MAX);
    let title = vec![("id", n(d.id)), ("title", inline(&title, usize::MAX))];
    let source = match d.said_at(zone) {
        Some(at) => Md::fixed("beneath_dm", vec![("at", n(at))]),
        None => Md::word("beneath_no_dm"),
    };
    let mut state = Md::word(match d.confirmed {
        true => "beneath_confirmed",
        false => "decision_draft",
    });
    if let Some(now) = d.replaced {
        // Its last day says nothing any more.
        state = match now {
            Some(now) => Md::fixed("beneath_replaced_now", vec![("now", n(now))]),
            None => Md::word("beneath_replaced"),
        };
    } else if let Some(day) = &d.last_day {
        let holes = vec![("state", Hole::Md(state)), ("day", n(day))];
        state = match d.ended {
            true => Md::fixed("beneath_ended", holes),
            false => Md::fixed("beneath_until", holes),
        };
    }
    let from = vec![
        ("day", n(&d.decided_on)),
        ("source", Hole::Md(source)),
        ("state", Hole::Md(state)),
    ];
    let said = said
        .line(Md::fixed("decision_title", title))
        .line(Md::fixed("beneath_from", from));
    match &d.replaces {
        Some((old, day)) => {
            let holes = vec![("old", n(old)), ("day", n(day))];
            said.line(Md::fixed("beneath_replaces", holes))
        }
        None => said,
    }
}

/// An answer about a reminder that is one line, its state in it: the entry `name`, with a time when
/// it names one.
pub(in crate::bot) fn reminder_line(name: &str, at: Option<&str>) -> Dm {
    reminder_line_with(name, at, Vec::new())
}

/// The same, with `buttons`.
pub(in crate::bot) fn reminder_line_with(name: &str, at: Option<&str>, buttons: Vec<Button>) -> Dm {
    let line = Md::fixed(name, at.map(|at| ("at", n(at))).into_iter().collect());
    // The mark each of these lines begins with is of its frame's colour.
    let tone = match line.0.chars().next() {
        Some('🔴') => Tone::Trouble,
        Some('🟡') => Tone::Caution,
        Some('🔵') => Tone::Now,
        _ => Tone::Over,
    };
    let lines = vec![line];
    Said { tone, lines }.with(buttons)
}

/// A check that is not in use, or is again (`in_use`); the row's text names it and says why.
pub(in crate::bot) fn check(in_use: bool, plain: Outgoing) -> Dm {
    let said = if in_use {
        Said::new(Tone::Good, about("say_back", md("say_checks")))
            .title(Md::word("say_check_in_use"))
    } else {
        Said::new(Tone::Caution, about("say_unused", md("say_checks")))
            .title(Md::word("say_check_unused"))
    };
    told(said, plain)
}

/// What waits behind a page's link; a count that could not be read is not named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::bot) enum Waits {
    Pending(Option<usize>),
    /// Nothing can wait there: makiba is not connected, and the page shows what was told
    /// (kureha#360).
    Told,
    /// The rows of "about you" that wait for a yes; with none, the confirmed ones can be put
    /// right.
    AboutYou(Option<usize>),
    Methods(usize),
}

/// A page's one-time link. `forwarded`: the ports are fixed, so it opens on a machine with an SSH
/// forwarding too. `plain` ends in `url`.
pub(in crate::bot) fn link(waits: Waits, forwarded: bool, url: &str, plain: String) -> Dm {
    let waiting = |what: Md| Md::fixed("say_waits", vec![("what", Hole::Md(what))]);
    let count = |name, k: usize| waiting(Md::fixed(name, vec![("n", Hole::N(k))]));
    let word = |name| waiting(Md::word(name));
    let (page, title, what) = match waits {
        Waits::Pending(Some(0)) => ("say_screen", "say_link", word("say_waits_none")),
        Waits::Pending(Some(k)) => ("say_screen", "say_link", count("say_waits_pending", k)),
        Waits::Pending(None) => ("say_screen", "say_link", word("say_waits_list")),
        Waits::Told => ("say_screen", "say_link", Md::word("say_shows_told")),
        Waits::AboutYou(Some(k)) if k > 0 => (
            "say_about_you",
            "say_link_about_you",
            count("say_waits_rows", k),
        ),
        Waits::AboutYou(None) => (
            "say_about_you",
            "say_link_about_you",
            word("say_waits_about_you"),
        ),
        Waits::AboutYou(Some(_)) => (
            "say_about_you",
            "say_link_about_you",
            word("say_waits_confirmed"),
        ),
        Waits::Methods(k) => (
            "say_methods",
            "say_link_methods",
            count("say_waits_methods", k),
        ),
    };
    let place = if forwarded {
        "say_link_forwarded"
    } else {
        "say_link_here"
    };
    Said::new(Tone::Now, about("say_can_open", md(page)))
        .title(Md::word(title))
        .line(what)
        .word(place)
        .word("say_link_once")
        // kureha's own address: its host is a number, its token hexadecimal digits.
        .line(Md(url.to_string()))
        .small(Md::fixed(
            "say_link_new",
            vec![("page_words", Hole::Md(Md(text::page_words_quoted())))],
        ))
        .dm(Outgoing::composed(plain))
}

/// The permission to ask outside was given on the page (kureha#354): each of its bounds, and how it is
/// ended.
pub(in crate::bot) fn talk_given(bounds: &Bounds) -> Dm {
    let mut said =
        Said::new(Tone::Good, Md::word("talk_state_given")).title(Md::word("talk_title_given"));
    // The program's own words and numbers.
    for line in bounds.lines() {
        said = said.item(Md(line));
    }
    // Each space and each character that does not show is drawn: `name` alone drops them.
    let folder = bounds.folder.escape_debug().to_string().replace(' ', "␣");
    let desk = vec![
        ("desk", name(&bounds.desk, NAME)),
        ("folder", name(&folder, NAMES)),
    ];
    said.item(Md::fixed("talk_desk", desk))
        .word("talk_amounts")
        .word("talk_not_used")
        .word("talk_withdraw")
        .alone()
}

/// The one-time link to the page where that permission is given.
pub(in crate::bot) fn talk_link(forwarded: bool, url: &str) -> Dm {
    let place = if forwarded {
        "say_link_forwarded"
    } else {
        "say_link_here"
    };
    Said::new(Tone::Now, Md::word("talk_state"))
        .title(Md::word("talk_link_title"))
        .word(place)
        .word("say_link_once")
        // kureha's own address, as in `link`.
        .line(Md(url.to_string()))
        .alone()
}

/// Another answer about that permission, the entry `name` of the text table.
pub(in crate::bot) fn talk_word(name: &str) -> Dm {
    Said::new(Tone::Now, Md::word("talk_state"))
        .word(name)
        .alone()
}

/// Whether an address with a scheme (`https:`) begins `target`, the only kind Discord opens. `<`
/// can stand before one, and `\` before any of its characters but a letter or a digit; what does
/// not show is passed over. Read no further than the scheme, so an answer full of `](` costs no
/// more than its length.
fn has_scheme(target: &str) -> bool {
    let unseen = |c: char| !c.is_ascii_graphic() && !c.is_whitespace();
    let mut chars = target.chars().filter(|c| !unseen(*c)).peekable();
    while chars.next_if(|c| c.is_whitespace()).is_some() {}
    let mut length = 0;
    while let Some(c) = chars.next() {
        match c {
            ':' if length > 0 => {
                return chars.next().is_some_and(|c| !c.is_whitespace() && c != ')');
            }
            'a'..='z' | 'A'..='Z' => length += 1,
            '0'..='9' | '+' | '.' | '-' if length > 0 => length += 1,
            '<' if length == 0 => {}
            '\\' if chars.peek().is_some_and(char::is_ascii_punctuation) => {}
            _ => return false,
        }
    }
    false
}

/// `answer` with every link that hides its address made one that shows it: `[text](address)`
/// becomes `[text] (address)`, which Discord does not read as a link's text. The space goes
/// wherever an address follows, in code too, so that nothing hangs on reading the answer's
/// formatting exactly as Discord does. Everything else stays as it is.
pub(in crate::bot) fn links_written_out(answer: &str) -> String {
    let (mut out, mut rest) = (String::with_capacity(answer.len()), answer);
    while let Some(i) = rest.find("](") {
        let (head, tail) = rest.split_at(i + 1);
        out.push_str(head);
        if has_scheme(&tail[1..]) {
            out.push(' ');
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::super::Outside;
    use super::*;

    fn text_of(dm: &Dm) -> String {
        let laid = dm.laying.laid(dm.plain.clone()).expect("laid out");
        laid.components[0]["components"][0]["content"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// Every text laid out here, with the longest words from outside it can carry.
    fn longest() -> Vec<Dm> {
        let long = || "`*あ𠮷\n".repeat(4000);
        let plain = || Outgoing::composed(long());
        let page = "あなたについて";
        let port = u16::MAX;
        let minutes = u64::MAX;
        let (cancelled, asked, left) = (usize::MAX, usize::MAX, usize::MAX);
        let at = jiff::Timestamp::now();
        let zone = TimeZone::UTC;
        let mut out: Vec<Dm> = [
            Text::Working,
            Text::Closed,
            Text::AlreadyStopped,
            Text::AlreadyStoppedLeft {
                left,
                pids: vec![i32::MAX; 4000],
            },
            Text::Stopped { cancelled, asked },
            Text::StoppedLeft {
                cancelled,
                asked,
                left,
            },
            Text::StopDropUnsaved { n: left },
            Text::StopGateUnsaved,
            Text::StopCountUnsaved,
            Text::AlreadyOpen,
            Text::Resumed {
                sends: minutes,
                notices: minutes,
                calls: minutes,
            },
            Text::ResumeFailed,
            Text::NoteDone,
            Text::NoteFailed,
            Text::NoteStopped,
            Text::ModelFailed,
            Text::CapReached { cap: u32::MAX },
            Text::SourceUnreadable {
                minutes,
                error: long(),
            },
            Text::SourceRecovered { pending: left },
            Text::MailUnreadable {
                minutes,
                error: long(),
            },
            Text::MailRecovered,
            Text::MailFolderRecovered { folder: long() },
            Text::PageUnavailable,
            Text::PagePortTaken { page, port },
            Text::PagePortTakenApproval { page, port },
            Text::PagePortTakenProposals { page, port },
            Text::PagePortWrong,
        ]
        .into_iter()
        .map(fixed)
        .collect();
        let connector = long();
        let late = Stale {
            connector,
            last_read_at: at,
        };
        out.push(stale(&late, &zone, plain()));
        out.push(silence(&Silence::Silent { since: at }, &zone, plain()));
        out.push(silence(&Silence::Back { since: at }, &zone, plain()));
        out.push(refused_host(Some(&long()), &[long()], plain()));
        out.push(refused_host(None, &[long()], plain()));
        out.push(locked(plain()));
        out.push(money_cap(plain()));
        out.push(check(true, plain()));
        out.push(check(false, plain()));
        out.extend(Why::ALL.map(|w| no_model(w, true, true)));
        out.extend(Why::ALL.map(no_model_answer));
        for waits in [
            Waits::Pending(Some(left)),
            Waits::Pending(None),
            Waits::Pending(Some(0)),
            Waits::AboutYou(Some(left)),
            Waits::AboutYou(Some(0)),
            Waits::AboutYou(None),
            Waits::Methods(left),
        ] {
            out.push(link(waits, true, "http://127.0.0.1:1/?t=0", long()));
        }
        // The longest title there is, of characters of two units and of escaped ones.
        for title in ["𠮷".repeat(80), "*".repeat(80)] {
            let ten = (0..10).map(|n| Found::longest(i64::MAX - n, &title));
            let ten: Vec<Found> = ten.collect();
            for about in [None, Some(About::NotSaid)] {
                let two = decisions(about, true, &ten, &zone);
                assert_eq!(two.len(), 2);
                out.extend(two);
            }
        }
        out.extend(decisions(Some(About::Absent), true, &[], &zone));
        out
    }

    /// kureha#360: with makiba not connected the link names what the page shows, and nothing that
    /// waits.
    #[test]
    fn the_link_without_makiba_names_nothing_that_waits() {
        let url = "http://127.0.0.1:1/?t=0";
        let dm = link(Waits::Told, true, url, url.to_string());
        let text = text_of(&dm);
        assert!(
            text.contains("**見られるもの：**今日お伝えしたこと"),
            "{text}"
        );
        assert!(!text.contains("待っているもの"), "{text}");
        assert!(!text.contains("判断待ち"), "{text}");
        assert!(units(&text) <= PLAIN_LIMIT && !text.contains('{'), "{text}");
    }

    #[test]
    fn every_layout_and_its_stand_in_keep_discords_limits() {
        for dm in longest() {
            let text = text_of(&dm);
            assert!(units(&text) <= PLAIN_LIMIT, "{text}");
            let stand_in = dm.laying.stand_in(Vec::new()).unwrap().text;
            assert_eq!(stand_in, text);
            assert!(text.starts_with("-# "), "a state first: {text}");
            assert!(!text.contains('{'), "an unfilled hole: {text}");
            assert!(!text.contains("保留"), "{text}");
        }
    }

    /// What is said of a stop word that was read back from the DM.
    #[test]
    fn a_late_stop_says_first_when_it_was_sent() {
        let reply = Text::Stopped {
            cancelled: usize::MAX,
            asked: usize::MAX,
        };
        let usual = text_of(&fixed(reply.clone()));
        let (late, unread) = (stopped_late("1月5日 09:00", reply), dm_unread(u64::MAX));
        for dm in [&late, &unread] {
            let text = text_of(dm);
            assert!(units(&text) <= PLAIN_LIMIT && !text.contains('{'), "{text}");
            assert_eq!(dm.laying.stand_in(Vec::new()).unwrap().text, text);
        }
        let text = text_of(&late);
        let mut lines: Vec<&str> = text.lines().collect();
        let first = lines.remove(1);
        let sent = "1月5日 09:00に送られた停止の言葉";
        assert!(first.starts_with(sent), "{text}");
        assert_eq!(lines.join("\n"), usual);
    }

    /// kureha#455: the same for decisions that were replaced.
    #[test]
    fn replaced_decisions_keep_discords_limits() {
        let zone = TimeZone::UTC;
        for title in ["𠮷".repeat(80), "*".repeat(80)] {
            for now in [None, Some(i64::MAX)] {
                let ten = (0..10).map(|n| Found::longest_replaced(i64::MAX - n, &title, now));
                let ten: Vec<Found> = ten.collect();
                let two = decisions(Some(About::NotSaid), true, &ten, &zone);
                assert_eq!(two.len(), 2);
                for dm in two {
                    let text = text_of(&dm);
                    assert!(units(&text) <= PLAIN_LIMIT, "{text}");
                    let stand_in = dm.laying.stand_in(Vec::new()).unwrap().text;
                    assert_eq!(stand_in, text);
                    assert!(text.contains("⚪ 置き換え済み（いまは"), "{text}");
                    assert!(!text.contains('{'), "an unfilled hole: {text}");
                }
            }
        }
    }

    #[test]
    fn a_code_block_is_not_left() {
        for raw in ["a```b", "````", "`````x", "```\n# a\n```", "``", "x``\n`"] {
            let block = code(raw, 100).0;
            let inner = block
                .strip_prefix("```\n")
                .and_then(|b| b.strip_suffix("\n```"))
                .unwrap();
            assert!(!inner.contains("```"), "{block}");
        }
        assert!(!code(" \n", 100).0.contains("```"));
        assert!(code(&"x".repeat(200), 100).0.contains('…'));
    }

    #[test]
    fn a_hidden_address_is_written_out_and_nothing_else_changes() {
        for (answer, shown) in [
            ("[a](https://x.example)", "[a] (https://x.example)"),
            ("[a](<https://x.example>)", "[a] (<https://x.example>)"),
            ("[a](\n https://x.example)", "[a] (\n https://x.example)"),
            ("[a](https\\://x.example)", "[a] (https\\://x.example)"),
            ("[a [b]](https://x \"t\")", "[a [b]] (https://x \"t\")"),
            ("[a](x)[b](http://y)", "[a](x)[b] (http://y)"),
            (
                "**b** `f[i](x, y)` https://z",
                "**b** `f[i](x, y)` https://z",
            ),
            ("](", "]("),
            ("[a](\\<HTTPS\\:\\/\\/x)", "[a] (\\<HTTPS\\:\\/\\/x)"),
            ("[a](\u{200b}https://x)", "[a] (\u{200b}https://x)"),
            // Not addresses.
            ("`[a-z](\\d+)`", "`[a-z](\\d+)`"),
            ("`[a-z](\\w+:\\d+)`", "`[a-z](\\w+:\\d+)`"),
            ("`[a-z](?:x|y)`", "`[a-z](?:x|y)`"),
            ("`f[i](a / b, x: 1)`", "`f[i](a / b, x: 1)`"),
            ("`f[i](&x, <T>, 5%)`", "`f[i](&x, <T>, 5%)`"),
        ] {
            assert_eq!(links_written_out(answer), shown);
            assert_eq!(links_written_out(shown), shown);
        }
    }

    /// Read again from each `](` to the end, this would take minutes and more memory than there is.
    #[test]
    fn a_long_answer_of_open_links_is_read_once() {
        for piece in ["[a](", "[a](x\\", "[a](https", "[a](<<"] {
            let answer = piece.repeat(500_000);
            assert_eq!(links_written_out(&answer), answer);
        }
    }

    /// The outside words of [`Outside`] stay escaped in a row's text.
    #[test]
    fn a_rows_text_makes_no_heading_and_no_link() {
        let text = text_of(&money_cap(Outgoing::composed("# a\n[b](http://c)".into())));
        assert!(text.contains("\\# a\n\\[b\\]\\(http\\:"), "{text}");
        let Outside(escaped) = fitted(&Part::of(Some("# a"), 10), "", 10).text;
        assert_eq!(escaped, "\\# a");
    }
}
