//! An approval of a draft (kureha#104): written only by the person's own act, bound to the body,
//! the recipients and the source version.
//!
//! A draft is shown to the person by DM ([`offer`]): the subject, the recipients and the body in
//! one fenced block (where Discord draws no link, mention or other markup), with a button
//! "このまま承認", a button "画面で直して承認" and the button that says the mail needs no reply
//! (`dismiss.rs`, kureha#229). What the DM showed is written first as an
//! `approval_shown` row (kind `offered`) and an `approval_offered` event naming that row by id;
//! the approve button names the draft and that event, and its press approves only when the
//! draft's body, recipients and source version are still, byte for byte, the ones the row
//! recorded. A row deleted since (forget, [`forget_shown`]) approves nothing (kureha#149). A DM that cannot show the body faithfully (too long, or a fence
//! inside it) carries no approve button. The page button answers each press with a fresh
//! one-time link to the approval page, where the person approves the draft as drawn, or edits
//! the body and approves the edited text ([`respond`]).
//!
//! The page draws every character the DM counts as hidden (`layout::hidden_in`) as a mark with its
//! code. [`approve`] holds what that allows, whichever way it is asked (kureha#281): with such a
//! character, only a form that showed the marks approves, and only when each is a joiner or a
//! variant selector (`layout::may_stay`).
//!
//! The approval rows are written here and nowhere else, from those two acts only: a Discord
//! button of the person's own DM (`filter` has passed before [`press`] sees it) and a POST of
//! the page from the loopback carrying the one-time nonce of a form the page drew. No model
//! output reaches either. An approval holds ([`live`]) while it is the newest of its draft, the
//! draft is the newest of its open matter, its body is still the one the approval was given
//! against (an `approval_shown` row of kind `bound`, which an `approval_bound` event names), and
//! the recipients and source version are still the
//! draft's and the newest version of the source row; [`void_stale`] writes `revoked_at` on the
//! ones that no longer hold, at start and inside every approval act, and [`revoke_matter`] on those
//! of a mail the person dismissed. Nothing is sent here.
//!
//! The event log is append-only and keeps no draft content: the two approval events hold only
//! `{"shown": <row id>}`. The `approval_shown` rows are written and deleted here and nowhere else.
//!
//! The texts shown to the person are this module's own, in the person's language (Japanese).

use super::layout::{self, About, Dm, Place, Sentence, Sheet, SheetHole, SheetState};
use super::outbox::Hold;
use super::page::Response;
use super::talk_permission::{self, Offer as TalkOffer};
use super::text::{fixed, laid};
use super::{Bot, Button, Discord, Incoming, Inner, InteractionRef, Model, Outgoing};
use crate::Error;
use crate::store::{self, EventLog};
use jiff::Timestamp;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::task::JoinHandle;

/// The one account there is (`account` table).
const ACCOUNT: i64 = 1;

/// The event that names the `approval_shown` row of what a DM showed (`ref` = draft id), which
/// its approve button names.
pub const OFFERED: &str = "approval_offered";

/// The event that names the `approval_shown` row of the draft an approval was given against
/// (`ref` = approval id).
pub const BOUND: &str = "approval_bound";

/// The event the outbox's sender writes once Discord accepted a draft's approval DM
/// (`ref` = draft id, no detail).
pub const OFFER_SENT: &str = "approval_offer_sent";

/// The largest request the page reads, head and body; a longer one is refused whole.
pub const REQUEST_MAX: usize = 1024 * 1024;

/// How often a start that has drafts to offer looks whether the gate is open yet.
const OPEN_LOOK: Duration = Duration::from_secs(15);

/// Discord refuses message content over this many characters.
const MESSAGE_LIMIT: usize = 2000;

pub(super) const APPROVE_PREFIX: &str = "kureha:approve:";
pub(super) const PAGE_ID: &str = "kureha:approval-page";
const FENCE: &str = "```";

// The DM's texts.
const DM_HEAD: &str = fixed("approval_head");
const SUBJECT: &str = "件名: ";
const NO_SUBJECT: &str = "（なし）";
const TO: &str = "宛先: ";
const BODY: &str = "本文:";
const CANNOT_SHOW: &str = fixed("approval_cannot_show");
const HIDDEN: &str = fixed("approval_hidden");
const APPROVE_LABEL: &str = fixed("approval_label");
const PAGE_LABEL: &str = fixed("approval_page_label");

// The answers to a press, and the page's receipts and refusals.
const APPROVED: &str = fixed("approval_approved");
const ALREADY: &str = fixed("approval_already");
const CHANGED: &str = fixed("approval_changed");
const NEWER_SOURCE: &str = fixed("approval_newer_source");
const GONE: &str = fixed("approval_gone");
const NOT_WRITTEN: &str = fixed("approval_not_written");
const UNMARKED: &str = fixed("approval_unmarked");
const HIDDEN_LEFT: &str = fixed("approval_hidden_left");
const LOOK_AGAIN: &str = fixed("approval_look_again");
const TAKEN_OUT: &str = fixed("approval_taken_out");
const NONE_TO_TAKE: &str = fixed("approval_none_to_take");
const HIDDEN_FIXED: &str = fixed("approval_hidden_fixed");
const LINK: &str = fixed("approval_link");
const NO_PAGE: &str = fixed("approval_no_page");
const LINK_FORWARDED: &str = fixed("approval_link_forwarded");

// The page's texts.
const TITLE: &str = "下書きの承認";
const INTRO: &str = "kureha が書いた返信の下書きです。本文を直してから承認できます。承認しても、まだ何も送られません。";
const NONE: &str = "承認待ちの下書きはありません。";
const IS_APPROVED: &str = "承認済みです。直して承認し直すと、前の承認は取り消されます。";
const APPROVE_EDITED: &str = "この内容で承認";
const MARKS: &str = "色の付いた「U+…」は、そこにある見えない文字か、並びを変える文字の番号です。";
const MARKS_STAY: &str = "承認すると、この文字も入ったまま承認されます。";
const MARKS_GO: &str = "本文にこの文字（{codes}）があるため、このままでは承認できません。上の「承認できない文字を取り除く」を押すと、欄の本文からまとめて取り除けます（押しても、承認はされません）。";
const MARKS_GONE: &str = "元の下書きにはこの文字（{codes}）があるため、元のままでは承認できません。上の欄の本文には、もうありません。";
const TAKE_OUT_LABEL: &str = "承認できない文字を取り除く";
const APPROVED_TEXT: &str = "承認済みの本文:";
const EDITED_TEXT: &str = "直した本文（まだ承認していません）:";
const DRAFT_TEXT: &str = "元の下書き:";
const REFUSED: &str = "このページは開けません。DMのボタンから、新しいリンクを受け取ってください。";
const BAD_REQUEST: &str = "この操作は受け付けられません。";
const EMPTY: &str = fixed("approval_empty");
const NO_RECORD: &str = "記録を読めませんでした。";

/// A draft as the record holds it now, with what decides whether it may be approved.
struct Current {
    matter_id: i64,
    body: String,
    recipients: String,
    source_version: Option<String>,
    /// The matter is open and this draft is its newest.
    open_and_newest: bool,
    /// The `version` of the newest row of the source the matter names.
    newest_version: Option<String>,
    /// The `subject` of the mail, when it has one.
    subject: Option<String>,
}

impl Current {
    /// The source version, when it is still the newest version of the source row.
    fn current_version(&self) -> bool {
        self.source_version.is_some() && self.source_version == self.newest_version
    }
}

fn current(conn: &Connection, draft_id: i64) -> Result<Option<Current>, Error> {
    Ok(conn
        .query_row(
            "SELECT d.body, d.recipients, d.source_version,
                    m.state = 'open' AND d.id = (SELECT max(d2.id) FROM draft d2
                                                 WHERE d2.account = d.account
                                                   AND d2.matter_id = d.matter_id),
                    (SELECT s2.version FROM source_observation s2
                     WHERE s2.account = s.account AND s2.source = s.source
                       AND s2.source_ref = s.source_ref
                     ORDER BY s2.id DESC LIMIT 1),
                    json_extract(s.detail, '$.subject'), m.id
             FROM draft d
             JOIN matter m ON m.id = d.matter_id AND m.account = d.account
             LEFT JOIN source_observation s
                    ON s.id = m.source_observation_id AND s.account = d.account
             WHERE d.id = ?1 AND d.account = ?2",
            params![draft_id, ACCOUNT],
            |r| {
                Ok(Current {
                    body: r.get(0)?,
                    recipients: r.get(1)?,
                    source_version: r.get(2)?,
                    open_and_newest: r.get::<_, Option<bool>>(3)?.unwrap_or(false),
                    newest_version: r.get(4)?,
                    subject: r.get::<_, Option<String>>(5).ok().flatten(),
                    matter_id: r.get(6)?,
                })
            },
        )
        .optional()?)
}

/// Whether approval `id` still holds: not revoked, the newest approval of its draft, the draft
/// the newest of its open matter, its recipients the draft's, its source version the draft's and
/// the newest version of the source row.
pub fn live(conn: &Connection, id: i64) -> Result<bool, Error> {
    let row: Option<(bool, i64, String, Option<String>, bool)> = conn
        .query_row(
            "SELECT a.revoked_at IS NULL, a.draft_id, a.recipients, a.source_version,
                    NOT EXISTS (SELECT 1 FROM approval a2 WHERE a2.account = a.account
                                AND a2.draft_id = a.draft_id AND a2.id > a.id)
             FROM approval a WHERE a.id = ?1 AND a.account = ?2",
            params![id, ACCOUNT],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((not_revoked, draft_id, recipients, version, newest)) = row else {
        return Ok(false);
    };
    if !not_revoked || !newest {
        return Ok(false);
    }
    let Some(cur) = current(conn, draft_id)? else {
        return Ok(false);
    };
    // An approval with no record of the draft body it was given against does not hold.
    let same_body = bound_draft_body(conn, id, draft_id)?.is_some_and(|b| b == cur.body);
    Ok(cur.open_and_newest
        && cur.current_version()
        && same_body
        && cur.recipients == recipients
        && cur.source_version == version)
}

/// Deletes the approvals of the drafts `draft_ids` of `account`; returns how many. Called by
/// `forget` (kureha#96) alone, inside its transaction, for the drafts of a forgotten source row.
pub fn delete_for_drafts(
    tx: &Transaction,
    account: i64,
    draft_ids: &[i64],
) -> Result<usize, Error> {
    let mut n = 0;
    for id in draft_ids {
        n += tx.execute(
            "DELETE FROM approval WHERE account = ?1 AND draft_id = ?2",
            params![account, id],
        )?;
    }
    Ok(n)
}

/// Writes `revoked_at` on every approval that no longer holds; returns how many.
pub fn void_stale(conn: &Connection, now: Timestamp) -> Result<usize, Error> {
    let ids: Vec<i64> = conn
        .prepare("SELECT id FROM approval WHERE account = ?1 AND revoked_at IS NULL ORDER BY id")?
        .query_map(params![ACCOUNT], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut n = 0;
    for id in ids {
        if !live(conn, id)? {
            conn.execute(
                "UPDATE approval SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
                params![id, now.to_string()],
            )?;
            n += 1;
        }
    }
    Ok(n)
}

/// Writes `revoked_at` on every approval of the drafts of matter `matter` that has none; returns
/// their ids. Called by the person's dismissal of the matter alone (kureha#229), inside its
/// transaction.
pub(super) fn revoke_matter(
    tx: &Transaction,
    matter: i64,
    now: Timestamp,
) -> Result<Vec<i64>, Error> {
    let ids: Vec<i64> = tx
        .prepare(
            "SELECT a.id FROM approval a
             JOIN draft d ON d.id = a.draft_id AND d.account = a.account
             WHERE a.account = ?1 AND d.matter_id = ?2 AND a.revoked_at IS NULL ORDER BY a.id",
        )?
        .query_map(params![ACCOUNT, matter], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for id in &ids {
        tx.execute(
            "UPDATE approval SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
            params![id, now.to_string()],
        )?;
    }
    Ok(ids)
}

/// Writes `revoked_at` on every approval that could still lead to a send: it has none, or only ones that
/// ended so that the gate may offer it again. Returns how many of them held. Called by a start that found
/// an older record put back alone (kureha#475), in its transaction and after the waiting sends were
/// cancelled. One whose send went, may have gone or was cancelled by the person stays: the gate never
/// numbers it again, and its draft is not to be shown as if it waited.
pub(super) fn revoke_unsent(conn: &Connection, now: Timestamp) -> Result<usize, Error> {
    let ids: Vec<i64> = conn
        .prepare(
            "SELECT a.id FROM approval a WHERE a.revoked_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM send s
                               WHERE s.account = a.account AND s.approval_id = a.id
                                 AND NOT (s.state = 'cancelled'
                                          AND coalesce(s.result, '') IN (?1, ?2)))
             ORDER BY a.id",
        )?
        .query_map(
            [super::gate::CHECK_RESULT, super::gate::PUT_BACK_RESULT],
            |r| r.get(0),
        )?
        .collect::<Result<_, _>>()?;
    let mut held = 0;
    for id in ids {
        held += usize::from(live(conn, id)?);
        conn.execute(
            "UPDATE approval SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
            params![id, now.to_string()],
        )?;
    }
    Ok(held)
}

/// Who approved.
#[derive(Clone, Copy)]
enum By<'a> {
    Button(i64),
    /// A form of the page that does not say it showed the marks, as those before kureha#281.
    Screen,
    /// A form of the page that showed each hidden character of what it drew as a mark.
    MarkedScreen(&'a Drawn),
}

/// What an act approves: the body and what the person saw it bound to.
struct Seen {
    draft_id: i64,
    /// The body shown; `None` for the page's edit form, whose body is posted.
    body: Option<String>,
    recipients: String,
    source_version: Option<String>,
}

/// The outcome of an act.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Approved,
    /// The press was taken before; whether the draft still has an approval that holds.
    Already {
        holds: bool,
    },
    Changed,
    NewerSource,
    Gone,
    Empty,
    /// It has a hidden character, and what was answered did not show where.
    Unmarked,
    /// The body still has these characters, which are approved nowhere.
    HiddenLeft(Vec<char>),
    /// The edited body has these characters, which may stay once the person saw where they are.
    LookAgain(Vec<char>),
    /// The subject or the recipients have these characters, which are approved nowhere.
    HiddenFixed(Vec<char>),
}

impl Outcome {
    fn sentence(&self) -> Sentence {
        Sentence::word(match self {
            Outcome::Approved => APPROVED,
            Outcome::Already { .. } => ALREADY,
            Outcome::Changed => CHANGED,
            Outcome::NewerSource => NEWER_SOURCE,
            Outcome::Gone => GONE,
            Outcome::Empty => EMPTY,
            Outcome::Unmarked => UNMARKED,
            Outcome::HiddenLeft(found) => return naming(HIDDEN_LEFT, found),
            Outcome::LookAgain(found) => return naming(LOOK_AGAIN, found),
            Outcome::HiddenFixed(found) => return naming(HIDDEN_FIXED, found),
        })
    }

    fn state(&self) -> SheetState {
        match self {
            Outcome::Approved | Outcome::Already { holds: true } => SheetState::Approved,
            _ => SheetState::NotApproved,
        }
    }
}

/// Whether `s` is only white space beside its hidden characters `found`.
fn blank_without(s: &str, found: &[(usize, char)]) -> bool {
    let mut from = 0;
    for (at, c) in found {
        if !s[from..*at].trim().is_empty() {
            return false;
        }
        from = at + c.len_utf8();
    }
    s[from..].trim().is_empty()
}

/// `ja` with the codes of `found` in its hole.
fn naming(ja: &'static str, found: &[char]) -> Sentence {
    Sentence::of(ja, vec![("codes", SheetHole::Codes(found.to_vec()))])
}

/// The hidden characters of a subject and recipients, and of a body.
struct Hidden {
    fixed: Vec<char>,
    body: Vec<char>,
}

impl Hidden {
    fn of(cur: &Current, body: &str) -> Hidden {
        let found = |s: &str, place| layout::hidden_in(s, place).into_iter().map(|(_, c)| c);
        let subject = cur.subject.as_deref().unwrap_or_default();
        Hidden {
            fixed: found(subject, Place::Line)
                .chain(found(&recipients_line(&cur.recipients), Place::Line))
                .collect(),
            body: found(body, Place::Body).collect(),
        }
    }

    fn none(&self) -> bool {
        self.fixed.is_empty() && self.body.is_empty()
    }

    /// Those that are approved nowhere.
    fn barred(self) -> Hidden {
        let barred = |found: Vec<char>| {
            let all = found.into_iter();
            all.filter(|c| !layout::may_stay(*c)).collect()
        };
        Hidden {
            fixed: barred(self.fixed),
            body: barred(self.body),
        }
    }
}

/// `s` with every line break as LF. A `textarea` shows CRLF and CR as LF and submits CRLF.
pub(super) fn line_breaks(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// The answer to a press of `draft_id`'s button that approved it before; `None` for a new one.
fn already(conn: &Connection, draft_id: i64, interaction: i64) -> Result<Option<Outcome>, Error> {
    let done: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM approval WHERE interaction = ?1)",
        [interaction],
        |r| r.get(0),
    )?;
    if !done {
        return Ok(None);
    }
    let holds = live_approval(conn, draft_id)?.is_some();
    Ok(Some(Outcome::Already { holds }))
}

/// The one place an approval row is written: in one transaction, stale approvals are voided,
/// the draft is checked against what the person saw and for hidden characters, the earlier
/// approvals of the draft are revoked and the new one is written.
fn approve(
    tx: &Transaction,
    seen: &Seen,
    posted: Option<&str>,
    by: By,
    now: Timestamp,
) -> Result<Outcome, Error> {
    if let By::Button(interaction) = by
        && let Some(already) = already(tx, seen.draft_id, interaction)?
    {
        return Ok(already);
    }
    void_stale(tx, now)?;
    let Some(cur) = current(tx, seen.draft_id)? else {
        return Ok(Outcome::Gone);
    };
    if !cur.open_and_newest {
        return Ok(Outcome::Gone);
    }
    if !cur.current_version() {
        return Ok(Outcome::NewerSource);
    }
    if cur.recipients != seen.recipients || cur.source_version != seen.source_version {
        return Ok(Outcome::Changed);
    }
    let body = match (&seen.body, posted) {
        (Some(shown), None) if *shown == cur.body => shown.clone(),
        (Some(_), None) => return Ok(Outcome::Changed),
        // A browser rewrites line breaks: a text that differs from the draft in them alone is
        // the draft's, and is approved as the draft has it. Not one with a lone CR: that counts as
        // hidden, and the text that was posted has none.
        (None, Some(text)) => {
            let text = line_breaks(text);
            // Hidden characters make no text; one that is approved nowhere is named below.
            let hidden = layout::hidden_in(&text, Place::Body);
            if hidden.iter().all(|(_, c)| layout::may_stay(*c)) && blank_without(&text, &hidden) {
                return Ok(Outcome::Empty);
            }
            let hidden = layout::hidden_in(&cur.body, Place::Body);
            let lone_cr = hidden.iter().any(|(_, c)| *c == '\r');
            if !lone_cr && text == line_breaks(&cur.body) {
                cur.body.clone()
            } else {
                text
            }
        }
        _ => return Ok(Outcome::Changed),
    };
    let hidden = Hidden::of(&cur, &body);
    // A reread of the mail may fill a missing subject under the same version: a mark in it that
    // the form did not show.
    let marked = matches!(by, By::MarkedScreen(drawn) if drawn.subject == cur.subject);
    let hides_none = hidden.none() && Hidden::of(&cur, &cur.body).none();
    if !marked && !hides_none {
        return Ok(Outcome::Unmarked);
    }
    let in_body = hidden.body.clone();
    let barred = hidden.barred();
    if !barred.fixed.is_empty() {
        return Ok(Outcome::HiddenFixed(barred.fixed));
    }
    if !barred.body.is_empty() {
        return Ok(Outcome::HiddenLeft(barred.body));
    }
    // An edit can bare a joiner that no form marked, as half of a joined emoji does. The answer
    // draws the text with its marks, in a form that approves it if it is left as it is.
    if let By::MarkedScreen(drawn) = by
        && !in_body.is_empty()
        && line_breaks(&body) != line_breaks(&drawn.text)
    {
        return Ok(Outcome::LookAgain(in_body));
    }
    let at = now.to_string();
    tx.execute(
        "UPDATE approval SET revoked_at = ?3
         WHERE account = ?1 AND draft_id = ?2 AND revoked_at IS NULL",
        params![ACCOUNT, seen.draft_id, at],
    )?;
    let (by_name, interaction) = match by {
        By::Button(i) => ("discord_button", Some(i)),
        By::Screen | By::MarkedScreen(_) => ("screen", None),
    };
    tx.execute(
        "INSERT INTO approval
             (account, draft_id, body, recipients, source_version, by, interaction, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            ACCOUNT,
            seen.draft_id,
            body,
            cur.recipients,
            cur.source_version,
            by_name,
            interaction,
            at
        ],
    )?;
    // The draft the approval was given against (for an edit, not the approved body): a later
    // change of the draft's body voids the approval (`live`). The event names the row only.
    let id = tx.last_insert_rowid();
    let row = write_shown(
        tx,
        seen.draft_id,
        SHOWN_BOUND,
        &cur.body,
        &cur.recipients,
        cur.source_version.as_deref(),
        now,
    )?;
    store::append(tx, now, BOUND, &id.to_string(), &shown_detail(row))?;
    // The track record of the kind: the amount the person edited, written by this act alone.
    super::track::record(
        tx,
        seen.draft_id,
        &cur.body,
        &body,
        &cur.recipients,
        by_name,
        now,
    )?;
    Ok(Outcome::Approved)
}

/// The `approval_shown` kind of what a DM showed.
const SHOWN_OFFERED: &str = "offered";
/// The `approval_shown` kind of the draft an approval was given against.
const SHOWN_BOUND: &str = "bound";

/// Writes one `approval_shown` row; returns its id.
fn write_shown(
    conn: &Connection,
    draft_id: i64,
    kind: &str,
    body: &str,
    recipients: &str,
    source_version: Option<&str>,
    now: Timestamp,
) -> Result<i64, Error> {
    conn.execute(
        "INSERT INTO approval_shown
             (account, draft_id, kind, body, recipients, source_version, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            ACCOUNT,
            draft_id,
            kind,
            body,
            recipients,
            source_version,
            now.to_string()
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// The detail of an approval event: the id of its `approval_shown` row and nothing else.
fn shown_detail(row: i64) -> String {
    serde_json::json!({ "shown": row }).to_string()
}

/// The row id an approval event's detail names; `None` when the detail is anything else.
fn shown_of(detail: &str) -> Option<i64> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Detail {
        shown: i64,
    }
    serde_json::from_str::<Detail>(detail).ok().map(|d| d.shown)
}

/// The body, recipients and source version of `approval_shown` row `row`, when it is a row of
/// `kind` for `draft_id`.
fn read_shown(
    conn: &Connection,
    row: i64,
    draft_id: i64,
    kind: &str,
) -> Result<Option<(String, String, Option<String>)>, Error> {
    Ok(conn
        .query_row(
            "SELECT body, recipients, source_version FROM approval_shown
             WHERE id = ?1 AND account = ?2 AND draft_id = ?3 AND kind = ?4",
            params![row, ACCOUNT, draft_id, kind],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?)
}

/// Deletes the `approval_shown` rows of draft `draft_id`; returns how many. Its offered DMs then
/// approve nothing, and its approvals no longer hold. The one delete of these rows, for forget.
pub fn forget_shown(conn: &Connection, draft_id: i64) -> Result<usize, Error> {
    Ok(conn.execute(
        "DELETE FROM approval_shown WHERE account = ?1 AND draft_id = ?2",
        params![ACCOUNT, draft_id],
    )?)
}

/// The draft body approval `id` (of draft `draft_id`) was given against: the row its newest
/// `approval_bound` event names. `None` when there is no event, its detail names no row, or the
/// row is gone.
fn bound_draft_body(conn: &Connection, id: i64, draft_id: i64) -> Result<Option<String>, Error> {
    let detail: Option<String> = conn
        .query_row(
            "SELECT detail FROM event WHERE kind = ?1 AND \"ref\" = ?2 ORDER BY id DESC LIMIT 1",
            params![BOUND, id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let Some(row) = detail.as_deref().and_then(shown_of) else {
        return Ok(None);
    };
    Ok(read_shown(conn, row, draft_id, SHOWN_BOUND)?.map(|(body, _, _)| body))
}

fn recipients_line(recipients: &str) -> String {
    serde_json::from_str::<Vec<String>>(recipients)
        .map(|v| v.join(", "))
        .unwrap_or_else(|_| recipients.to_string())
}

/// The DM of a draft, as plain text and laid out, and whether it carries the approve button: only
/// when both forms show every field whole, so that whichever of them Discord takes, what is
/// approved was read.
fn dm_text(cur: &Current) -> (String, Sheet, bool) {
    let to = recipients_line(&cur.recipients);
    let (text, faithful) = plain_text(cur, &to);
    let subject = cur.subject.as_deref();
    if faithful && let Some(sheet) = Sheet::draft(subject, &to, &cur.body) {
        return (text, sheet, true);
    }
    let why = if layout::draft_hides(subject, &to, &cur.body) {
        HIDDEN
    } else {
        CANNOT_SHOW
    };
    let sheet = Sheet::draft_left_out(&About::of(&to, subject), Sentence::word(why));
    (format!("{DM_HEAD}\n{why}"), sheet, false)
}

/// The plain text of a draft to `to`, and whether every field sits whole inside the fence and
/// the message fits.
fn plain_text(cur: &Current, to: &str) -> (String, bool) {
    let subject = cur.subject.as_deref().unwrap_or(NO_SUBJECT);
    let full = format!(
        "{DM_HEAD}\n{FENCE}\n{SUBJECT}{subject}\n{TO}{to}\n{BODY}\n{}\n{FENCE}",
        cur.body
    );
    let faithful = [subject, to, cur.body.as_str()]
        .iter()
        .all(|f| !f.contains(FENCE))
        && full.chars().count() <= MESSAGE_LIMIT;
    (full, faithful)
}

/// A draft's approval DM in the outbox (kureha#157).
#[derive(Debug, Clone, Copy)]
pub(super) struct Offer {
    pub(super) draft_id: i64,
    /// Whom the DM channel is opened with, when it could not be opened at the offer.
    pub(super) person: u64,
    /// The `approval_shown` row the approve button leads to; `None` for a DM without one.
    shown: Option<i64>,
    /// The newest event when the DM was built: an acceptance after it is of this draft's DM.
    after: i64,
}

/// Whether the DM of `offer` is still to be sent: Discord accepted none of its draft since it
/// was built, the draft still waits, and what its button shows is still recorded (forget deletes
/// it).
pub(super) fn offer_due(conn: &Connection, offer: &Offer) -> Result<bool, Error> {
    if accepted(conn, offer.draft_id, offer.after)? || !waits(conn, offer.draft_id)? {
        return Ok(false);
    }
    Ok(match offer.shown {
        Some(row) => read_shown(conn, row, offer.draft_id, SHOWN_OFFERED)?.is_some(),
        None => true,
    })
}

/// Whether Discord accepted an approval DM of `draft_id` after the event `after`.
fn accepted(conn: &Connection, draft_id: i64, after: i64) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM event WHERE kind = ?1 AND \"ref\" = ?2 AND id > ?3)",
        params![OFFER_SENT, draft_id.to_string(), after],
        |r| r.get(0),
    )?)
}

/// Shows draft `draft_id` to the person by DM; the outbox sends it again until Discord accepts
/// it, a stop cancels it or the draft no longer waits. True when a DM was queued; false when the
/// draft is not one that may be approved now (gone, not the newest, or its source moved on), or
/// the gate is closed.
pub async fn offer<D: Discord, M: Model>(bot: &Bot<D, M>, draft_id: i64) -> Result<bool, Error> {
    offer_of(bot, Hold::Gate, draft_id).await
}

/// [`offer`] of a draft that the model has just written: `hold` may refuse its DM.
pub(super) async fn offer_of<D: Discord, M: Model>(
    bot: &Bot<D, M>,
    hold: Hold,
    draft_id: i64,
) -> Result<bool, Error> {
    let Some(events) = bot.inner.events.clone() else {
        return Ok(false);
    };
    let now = bot.inner.now();
    // What the DM shows is written down before it is queued; the button names that record. One
    // transaction with the write lock from the start: a forget either finds the shown copy of
    // the draft and deletes it, or is seen here and nothing is copied (kureha#190).
    let person = bot.inner.config.person;
    let built = events.with_conn(|c| -> Result<Option<(Dm, Offer)>, Error> {
        let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
        let Some(cur) = current(&tx, draft_id)? else {
            return Ok(None);
        };
        if !cur.open_and_newest || !cur.current_version() {
            return Ok(None);
        }
        let (text, sheet, button) = dm_text(&cur);
        let mut buttons = Vec::new();
        let mut shown = None;
        if button {
            let row = write_shown(
                &tx,
                draft_id,
                SHOWN_OFFERED,
                &cur.body,
                &cur.recipients,
                cur.source_version.as_deref(),
                now,
            )?;
            store::append(&tx, now, OFFERED, &draft_id.to_string(), &shown_detail(row))?;
            let event = tx.last_insert_rowid();
            shown = Some(row);
            buttons.push(Button {
                custom_id: format!("{APPROVE_PREFIX}{draft_id}:{event}"),
                label: APPROVE_LABEL.to_string(),
            });
        }
        buttons.push(Button {
            custom_id: PAGE_ID.to_string(),
            label: PAGE_LABEL.to_string(),
        });
        buttons.push(super::dismiss::button(cur.matter_id));
        let after = tx.query_row("SELECT ifnull(max(id), 0) FROM event", [], |r| r.get(0))?;
        tx.commit()?;
        let offer = Offer {
            draft_id,
            person,
            shown,
            after,
        };
        Ok(Some((Dm::drawn(Outgoing { text, buttons }, sheet), offer)))
    })?;
    let Some((msg, offer)) = built else {
        return Ok(false);
    };
    let channel = bot.dm_channel().await;
    let outbox = &bot.inner.outbox;
    Ok(outbox.enqueue_offer(hold, channel, msg, offer))
}

/// Whether draft `draft_id` waits for the person: the newest draft of its open matter, its
/// source version still the newest, with no approval that holds.
fn waits(conn: &Connection, draft_id: i64) -> Result<bool, Error> {
    let Some(cur) = current(conn, draft_id)? else {
        return Ok(false);
    };
    Ok(cur.open_and_newest && cur.current_version() && live_approval(conn, draft_id)?.is_none())
}

/// Whether draft `draft_id` waits and Discord accepted no DM of it in this life of the record: the
/// buttons of one from before are refused (kureha#475).
fn not_shown(conn: &Connection, draft_id: i64) -> Result<bool, Error> {
    let life: i64 = conn.query_row(
        "SELECT coalesce(max(id), 0) FROM event WHERE kind = ?1",
        [super::life::PUT_BACK],
        |r| r.get(0),
    )?;
    Ok(waits(conn, draft_id)? && !accepted(conn, draft_id, life)?)
}

/// The drafts to offer at a start, of those up to number `last`: a later one is offered by the pass
/// that writes it.
fn unoffered(conn: &Connection, last: i64) -> Result<Vec<i64>, Error> {
    let ids: Vec<i64> = conn
        .prepare(
            "SELECT d.id FROM draft d JOIN matter m ON m.id = d.matter_id AND m.account = d.account
             WHERE d.account = ?1 AND m.state = 'open' AND d.id <= ?2
               AND d.id = (SELECT max(d2.id) FROM draft d2
                           WHERE d2.account = d.account AND d2.matter_id = d.matter_id)
             ORDER BY d.id",
        )?
        .query_map(params![ACCOUNT, last], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for id in ids {
        if not_shown(conn, id)? {
            out.push(id);
        }
    }
    Ok(out)
}

/// The highest number of a draft there is; 0 with none.
pub(super) fn last_draft(conn: &Connection) -> Result<i64, Error> {
    Ok(conn.query_row("SELECT coalesce(max(id), 0) FROM draft", [], |r| r.get(0))?)
}

/// The body of the approval of `draft_id` that holds, if one does.
fn live_approval(conn: &Connection, draft_id: i64) -> Result<Option<String>, Error> {
    let newest: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, body FROM approval WHERE account = ?1 AND draft_id = ?2
             ORDER BY id DESC LIMIT 1",
            params![ACCOUNT, draft_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match newest {
        Some((id, body)) if live(conn, id)? => Ok(Some(body)),
        _ => Ok(None),
    }
}

// ---- the buttons ----

/// The page of each running bot, by its event log: where it listens and its tokens.
type Pages = Mutex<Vec<(usize, String, Arc<Tokens>)>>;

fn pages() -> &'static Pages {
    static PAGES: OnceLock<Pages> = OnceLock::new();
    PAGES.get_or_init(Pages::default)
}

fn key(events: &Arc<EventLog>) -> usize {
    Arc::as_ptr(events) as usize
}

enum Pressed {
    Approve { draft_id: i64, event: i64 },
    Page,
}

fn parse(custom_id: &str) -> Option<Pressed> {
    if custom_id == PAGE_ID {
        return Some(Pressed::Page);
    }
    let (draft, event) = custom_id.strip_prefix(APPROVE_PREFIX)?.split_once(':')?;
    Some(Pressed::Approve {
        draft_id: draft.parse().ok()?,
        event: event.parse().ok()?,
    })
}

/// A press of one of this module's buttons, in a task of its own; `None` for any other event.
pub(super) fn press<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    ev: &Incoming,
) -> Option<JoinHandle<()>> {
    let Incoming::Button {
        interaction,
        custom_id,
        ..
    } = ev
    else {
        return None;
    };
    let pressed = parse(custom_id)?;
    Some(tokio::spawn(run_press(
        inner.clone(),
        interaction.clone(),
        pressed,
    )))
}

/// What an approve button's `approval_offered` event leads to.
enum Offered {
    /// No such event, one of another kind or draft, or a detail that names no row.
    NoEvent,
    /// The event names a row that is gone (forget deleted it).
    NoRow,
    /// What the DM showed, from the row the event names.
    Shown(Seen),
}

/// What the `approval_offered` event `event` of `draft_id` names.
fn offered(conn: &Connection, draft_id: i64, event: i64) -> Result<Offered, Error> {
    let detail: Option<String> = conn
        .query_row(
            "SELECT detail FROM event WHERE id = ?1 AND kind = ?2 AND \"ref\" = ?3",
            params![event, OFFERED, draft_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let Some(row) = detail.as_deref().and_then(shown_of) else {
        return Ok(Offered::NoEvent);
    };
    Ok(match read_shown(conn, row, draft_id, SHOWN_OFFERED)? {
        Some((body, recipients, source_version)) => Offered::Shown(Seen {
            draft_id,
            body: Some(body),
            recipients,
            source_version,
        }),
        None => Offered::NoRow,
    })
}

fn press_approve(
    conn: &Connection,
    draft_id: i64,
    event: i64,
    interaction: i64,
    now: Timestamp,
) -> Result<Outcome, Error> {
    let tx = conn.unchecked_transaction()?;
    if let Some(already) = already(&tx, draft_id, interaction)? {
        return Ok(already);
    }
    let outcome = match offered(&tx, draft_id, event)? {
        Offered::Shown(seen) => approve(&tx, &seen, None, By::Button(interaction), now)?,
        // A missing recorded row never approves: the press closes.
        Offered::NoRow => Outcome::Gone,
        Offered::NoEvent => Outcome::Changed,
    };
    tx.commit()?;
    Ok(outcome)
}

async fn run_press<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    interaction: InteractionRef,
    pressed: Pressed,
) {
    if let Err(e) = inner.discord.defer(&interaction).await {
        inner.log.line(&format!("defer failed: {e}"));
    }
    let answer = |state, words: Sentence| (words.plain(), Sheet::said(state, words));
    let said = |state, text: &'static str| answer(state, Sentence::word(text));
    let (text, sheet) = match pressed {
        Pressed::Approve { draft_id, event } => match &inner.events {
            Some(events) => {
                // Discord's ids fit in 63 bits; one that does not is no press of the person's.
                let id = i64::try_from(interaction.id).unwrap_or(-1);
                let now = inner.now();
                match events.with_conn(|c| press_approve(c, draft_id, event, id, now)) {
                    Ok(o) => answer(o.state(), o.sentence()),
                    Err(e) => {
                        inner.log.line(&format!("an approval was not written: {e}"));
                        said(SheetState::NotApproved, NOT_WRITTEN)
                    }
                }
            }
            None => said(SheetState::NotApproved, NOT_WRITTEN),
        },
        Pressed::Page => {
            let page = inner.events.as_ref().and_then(|events| {
                let k = key(events);
                pages()
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|(p, _, _)| *p == k)
                    .map(|(_, addr, tokens)| (addr.clone(), tokens.clone()))
            });
            let link = if super::page::forwarded(&inner) {
                LINK_FORWARDED
            } else {
                LINK
            };
            match page {
                Some((addr, tokens)) => Sheet::link(Sentence::word(link), &addr, &tokens.issue()),
                None => said(SheetState::NoPage, NO_PAGE),
            }
        }
    };
    let answer = Outgoing::composed(text);
    if let Err(e) = inner.answer(&interaction, answer, &sheet).await {
        inner.log.line(&format!("followup failed: {e}"));
    }
}

// ---- the page ----

/// The one-time page tokens handed out, and the one-time nonces of the forms drawn, each with
/// what its form showed.
#[derive(Default)]
pub struct Tokens {
    pages: Mutex<HashSet<String>>,
    nonces: Mutex<HashMap<String, Drawn>>,
    /// The nonces of the forms at [`TALK`], each with the offer its form showed.
    offers: Mutex<HashMap<String, TalkOffer>>,
    /// The store for [`TALK`] alone, as the running page has it: so a link or a nonce for that address
    /// does nothing for the drafts, and one for the drafts gives no permission.
    talk: Option<Box<Tokens>>,
}

/// What a form showed: what it approves, and beside it the subject, which no approval is bound
/// to, and the body it drew, in its text field or as it is.
struct Drawn {
    seen: Seen,
    subject: Option<String>,
    text: String,
}

pub(super) fn random_hex() -> String {
    let mut raw = [0u8; 16];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut raw));
    filled.expect("/dev/urandom must be readable");
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

impl Tokens {
    pub fn new() -> Self {
        Self::default()
    }

    /// Those of a running page: the drafts and [`TALK`] have a store each.
    fn of_page() -> Self {
        Tokens {
            talk: Some(Box::default()),
            ..Self::default()
        }
    }

    /// The store for [`TALK`].
    fn talk(&self) -> &Tokens {
        self.talk.as_deref().unwrap_or(self)
    }

    /// A new page token.
    pub fn issue(&self) -> String {
        let t = random_hex();
        self.pages.lock().unwrap().insert(t.clone());
        t
    }

    fn redeem(&self, token: &str) -> bool {
        self.pages.lock().unwrap().remove(token)
    }

    /// A nonce for a form of draft `id`, drawn from `cur` with the body `text`: one that approves
    /// it `as_is`, or the edit form.
    fn nonce_for(&self, id: i64, cur: &Current, text: &str, as_is: bool) -> String {
        let drawn = Drawn {
            seen: Seen {
                draft_id: id,
                body: as_is.then(|| text.to_string()),
                recipients: cur.recipients.clone(),
                source_version: cur.source_version.clone(),
            },
            subject: cur.subject.clone(),
            text: text.to_string(),
        };
        let n = random_hex();
        self.nonces.lock().unwrap().insert(n.clone(), drawn);
        n
    }

    /// Spends a nonce drawn for draft `id`; a nonce of another draft spends nothing.
    fn spend(&self, nonce: &str, id: i64) -> Option<Drawn> {
        let mut map = self.nonces.lock().unwrap();
        if map.get(nonce).is_some_and(|d| d.seen.draft_id == id) {
            map.remove(nonce)
        } else {
            None
        }
    }

    /// A nonce for the form that shows `offer`.
    fn nonce_for_offer(&self, offer: TalkOffer) -> String {
        let n = random_hex();
        self.offers.lock().unwrap().insert(n.clone(), offer);
        n
    }
}

/// Every value from the record that goes into the page goes through here.
pub(super) fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// The form field that says the page showed each hidden character as a mark.
const MARKED: &str = "marked";

/// `s` escaped, each of its hidden characters drawn as a mark with its code in place of itself.
/// Words from the record make no such mark: their markup is escaped.
fn marks(s: &str, place: Place) -> String {
    let mut out = String::new();
    let mut from = 0;
    for (at, c) in layout::hidden_in(s, place) {
        out.push_str(&escape(&s[from..at]));
        out.push_str(&format!("<mark dir=\"ltr\">{}</mark>", layout::code(c)));
        from = at + c.len_utf8();
    }
    out + &escape(&s[from..])
}

/// The characters of a body that are approved nowhere, each with the byte it starts at.
fn barred_in(body: &str) -> Vec<(usize, char)> {
    let mut found = layout::hidden_in(body, Place::Body);
    found.retain(|(_, c)| !layout::may_stay(*c));
    found
}

/// `text` without its characters that are approved nowhere, and those characters. Its line breaks
/// are LF, so none of them hides or bares another: one pass finds all.
fn take_out(text: &str) -> (String, Vec<char>) {
    let mut left = String::new();
    let mut from = 0;
    let mut taken = Vec::new();
    for (at, c) in barred_in(text) {
        left.push_str(&text[from..at]);
        from = at + c.len_utf8();
        taken.push(c);
    }
    (left + &text[from..], taken)
}

/// `s` without U+0000, of which the HTML parser makes a U+FFFD in a `textarea`. The line breaks go
/// first, so that a CR and an LF on its two sides stay two.
fn without_nul(s: String) -> String {
    if s.contains('\0') {
        line_breaks(&s).replace('\0', "")
    } else {
        s
    }
}

/// What the person wrote, where no form is drawn for it: in a field to copy it from exactly, and
/// above that with its marks when it has any.
fn to_copy(text: &str) -> String {
    let text = without_nul(text.to_string());
    let marked = if layout::hidden_in(&text, Place::Body).is_empty() {
        String::new()
    } else {
        let marked = marks(&text, Place::Body);
        format!("<p style=\"white-space:pre-wrap\">{marked}</p>")
    };
    format!(
        "<p>{EDITED_TEXT}</p>{marked}\
         <textarea readonly rows=\"12\" cols=\"80\">\n{}</textarea>",
        escape(&text)
    )
}

/// The page has forms, so its referrer policy, here and in [`to_bytes`], is `same-origin`: under
/// `no-referrer` a browser posts them with `Origin: null`, which is refused. The address, with its
/// token, still goes to no other site.
fn html(body: &str) -> String {
    titled(TITLE, body)
}

fn titled(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"ja\"><head><meta charset=\"utf-8\">\
         <meta name=\"referrer\" content=\"same-origin\"><title>{title}</title></head>\
         <body><h1>{title}</h1>{body}</body></html>"
    )
}

fn text(status: u16, t: &str) -> Response {
    Response {
        status,
        body: html(&format!("<p>{}</p>", escape(t))),
    }
}

pub(super) fn header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    request
        .lines()
        .skip(1)
        .take_while(|l| !l.is_empty())
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim())
        })
}

/// Whether `h` (`host`, `host:port` or `[::1]:port`) names the loopback itself.
pub(super) fn names_loopback(h: &str) -> bool {
    let name = if let Some(rest) = h.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        h.split(':').next().unwrap_or("")
    };
    matches!(name, "127.0.0.1" | "localhost" | "::1")
}

/// A request that carries an `Origin` must carry this page's own: the `Host` it was sent to.
pub(super) fn origin_is_own(request: &str) -> bool {
    header(request, "origin").is_none_or(|o| {
        o.strip_prefix("http://")
            .is_some_and(|rest| Some(rest) == header(request, "host"))
    })
}

/// Decodes one `application/x-www-form-urlencoded` value; `None` when it is not UTF-8.
pub(super) fn decode(v: &str) -> Option<String> {
    let bytes = v.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

pub(super) fn form_value(body: &str, key: &str) -> Option<String> {
    body.split('&')
        .find_map(|kv| kv.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
        .and_then(decode)
}

/// The form field of the button that takes the characters that are approved nowhere out of the body.
const TAKE_OUT: &str = "take_out";

/// Whether the form is a press of that button; `None` when it has the field in any other shape than
/// the button's, which is neither that press nor an approval.
fn asks_to_take_out(form: &str) -> Option<bool> {
    let mut values = form.split('&').filter_map(|kv| {
        let (key, value) = kv.split_once('=').unwrap_or((kv, ""));
        (decode(key).as_deref() == Some(TAKE_OUT)).then_some(value)
    });
    match (values.next(), values.next()) {
        (None, _) => Some(false),
        (Some("1"), None) => Some(true),
        _ => None,
    }
}

/// Answers one request from a peer that is (`loopback`) or is not on the loopback: the peer,
/// host and origin first; then `GET /?t=<token>` (the list, which writes nothing) or
/// `POST /approve` with `id`, the form's nonce and, for an edit, `body`; with `take_out` it
/// approves nothing and writes nothing. The same two at [`TALK`] show and give the permission to ask an
/// AI outside in a talk (kureha#354), by links and nonces of their own.
pub fn respond(
    db: &Path,
    tokens: &Tokens,
    loopback: bool,
    request: &str,
    now: Timestamp,
) -> Response {
    if !loopback || !header(request, "host").is_some_and(names_loopback) || !origin_is_own(request)
    {
        return text(403, REFUSED);
    }
    let line = request.lines().next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    match (method, target.split('?').next().unwrap_or("")) {
        ("GET", "/") => {
            match token_of(target) {
                Some(t) if tokens.redeem(t) => {}
                _ => return text(403, REFUSED),
            }
            match list_page(db, tokens, "", None) {
                Ok(body) => Response { status: 200, body },
                Err(_) => text(500, NO_RECORD),
            }
        }
        ("POST", "/approve") => post(db, tokens, request, now),
        ("GET", TALK) => match token_of(target) {
            Some(t) if tokens.talk().redeem(t) => talk_page(db, tokens.talk(), None, now),
            _ => talk_text(403, TALK_REFUSED),
        },
        ("POST", TALK) => give_talk(db, tokens.talk(), request, now),
        _ => text(405, BAD_REQUEST),
    }
}

/// The page token in the address of a request.
fn token_of(target: &str) -> Option<&str> {
    let (_, query) = target.split_once('?')?;
    query.split('&').find_map(|kv| kv.strip_prefix("t="))
}

/// The body of a POST as its `Content-Length` frames it, or the status that refuses it: 413 when
/// head and announced body together pass [`REQUEST_MAX`], 400 when no length is announced or the
/// body is shorter than announced. Bytes past the announced length are not part of the request
/// (HTTP framing; the connection is closed after the answer), whether or not they were read.
pub(super) fn framed_body(request: &str) -> Result<&str, u16> {
    let Some((head, body)) = request.split_once("\r\n\r\n") else {
        return Err(400);
    };
    let Some(n) = header(request, "content-length").and_then(|v| v.parse::<usize>().ok()) else {
        return Err(400);
    };
    if n.saturating_add(head.len() + 4) > REQUEST_MAX {
        return Err(413);
    }
    if body.len() < n {
        return Err(400);
    }
    body.get(..n).ok_or(400)
}

fn post(db: &Path, tokens: &Tokens, request: &str, now: Timestamp) -> Response {
    let body = match framed_body(request) {
        Ok(b) => b,
        Err(status) => return text(status, BAD_REQUEST),
    };
    let (Some(id), Some(nonce)) = (
        form_value(body, "id").and_then(|v| v.parse::<i64>().ok()),
        form_value(body, "n"),
    ) else {
        return text(400, BAD_REQUEST);
    };
    let posted = form_value(body, "body");
    let to_take_out = match (asks_to_take_out(body), &posted) {
        (Some(false), _) => None,
        (Some(true), Some(posted)) => Some(posted),
        _ => return text(400, BAD_REQUEST),
    };
    let Some(drawn) = tokens.spend(&nonce, id) else {
        return text(403, REFUSED);
    };
    if let Some(posted) = to_take_out {
        return taken_out(db, tokens, id, posted);
    }
    let by = match form_value(body, MARKED) {
        Some(_) => By::MarkedScreen(&drawn),
        None => By::Screen,
    };
    let done = Connection::open(db).map_err(Error::from).and_then(|conn| {
        conn.busy_timeout(Duration::from_secs(5))?;
        let tx = conn.unchecked_transaction()?;
        let o = approve(&tx, &drawn.seen, posted.as_deref(), by, now)?;
        tx.commit()?;
        Ok(o)
    });
    // What the person wrote stays in the field where a hidden character held it back.
    let mut kept = None;
    let (status, lead) = match done {
        Ok(o) => {
            if let Outcome::Unmarked | Outcome::HiddenLeft(_) | Outcome::LookAgain(_) = o {
                kept = posted.as_deref().map(|text| Kept {
                    draft: id,
                    text: line_breaks(text),
                    taken_out: false,
                });
            }
            let status = match o {
                Outcome::Approved => 200,
                Outcome::Empty => 400,
                _ => 409,
            };
            (status, o.sentence().plain())
        }
        Err(_) => return text(500, NOT_WRITTEN),
    };
    // The answer carries the list again with fresh nonces, so the next draft can be dealt with
    // without a second link.
    match list_page(db, tokens, &format!("<p>{}</p>", escape(&lead)), kept) {
        Ok(body) => Response { status, body },
        Err(_) => text(status, &lead),
    }
}

// ---- the permission to ask an AI outside in a talk (kureha#354)

/// The address of its page, and of its form.
const TALK: &str = "/talk";

const TALK_TITLE: &str = "外に聞く許可";
const TALK_INTRO: &str =
    "DM の質問を外の AI に渡してよいか、ここで決めます。押すまで、何も許可しません。";
const TALK_GIVE: &str = "この内容で許可";
const TALK_NONE: &str = "許可を待っている申し出はありません。kureha が動いている端末で `kureha talk offer` を実行し、DM で「外に聞く許可」と送ってください。";
const TALK_REPLACES: &str = "許可すると、いまの許可 #{id} は終わります。";
const TALK_GIVEN: &str = "許可しました。DM でもお知らせします。終わらせるときは、DM で「外に聞かない」と送ってください。";
const TALK_CHANGED: &str = "この申し出は、もう許可を待っていません。何も許可していません。";
const TALK_REFUSED: &str = "このページは開けません。何も許可していません。DM で「外に聞く許可」と送って、新しいリンクを受け取ってください。";
const TALK_NOT_WRITTEN: &str = "記録に書けなかったため、許可していません。";

fn talk_text(status: u16, t: &str) -> Response {
    Response {
        status,
        body: titled(TALK_TITLE, &format!("<p>{}</p>", escape(t))),
    }
}

/// The offer that waits, whole, with the form that gives it; after `press`, what became of that one and
/// its status, above it. Read through a read-only handle: a draw writes nothing. `tokens` is the store
/// for [`TALK`].
fn talk_page(db: &Path, tokens: &Tokens, press: Option<(u16, &str)>, now: Timestamp) -> Response {
    let read = || -> Result<_, Error> {
        let conn = Connection::open_with_flags(
            db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let offer = talk_permission::waiting(&conn, now)?;
        Ok((offer, talk_permission::given(&conn, now)?))
    };
    let (status, lead) = press.unwrap_or((200, ""));
    let Ok((offer, given)) = read() else {
        return match press {
            Some((status, lead)) => talk_text(status, lead),
            None => talk_text(500, NO_RECORD),
        };
    };
    let paragraph = |t: &str| format!("<p>{}</p>", escape(t));
    let mut out = String::new();
    if !lead.is_empty() {
        out.push_str(&paragraph(lead));
    }
    match offer {
        Some(offer) => {
            out.push_str(&paragraph(TALK_INTRO));
            out.push_str("<ul>");
            for line in offer.bounds.lines() {
                out.push_str(&format!("<li>{}</li>", escape(&line)));
            }
            // The desk's own words, with each space and a mark for each character that does not show.
            let desk = [
                ("desk", marks(&offer.bounds.desk, Place::Line)),
                ("folder", marks(&offer.bounds.folder, Place::Line)),
            ];
            out.push_str(&format!(
                "<li style=\"white-space:pre-wrap\">{}</li></ul>",
                laid("talk_desk", &desk)
            ));
            for word in ["talk_amounts", "talk_not_used"] {
                out.push_str(&paragraph(&laid(word, &[])));
            }
            if let Some(id) = given {
                out.push_str(&paragraph(&TALK_REPLACES.replace("{id}", &id.to_string())));
            }
            let n = tokens.nonce_for_offer(offer);
            out.push_str(&format!(
                "<form method=\"post\" action=\"{TALK}\" data-kind=\"talk\">\
                 <input type=\"hidden\" name=\"n\" value=\"{n}\">\
                 <p><button type=\"submit\">{TALK_GIVE}</button></p></form>"
            ));
        }
        None if press.is_none() => out.push_str(&paragraph(TALK_NONE)),
        None => {}
    }
    Response {
        status,
        body: titled(TALK_TITLE, &out),
    }
}

/// The person's press on that form: it gives the offer the form showed, and nothing else. The form has
/// no value of it, so none can be changed on the way. `now` is when the request came; a wait for the
/// record counts on from there.
fn give_talk(db: &Path, tokens: &Tokens, request: &str, now: Timestamp) -> Response {
    let came = Instant::now();
    let now = || now + came.elapsed();
    let body = match framed_body(request) {
        Ok(b) => b,
        Err(status) => return talk_text(status, BAD_REQUEST),
    };
    let Some(nonce) = form_value(body, "n") else {
        return talk_text(400, BAD_REQUEST);
    };
    let shown = tokens.offers.lock().unwrap().remove(&nonce);
    let Some(shown) = shown else {
        return talk_text(403, TALK_REFUSED);
    };
    let done = Connection::open(db).map_err(Error::from).and_then(|conn| {
        conn.busy_timeout(Duration::from_secs(5))?;
        talk_permission::give(&conn, &shown, now)
    });
    match done {
        Ok(true) => talk_page(db, tokens, Some((200, TALK_GIVEN)), now()),
        Ok(false) => talk_page(db, tokens, Some((409, TALK_CHANGED)), now()),
        Err(_) => talk_text(500, TALK_NOT_WRITTEN),
    }
}

/// A fresh one-time link to that page of the bot whose event log is `events`; `None` while it does not
/// run.
pub(super) fn talk_link(events: &Arc<EventLog>) -> Option<String> {
    let k = key(events);
    let pages = pages().lock().unwrap();
    let (_, addr, tokens) = pages.iter().find(|(p, _, _)| *p == k)?;
    Some(format!("http://{addr}{TALK}?t={}", tokens.talk().issue()))
}

/// The text the person wrote for a draft, which the page goes on showing.
struct Kept {
    draft: i64,
    text: String,
    /// It is what [`taken_out`] left.
    taken_out: bool,
}

/// Answers the press that takes the characters that are approved nowhere out of `posted`, the text
/// in the field of draft `id`: the page again, with what is left in the field, to be read and then
/// approved by the button that is there for it. Nothing is approved or written here (kureha#291).
fn taken_out(db: &Path, tokens: &Tokens, id: i64, posted: &str) -> Response {
    let (left, taken) = take_out(&line_breaks(posted));
    let lead = if taken.is_empty() {
        Sentence::word(NONE_TO_TAKE)
    } else {
        let n = i64::try_from(taken.len()).unwrap_or(i64::MAX);
        let holes = vec![("n", SheetHole::N(n)), ("codes", SheetHole::Codes(taken))];
        Sentence::of(TAKEN_OUT, holes)
    };
    let kept = Kept {
        draft: id,
        text: left.clone(),
        taken_out: true,
    };
    let lead = format!("<p>{}</p>", escape(&lead.plain()));
    match list_page(db, tokens, &lead, Some(kept)) {
        Ok(body) => Response { status: 200, body },
        Err(_) => Response {
            status: 500,
            body: html(&format!("<p>{NO_RECORD}</p>{}", to_copy(&left))),
        },
    }
}

/// The drafts of open matters (the newest of each), each with an edit form and an as-is form
/// carrying their own one-time nonces; the as-is form only where the body has no character that is
/// approved nowhere, and neither where the subject or the recipients have one. The edit form has
/// the button that takes such characters out while its field holds one. The edit form of the draft
/// that `kept` names holds the text there. Read through a read-only handle: a draw writes nothing.
fn list_page(db: &Path, tokens: &Tokens, lead: &str, kept: Option<Kept>) -> Result<String, Error> {
    let conn = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let ids: Vec<i64> = conn
        .prepare(
            "SELECT d.id FROM draft d JOIN matter m ON m.id = d.matter_id AND m.account = d.account
             WHERE d.account = ?1 AND m.state = 'open'
               AND d.id = (SELECT max(d2.id) FROM draft d2
                           WHERE d2.account = d.account AND d2.matter_id = d.matter_id)
             ORDER BY d.id",
        )?
        .query_map(params![ACCOUNT], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut out = format!("{lead}<p>{INTRO}</p>");
    let mut any = false;
    let mut kept_shown = false;
    for id in ids {
        let Some(cur) = current(&conn, id)? else {
            continue;
        };
        any = true;
        let kept = kept.as_ref().filter(|k| k.draft == id);
        kept_shown |= kept.is_some();
        // Two texts stand one above the other after a press that took characters out.
        let draft_text = match kept {
            Some(Kept {
                taken_out: true, ..
            }) => format!("<p>{DRAFT_TEXT}</p>"),
            _ => String::new(),
        };
        let subject = cur.subject.as_deref().unwrap_or(NO_SUBJECT);
        out.push_str(&format!(
            "<section><h2>{SUBJECT}{}</h2><p>{TO}{}</p>",
            marks(subject, Place::Line),
            marks(&recipients_line(&cur.recipients), Place::Line)
        ));
        let drawn = marks(&cur.body, Place::Body);
        let hidden = Hidden::of(&cur, &cur.body);
        let any_hidden = !hidden.none();
        let barred = hidden.barred();
        if any_hidden {
            out.push_str(&format!("<p>{MARKS}</p>"));
        }
        let refused = if !cur.current_version() {
            Some(NEWER_SOURCE.to_string())
        } else if !barred.fixed.is_empty() {
            Some(naming(HIDDEN_FIXED, &barred.fixed).plain())
        } else {
            None
        };
        if let Some(why) = refused {
            // No form is drawn: what the person wrote is shown, to be copied.
            if let Some(kept) = kept {
                out.push_str(&to_copy(&kept.text));
            }
            out.push_str(&format!(
                "{draft_text}<p style=\"white-space:pre-wrap\">{drawn}</p><p>{}</p></section>",
                escape(&why)
            ));
            continue;
        }
        let approved = live_approval(&conn, id)?;
        if approved.is_some() {
            out.push_str(&format!("<p>{IS_APPROVED}</p>"));
        }
        let holds = approved.is_some();
        let (what, shown) = match (kept, approved) {
            // A kept text that is the approved one is called so.
            (Some(k), Some(approved)) if k.text == line_breaks(&approved) => {
                (APPROVED_TEXT, approved)
            }
            (Some(k), _) => (EDITED_TEXT, k.text.clone()),
            (None, Some(approved)) => (APPROVED_TEXT, approved),
            (None, None) => ("", cur.body.clone()),
        };
        // A `textarea` holds no mark, and the draft's body below is not this text: also not the
        // draft's own without its U+0000, which can bare a joiner that has no mark below.
        let shown = without_nul(shown);
        if shown != cur.body && !layout::hidden_in(&shown, Place::Body).is_empty() {
            if !any_hidden {
                out.push_str(&format!("<p>{MARKS}</p>"));
            }
            if !what.is_empty() {
                out.push_str(&format!("<p>{what}</p>"));
            }
            out.push_str(&format!(
                "<p style=\"white-space:pre-wrap\">{}</p>",
                marks(&shown, Place::Body)
            ));
        } else if holds && what == EDITED_TEXT {
            // The page has just said that the draft is approved: not with this text.
            out.push_str(&format!("<p>{what}</p>"));
        }
        // The HTML parser drops one line break right after `<textarea>`: the form writes one
        // there, so that a body's own first line break is kept.
        let edit = tokens.nonce_for(id, &cur, &shown, false);
        let field_barred = !barred_in(&line_breaks(&shown)).is_empty();
        let take_out = if field_barred {
            format!(
                "<p><button type=\"submit\" name=\"{TAKE_OUT}\" value=\"1\">{TAKE_OUT_LABEL}\
                 </button></p>"
            )
        } else {
            String::new()
        };
        out.push_str(&format!(
            "<form method=\"post\" action=\"/approve\" data-kind=\"edit\" data-draft=\"{id}\">\
             <input type=\"hidden\" name=\"id\" value=\"{id}\">\
             <input type=\"hidden\" name=\"n\" value=\"{edit}\">\
             <input type=\"hidden\" name=\"{MARKED}\" value=\"1\">\
             <textarea name=\"body\" rows=\"12\" cols=\"80\">\n{}</textarea>\
             {take_out}<p><button type=\"submit\">{APPROVE_EDITED}</button></p></form>",
            escape(&shown),
        ));
        if !barred.body.is_empty() {
            let why = if field_barred { MARKS_GO } else { MARKS_GONE };
            out.push_str(&format!(
                "{draft_text}<p style=\"white-space:pre-wrap\">{drawn}</p><p>{}</p></section>",
                escape(&naming(why, &barred.body).plain())
            ));
            continue;
        }
        let as_is = tokens.nonce_for(id, &cur, &cur.body, true);
        let stay = if any_hidden { MARKS_STAY } else { "" };
        out.push_str(&format!(
            "<form method=\"post\" action=\"/approve\" data-kind=\"as-is\" data-draft=\"{id}\">\
             {draft_text}<p style=\"white-space:pre-wrap\">{drawn}</p>\
             <input type=\"hidden\" name=\"id\" value=\"{id}\">\
             <input type=\"hidden\" name=\"n\" value=\"{as_is}\">\
             <input type=\"hidden\" name=\"{MARKED}\" value=\"1\">\
             <p>{stay}<button type=\"submit\">{APPROVE_LABEL}</button></p></form></section>"
        ));
    }
    if !any {
        out.push_str(&format!("<p>{NONE}</p>"));
    }
    if let Some(kept) = kept.filter(|_| !kept_shown) {
        out.push_str(&format!("<p>{GONE}</p>{}", to_copy(&kept.text)));
    }
    Ok(html(&out))
}

pub(super) fn to_bytes(r: &Response) -> Vec<u8> {
    let reason = match r.status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Content Too Large",
        _ => "Internal Server Error",
    };
    format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: same-origin\r\n\
         Connection: close\r\n\r\n{}",
        r.status,
        r.body.len(),
        r.body
    )
    .into_bytes()
}

/// Reads one request whole: the head, then as much body as it announces, and no more. `None`
/// when head and announced body pass [`REQUEST_MAX`] (to be answered 413); one cut short is
/// given as it came (refused by [`framed_body`]); bytes past the announced body are not part of
/// the request.
pub(super) async fn read_request<S: AsyncRead + Unpin>(stream: &mut S) -> Option<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
            let want = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if want.saturating_add(end + 4) > REQUEST_MAX {
                return None;
            }
            if buf.len() >= end + 4 + want {
                break;
            }
        }
        if buf.len() > REQUEST_MAX {
            return None;
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Answers one request of `stream`.
async fn answer<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    loopback: bool,
    db: &Path,
    tokens: &Tokens,
) {
    let response = match read_request(&mut stream).await {
        Some(request) => respond(db, tokens, loopback, &request, Timestamp::now()),
        None => text(413, BAD_REQUEST),
    };
    super::weekly::page_answered(db, response.status, Timestamp::now());
    let _ = stream.write_all(&to_bytes(&response)).await;
    let _ = stream.shutdown().await;
}

/// The page's answer to a request with no token.
pub(crate) fn refusal() -> String {
    text(403, REFUSED).body
}

/// Runs the approval page for a bot: binds the loopback interface, makes the page reachable from
/// the DM's page button, voids the approvals that no longer hold, offers each draft that waits
/// and whose DM Discord has not accepted, once the gate is open, and serves until dropped. A page
/// that cannot bind is told by `page::open`; the voiding and the offers go on without it.
pub async fn run<D: Discord, M: Model>(bot: Bot<D, M>, db: PathBuf) {
    let Some(events) = bot.inner.events.clone() else {
        return;
    };
    // The loopback listener is the read-only page's (`page::open`); this module only answers.
    let page = super::page::Page::Approval;
    let listener = super::page::open(&bot, page, "the approval page").await;
    let tokens = Arc::new(Tokens::of_page());
    {
        let mut pages = pages().lock().unwrap();
        let k = key(&events);
        pages.retain(|(p, _, _)| *p != k);
        if let Some(Ok(addr)) = listener.as_ref().map(|l| l.local_addr()) {
            pages.push((k, addr.to_string(), tokens.clone()));
        }
    }
    // In a task of its own, so that a wait for the database or for Discord holds no request up.
    tokio::spawn(async move {
        let now = bot.inner.now();
        let last = bot.inner.last_draft.get().copied().unwrap_or(i64::MAX);
        let ready = events.with_conn(|c| {
            void_stale(c, now)?;
            unoffered(c, last)
        });
        match ready {
            Ok(ids) => {
                // A closed gate would drop them until the next start.
                while !ids.is_empty() && !bot.inner.children.is_open() {
                    tokio::time::sleep(OPEN_LOOK).await;
                }
                for id in ids {
                    // Approved on the page, dismissed or forgotten meanwhile.
                    if let Ok(false) = events.with_conn(|c| not_shown(c, id)) {
                        continue;
                    }
                    if let Err(e) = offer(&bot, id).await {
                        bot.inner
                            .log
                            .line(&format!("draft {id} could not be offered: {e}"));
                    }
                }
            }
            Err(e) => bot
                .inner
                .log
                .line(&format!("the drafts to approve could not be read: {e}")),
        }
    });
    let Some(listener) = listener else {
        return;
    };
    loop {
        let Ok((stream, peer)) = listener.accept().await else {
            continue;
        };
        let loopback = peer.ip().to_canonical().is_loopback();
        let (db, tokens) = (db.clone(), tokens.clone());
        tokio::spawn(async move {
            let _ = tokio::time::timeout(
                Duration::from_secs(10),
                answer(stream, loopback, &db, &tokens),
            )
            .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "127.0.0.1:4000";

    /// A POST whose head carries `pad` bytes of an extra header, announcing `announced` bytes.
    fn request(pad: usize, announced: usize, body: &str) -> String {
        format!(
            "POST /approve HTTP/1.1\r\nHost: {HOST}\r\nX-Pad: {}\r\nContent-Length: {announced}\r\n\r\n{body}",
            "p".repeat(pad)
        )
    }

    /// A record with one mail, its open matter and one draft; returns (connection, draft id).
    fn record(name: &str) -> (Connection, i64) {
        let dir = std::env::temp_dir().join(format!(
            "kureha-approval-unit-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conn = store::open(&dir.join("kureha.db")).unwrap();
        conn.execute_batch(
            "INSERT INTO source_observation
                 (account, source, source_ref, version, body, detail, observed_at)
             VALUES (1, 'mail', '<m1@example.com>', 'v1', 'hi', '{}', '2026-12-20T09:00:00Z');
             INSERT INTO matter (account, kind, summary, state, written_by, created_at,
                                 source_observation_id)
             VALUES (1, 'needs_reply', 's', 'open', 'ai', '2026-12-20T09:00:00Z', 1);
             INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
             VALUES (1, 1, 'the draft', '[\"a@example.com\"]', 'v1', '2026-12-20T09:00:00Z');",
        )
        .unwrap();
        (conn, 1)
    }

    fn approve_now(conn: &Connection, draft: i64, edited: Option<&str>, by: By) -> i64 {
        let seen = Seen {
            draft_id: draft,
            body: edited.is_none().then(|| "the draft".to_string()),
            recipients: "[\"a@example.com\"]".to_string(),
            source_version: Some("v1".to_string()),
        };
        let tx = conn.unchecked_transaction().unwrap();
        let o = approve(&tx, &seen, edited, by, Timestamp::UNIX_EPOCH).unwrap();
        tx.commit().unwrap();
        assert_eq!(o, Outcome::Approved);
        conn.last_insert_rowid()
    }

    #[test]
    fn a_draft_body_changed_after_the_approval_voids_it() {
        for (name, edited, by) in [
            ("button", None, By::Button(9)),
            ("screen", Some("an edited body"), By::Screen),
        ] {
            let (conn, d) = record(name);
            let id: i64 = {
                approve_now(&conn, d, edited, by);
                conn.query_row("SELECT max(id) FROM approval", [], |r| r.get(0))
                    .unwrap()
            };
            assert!(live(&conn, id).unwrap(), "{name}");
            conn.execute("UPDATE draft SET body = 'rewritten' WHERE id = ?1", [d])
                .unwrap();
            assert!(
                !live(&conn, id).unwrap(),
                "{name}: a rewritten draft keeps it"
            );
            assert_eq!(
                void_stale(&conn, Timestamp::UNIX_EPOCH).unwrap(),
                1,
                "{name}"
            );
        }
    }

    #[test]
    fn a_request_over_the_cap_with_its_head_is_refused() {
        // The body alone is within the cap; head and body together are not.
        let body = "x".repeat(REQUEST_MAX - 100);
        let r = request(200, body.len(), &body);
        assert!(r.len() > REQUEST_MAX);
        let got = respond(
            Path::new("/nonexistent/kureha.db"),
            &Tokens::new(),
            true,
            &r,
            Timestamp::UNIX_EPOCH,
        );
        assert_eq!(got.status, 413);
    }

    #[test]
    fn bytes_past_the_announced_length_are_not_part_of_the_request() {
        let form = "id=1&n=abc&body=ok";
        let r = request(0, form.len(), &format!("{form}&body=more"));
        assert_eq!(framed_body(&r), Ok(form));
        // Cut short: refused.
        let r = request(0, form.len() + 5, form);
        assert_eq!(framed_body(&r), Err(400));
        // No length: refused.
        let r = format!("POST /approve HTTP/1.1\r\nHost: {HOST}\r\n\r\n{form}");
        assert_eq!(framed_body(&r), Err(400));
    }

    #[tokio::test]
    async fn the_socket_reader_refuses_a_head_and_body_over_the_cap() {
        let (mut client, server) = tokio::io::duplex(4 * REQUEST_MAX);
        let body = "x".repeat(REQUEST_MAX - 100);
        let r = request(200, body.len(), &body);
        client.write_all(r.as_bytes()).await.unwrap();
        answer(
            server,
            true,
            Path::new("/nonexistent/kureha.db"),
            &Tokens::new(),
        )
        .await;
        let mut out = Vec::new();
        client.read_to_end(&mut out).await.unwrap();
        assert!(
            String::from_utf8_lossy(&out).starts_with("HTTP/1.1 413"),
            "{}",
            String::from_utf8_lossy(&out[..out.len().min(200)])
        );
    }
}
