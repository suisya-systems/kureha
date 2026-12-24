//! The send gate (kureha#105): the only way from an approved draft to a sender.
//!
//! A send passes only with an approval that still holds ([`approval::live`]), bound to exactly
//! its body, recipients and source version, and only when the kind the gate computes itself
//! ([`kind_of`], from the record alone, never from a field a model wrote) has no new recipient,
//! no attachment and no link. Every send gets a number ([`submit`]) and waits for the undo window
//! before it goes to the sender; the person can cancel it within the window ([`cancel`]). The
//! window starts only once Discord accepted a message carrying the send's cancel button, after
//! the latest start of kureha ([`shown`], and the control DMs of [`pass`]). A stop cancels every
//! waiting send in the transaction that closes the gate ([`cancel_waiting`]).
//!
//! Before a send is handed to the sender its row is written `unknown` ([`dispatch_due`]); only
//! the sender's own success makes it `sent`. A send whose result is unknown (the sender failed,
//! or kureha died while it ran) is never handed over again: the gate shows the case to the
//! person ([`tell_due`]).
//!
//! Every path that decides on a send (the offer, [`submit`] and the claim of [`dispatch_due`])
//! asks [`judge`], which also runs the admitted checks of the kind (`checked.rs`, kureha#176).
//! While the kind acts at "show only", a draft a check refuses is shown with a warning and a
//! button that sends it anyway, over the checks that warning named and no other; at a higher
//! step the refusal is hard. A send a check cancels at the claim was handed to no one, so its
//! approval is offered again and may be numbered anew.
//!
//! The limit of these protections: they stop data being carried out through new channels (new
//! recipients, attachments, links); they do not stop text in a mail from steering what the AI
//! writes.
//!
//! The only sender is the dry-run one (`sender.rs`), so the texts say that a send is recorded
//! and reaches no one. The texts shown to the person are this module's own, in the person's
//! language (Japanese).

use super::approval;
use super::bound::MESSAGE_LIMIT;
use super::checked::{self, Flag};
use super::checks::Checks;
use super::kind::{Audience, Connector, Kind, Operation, SendContent, kind_of};
use super::ladder::{self, Stage};
use super::layout::{Dm, said};
use super::sender::{DryRunSender, Outgoing as SendOut, Sender};
use super::{Bot, Button, Discord, Incoming, Inner, InteractionRef, Model, Outgoing};
use crate::Error;
use crate::store::{self, EventLog};
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;

/// The one account there is (`account` table).
const ACCOUNT: i64 = 1;

/// How long a send waits, after the person was shown its cancel button, before it goes to the
/// sender.
pub const UNDO_WINDOW: SignedDuration = SignedDuration::from_mins(5);

/// How often the running bot's gate looks for work.
const TICK: Duration = Duration::from_secs(15);

// The events the gate writes; each send's ref is `send@<number>`.
pub const QUEUED_EVENT: &str = "send_queued";
pub const CANCELLED_EVENT: &str = "send_cancelled";
pub const SHOWN_EVENT: &str = "send_shown";
pub const CONTROL_EVENT: &str = "send_control";
pub const TOLD_EVENT: &str = "send_told";
pub const OFFERED_EVENT: &str = "send_offered";

const SEND_PREFIX: &str = "kureha:send:";
const CANCEL_PREFIX: &str = "kureha:send-cancel:";
const ANYWAY_PREFIX: &str = "kureha:send-anyway:";

// The texts.
const OFFER: &str = "承認済みの返信を送信にできます。「送る」を押すと番号を付け、5分待ってから送信として記録します（その間は取り消せます）。今の kureha は記録するだけで、実際には誰にも送りません。";
const OFFER_REFUSED: &str = "この返信は送信にできません: ";
const TO: &str = "宛先: ";
const SUBJECT: &str = "件名: ";
const NO_SUBJECT: &str = "（なし）";
const SEND_LABEL: &str = "送る";
const CANCEL_LABEL: &str = "取り消す";
const QUEUED: &str = "送信 #{n} を受け付けました。5分後（{at} 以降）に送信として記録します（実際には送りません）。それまでは「取り消す」で止められます。";
const ALREADY: &str = "この承認の送信は、もう受け付けています（#{n}）。";
const CLOSED: &str = "止めている間は、送信を受け付けません。";
const NOT_LIVE: &str = "承認がもう有効ではありません（下書きか元のメールが変わりました）。";
const NEW_RECIPIENT: &str = "元のやり取りにいない宛先が含まれています。";
const ATTACHMENT: &str = "添付があります。";
const LINK: &str = "リンクが含まれています。";
const OPERATION: &str = "返信以外の送信は、まだ扱えません。";
const CHECK: &str = "検査が止めました。";
const WARNING: &str = "この返信には検査の警告があります。内容を確かめてから決めてください。";
const WARNING_HOW: &str = "「警告を承知で送る」を押すと番号を付け、5分待ってから送信として記録します（その間は取り消せます）。今の kureha は記録するだけで、実際には誰にも送りません。";
const ANYWAY_LABEL: &str = "警告を承知で送る";
const TOO_MANY: &str = "検査の警告が多く、ここに表示しきれないため、送信にできません。";
const CANCELLED: &str = "送信 #{n} を取り消しました。記録も送信もしていません。";
const CANCEL_SENT: &str =
    "送信 #{n} はもう送信として記録しました（実際には誰にも送っていません）。取り消せません。";
const CANCEL_UNKNOWN: &str = "送信 #{n} は、記録できたかどうか分かりません。取り消せません。";
const CANCEL_ALREADY: &str = "送信 #{n} はもう取り消されています。";
const CANCEL_NONE: &str = "その送信は見つかりません。";
const NOT_WRITTEN: &str = "記録に書けなかったため、受け付けていません。";
const TOLD_UNKNOWN: &str = "送信 #{n} は、送信として記録できたかどうか分かりません。kureha はこれをやり直しません。今の kureha は実際には送らないため、相手には何も届いていません。`kureha sends` に載っていなければ、記録されていません。";
const TOLD_STOPPED: &str =
    "送信 #{n} は、止める操作があったため取り消しました。記録も送信もしていません。";
const TOLD_REFUSED: &str = "送信 #{n} は取り消しました: {why} 記録も送信もしていません。";

/// Fills `{n}`, `{at}` and `{why}` in one pass, so that a value is never read again as a hole.
fn fill(template: &str, n: i64, at: &str, why: &str) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let j = rest[i..].find('}').map_or(rest.len(), |j| i + j + 1);
        match &rest[i..j] {
            "{n}" => out.push_str(&n.to_string()),
            "{at}" => out.push_str(at),
            "{why}" => out.push_str(why),
            other => out.push_str(other),
        }
        rest = &rest[j..];
    }
    out.push_str(rest);
    out
}

fn send_ref(number: i64) -> String {
    format!("send@{number}")
}

/// Why the gate refuses a send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// A recipient who is not a party of the original thread.
    NewRecipient,
    Attachment,
    Link,
    /// Anything but a mail reply.
    Operation,
    /// The approval no longer holds.
    NotLive,
    /// An admitted check of the kind.
    Check,
}

/// The `result` of a send a check cancelled at the claim: the one end of a send after which its
/// approval may be numbered again.
const CHECK_RESULT: &str = "refused:check";

impl Refused {
    /// The reason in the person's words.
    pub fn words(self) -> &'static str {
        match self {
            Refused::NewRecipient => NEW_RECIPIENT,
            Refused::Attachment => ATTACHMENT,
            Refused::Link => LINK,
            Refused::Operation => OPERATION,
            Refused::NotLive => NOT_LIVE,
            Refused::Check => CHECK,
        }
    }

    fn code(self) -> &'static str {
        match self {
            Refused::NewRecipient => "new-recipient",
            Refused::Attachment => "attachment",
            Refused::Link => "link",
            Refused::Operation => "operation",
            Refused::NotLive => "not-live",
            Refused::Check => "check",
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        [
            Refused::NewRecipient,
            Refused::Attachment,
            Refused::Link,
            Refused::Operation,
            Refused::NotLive,
            Refused::Check,
        ]
        .into_iter()
        .find(|r| r.code() == code)
    }
}

/// What the gate refuses of a kind: a new recipient, an attachment, a link, or anything but a
/// mail reply. `None`: the kind passes.
pub fn refusal(kind: &Kind) -> Option<Refused> {
    if kind.connector != Connector::Mail || kind.operation != Operation::Reply {
        Some(Refused::Operation)
    } else if kind.audience == Audience::NewRecipient {
        Some(Refused::NewRecipient)
    } else if kind.has_attachment {
        Some(Refused::Attachment)
    } else if kind.has_link {
        Some(Refused::Link)
    } else {
        None
    }
}

/// The content of the send of approval `approval_id`, read from the record alone.
struct Content {
    body: String,
    recipients: Vec<String>,
    thread_party: Vec<String>,
    operation: Option<Operation>,
}

fn content_of(conn: &Connection, approval_id: i64) -> Result<Option<Content>, Error> {
    let row: Option<(String, String, Option<String>, Option<i64>)> = conn
        .query_row(
            "SELECT a.body, a.recipients, m.kind, m.source_observation_id
             FROM approval a
             JOIN draft d ON d.id = a.draft_id AND d.account = a.account
             JOIN matter m ON m.id = d.matter_id AND m.account = a.account
             WHERE a.id = ?1 AND a.account = ?2",
            params![approval_id, ACCOUNT],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((body, recipients, matter_kind, source_row)) = row else {
        return Ok(None);
    };
    // Recipients that do not read as a list of addresses are taken as one unknown recipient,
    // which is never a party of the thread.
    let recipients: Vec<String> =
        serde_json::from_str(&recipients).unwrap_or_else(|_| vec![recipients]);
    let operation = match matter_kind.as_deref() {
        Some("needs_reply") => Some(Operation::Reply),
        _ => None,
    };
    let mut thread_party = Vec::new();
    if let Some(row) = source_row {
        let mut stmt = conn.prepare(
            "SELECT lower(json_extract(o.detail, '$.from')) FROM source_observation o
             JOIN source_observation s ON s.id = ?1 AND s.account = ?2
             WHERE o.account = s.account AND o.source = s.source
               AND (o.id = s.id OR (json_extract(s.detail, '$.thread') IS NOT NULL
                    AND json_extract(o.detail, '$.thread') = json_extract(s.detail, '$.thread')))
               AND json_extract(o.detail, '$.from') IS NOT NULL",
        )?;
        thread_party = stmt
            .query_map(params![row, ACCOUNT], |r| r.get::<_, String>(0))?
            .collect::<Result<_, _>>()?;
    }
    Ok(Some(Content {
        body,
        recipients,
        thread_party,
        operation,
    }))
}

/// What the gate finds of a send.
struct Judged {
    kind: Kind,
    /// What it refuses of the kind itself; no check is run then.
    refused: Option<Refused>,
    /// The checks of the kind that do not let the draft through.
    flags: Vec<Flag>,
    /// The step the kind acts at now.
    stage: Stage,
}

/// What a path does with a send.
enum Ruling {
    Pass,
    Refuse(Refused),
    /// "Show only": the person decides, once shown the checks.
    Warn,
}

impl Judged {
    /// `seen`: the checks a warning named to the person, who then chose to send.
    fn ruling(&self, seen: &[String]) -> Ruling {
        if let Some(r) = self.refused {
            return Ruling::Refuse(r);
        }
        if self.flags.is_empty() {
            return Ruling::Pass;
        }
        if self.stage != Stage::ShowOnly {
            return Ruling::Refuse(Refused::Check);
        }
        if self.flags.iter().all(|f| seen.iter().any(|s| s == f.check)) {
            Ruling::Pass
        } else {
            Ruling::Warn
        }
    }
}

/// The one judgement of a send, for every path: the gate's kind of the send of approval
/// `approval_id`, what it refuses of it, and what the admitted checks of the kind say. `None`
/// when the approval is gone.
fn judge(
    conn: &Connection,
    checks: &Checks,
    approval_id: i64,
    now: Timestamp,
) -> Result<Option<Judged>, Error> {
    let Some(c) = content_of(conn, approval_id)? else {
        return Ok(None);
    };
    let recipients: Vec<&str> = c.recipients.iter().map(String::as_str).collect();
    let party: Vec<&str> = c.thread_party.iter().map(String::as_str).collect();
    let account = ACCOUNT.to_string();
    let kind = kind_of(&SendContent {
        connector: Connector::Mail,
        operation: c.operation.unwrap_or(Operation::Compose),
        account: &account,
        recipients: &recipients,
        thread_party: &party,
        body: &c.body,
        // Neither a draft nor an approval has a place for an attachment, and the sender is
        // handed none.
        attachments: 0,
    });
    let refused = if c.operation.is_none() || recipients.is_empty() {
        Some(Refused::Operation)
    } else {
        refusal(&kind)
    };
    let flags = match refused {
        Some(_) => Vec::new(),
        None => checked::flags(conn, checks, &kind.key(), approval_id)?,
    };
    let stage = ladder::effective_stage(conn, &kind.key(), now)?;
    Ok(Some(Judged {
        kind,
        refused,
        flags,
        stage,
    }))
}

/// The recipients and the subject of approval `id`, as the gate's DMs show them.
fn send_lines(conn: &Connection, id: i64) -> Result<String, Error> {
    let (recipients, subject): (String, Option<String>) = conn.query_row(
        "SELECT a.recipients, json_extract(s.detail, '$.subject')
         FROM approval a
         JOIN draft d ON d.id = a.draft_id AND d.account = a.account
         JOIN matter m ON m.id = d.matter_id AND m.account = a.account
         LEFT JOIN source_observation s ON s.id = m.source_observation_id
                                       AND s.account = a.account
         WHERE a.id = ?1 AND a.account = ?2",
        params![id, ACCOUNT],
        |r| Ok((r.get(0)?, r.get::<_, Option<String>>(1).ok().flatten())),
    )?;
    let to = serde_json::from_str::<Vec<String>>(&recipients)
        .map(|v| v.join(", "))
        .unwrap_or(recipients);
    Ok(format!(
        "{TO}{}\n{SUBJECT}{}",
        super::awaited::escape_cut(&to, 300),
        super::awaited::escape_cut(subject.as_deref().unwrap_or(NO_SUBJECT), 200)
    ))
}

/// `before`, one line per flag and `after`, within Discord's limit; `None` when the checks cannot
/// all be named in it.
fn with_flags(before: &str, flags: &[Flag], after: &str) -> Option<GateText> {
    let fixed = before.chars().count() + after.chars().count() + 2;
    let room = MESSAGE_LIMIT.checked_sub(fixed)?;
    let text = |flags: &[Flag]| {
        Some(format!(
            "{before}\n{}\n{after}",
            checked::lines(flags, room)?
        ))
    };
    Some(GateText {
        shown: text(flags)?,
        kept: text(&checked::without_reasons(flags))?,
    })
}

/// The text of a gate DM, and what its `notice` row keeps of it: the same without the checks'
/// reasons, which can quote any mail the draft was written from or the reply sent before it
/// (kureha#205). So no forget has to find them again.
struct GateText {
    shown: String,
    kept: String,
}

impl From<String> for GateText {
    /// A text with no reason in it.
    fn from(text: String) -> Self {
        GateText {
            shown: text.clone(),
            kept: text,
        }
    }
}

/// The warning that the checks of `flags` refuse approval `id`'s draft, with the button that sends
/// it anyway. The button names the event that holds the checks shown, so a warning that cannot
/// name them all has none.
fn warning(
    conn: &Connection,
    id: i64,
    flags: &[Flag],
    now: Timestamp,
) -> Result<(GateText, Vec<Button>), Error> {
    let lines = send_lines(conn, id)?;
    let Some(text) = with_flags(WARNING, flags, &format!("{WARNING_HOW}\n{lines}")) else {
        return Ok((format!("{TOO_MANY}\n{lines}").into(), Vec::new()));
    };
    let event = checked::warned(conn, id, flags, now)?;
    let anyway = Button {
        custom_id: format!("{ANYWAY_PREFIX}{id}:{event}"),
        label: ANYWAY_LABEL.to_string(),
    };
    Ok((text, vec![anyway]))
}

fn gate_open(conn: &Connection) -> Result<bool, Error> {
    let open: Option<i64> = conn
        .query_row("SELECT open FROM gate WHERE id = 1", [], |r| r.get(0))
        .optional()?;
    Ok(open == Some(1))
}

/// What [`submit`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Submitted {
    /// Numbered and waiting; it goes no earlier than `send_after`, and only once the person was
    /// shown its cancel button for the whole window.
    Queued {
        number: i64,
        send_after: Timestamp,
    },
    /// The approval has a send already; `waiting` while it can still be cancelled.
    Already {
        number: i64,
        waiting: bool,
    },
    /// The gate is closed (a stop).
    Closed,
    /// The approval no longer holds.
    NotLive,
    Refused(Refused),
    /// A check refused the draft under "show only": not numbered, and this is what the person is
    /// shown, with the button that sends it anyway.
    Warned(Outgoing),
}

/// [`submit_with`], with the program's own checks and over no warning.
pub fn submit(conn: &Connection, approval_id: i64, now: Timestamp) -> Result<Submitted, Error> {
    submit_with(conn, &Checks::program(), approval_id, None, now)
}

/// Numbers the send of approval `approval_id`, in one transaction: the gate is open, the
/// approval has no send yet (but for one a check cancelled at the claim), still holds
/// ([`approval::live`], inside this transaction), the kind the gate computes passes, and so do
/// its checks. `warned` is the event of the warning the person chose to send over, if any.
pub fn submit_with(
    conn: &Connection,
    checks: &Checks,
    approval_id: i64,
    warned: Option<i64>,
    now: Timestamp,
) -> Result<Submitted, Error> {
    let tx = conn.unchecked_transaction()?;
    if !gate_open(&tx)? {
        return Ok(Submitted::Closed);
    }
    let existing: Option<(i64, String)> = tx
        .query_row(
            "SELECT number, state FROM send WHERE account = ?1 AND approval_id = ?2
               AND NOT (state = 'cancelled' AND coalesce(result, '') = ?3)
             ORDER BY number LIMIT 1",
            params![ACCOUNT, approval_id, CHECK_RESULT],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((number, state)) = existing {
        return Ok(Submitted::Already {
            number,
            waiting: state == "waiting",
        });
    }
    approval::void_stale(&tx, now)?;
    if !approval::live(&tx, approval_id)? {
        tx.commit()?;
        return Ok(Submitted::NotLive);
    }
    let Some(judged) = judge(&tx, checks, approval_id, now)? else {
        tx.commit()?;
        return Ok(Submitted::NotLive);
    };
    checked::record(&tx, approval_id, &judged.flags, now)?;
    let seen = match warned {
        Some(event) => checked::shown(&tx, approval_id, event)?,
        None => Vec::new(),
    };
    match judged.ruling(&seen) {
        Ruling::Pass => {}
        Ruling::Refuse(r) => {
            tx.commit()?;
            return Ok(Submitted::Refused(r));
        }
        Ruling::Warn => {
            let (text, buttons) = warning(&tx, approval_id, &judged.flags, now)?;
            tx.commit()?;
            return Ok(Submitted::Warned(Outgoing {
                text: text.shown,
                buttons,
            }));
        }
    }
    let kind = judged.kind;
    let send_after = now + UNDO_WINDOW;
    tx.execute(
        "INSERT INTO send (account, approval_id, kind, connector, operation, state, queued_at,
                           send_after)
         VALUES (?1, ?2, ?3, 'mail', 'reply', 'waiting', ?4, ?5)",
        params![
            ACCOUNT,
            approval_id,
            kind.key(),
            now.to_string(),
            send_after.to_string()
        ],
    )?;
    let number = tx.last_insert_rowid();
    store::append(
        &tx,
        now,
        QUEUED_EVENT,
        &send_ref(number),
        &match warned {
            Some(event) => format!("approval={approval_id}{WARNED_IN_DETAIL}{event}"),
            None => format!("approval={approval_id}"),
        },
    )?;
    checked::link(&tx, approval_id, number, now)?;
    tx.commit()?;
    Ok(Submitted::Queued { number, send_after })
}

/// What precedes the warning's event in the detail of the `send_queued` event of a send the person
/// sent over it.
const WARNED_IN_DETAIL: &str = " warned=";

/// The checks send `number` of approval `approval_id` was sent over: those the warning its
/// `send_queued` event names showed.
fn sent_over(conn: &Connection, number: i64, approval_id: i64) -> Result<Vec<String>, Error> {
    let detail: Option<String> = conn
        .query_row(
            "SELECT detail FROM event WHERE kind = ?1 AND \"ref\" = ?2 ORDER BY id DESC LIMIT 1",
            params![QUEUED_EVENT, send_ref(number)],
            |r| r.get(0),
        )
        .optional()?;
    let event = detail
        .as_deref()
        .and_then(|d| d.split_once(WARNED_IN_DETAIL))
        .and_then(|(_, event)| event.parse().ok());
    match event {
        Some(event) => checked::shown(conn, approval_id, event),
        None => Ok(Vec::new()),
    }
}

/// What [`cancel`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Cancelled {
    Done,
    AlreadySent,
    Unknown,
    AlreadyCancelled,
    NoSuch,
}

/// The person's cancel of send `number`: only a send still waiting is cancelled.
pub fn cancel(conn: &Connection, number: i64, now: Timestamp) -> Result<Cancelled, Error> {
    let tx = conn.unchecked_transaction()?;
    let n = tx.execute(
        "UPDATE send SET state = 'cancelled', done_at = ?3, result = 'person'
         WHERE number = ?1 AND account = ?2 AND state = 'waiting'",
        params![number, ACCOUNT, now.to_string()],
    )?;
    if n == 1 {
        store::append(&tx, now, CANCELLED_EVENT, &send_ref(number), "by=person")?;
        tx.commit()?;
        return Ok(Cancelled::Done);
    }
    let state: Option<String> = tx
        .query_row(
            "SELECT state FROM send WHERE number = ?1 AND account = ?2",
            params![number, ACCOUNT],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match state.as_deref() {
        Some("sent") => Cancelled::AlreadySent,
        Some("unknown") => Cancelled::Unknown,
        Some(_) => Cancelled::AlreadyCancelled,
        None => Cancelled::NoSuch,
    })
}

/// Cancels every waiting send of the drafts of matter `matter`, recorded as the person's own cancel
/// ([`cancel`]): the person dismissed the mail (kureha#229), and this runs in that transaction.
/// Returns the numbers cancelled, and those already handed over (`sent` or `unknown`), which stay
/// as they are.
pub(super) fn cancel_matter(
    tx: &Transaction,
    matter: i64,
    now: Timestamp,
) -> Result<(Vec<i64>, Vec<i64>), Error> {
    let rows: Vec<(i64, bool)> = tx
        .prepare(
            "SELECT s.number, s.state = 'waiting' FROM send s
             JOIN approval a ON a.id = s.approval_id AND a.account = s.account
             JOIN draft d ON d.id = a.draft_id AND d.account = a.account
             WHERE s.account = ?1 AND d.matter_id = ?2
               AND s.state IN ('waiting', 'sent', 'unknown')
             ORDER BY s.number",
        )?
        .query_map(params![ACCOUNT, matter], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let (waiting, left): (Vec<_>, Vec<_>) = rows.into_iter().partition(|(_, waiting)| *waiting);
    for (number, _) in &waiting {
        tx.execute(
            "UPDATE send SET state = 'cancelled', done_at = ?2, result = 'person'
             WHERE number = ?1 AND state = 'waiting'",
            params![number, now.to_string()],
        )?;
        store::append(tx, now, CANCELLED_EVENT, &send_ref(*number), "by=person")?;
    }
    let ids = |rows: Vec<(i64, bool)>| rows.into_iter().map(|(n, _)| n).collect();
    Ok((ids(waiting), ids(left)))
}

/// Cancels every waiting send; returns how many. `EventLog::gate_closed` calls it in the
/// transaction that writes the gate closed, so that no send waits behind a closed gate.
pub fn cancel_waiting(conn: &Connection, now: Timestamp) -> Result<usize, Error> {
    let numbers: Vec<i64> = conn
        .prepare("SELECT number FROM send WHERE state = 'waiting' ORDER BY number")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for number in &numbers {
        conn.execute(
            "UPDATE send SET state = 'cancelled', done_at = ?2, result = 'stopped'
             WHERE number = ?1 AND state = 'waiting'",
            params![number, now.to_string()],
        )?;
        store::append(conn, now, CANCELLED_EVENT, &send_ref(*number), "by=stop")?;
    }
    Ok(numbers.len())
}

/// Writes that Discord accepted a message carrying send `number`'s cancel button at `now`: its
/// undo window runs from here.
pub fn shown(conn: &Connection, number: i64, now: Timestamp) -> Result<(), Error> {
    store::append(conn, now, SHOWN_EVENT, &send_ref(number), "")
}

/// The id of the latest `start` event, 0 when there is none.
fn latest_start(conn: &Connection) -> Result<i64, Error> {
    Ok(conn.query_row(
        "SELECT coalesce(max(id), 0) FROM event WHERE kind = ?1",
        [store::kind::START],
        |r| r.get(0),
    )?)
}

/// When the person was last shown send `number`'s cancel button in this run of kureha: a
/// `send_shown` event, or a control DM's notice that Discord accepted, written after the latest
/// start. `None`: not shown yet.
fn shown_at(conn: &Connection, number: i64) -> Result<Option<Timestamp>, Error> {
    let start = latest_start(conn)?;
    let reference = send_ref(number);
    let mut times: Vec<String> = conn
        .prepare("SELECT at FROM event WHERE kind = ?1 AND \"ref\" = ?2 AND id > ?3")?
        .query_map(params![SHOWN_EVENT, reference, start], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let sent: Vec<String> = conn
        .prepare(
            "SELECT n.sent_at FROM event e
             JOIN notice n ON n.id = CAST(substr(e.detail, instr(e.detail, 'notice=') + 7)
                                          AS INTEGER)
             WHERE e.kind = ?1 AND e.\"ref\" = ?2 AND e.id > ?3 AND n.sent_at IS NOT NULL",
        )?
        .query_map(params![CONTROL_EVENT, reference, start], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    times.extend(sent);
    let mut latest: Option<Timestamp> = None;
    for t in times {
        let t: Timestamp = t
            .parse()
            .map_err(|e| Error::Config(format!("a stored time does not read: {e}")))?;
        latest = Some(latest.map_or(t, |l| l.max(t)));
    }
    Ok(latest)
}

/// What happened to one send [`dispatch_due`] took up.
#[derive(Debug, PartialEq, Eq)]
pub enum Dispatched {
    /// The sender took it.
    Delivered(i64),
    /// The sender failed: the result is unknown, and it is never handed over again.
    Unknown(i64),
    /// Not handed over: the gate refused it at the last check.
    Cancelled(i64, Refused),
    /// Not handed over: the gate was closed.
    Stopped(i64),
}

/// [`dispatch_due_with`], with the program's own checks.
pub fn dispatch_due(
    conn: &Connection,
    sender: &dyn Sender,
    now: Timestamp,
) -> Result<Vec<Dispatched>, Error> {
    dispatch_due_with(conn, &Checks::program(), sender, now)
}

/// Hands every send whose window has run out to `sender`, oldest first. Each is checked again
/// in a transaction that writes it `unknown` before the sender sees it; only the sender's own
/// success makes it `sent`. Rows in any other state than `waiting` are never read here.
pub fn dispatch_due_with(
    conn: &Connection,
    checks: &Checks,
    sender: &dyn Sender,
    now: Timestamp,
) -> Result<Vec<Dispatched>, Error> {
    let due: Vec<(i64, i64, String)> = conn
        .prepare(
            "SELECT number, approval_id, send_after FROM send
             WHERE account = ?1 AND state = 'waiting' ORDER BY number",
        )?
        .query_map(params![ACCOUNT], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (number, approval_id, send_after) in due {
        let send_after: Timestamp = send_after
            .parse()
            .map_err(|e| Error::Config(format!("a stored time does not read: {e}")))?;
        if now < send_after {
            continue;
        }
        match shown_at(conn, number)? {
            Some(at) if now >= at + UNDO_WINDOW => {}
            _ => continue,
        }
        // The claim: everything checked again, and the marker written before the act.
        let tx = conn.unchecked_transaction()?;
        if !gate_open(&tx)? {
            tx.execute(
                "UPDATE send SET state = 'cancelled', done_at = ?2, result = 'stopped'
                 WHERE number = ?1 AND state = 'waiting'",
                params![number, now.to_string()],
            )?;
            store::append(&tx, now, CANCELLED_EVENT, &send_ref(number), "by=stop")?;
            tx.commit()?;
            out.push(Dispatched::Stopped(number));
            continue;
        }
        approval::void_stale(&tx, now)?;
        let judged = if approval::live(&tx, approval_id)? {
            judge(&tx, checks, approval_id, now)?
        } else {
            None
        };
        let refused = match &judged {
            None => Some(Refused::NotLive),
            Some(j) => {
                checked::record(&tx, approval_id, &j.flags, now)?;
                match j.ruling(&sent_over(&tx, number, approval_id)?) {
                    Ruling::Pass => None,
                    Ruling::Refuse(r) => Some(r),
                    // A check no warning showed: the next pass offers the approval with it.
                    Ruling::Warn => Some(Refused::Check),
                }
            }
        };
        let kind = match (judged, refused) {
            (Some(j), None) => j.kind,
            (_, refused) => {
                let r = refused.unwrap_or(Refused::NotLive);
                refuse_at_claim(&tx, number, r, now)?;
                tx.commit()?;
                out.push(Dispatched::Cancelled(number, r));
                continue;
            }
        };
        let claimed = tx.execute(
            "UPDATE send SET state = 'unknown', kind = ?2 WHERE number = ?1 AND state = 'waiting'",
            params![number, kind.key()],
        )?;
        tx.commit()?;
        if claimed != 1 {
            continue;
        }
        let handed = SendOut {
            account: ACCOUNT,
            approval_id,
            kind: kind.key(),
            connector: "mail".to_string(),
            operation: "reply".to_string(),
            at: now,
        };
        match sender.deliver(conn, number, &handed) {
            Ok(()) => out.push(Dispatched::Delivered(number)),
            Err(_) => out.push(Dispatched::Unknown(number)),
        }
    }
    Ok(out)
}

fn refuse_at_claim(
    conn: &Connection,
    number: i64,
    r: Refused,
    now: Timestamp,
) -> Result<(), Error> {
    conn.execute(
        "UPDATE send SET state = 'cancelled', done_at = ?2, result = ?3
         WHERE number = ?1 AND state = 'waiting'",
        params![number, now.to_string(), format!("refused:{}", r.code())],
    )?;
    store::append(
        conn,
        now,
        CANCELLED_EVENT,
        &send_ref(number),
        &format!("by=gate why={}", r.code()),
    )
}

/// Queues the person's DM for each send whose result is unknown, and each the gate itself
/// cancelled (a stop, or a refusal at the last check), once: a `notice` row and a `send_told`
/// event in one transaction. One whose notice was dropped (a closed gate) is told again. The
/// notice names the send by its number only. Returns each notice's id and text.
pub fn tell_due(conn: &Connection, now: Timestamp) -> Result<Vec<(i64, String)>, Error> {
    let rows: Vec<(i64, String, Option<String>)> = conn
        .prepare(
            "SELECT s.number, s.state, s.result FROM send s
             WHERE s.account = ?1
               AND (s.state = 'unknown'
                    OR (s.state = 'cancelled'
                        AND (s.result = 'stopped' OR s.result LIKE 'refused:%')))
               AND NOT EXISTS (
                   SELECT 1 FROM event e
                   JOIN notice n ON n.id = CAST(substr(e.detail, instr(e.detail, 'notice=') + 7)
                                                AS INTEGER)
                   WHERE e.kind = ?2 AND e.\"ref\" = 'send@' || s.number
                     AND n.state IN ('queued', 'sent'))
             ORDER BY s.number",
        )?
        .query_map(params![ACCOUNT, TOLD_EVENT], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (number, state, result) in rows {
        let (outcome, text) = if state == "unknown" {
            ("unknown", fill(TOLD_UNKNOWN, number, "", ""))
        } else if result.as_deref() == Some("stopped") {
            ("stopped", fill(TOLD_STOPPED, number, "", ""))
        } else {
            let why = result
                .as_deref()
                .and_then(|r| r.strip_prefix("refused:"))
                .and_then(Refused::from_code)
                .unwrap_or(Refused::NotLive);
            ("refused", fill(TOLD_REFUSED, number, "", why.words()))
        };
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO notice (state, body, created_at) VALUES ('queued', ?1, ?2)",
            params![text, now.to_string()],
        )?;
        let notice = tx.last_insert_rowid();
        store::append(
            &tx,
            now,
            TOLD_EVENT,
            &send_ref(number),
            &format!("outcome={outcome} notice={notice}"),
        )?;
        tx.commit()?;
        out.push((notice, text));
    }
    Ok(out)
}

// ---- the running bot ----

fn cancel_button(number: i64) -> Button {
    Button {
        custom_id: format!("{CANCEL_PREFIX}{number}"),
        label: CANCEL_LABEL.to_string(),
    }
}

fn hh_mm<D: Discord, M: Model>(inner: &Inner<D, M>, at: Timestamp) -> String {
    inner.zone().to_datetime(at).strftime("%H:%M").to_string()
}

fn queued_text<D: Discord, M: Model>(
    inner: &Inner<D, M>,
    number: i64,
    send_after: Timestamp,
) -> Outgoing {
    Outgoing {
        text: fill(QUEUED, number, &hh_mm(inner, send_after), ""),
        buttons: vec![cancel_button(number)],
    }
}

/// The notice an event's detail names (`notice=<id>`), as SQL over the event `e`.
pub(super) const EVENT_NOTICE: &str =
    "CAST(substr(e.detail, instr(e.detail, 'notice=') + 7) AS INTEGER)";

/// The live approvals with no send, and whether each was offered already: an offer whose notice
/// is still queued or was accepted by Discord (one dropped by a stop is offered again). A send a
/// check cancelled at the claim is no send here, and only an offer made after it counts.
fn to_offer(conn: &Connection) -> Result<Vec<(i64, bool)>, Error> {
    let ids: Vec<(i64, bool)> = conn
        .prepare(&format!(
            "SELECT a.id, EXISTS (SELECT 1 FROM event e
                                  JOIN notice n ON n.id = {EVENT_NOTICE}
                                  WHERE e.kind = ?2 AND e.\"ref\" = 'approval@' || a.id
                                    AND n.state IN ('queued', 'sent')
                                    AND e.id > (SELECT coalesce(max(c.id), 0) FROM event c
                                                JOIN send s ON c.\"ref\" = 'send@' || s.number
                                                WHERE c.kind = ?3 AND s.account = a.account
                                                  AND s.approval_id = a.id))
             FROM approval a
             WHERE a.account = ?1 AND a.revoked_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM send s WHERE s.account = a.account
                               AND s.approval_id = a.id
                               AND NOT (s.state = 'cancelled'
                                        AND coalesce(s.result, '') = ?4))
             ORDER BY a.id"
        ))?
        .query_map(
            params![ACCOUNT, OFFERED_EVENT, CANCELLED_EVENT, CHECK_RESULT],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (id, offered) in ids {
        if approval::live(conn, id)? {
            out.push((id, offered));
        }
    }
    Ok(out)
}

/// Queues the offer DM of approval `id`: the recipients, the subject and, when the gate would let
/// it pass, the button that numbers it. What a check refused, and the DM's `notice` row, are
/// written in the transaction that reads the mail: a forget is either seen here, or finds the
/// queued row and drops it (kureha#205). Returns the notice's id and the DM.
fn queue_offer(
    conn: &Connection,
    checks: &Checks,
    id: i64,
    now: Timestamp,
) -> Result<Option<(i64, Outgoing)>, Error> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let Some(judged) = judge(&tx, checks, id, now)? else {
        return Ok(None);
    };
    checked::record(&tx, id, &judged.flags, now)?;
    let (text, buttons) = match judged.ruling(&[]) {
        Ruling::Pass => (
            format!("{OFFER}\n{}", send_lines(&tx, id)?).into(),
            vec![Button {
                custom_id: format!("{SEND_PREFIX}{id}"),
                label: SEND_LABEL.to_string(),
            }],
        ),
        Ruling::Refuse(r) => {
            let why = format!("{OFFER_REFUSED}{}", r.words());
            let lines = send_lines(&tx, id)?;
            let named = match judged.flags.is_empty() {
                true => None,
                false => with_flags(&why, &judged.flags, &lines),
            };
            let text = named.unwrap_or_else(|| format!("{why}\n{lines}").into());
            (text, Vec::new())
        }
        Ruling::Warn => warning(&tx, id, &judged.flags, now)?,
    };
    let reference = format!("approval@{id}");
    let notice = write_notice(&tx, OFFERED_EVENT, &reference, &text.kept, now)?;
    tx.commit()?;
    let msg = Outgoing {
        text: text.shown,
        buttons,
    };
    Ok(Some((notice, msg)))
}

/// Writes a queued `notice` row with `body` and the event `kind` on `reference` that names it, in
/// the caller's transaction; returns the row's id.
fn write_notice(
    tx: &Transaction,
    kind: &str,
    reference: &str,
    body: &str,
    now: Timestamp,
) -> Result<i64, Error> {
    tx.execute(
        "INSERT INTO notice (state, body, created_at) VALUES ('queued', ?1, ?2)",
        params![body, now.to_string()],
    )?;
    let notice = tx.last_insert_rowid();
    store::append(tx, now, kind, reference, &format!("notice={notice}"))?;
    Ok(notice)
}

/// Queues a control DM for send `number`: the DM with its cancel button, as a notice whose
/// `sent_at` starts the window. The outbox sends it again until Discord takes it. The DM channel
/// is open before anything is written, so no row is left queued that no one hands over.
async fn control_dm<D: Discord, M: Model>(
    bot: &Bot<D, M>,
    events: &EventLog,
    channel: u64,
    number: i64,
    send_after: Timestamp,
) {
    let msg = queued_text(&bot.inner, number, send_after);
    let now = bot.inner.now();
    let reference = send_ref(number);
    let written = events.with_conn(|c| -> Result<i64, Error> {
        let tx = c.unchecked_transaction()?;
        let notice = write_notice(&tx, CONTROL_EVENT, &reference, &msg.text, now)?;
        tx.commit()?;
        Ok(notice)
    });
    match written {
        Ok(notice) => enqueue_notice(bot, events, channel, notice, msg, now),
        Err(e) => bot
            .inner
            .log
            .line(&format!("{reference}: a gate DM could not be queued: {e}")),
    }
}

/// Hands a queued notice to the outbox; one a closed gate refuses is marked `dropped`.
fn enqueue_notice<D: Discord, M: Model>(
    bot: &Bot<D, M>,
    events: &EventLog,
    channel: u64,
    notice: i64,
    msg: impl Into<Dm>,
    now: Timestamp,
) {
    let reference = store::notice_ref(now);
    let queued = bot.inner.outbox.enqueue_notice(
        channel,
        msg,
        super::outbox::Notice {
            kind: super::NoticeKind::Gate,
            id: Some(notice),
            reference: reference.clone(),
        },
    );
    if !queued && let Err(e) = events.notices_dropped(&[(notice, reference)]) {
        bot.inner
            .log
            .line(&format!("a gate notice could not be dropped: {e}"));
    }
}

/// The gate's DMs of an earlier run still queued (offers, cancel buttons, outcome notices, checks
/// not in use): at a start they are dropped, and made again. `store::queued_notices` leaves them
/// out, so the gate alone recovers them.
fn old_queued(c: &Connection) -> Result<Vec<(i64, String)>, Error> {
    Ok(c.prepare(&format!(
        "SELECT n.id, e.\"ref\" FROM event e JOIN notice n ON n.id = {EVENT_NOTICE}
         WHERE e.kind IN (?1, ?2, ?3, ?4) AND n.state = 'queued'"
    ))?
    .query_map(
        [CONTROL_EVENT, OFFERED_EVENT, TOLD_EVENT, checked::TOLD],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?
    .collect::<Result<_, _>>()?)
}

/// How long a send numbered in this run is left to the answer to its press, which carries its
/// cancel button, before a pass sends the button as a DM of its own.
const PRESS_GRACE: SignedDuration = SignedDuration::from_mins(1);

/// The waiting sends whose cancel button the person has not been shown in this run, and none is
/// queued for: since the latest start, no `send_shown` event and no `send_control` notice that
/// is queued or was accepted. A send numbered in this run within [`PRESS_GRACE`] is left out.
fn needing_control(c: &Connection, now: Timestamp) -> Result<Vec<(i64, String)>, Error> {
    let start = latest_start(c)?;
    let rows: Vec<(i64, String, String, bool)> = c
        .prepare(&format!(
            "SELECT s.number, s.send_after, s.queued_at,
                    EXISTS (SELECT 1 FROM event q WHERE q.kind = ?3
                            AND q.\"ref\" = 'send@' || s.number AND q.id > ?2)
             FROM send s
             WHERE s.account = ?1 AND s.state = 'waiting'
               AND NOT EXISTS (SELECT 1 FROM event e WHERE e.kind = ?4
                               AND e.\"ref\" = 'send@' || s.number AND e.id > ?2)
               AND NOT EXISTS (SELECT 1 FROM event e JOIN notice n ON n.id = {EVENT_NOTICE}
                               WHERE e.kind = ?5 AND e.\"ref\" = 'send@' || s.number
                                 AND e.id > ?2 AND n.state IN ('queued', 'sent'))
             ORDER BY s.number"
        ))?
        .query_map(
            params![ACCOUNT, start, QUEUED_EVENT, SHOWN_EVENT, CONTROL_EVENT],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (number, send_after, queued_at, this_run) in rows {
        let young = this_run
            && queued_at
                .parse::<Timestamp>()
                .is_ok_and(|q| now < q + PRESS_GRACE);
        if !young {
            out.push((number, send_after));
        }
    }
    Ok(out)
}

/// One pass of the gate in the running bot; false when it did nothing, and the next pass is the
/// first again. It does nothing until the person's DM channel opens, so that each DM it writes
/// is handed over. At the first pass of a run the gate's DMs still queued from before are
/// dropped (it does nothing more when they cannot be), and every live approval with no send is
/// offered again; at each pass, the cancel button of each waiting send not shown in this run,
/// the offers not made yet, the sends due, and the notices due.
pub async fn pass<D: Discord, M: Model>(bot: &Bot<D, M>, first: bool) -> bool {
    let Some(events) = bot.inner.events.clone() else {
        return false;
    };
    let inner = &bot.inner;
    let Some(channel) = bot.dm_channel().await else {
        inner.log.line("the gate waits for the DM channel");
        return false;
    };
    if first {
        let dropped = events
            .with_conn(old_queued)
            .and_then(|old| match old.is_empty() {
                true => Ok(()),
                false => events.notices_dropped(&old),
            });
        if let Err(e) = dropped {
            inner
                .log
                .line(&format!("old gate DMs could not be dropped: {e}"));
            return false;
        }
    }
    let now = inner.now();
    match events.with_conn(|c| needing_control(c, now)) {
        Ok(waiting) => {
            for (number, send_after) in waiting {
                let after = send_after.parse().unwrap_or_else(|_| inner.now());
                control_dm(bot, &events, channel, number, after).await;
            }
        }
        Err(e) => inner
            .log
            .line(&format!("the waiting sends could not be read: {e}")),
    }
    // Offers.
    let checks = inner.checks.lock().unwrap().clone();
    let now = inner.now();
    // Filled as it goes: each offer written is handed over, also when a later one fails.
    let mut offers = Vec::new();
    let queued = events.with_conn(|c| -> Result<(), Error> {
        for (id, offered) in to_offer(c)? {
            if offered && !first {
                continue;
            }
            offers.extend(queue_offer(c, &checks, id, now)?);
        }
        Ok(())
    });
    for (notice, msg) in offers {
        enqueue_notice(bot, &events, channel, notice, msg, now);
    }
    if let Err(e) = queued {
        inner
            .log
            .line(&format!("the approved replies could not be offered: {e}"));
    }
    // Sends due, then the cases the person is shown.
    if inner.children.is_open() {
        let now = inner.now();
        if let Err(e) = events.with_conn(|c| dispatch_due_with(c, &checks, &DryRunSender, now)) {
            inner
                .log
                .line(&format!("the sends due could not be handed over: {e}"));
        }
    }
    let now = inner.now();
    match events.with_conn(|c| tell_due(c, now)) {
        Ok(told) => {
            for (notice, text) in told {
                enqueue_notice(bot, &events, channel, notice, Outgoing::composed(text), now);
            }
        }
        Err(e) => inner
            .log
            .line(&format!("the send notices could not be written: {e}")),
    }
    true
}

/// How many passes that did their work go by between two looks at which checks are in use: every 5
/// minutes. Not at each pass, since a look reads every sent draft of the checks' kinds.
const PASSES_PER_LOOK: u32 = 20;

/// Tells the person which checks are not in use, and which are again (`checked::tell_unused`,
/// kureha#198).
async fn tell_checks<D: Discord, M: Model>(bot: &Bot<D, M>) {
    let inner = &bot.inner;
    let Some(events) = inner.events.clone() else {
        return;
    };
    let Some(channel) = bot.dm_channel().await else {
        return;
    };
    let checks = inner.checks.lock().unwrap().clone();
    let now = inner.now();
    match events.with_conn(|c| checked::tell_unused(c, &checks, now)) {
        Ok(told) => {
            for (notice, text, in_use) in told {
                let msg = said::check(in_use, Outgoing::composed(text));
                enqueue_notice(bot, &events, channel, notice, msg, now);
            }
        }
        Err(e) => inner
            .log
            .line(&format!("the checks not in use could not be told: {e}")),
    }
}

/// Runs the gate for a bot: a pass every 15 seconds while the gate is open. A run's first pass
/// stays first until one does its work. After it, and every [`PASSES_PER_LOOK`] passes, the
/// person is told which checks are not in use.
pub async fn run<D: Discord, M: Model>(bot: Bot<D, M>) {
    let mut first = true;
    let mut passes: u32 = 0;
    loop {
        if bot.inner.children.is_open() && pass(&bot, first).await {
            first = false;
            if passes.is_multiple_of(PASSES_PER_LOOK) {
                tell_checks(&bot).await;
            }
            passes = passes.wrapping_add(1);
        }
        tokio::time::sleep(TICK).await;
    }
}

// ---- the buttons ----

enum Pressed {
    /// The approval, and the event of the warning it is sent over ("send anyway").
    Send(i64, Option<i64>),
    Cancel(i64),
}

fn parse(custom_id: &str) -> Option<Pressed> {
    if let Some(n) = custom_id.strip_prefix(CANCEL_PREFIX) {
        return n.parse().ok().map(Pressed::Cancel);
    }
    if let Some(rest) = custom_id.strip_prefix(ANYWAY_PREFIX) {
        let (id, event) = rest.split_once(':')?;
        return Some(Pressed::Send(id.parse().ok()?, Some(event.parse().ok()?)));
    }
    let id = custom_id.strip_prefix(SEND_PREFIX)?.parse().ok()?;
    Some(Pressed::Send(id, None))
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
    let bot = Bot {
        inner: inner.clone(),
    };
    Some(tokio::spawn(run_press(bot, interaction.clone(), pressed)))
}

async fn run_press<D: Discord, M: Model>(
    bot: Bot<D, M>,
    interaction: InteractionRef,
    pressed: Pressed,
) {
    let inner = &bot.inner;
    if let Err(e) = inner.discord.defer(&interaction).await {
        inner.log.line(&format!("defer failed: {e}"));
    }
    let Some(events) = inner.events.clone() else {
        let _ = inner
            .discord
            .followup(&interaction, Outgoing::composed(NOT_WRITTEN.to_string()))
            .await;
        return;
    };
    let now = inner.now();
    // The message, and the send whose cancel button it carries.
    let (msg, carries) = match pressed {
        Pressed::Send(approval_id, warned) => {
            let checks = inner.checks.lock().unwrap().clone();
            let done = if inner.children.is_open() {
                events.with_conn(|c| submit_with(c, &checks, approval_id, warned, now))
            } else {
                Ok(Submitted::Closed)
            };
            match done {
                Ok(Submitted::Queued { number, send_after }) => (
                    queued_text(inner, number, send_after),
                    Some((number, send_after)),
                ),
                Ok(Submitted::Already { number, waiting }) => {
                    let mut msg = Outgoing::composed(fill(ALREADY, number, "", ""));
                    if waiting {
                        msg.buttons.push(cancel_button(number));
                        (msg, Some((number, now + UNDO_WINDOW)))
                    } else {
                        (msg, None)
                    }
                }
                Ok(Submitted::Closed) => (Outgoing::composed(CLOSED.to_string()), None),
                Ok(Submitted::NotLive) => (Outgoing::composed(NOT_LIVE.to_string()), None),
                Ok(Submitted::Warned(msg)) => (msg, None),
                Ok(Submitted::Refused(r)) => (
                    Outgoing::composed(format!("{OFFER_REFUSED}{}", r.words())),
                    None,
                ),
                Err(e) => {
                    inner.log.line(&format!("a send was not numbered: {e}"));
                    (Outgoing::composed(NOT_WRITTEN.to_string()), None)
                }
            }
        }
        Pressed::Cancel(number) => {
            let text = match events.with_conn(|c| cancel(c, number, now)) {
                Ok(Cancelled::Done) => fill(CANCELLED, number, "", ""),
                Ok(Cancelled::AlreadySent) => fill(CANCEL_SENT, number, "", ""),
                Ok(Cancelled::Unknown) => fill(CANCEL_UNKNOWN, number, "", ""),
                Ok(Cancelled::AlreadyCancelled) => fill(CANCEL_ALREADY, number, "", ""),
                Ok(Cancelled::NoSuch) => CANCEL_NONE.to_string(),
                Err(e) => {
                    inner.log.line(&format!("a send was not cancelled: {e}"));
                    NOT_WRITTEN.to_string()
                }
            };
            (Outgoing::composed(text), None)
        }
    };
    match inner.discord.followup(&interaction, msg).await {
        Ok(()) => {
            if let Some((number, _)) = carries {
                let at = inner.now();
                if let Err(e) = events.with_conn(|c| shown(c, number, at)) {
                    inner
                        .log
                        .line(&format!("send #{number}: could not write it shown: {e}"));
                }
            }
        }
        Err(e) => {
            inner.log.line(&format!("followup failed: {e}"));
            // The cancel button must reach the person: it goes again as a DM of its own.
            // Without a channel, a pass sends it once the channel opens.
            if let Some((number, send_after)) = carries
                && let Some(channel) = bot.dm_channel().await
            {
                control_dm(&bot, &events, channel, number, send_after).await;
            }
        }
    }
}
