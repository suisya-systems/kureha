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
//! The limit of these protections: they stop data being carried out through new channels (new
//! recipients, attachments, links); they do not stop text in a mail from steering what the AI
//! writes.
//!
//! The only sender is the dry-run one (`sender.rs`), so the texts say that a send is recorded
//! and reaches no one. The texts shown to the person are this module's own, in the person's
//! language (Japanese).

use super::approval;
use super::kind::{Audience, Connector, Kind, Operation, SendContent, kind_of};
use super::sender::{DryRunSender, Outgoing as SendOut, Sender};
use super::{Bot, Button, Discord, Incoming, Inner, InteractionRef, Model, Outgoing};
use crate::Error;
use crate::store::{self, EventLog};
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension, params};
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
}

impl Refused {
    /// The reason in the person's words.
    pub fn words(self) -> &'static str {
        match self {
            Refused::NewRecipient => NEW_RECIPIENT,
            Refused::Attachment => ATTACHMENT,
            Refused::Link => LINK,
            Refused::Operation => OPERATION,
            Refused::NotLive => NOT_LIVE,
        }
    }

    fn code(self) -> &'static str {
        match self {
            Refused::NewRecipient => "new-recipient",
            Refused::Attachment => "attachment",
            Refused::Link => "link",
            Refused::Operation => "operation",
            Refused::NotLive => "not-live",
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        [
            Refused::NewRecipient,
            Refused::Attachment,
            Refused::Link,
            Refused::Operation,
            Refused::NotLive,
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

/// The gate's kind of the send of approval `approval_id`, and what it refuses. `None` when the
/// approval is gone.
fn judge(conn: &Connection, approval_id: i64) -> Result<Option<(Kind, Option<Refused>)>, Error> {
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
    Ok(Some((kind, refused)))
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
}

/// Numbers the send of approval `approval_id`, in one transaction: the gate is open, the
/// approval has no send yet, still holds ([`approval::live`], inside this transaction), and the
/// kind the gate computes passes.
pub fn submit(conn: &Connection, approval_id: i64, now: Timestamp) -> Result<Submitted, Error> {
    let tx = conn.unchecked_transaction()?;
    if !gate_open(&tx)? {
        return Ok(Submitted::Closed);
    }
    let existing: Option<(i64, String)> = tx
        .query_row(
            "SELECT number, state FROM send WHERE account = ?1 AND approval_id = ?2
             ORDER BY number LIMIT 1",
            params![ACCOUNT, approval_id],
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
    let Some((kind, refused)) = judge(&tx, approval_id)? else {
        tx.commit()?;
        return Ok(Submitted::NotLive);
    };
    if let Some(r) = refused {
        tx.commit()?;
        return Ok(Submitted::Refused(r));
    }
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
        &format!("approval={approval_id}"),
    )?;
    tx.commit()?;
    Ok(Submitted::Queued { number, send_after })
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

/// Hands every send whose window has run out to `sender`, oldest first. Each is checked again
/// in a transaction that writes it `unknown` before the sender sees it; only the sender's own
/// success makes it `sent`. Rows in any other state than `waiting` are never read here.
pub fn dispatch_due(
    conn: &Connection,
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
            judge(&tx, approval_id)?
        } else {
            None
        };
        let kind = match judged {
            Some((kind, None)) => kind,
            Some((_, Some(r))) => {
                refuse_at_claim(&tx, number, r, now)?;
                tx.commit()?;
                out.push(Dispatched::Cancelled(number, r));
                continue;
            }
            None => {
                refuse_at_claim(&tx, number, Refused::NotLive, now)?;
                tx.commit()?;
                out.push(Dispatched::Cancelled(number, Refused::NotLive));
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
const EVENT_NOTICE: &str = "CAST(substr(e.detail, instr(e.detail, 'notice=') + 7) AS INTEGER)";

/// The live approvals with no send, and whether each was offered already: an offer whose notice
/// is still queued or was accepted by Discord (one dropped by a stop is offered again).
fn to_offer(conn: &Connection) -> Result<Vec<(i64, bool)>, Error> {
    let ids: Vec<(i64, bool)> = conn
        .prepare(&format!(
            "SELECT a.id, EXISTS (SELECT 1 FROM event e
                                  JOIN notice n ON n.id = {EVENT_NOTICE}
                                  WHERE e.kind = ?2 AND e.\"ref\" = 'approval@' || a.id
                                    AND n.state IN ('queued', 'sent'))
             FROM approval a
             WHERE a.account = ?1 AND a.revoked_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM send s WHERE s.account = a.account
                               AND s.approval_id = a.id)
             ORDER BY a.id"
        ))?
        .query_map(params![ACCOUNT, OFFERED_EVENT], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (id, offered) in ids {
        if approval::live(conn, id)? {
            out.push((id, offered));
        }
    }
    Ok(out)
}

/// The offer DM of approval `id`: the recipients, the subject and, when the gate would let it
/// pass, the button that numbers it.
fn offer_message(conn: &Connection, id: i64) -> Result<Option<Outgoing>, Error> {
    let Some((_, refused)) = judge(conn, id)? else {
        return Ok(None);
    };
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
    let lines = format!(
        "{TO}{}\n{SUBJECT}{}",
        super::awaited::escape_cut(&to, 300),
        super::awaited::escape_cut(subject.as_deref().unwrap_or(NO_SUBJECT), 200)
    );
    Ok(Some(match refused {
        None => Outgoing {
            text: format!("{OFFER}\n{lines}"),
            buttons: vec![Button {
                custom_id: format!("{SEND_PREFIX}{id}"),
                label: SEND_LABEL.to_string(),
            }],
        },
        Some(r) => Outgoing {
            text: format!("{OFFER_REFUSED}{}\n{lines}", r.words()),
            buttons: Vec::new(),
        },
    }))
}

/// Writes a queued `notice` row with `msg`'s text and the event `kind` on `reference` that names
/// it, in one transaction, then hands the DM to the outbox, which sends it again until Discord
/// takes it and then writes the row's `sent_at`. The DM channel is open before anything is
/// written, so no row is left queued that no one hands over.
async fn notice_dm<D: Discord, M: Model>(
    bot: &Bot<D, M>,
    events: &EventLog,
    channel: u64,
    kind: &str,
    reference: &str,
    msg: Outgoing,
) {
    let now = bot.inner.now();
    let written = events.with_conn(|c| -> Result<i64, Error> {
        let tx = c.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO notice (state, body, created_at) VALUES ('queued', ?1, ?2)",
            params![msg.text, now.to_string()],
        )?;
        let notice = tx.last_insert_rowid();
        store::append(&tx, now, kind, reference, &format!("notice={notice}"))?;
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

/// Queues a control DM for send `number`: the DM with its cancel button, as a notice whose
/// `sent_at` starts the window.
async fn control_dm<D: Discord, M: Model>(
    bot: &Bot<D, M>,
    events: &EventLog,
    channel: u64,
    number: i64,
    send_after: Timestamp,
) {
    let msg = queued_text(&bot.inner, number, send_after);
    notice_dm(bot, events, channel, CONTROL_EVENT, &send_ref(number), msg).await;
}

/// Hands a queued notice to the outbox; one a closed gate refuses is marked `dropped`.
fn enqueue_notice<D: Discord, M: Model>(
    bot: &Bot<D, M>,
    events: &EventLog,
    channel: u64,
    notice: i64,
    msg: Outgoing,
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

/// The gate's DMs of an earlier run still queued (offers, cancel buttons, outcome notices): at
/// a start they are dropped, and made again. `store::queued_notices` leaves them out, so the
/// gate alone recovers them.
fn old_queued(c: &Connection) -> Result<Vec<(i64, String)>, Error> {
    Ok(c.prepare(&format!(
        "SELECT n.id, e.\"ref\" FROM event e JOIN notice n ON n.id = {EVENT_NOTICE}
         WHERE e.kind IN (?1, ?2, ?3) AND n.state = 'queued'"
    ))?
    .query_map([CONTROL_EVENT, OFFERED_EVENT, TOLD_EVENT], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })?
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
    let offers = events.with_conn(|c| -> Result<Vec<(i64, Outgoing)>, Error> {
        let mut out = Vec::new();
        for (id, offered) in to_offer(c)? {
            if offered && !first {
                continue;
            }
            if let Some(msg) = offer_message(c, id)? {
                out.push((id, msg));
            }
        }
        Ok(out)
    });
    match offers {
        Ok(offers) => {
            for (id, msg) in offers {
                let reference = format!("approval@{id}");
                notice_dm(bot, &events, channel, OFFERED_EVENT, &reference, msg).await;
            }
        }
        Err(e) => inner
            .log
            .line(&format!("the approved replies could not be read: {e}")),
    }
    // Sends due, then the cases the person is shown.
    if inner.children.is_open() {
        let now = inner.now();
        if let Err(e) = events.with_conn(|c| dispatch_due(c, &DryRunSender, now)) {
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

/// Runs the gate for a bot: a pass every 15 seconds while the gate is open. A run's first pass
/// stays first until one does its work.
pub async fn run<D: Discord, M: Model>(bot: Bot<D, M>) {
    let mut first = true;
    loop {
        if bot.inner.children.is_open() && pass(&bot, first).await {
            first = false;
        }
        tokio::time::sleep(TICK).await;
    }
}

// ---- the buttons ----

enum Pressed {
    Send(i64),
    Cancel(i64),
}

fn parse(custom_id: &str) -> Option<Pressed> {
    if let Some(n) = custom_id.strip_prefix(CANCEL_PREFIX) {
        return n.parse().ok().map(Pressed::Cancel);
    }
    custom_id
        .strip_prefix(SEND_PREFIX)?
        .parse()
        .ok()
        .map(Pressed::Send)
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
        Pressed::Send(approval_id) => {
            let done = if inner.children.is_open() {
                events.with_conn(|c| submit(c, approval_id, now))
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
