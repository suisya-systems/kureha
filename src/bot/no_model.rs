//! A run with no model (kureha#335). When the outside program's folders alone cannot be kept from
//! the model, the bot starts and starts no model child in that run; the rest of it works on.
//! `desk_folder.rs` finds that out, and `Children::set_no_model` holds the mark that every place asks
//! before it counts a call, writes a cost or a `handover` row, or hands a text to the model.
//!
//! Here are the reasons with their words, what a start writes down, and the DM.
//!
//! - [`NO_MODEL`], with the reason as its reference, is written by each start without a model;
//!   [`MODEL_AGAIN`] by the first one with a model after such a start. Neither holds a path.
//!   `kureha doctor` reads them ([`last`]).
//! - The DM is a `notice` row and a [`TOLD`] event (`<reason>#<notice id>`), written together by
//!   [`Bot::no_model_loop`] alone, when no DM of that reason was `sent` since the last
//!   [`MODEL_AGAIN`]. One that is still `queued` at a start is `dropped` there, since its words may
//!   be untrue by then, and made again while they are true.
//! - A morning list left `queued` by an earlier run may say that the day's calls for mail are used up.
//!   A start without a model takes that out of it.

use super::layout::{Layout, said};
use super::outbox::{Notice, NoticeKind};
use super::text::{self, Text};
use super::{Bot, Discord, Model};
use crate::{Error, store};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::time::Duration;

/// The event kind of a start with no model; its reference is the reason's word.
pub const NO_MODEL: &str = "no_model";

/// The event kind of the first start with a model after one without.
pub const MODEL_AGAIN: &str = "model_again";

/// The event kind of the DM; its reference is `<reason>#<notice id>`.
pub const TOLD: &str = "no_model_told";

/// How long the loop sleeps between two tries.
const MAX_WAIT: Duration = Duration::from_secs(30);

/// Why a run has no model. It holds no path; the start's log line names the folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// `KUREHA_DESK` is set, `KUREHA_DESK_DIR` is not.
    Unset,
    /// The setting is no path from `/`, or one no rule can hold.
    NotAPath,
    /// `KUREHA_DESK` is set and the folder is not there.
    NotThere,
    /// The folder holds something the model or kureha needs.
    TooWide,
    /// The same, for a folder of the record: it is followed at every start whatever the setting
    /// says, so a change of the setting repairs nothing. So for the two others of that name.
    TooWideRecorded,
    /// The folder lies in a system folder or a model child's work folder.
    Within,
    WithinRecorded,
    /// The folder's name has a character no rule can hold.
    Name,
    NameRecorded,
    /// What is in the folder cannot be listed.
    Unlisted,
    /// A file in the folder has a hard link outside it.
    SecondName,
    /// The startup proof's child opened something in the folder, and no other protected file.
    Opened,
    /// Anything else, such as a disk that does not answer.
    Unproven,
}

impl Why {
    pub const ALL: [Why; 13] = [
        Why::Unset,
        Why::NotAPath,
        Why::NotThere,
        Why::TooWide,
        Why::TooWideRecorded,
        Why::Within,
        Why::WithinRecorded,
        Why::Name,
        Why::NameRecorded,
        Why::Unlisted,
        Why::SecondName,
        Why::Opened,
        Why::Unproven,
    ];

    /// Its word in the record.
    pub fn word(self) -> &'static str {
        match self {
            Why::Unset => "unset",
            Why::NotAPath => "not_a_path",
            Why::NotThere => "not_there",
            Why::TooWide => "too_wide",
            Why::TooWideRecorded => "too_wide_recorded",
            Why::Within => "within",
            Why::WithinRecorded => "within_recorded",
            Why::Name => "name",
            Why::NameRecorded => "name_recorded",
            Why::Unlisted => "unlisted",
            Why::SecondName => "second_name",
            Why::Opened => "opened",
            Why::Unproven => "unproven",
        }
    }

    /// The reason of `word`; one another version of kureha wrote reads as `Unproven`.
    fn of(word: &str) -> Why {
        let known = Why::ALL.into_iter().find(|w| w.word() == word);
        known.unwrap_or(Why::Unproven)
    }

    /// What was found, in the person's language and without a full stop.
    pub fn found(self) -> &'static str {
        text::fixed(&format!("no_model_found_{}", self.word()))
    }

    /// What to do about it, without a full stop.
    pub fn todo(self) -> &'static str {
        text::fixed(&format!("no_model_todo_{}", self.word()))
    }

    /// The sentence to say before [`Why::todo`]: a key goes before its folder is moved, renamed or
    /// named anew, or what a path leads to is changed. `None` where the repair is none of these.
    pub fn key(self) -> Option<&'static str> {
        (!matches!(self, Why::Unlisted | Why::Unproven)).then(|| text::fixed("no_model_key"))
    }
}

/// The id of the last [`MODEL_AGAIN`]: what is older tells of a time that is over.
const SINCE: &str = "(SELECT COALESCE(MAX(id), 0) FROM event WHERE kind = 'model_again')";

/// Why the last start that came to its end had no model; `None` when it had one.
pub fn last(conn: &Connection) -> Result<Option<Why>, Error> {
    let word: Option<String> = conn
        .query_row(
            &format!(
                "SELECT \"ref\" FROM event WHERE kind = ?1 AND id > {SINCE}
                 ORDER BY id DESC LIMIT 1"
            ),
            params![NO_MODEL],
            |r| r.get(0),
        )
        .optional()?;
    Ok(word.as_deref().map(Why::of))
}

/// A transaction that holds the write from its start: what it reads stays true until it ends.
fn begin(conn: &Connection) -> Result<Transaction<'_>, Error> {
    Ok(Transaction::new_unchecked(
        conn,
        TransactionBehavior::Immediate,
    )?)
}

/// Writes down that this start has no model, and why, or that it has one again.
pub(super) fn on_start(conn: &Connection, why: Option<Why>, now: Timestamp) -> Result<(), Error> {
    let tx = begin(conn)?;
    match why {
        Some(why) => {
            store::append(&tx, now, NO_MODEL, why.word(), "")?;
            correct_queued_lists(&tx, now)?;
        }
        None if last(&tx)?.is_some() => store::append(&tx, now, MODEL_AGAIN, "bot", "")?,
        None => {}
    }
    tx.commit()?;
    Ok(())
}

/// Takes out of each morning list still `queued`, out of its text and its layout alike, that the
/// day's calls for mail are used up. One that says nothing else is `dropped`; its slot stays used.
fn correct_queued_lists(conn: &Connection, now: Timestamp) -> Result<(), Error> {
    let lists: Vec<(i64, String, String, Option<String>)> = conn
        .prepare(
            "SELECT n.id, s.slot, n.body, n.layout FROM notice n
             JOIN list_slot s ON s.notice_id = n.id
             WHERE n.state = 'queued' ORDER BY n.id",
        )?
        .query_map([], |r| {
            let body = store::lossy(r, 2)?.unwrap_or_default();
            Ok((r.get(0)?, r.get(1)?, body, store::lossy(r, 3)?))
        })?
        .collect::<Result<_, _>>()?;
    for (id, slot, body, layout) in lists {
        let lines: Vec<&str> = body.split('\n').collect();
        let mut left = lines.clone();
        left.retain(|l| !Text::is_mail_unjudged(l));
        if left.len() == lines.len() {
            continue;
        }
        if left.iter().all(|l| l.trim().is_empty()) {
            conn.execute(
                "UPDATE notice SET state = 'dropped' WHERE id = ?1",
                params![id],
            )?;
            store::append(
                conn,
                now,
                store::kind::NOTICE_DROPPED,
                &format!("morning-list@{slot}#{id}"),
                "it said only that no call for mail was left",
            )?;
            continue;
        }
        // A layout that does not read is not drawn: its text is shown.
        let layout = match layout.as_deref().and_then(Layout::read) {
            Some(read) => read.without_unjudged().stored(),
            None => layout,
        };
        conn.execute(
            "UPDATE notice SET body = ?2, layout = ?3 WHERE id = ?1",
            params![id, left.join("\n"), layout],
        )?;
    }
    Ok(())
}

/// Marks a DM an earlier run left `queued` as `dropped`.
fn drop_left(conn: &Connection, now: Timestamp) -> Result<(), Error> {
    let tx = begin(conn)?;
    let left: Vec<i64> = tx
        .prepare(
            "SELECT id FROM notice WHERE state = 'queued' AND id IN
             (SELECT CAST(substr(\"ref\", instr(\"ref\", '#') + 1) AS INTEGER) FROM event
              WHERE kind = ?1) ORDER BY id",
        )?
        .query_map(params![TOLD], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for id in left {
        tx.execute(
            "UPDATE notice SET state = 'dropped' WHERE id = ?1",
            params![id],
        )?;
        store::append(
            &tx,
            now,
            store::kind::NOTICE_DROPPED,
            &format!("notice@{id}"),
            "left by an earlier run",
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Writes the DM of `why` down as `queued` and gives its id; `None` when the person was told of that
/// reason since the last start with a model.
fn queue(conn: &Connection, why: Why, body: &str, now: Timestamp) -> Result<Option<i64>, Error> {
    let tx = begin(conn)?;
    let told: bool = tx.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM event e JOIN notice n
                 ON n.id = CAST(substr(e.\"ref\", instr(e.\"ref\", '#') + 1) AS INTEGER)
             WHERE e.kind = ?1 AND e.id > {SINCE} AND n.state = 'sent'
               AND substr(e.\"ref\", 1, instr(e.\"ref\", '#') - 1) = ?2)"
        ),
        params![TOLD, why.word()],
        |r| r.get(0),
    )?;
    if told {
        return Ok(None);
    }
    tx.execute(
        "INSERT INTO notice (state, body, created_at) VALUES ('queued', ?1, ?2)",
        params![body, now.to_string()],
    )?;
    let id = tx.last_insert_rowid();
    store::append(&tx, now, TOLD, &format!("{}#{id}", why.word()), "")?;
    tx.commit()?;
    Ok(Some(id))
}

impl<D: Discord, M: Model> Bot<D, M> {
    /// Drops the DM an earlier run left `queued`. Then, in a run with no model, tells the person why
    /// once the gate is open and the DM channel is there, unless they were told of that reason. At
    /// most one DM a run: one that a stop cancels is not made again in it (kureha#166); a message to
    /// kureha is answered with the reason all the same. A bot with no event log has no record of it
    /// and tells nothing.
    pub async fn no_model_loop(&self) {
        let Some(events) = self.inner.events.clone() else {
            return;
        };
        let failed = |what: &str, e: &str| {
            let line = format!("the notice that no model runs could not be {what}: {e}");
            self.inner.log.line(&line);
        };
        loop {
            let ev = events.clone();
            let now = self.inner.now();
            let dropped =
                tokio::task::spawn_blocking(move || ev.with_conn(|c| drop_left(c, now))).await;
            match dropped {
                Ok(Ok(())) => break,
                Ok(Err(e)) => failed("dropped", &e.to_string()),
                Err(e) => failed("dropped", &e.to_string()),
            }
            tokio::time::sleep(MAX_WAIT).await;
        }
        let Some(why) = self.inner.children.no_model() else {
            return;
        };
        loop {
            if self.inner.children.is_open()
                && let Some(channel) = self.dm_channel().await
            {
                let mail = self.inner.awaited.lock().unwrap().mail_dir.is_some();
                let dm = said::no_model(why, self.has_makiba(), mail);
                let (ev, body, now) = (events.clone(), dm.plain.text.clone(), self.inner.now());
                let queued = tokio::task::spawn_blocking(move || {
                    ev.with_conn(|c| queue(c, why, &body, now))
                })
                .await;
                match queued {
                    Ok(Ok(None)) => return,
                    Ok(Ok(Some(id))) => {
                        let notice = Notice {
                            kind: NoticeKind::NoModel,
                            id: Some(id),
                            reference: format!("notice@{id}"),
                        };
                        self.enqueue_or_drop(channel, dm, notice).await;
                        return;
                    }
                    Ok(Err(e)) => failed("written down", &e.to_string()),
                    Err(e) => failed("written down", &e.to_string()),
                }
            }
            tokio::time::sleep(MAX_WAIT).await;
        }
    }
}
