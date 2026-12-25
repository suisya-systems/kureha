//! "No reply needed" (kureha#229): the person takes a `needs_reply` matter off the list by one
//! press.
//!
//! The button sits on the DM of a draft (`approval::offer`) and on the DM that says no draft could
//! be made (`draft.rs`); its custom id names the matter. The press is the only caller of
//! [`dismiss`], and `filter` has passed before [`press`] sees it, so only the person's own press in
//! their DM gets here; no model output does. It works while the gate is closed too.
//!
//! In one transaction the open matter becomes `dropped` (the one place that writes it), every
//! approval of its drafts is revoked (`approval::revoke_matter`), every send of them still waiting
//! is cancelled (`gate::cancel_matter`), and one [`DISMISSED`] event with ids only is written. A
//! second press finds the matter no longer open and writes nothing. Every reader of the list and
//! of the drafts reads `open` matters alone, so none shows it again; a newer mail of the thread is
//! judged as any other.

use super::layout::{Sentence, Sheet, SheetHole, SheetState};
use super::text::{Text, fixed};
use super::{Bot, Button, Discord, Incoming, Inner, InteractionRef, Model, Outgoing};
use super::{approval, gate, needs_reply, stop};
use crate::Error;
use crate::store;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::sync::Arc;
use tokio::task::JoinHandle;

/// The event of a dismissed matter; ref `matter@<id>`, detail
/// `draft=<newest draft or none> revoked=<approval ids> cancelled=<send numbers>`.
pub const DISMISSED: &str = "needs_reply_dismissed";

/// The one account there is.
const ACCOUNT: i64 = 1;

const PREFIX: &str = "kureha:no-reply:";

/// The button that dismisses matter `matter`.
pub(super) fn button(matter: i64) -> Button {
    Button {
        custom_id: format!("{PREFIX}{matter}"),
        label: Text::NoReplyLabel.render(),
    }
}

/// What a press did.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Done {
        /// The sends it cancelled.
        cancelled: Vec<i64>,
        /// The sends already handed over, which it could not.
        left: Vec<i64>,
    },
    /// Dismissed before.
    Already,
    /// Answered, or forgotten.
    Gone,
}

fn numbers(list: &[i64], before: &str, between: &str) -> String {
    list.iter()
        .map(|n| format!("{before}{n}"))
        .collect::<Vec<_>>()
        .join(between)
}

impl Outcome {
    /// What the person is told, and how the matter stands.
    fn said(self) -> (SheetState, Sentence) {
        let sends =
            |name, numbers| Sentence::of(name, vec![("sends", SheetHole::Numbers(numbers))]);
        match self {
            Outcome::Done { cancelled, left } => {
                let mut said = Sentence::word(const { fixed("no_reply_done") });
                if !cancelled.is_empty() {
                    said = said.then(sends(const { fixed("no_reply_cancelled") }, cancelled));
                }
                if !left.is_empty() {
                    said = said.then(sends(const { fixed("no_reply_send_left") }, left));
                }
                (SheetState::Dismissed, said)
            }
            Outcome::Already => (
                SheetState::Dismissed,
                Sentence::word(const { fixed("no_reply_already") }),
            ),
            Outcome::Gone => (
                SheetState::NotDismissed,
                Sentence::word(const { fixed("no_reply_gone") }),
            ),
        }
    }
}

/// The person's dismissal of matter `matter`, whole or not at all.
fn dismiss(conn: &Connection, matter: i64, now: Timestamp) -> Result<Outcome, Error> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let state: Option<String> = tx
        .query_row(
            "SELECT state FROM matter WHERE account = ?1 AND id = ?2 AND kind = ?3",
            params![ACCOUNT, matter, needs_reply::KIND],
            |r| r.get(0),
        )
        .optional()?;
    match state.as_deref() {
        Some("open") => {}
        Some("dropped") => return Ok(Outcome::Already),
        _ => return Ok(Outcome::Gone),
    }
    tx.execute(
        "UPDATE matter SET state = 'dropped', closed_at = ?2 WHERE id = ?1 AND state = 'open'",
        params![matter, now.to_string()],
    )?;
    let revoked = approval::revoke_matter(&tx, matter, now)?;
    let (cancelled, left) = gate::cancel_matter(&tx, matter, now)?;
    let draft: Option<i64> = tx.query_row(
        "SELECT max(id) FROM draft WHERE account = ?1 AND matter_id = ?2",
        params![ACCOUNT, matter],
        |r| r.get(0),
    )?;
    store::append(
        &tx,
        now,
        DISMISSED,
        &format!("matter@{matter}"),
        &format!(
            "draft={} revoked={} cancelled={}",
            draft.map_or("none".to_string(), |d| d.to_string()),
            numbers(&revoked, "", ","),
            numbers(&cancelled, "", ",")
        ),
    )?;
    tx.commit()?;
    Ok(Outcome::Done { cancelled, left })
}

/// A press of this module's button, in a task of its own; `None` for any other event.
pub(super) fn press<D: Discord, M: Model>(
    inner: &Arc<Inner<D, M>>,
    ev: &Incoming,
) -> Option<JoinHandle<()>> {
    let Incoming::Button {
        interaction,
        custom_id,
        channel,
        ..
    } = ev
    else {
        return None;
    };
    let matter = custom_id.strip_prefix(PREFIX)?.parse().ok()?;
    let bot = Bot {
        inner: inner.clone(),
    };
    let task = run_press(bot, interaction.clone(), *channel, matter);
    Some(tokio::spawn(task))
}

async fn run_press<D: Discord, M: Model>(
    bot: Bot<D, M>,
    interaction: InteractionRef,
    channel: u64,
    matter: i64,
) {
    let inner = &bot.inner;
    // Beside the write, which waits for nothing of Discord (kureha#305): the undo window of a
    // waiting send runs on meanwhile.
    let ack = {
        let (inner, press) = (inner.clone(), interaction.clone());
        tokio::spawn(async move { stop::acknowledge(&inner, &press).await })
    };
    let now = inner.now();
    let failed = || {
        (
            SheetState::NotDismissed,
            Sentence::word(const { fixed("no_reply_failed") }),
        )
    };
    let (state, said) = match inner.events.clone() {
        Some(events) => {
            // Off the runtime, so that a write that waits holds back no acknowledgement.
            let written =
                tokio::task::spawn_blocking(move || events.with_conn(|c| dismiss(c, matter, now)))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r.map_err(|e| e.to_string()));
            match written {
                Ok(outcome) => outcome.said(),
                Err(e) => {
                    inner
                        .log
                        .line(&format!("matter {matter} was not dismissed: {e}"));
                    failed()
                }
            }
        }
        None => failed(),
    };
    let answer = Outgoing::composed(said.plain());
    let sheet = Sheet::said(state, said);
    stop::answer_press(inner, &interaction, channel, ack, answer, sheet).await;
}
