//! The PIN for an entry that lets something through (kureha#277): its salted hash, the count of
//! wrong tries, and the lock that turns every answer button off. This file alone writes
//! `answer_pin`. The press and the form are in `answer.rs`.
//!
//! The PIN is set, and the lock taken off, by a command at the machine and by nothing else. A try
//! is counted on disk before the hash is compared, so neither a restart nor two forms at once give
//! one for nothing. What was typed is held in [`Typed`] alone, which does not print it.

use super::layout::said;
use super::outbox::Notice;
use super::{Bot, Discord, Inner, Model, NoticeKind, Outgoing, answer, text};
use crate::store::{self, EventLog};
use crate::{Error, launchd};
use jiff::Timestamp;
use ring::pbkdf2;
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::HashSet;
use std::io::{IsTerminal, Read, Write};
use std::num::NonZeroU32;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

/// How many digits a PIN has.
pub const DIGITS: RangeInclusive<usize> = 6..=20;
/// How many wrong tries in a row turn the answer buttons off.
pub const TRIES: i64 = 5;
/// The rounds of the hash of a PIN set now; the record keeps those of each.
pub const ROUNDS: u32 = 600_000;

const HASH: pbkdf2::Algorithm = pbkdf2::PBKDF2_HMAC_SHA256;
const HASH_LEN: usize = 32;
const SALT_LEN: usize = 16;

const SET: &str = "answer_pin_set";
const WRONG: &str = "answer_pin_wrong";
const LOCKED: &str = "answer_buttons_locked";
const UNLOCKED: &str = "answer_buttons_unlocked";

/// What was typed where a PIN belongs. It is never printed: there is no `Display`, and `Debug`
/// does not show it.
#[derive(Clone, PartialEq, Eq)]
pub struct Typed(String);

impl Typed {
    /// `raw` without the white space around it; the full-width digits of a Japanese keyboard are
    /// the same digits.
    pub fn new(raw: &str) -> Self {
        let digit = |c: char| match c {
            '\u{ff10}'..='\u{ff19}' => char::from(b'0' + (c as u32 - 0xff10) as u8),
            c => c,
        };
        Typed(raw.trim().chars().map(digit).collect())
    }

    fn is_digits(&self) -> bool {
        !self.0.is_empty() && self.0.bytes().all(|b| b.is_ascii_digit())
    }

    /// Whether it can be a PIN.
    pub fn is_pin(&self) -> bool {
        self.is_digits() && DIGITS.contains(&self.0.len())
    }
}

impl std::fmt::Debug for Typed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Whether a DM is nothing but digits, enough of them for a PIN: it may be one typed in the wrong
/// place. It is not compared with the PIN.
pub(super) fn may_be_one(message: &str) -> bool {
    let typed = Typed::new(message);
    typed.is_digits() && typed.0.len() >= *DIGITS.start()
}

/// That the right PIN was typed for a press. Only [`tried`] makes one.
pub(super) struct Right(());

// ---- the record

fn immediate(conn: &Connection) -> Result<Transaction<'_>, Error> {
    Ok(Transaction::new_unchecked(
        conn,
        TransactionBehavior::Immediate,
    )?)
}

pub fn is_set(conn: &Connection) -> Result<bool, Error> {
    Ok(conn.query_row("SELECT EXISTS (SELECT 1 FROM answer_pin)", [], |r| r.get(0))?)
}

/// Whether wrong PINs turned the answer buttons off. Who cannot read it takes it for yes.
pub fn locked(conn: &Connection) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM answer_pin WHERE locked_at IS NOT NULL)",
        [],
        |r| r.get(0),
    )?)
}

fn rounds(n: u32) -> Result<NonZeroU32, Error> {
    NonZeroU32::new(n).ok_or_else(|| Error::Config("a PIN's hash has no rounds".into()))
}

/// Sets the PIN, in place of any other, and turns the answer buttons on again. False, with nothing
/// changed, when `typed` cannot be a PIN.
pub fn set(conn: &Connection, typed: &Typed, now: Timestamp) -> Result<bool, Error> {
    set_with(conn, typed, ROUNDS, now)
}

/// As [`set`], with another number of rounds; for tests, which try many PINs.
pub fn set_with(conn: &Connection, typed: &Typed, n: u32, now: Timestamp) -> Result<bool, Error> {
    if !typed.is_pin() {
        return Ok(false);
    }
    let mut salt = [0u8; SALT_LEN];
    SystemRandom::new()
        .fill(&mut salt)
        .map_err(|_| Error::Config("no random numbers for the salt".into()))?;
    let mut hash = [0u8; HASH_LEN];
    pbkdf2::derive(HASH, rounds(n)?, &salt, typed.0.as_bytes(), &mut hash);

    let tx = immediate(conn)?;
    let was_locked = locked(&tx)?;
    let changed = tx.execute(
        "UPDATE answer_pin SET salt = ?1, hash = ?2, rounds = ?3, set_at = ?4, wrong = 0,
                locked_at = NULL",
        params![salt, hash, n, now.to_string()],
    )?;
    if changed == 0 {
        tx.execute(
            "INSERT INTO answer_pin (account, salt, hash, rounds, set_at, wrong)
             VALUES (1, ?1, ?2, ?3, ?4, 0)",
            params![salt, hash, n, now.to_string()],
        )?;
    }
    store::append(&tx, now, SET, "pin", "")?;
    if was_locked {
        unlocked(&tx, now)?;
    }
    tx.commit()?;
    Ok(true)
}

/// What [`unlock`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unlock {
    Done,
    WasNotLocked,
    NoPin,
}

/// Turns the answer buttons on again after wrong PINs, and gives all tries back.
pub fn unlock(conn: &Connection, now: Timestamp) -> Result<Unlock, Error> {
    let tx = immediate(conn)?;
    if !is_set(&tx)? {
        return Ok(Unlock::NoPin);
    }
    // A fifth try with no result is no lock yet: it may still be right.
    let was_locked = locked(&tx)?;
    tx.execute("UPDATE answer_pin SET wrong = 0, locked_at = NULL", [])?;
    if was_locked {
        unlocked(&tx, now)?;
    }
    tx.commit()?;
    Ok(match was_locked {
        true => Unlock::Done,
        false => Unlock::WasNotLocked,
    })
}

/// Writes down that the lock was taken off; a DM on it that is still to be sent never goes.
fn unlocked(tx: &Connection, now: Timestamp) -> Result<(), Error> {
    let dropped: Option<i64> = tx
        .query_row(
            "SELECT id FROM notice WHERE state = 'queued'
             AND id IN (SELECT notice_id FROM answer_pin)",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = dropped {
        tx.execute("UPDATE notice SET state = 'dropped' WHERE id = ?1", [id])?;
        let kind = store::kind::NOTICE_DROPPED;
        store::append(tx, now, kind, &reference(id), "the buttons are on again")?;
    }
    store::append(tx, now, UNLOCKED, "pin", "")
}

fn reference(notice: i64) -> String {
    format!("answer-lock@{notice}")
}

/// Turns every answer button off, with the DM that tells the person.
fn lock(tx: &Connection, now: Timestamp) -> Result<(), Error> {
    tx.execute("UPDATE answer_pin SET locked_at = ?1", [now.to_string()])?;
    store::append(tx, now, LOCKED, "pin", "")?;
    queue_notice(tx, now).map(|_| ())
}

fn queue_notice(tx: &Connection, now: Timestamp) -> Result<(i64, String), Error> {
    let body = [
        text::laid("answer_locked_title", &[]),
        text::laid("answer_locked", &[]),
    ]
    .join("\n");
    tx.execute(
        "INSERT INTO notice (state, body, created_at) VALUES ('queued', ?1, ?2)",
        params![body, now.to_string()],
    )?;
    let id = tx.last_insert_rowid();
    tx.execute("UPDATE answer_pin SET notice_id = ?1", [id])?;
    store::append(tx, now, store::kind::NOTICE_QUEUED, &reference(id), "")?;
    Ok((id, body))
}

/// Makes a fifth wrong try that a killed run left without its lock the lock. Only for who holds
/// `Inner::pin_try`, or before any form can come: such a try may still be compared.
pub(super) fn settle_left(conn: &Connection, now: Timestamp) -> Result<bool, Error> {
    let tx = immediate(conn)?;
    let left: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM answer_pin WHERE wrong >= ?1 AND locked_at IS NULL)",
        [TRIES],
        |r| r.get(0),
    )?;
    if left {
        lock(&tx, now)?;
        tx.commit()?;
    }
    Ok(left)
}

/// The DM on the lock that is to be sent: the one still queued, or a new one when a stop dropped
/// it. `None` when the buttons are on, or the person was told.
fn notice_to_send(conn: &Connection, now: Timestamp) -> Result<Option<(i64, String)>, Error> {
    let tx = immediate(conn)?;
    let row: Option<(i64, String, String)> = tx
        .query_row(
            "SELECT n.id, n.body, n.state FROM answer_pin p JOIN notice n ON n.id = p.notice_id
             WHERE p.locked_at IS NOT NULL",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(match row {
        Some((id, body, state)) if state == "queued" => Some((id, body)),
        Some((_, _, state)) if state == "dropped" => {
            let made = queue_notice(&tx, now)?;
            tx.commit()?;
            Some(made)
        }
        _ => None,
    })
}

// ---- a try

/// What a try is compared with.
struct Kept {
    salt: Vec<u8>,
    hash: Vec<u8>,
    rounds: u32,
}

/// Counts a try as wrong before it is looked at. `Err` is why it is not to be looked at.
fn take(conn: &Connection, now: Timestamp) -> Result<Result<Kept, Tried>, Error> {
    if settle_left(conn, now)? {
        return Ok(Err(Tried::Locked));
    }
    let tx = immediate(conn)?;
    if locked(&tx)? {
        return Ok(Err(Tried::Locked));
    }
    let kept = tx
        .query_row("SELECT salt, hash, rounds FROM answer_pin", [], |r| {
            Ok(Kept {
                salt: r.get(0)?,
                hash: r.get(1)?,
                rounds: r.get(2)?,
            })
        })
        .optional()?;
    let Some(kept) = kept else {
        return Ok(Err(Tried::Changed));
    };
    tx.execute("UPDATE answer_pin SET wrong = wrong + 1", [])?;
    tx.commit()?;
    Ok(Ok(kept))
}

/// Writes down how the try that [`take`] counted ended.
fn end(conn: &Connection, salt: &[u8], right: bool, now: Timestamp) -> Result<Tried, Error> {
    let tx = immediate(conn)?;
    let wrong: Option<i64> = tx
        .query_row(
            "SELECT wrong FROM answer_pin WHERE salt = ?1 AND locked_at IS NULL",
            [salt],
            |r| r.get(0),
        )
        .optional()?;
    // Another PIN was set meanwhile.
    let Some(wrong) = wrong else {
        return Ok(Tried::Changed);
    };
    let tried = if right {
        tx.execute("UPDATE answer_pin SET wrong = 0", [])?;
        Tried::Right(Right(()))
    } else {
        store::append(&tx, now, WRONG, "pin", &format!("wrong={wrong}"))?;
        if wrong >= TRIES {
            lock(&tx, now)?;
            Tried::Locked
        } else {
            Tried::Wrong {
                left: TRIES - wrong,
            }
        }
    };
    tx.commit()?;
    Ok(tried)
}

pub(super) enum Tried {
    Right(Right),
    Wrong {
        /// How many more in a row turn the buttons off.
        left: i64,
    },
    /// The buttons are off, by this try or before it.
    Locked,
    /// The PIN is no longer the one the try was compared with.
    Changed,
}

/// One try. The caller holds `Inner::pin_try`, so that no other is under way. On an error nothing
/// goes on, and the try may be counted.
pub(super) async fn tried(
    events: &Arc<EventLog>,
    typed: Typed,
    now: Timestamp,
) -> Result<Tried, String> {
    let kept = match answer::on_conn(events, move |c| take(c, now)).await? {
        Ok(kept) => kept,
        Err(refused) => return Ok(refused),
    };
    let rounds = rounds(kept.rounds).map_err(|e| e.to_string())?;
    // The lost task's own words are left out: they are none of the PIN's, and are not needed.
    let (right, salt) = tokio::task::spawn_blocking(move || {
        let same = pbkdf2::verify(HASH, rounds, &kept.salt, typed.0.as_bytes(), &kept.hash);
        (same.is_ok(), kept.salt)
    })
    .await
    .map_err(|_| "the hash could not be compared".to_string())?;
    answer::on_conn(events, move |c| end(c, &salt, right, now)).await
}

/// Whether a PIN is set, or may be: a record that cannot be read may hold one.
pub(super) async fn may_be_set<D, M>(inner: &Inner<D, M>) -> bool {
    match &inner.events {
        Some(events) => answer::on_conn(events, is_set).await.unwrap_or(true),
        None => false,
    }
}

// ---- the loop

/// How long the loop sleeps between two looks at the lock.
const WAIT: Duration = Duration::from_secs(15);

impl<D: Discord, M: Model> Bot<D, M> {
    /// Follows the lock, which a command in another process takes off: the DMs get their buttons
    /// taken off or back, and the person the one DM that says they are off. It reads no makiba.
    pub async fn pin_loop(&self) {
        let Some(events) = self.inner.events.clone() else {
            return;
        };
        // The rows handed to the outbox in this run, each with its count of cancels then. The
        // outbox's own retries deal with a refusal, but not with one that a stop met on its way:
        // that one is handed over again. If it was sent after all, its row is no longer `queued`.
        let mut handed = HashSet::new();
        loop {
            let now = self.inner.now();
            let settled = {
                let _one = self.inner.pin_try.lock().await;
                answer::on_conn(&events, move |c| settle_left(c, now)).await
            };
            if let Err(e) = settled {
                self.log_pin(&format!("could not look for an unfinished try: {e}"));
            }
            answer::draw_others(&self.inner, None);
            if self.inner.children.is_open() {
                self.tell_locked(&events, &mut handed).await;
            }
            tokio::select! {
                () = tokio::time::sleep(WAIT) => {}
                () = self.inner.pin_wake.notified() => {}
            }
        }
    }

    fn log_pin(&self, line: &str) {
        self.inner.log.line(&format!("answer PIN: {line}"));
    }

    async fn tell_locked(&self, events: &Arc<EventLog>, handed: &mut HashSet<(i64, u64)>) {
        let now = self.inner.now();
        // Read before the row and the send: a stop after it only makes one hand-over too many.
        let cancels = self.inner.outbox.cancels();
        let (id, body) = match answer::on_conn(events, move |c| notice_to_send(c, now)).await {
            Ok(Some(row)) => row,
            Ok(None) => return,
            Err(e) => return self.log_pin(&format!("could not read the DM on the lock: {e}")),
        };
        if handed.contains(&(id, cancels)) {
            return;
        }
        let Some(channel) = self.dm_channel().await else {
            return;
        };
        let notice = Notice {
            kind: NoticeKind::PendingList,
            id: Some(id),
            reference: reference(id),
        };
        let msg = said::locked(Outgoing::composed(body));
        if self.enqueue_or_drop(channel, msg, notice).await {
            handed.insert((id, cancels));
        }
    }
}

// ---- the command

/// Why a new PIN was not taken from the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotTaken {
    NotAPin,
    NotTheSame,
    Cancelled,
}

impl NotTaken {
    fn words(self) -> &'static str {
        match self {
            NotTaken::NotAPin => "6〜20桁の数字にしてください。何も変えていません。",
            NotTaken::NotTheSame => "2回の入力が違います。何も変えていません。",
            NotTaken::Cancelled => "取り消しました。何も変えていません。",
        }
    }
}

/// One line as it is typed, with the terminal handing over each key: a backspace takes the last
/// character back. `None` for Ctrl-C, Ctrl-D and the end of the input.
fn line(input: &mut impl Read) -> std::io::Result<Option<String>> {
    let mut typed: Vec<u8> = Vec::new();
    let mut byte = [0u8];
    loop {
        if input.read(&mut byte)? == 0 {
            return Ok(None);
        }
        match byte[0] {
            0x03 | 0x04 => return Ok(None),
            b'\n' | b'\r' => return Ok(Some(String::from_utf8_lossy(&typed).into_owned())),
            0x08 | 0x7f => {
                // The bytes of one character: those that only go on with it, and its first.
                while typed.pop().is_some_and(|b| b & 0xc0 == 0x80) {}
            }
            b => typed.push(b),
        }
    }
}

/// Asks for a new PIN twice.
fn ask_twice(
    input: &mut impl Read,
    out: &mut impl Write,
) -> std::io::Result<Result<Typed, NotTaken>> {
    let mut asked = |words: &str| -> std::io::Result<Option<Typed>> {
        write!(out, "{words}")?;
        out.flush()?;
        let typed = line(input)?;
        writeln!(out)?;
        Ok(typed.map(|t| Typed::new(&t)))
    };
    let Some(first) = asked("新しい PIN（6〜20桁の数字、画面には出ません）: ")?
    else {
        return Ok(Err(NotTaken::Cancelled));
    };
    if !first.is_pin() {
        return Ok(Err(NotTaken::NotAPin));
    }
    let Some(second) = asked("もう一度: ")? else {
        return Ok(Err(NotTaken::Cancelled));
    };
    Ok(match first == second {
        true => Ok(first),
        false => Err(NotTaken::NotTheSame),
    })
}

/// The terminal at the standard input, which shows nothing that is typed and hands over each key,
/// Ctrl-C too, until this is dropped.
struct Silent(libc::termios);

impl Silent {
    fn new() -> std::io::Result<Silent> {
        // SAFETY: `termios` is plain data, and `tcgetattr` fills it or fails.
        let before = unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            t
        };
        let mut now = before;
        now.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ICANON | libc::ISIG);
        now.c_cc[libc::VMIN] = 1;
        now.c_cc[libc::VTIME] = 0;
        // SAFETY: `now` is what `tcgetattr` gave, but for some flags.
        if unsafe { libc::tcsetattr(0, libc::TCSAFLUSH, &now) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Silent(before))
    }
}

impl Drop for Silent {
    fn drop(&mut self) {
        // SAFETY: it is what `tcgetattr` gave.
        unsafe { libc::tcsetattr(0, libc::TCSAFLUSH, &self.0) };
    }
}

/// Takes where the record is from the settings file the service reads, for what this shell does
/// not set. Unlike the other commands, one that is there and does not read ends the command: the
/// PIN would go into a record the bot does not use.
fn take_record_settings() -> Result<(), Error> {
    let path = crate::service::env_file()?;
    if !path.try_exists()? {
        return Ok(());
    }
    for (name, value) in launchd::read_env_file(&path)? {
        let ours = ["KUREHA_DB", "XDG_STATE_HOME"].contains(&name.as_str());
        if ours && std::env::var_os(&name).is_none() {
            // SAFETY: the command runs on `main`'s own thread, before any other is started.
            unsafe { std::env::set_var(name, value) };
        }
    }
    Ok(())
}

fn record() -> Result<Result<(PathBuf, Connection), String>, Error> {
    take_record_settings()?;
    let path = store::db_path()?;
    Ok(match store::open_existing(&path)? {
        Some(conn) => Ok((path, conn)),
        None => Err(no_record(&path)),
    })
}

fn no_record(path: &Path) -> String {
    format!(
        "kureha の記録がありません（{}）。何も変えていません。",
        path.display()
    )
}

/// `kureha pin set`.
fn set_here() -> Result<Result<String, String>, Error> {
    if !std::io::stdin().is_terminal() {
        return Ok(Err("端末から実行してください。".into()));
    }
    let (path, conn) = match record()? {
        Ok(record) => record,
        Err(words) => return Ok(Err(words)),
    };
    println!("PIN は、許可を広げる判断待ちに Discord から回答するときに使います。");
    println!(
        "PIN は Discord を通って届きます。PIN を知った人は、あなたの Discord から回答できます。"
    );
    let taken = {
        let _silent = Silent::new()?;
        ask_twice(&mut std::io::stdin().lock(), &mut std::io::stdout().lock())?
    };
    let typed = match taken {
        Ok(typed) => typed,
        Err(why) => return Ok(Err(why.words().into())),
    };
    if !set(&conn, &typed, Timestamp::now())? {
        return Ok(Err(NotTaken::NotAPin.words().into()));
    }
    Ok(Ok(format!(
        "PIN を設定しました（記録: {}）。\n次に届く判断待ちの DM から使えます。ボタンには \
         KUREHA_ANSWER_BUTTONS=on が要ります。",
        path.display()
    )))
}

/// `kureha pin unlock`.
fn unlock_here() -> Result<Result<String, String>, Error> {
    let (path, conn) = match record()? {
        Ok(record) => record,
        Err(words) => return Ok(Err(words)),
    };
    let words = match unlock(&conn, Timestamp::now())? {
        Unlock::Done => {
            "回答のボタンを、また使えるようにしました。kureha が動いていれば、DM に順に戻ります。"
        }
        Unlock::WasNotLocked => "回答のボタンは止まっていません。",
        Unlock::NoPin => "PIN は設定されていません。",
    };
    Ok(Ok(format!("{words}（記録: {}）", path.display())))
}

/// Runs `kureha pin <what>`; `None` for a `what` it does not know. It takes no PIN as an argument.
pub fn run(what: &str) -> Option<ExitCode> {
    let done = match what {
        "set" => set_here(),
        "unlock" => unlock_here(),
        _ => return None,
    };
    Some(match done {
        Ok(Ok(words)) => {
            println!("{words}");
            ExitCode::SUCCESS
        }
        Ok(Err(words)) => {
            eprintln!("{words}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("kureha: {e}");
            ExitCode::FAILURE
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(keys: &str) -> (Result<Typed, NotTaken>, String) {
        let mut out = Vec::new();
        let taken = ask_twice(&mut keys.as_bytes(), &mut out).unwrap();
        (taken, String::from_utf8(out).unwrap())
    }

    #[test]
    fn a_new_pin_is_typed_twice_and_never_shown() {
        let (taken, shown) = asked("482913\n482913\n");
        assert!(taken == Ok(Typed::new("482913")));
        assert!(!shown.contains("482913"), "{shown}");
        // A key taken back, a carriage return, and the digits of a Japanese keyboard.
        assert!(asked("48291あ\u{7f}3\r４８２９１３\r").0 == Ok(Typed::new("482913")));
    }

    #[test]
    fn a_new_pin_that_does_not_fit_changes_nothing() {
        for (keys, why) in [
            ("482913\n482914\n", NotTaken::NotTheSame),
            ("48291\n", NotTaken::NotAPin),
            ("\n", NotTaken::NotAPin),
            ("48291a\n", NotTaken::NotAPin),
            ("123456789012345678901\n", NotTaken::NotAPin),
            ("482\u{3}", NotTaken::Cancelled),
            ("482913\n48\u{3}", NotTaken::Cancelled),
            ("482913\n", NotTaken::Cancelled),
        ] {
            assert_eq!(asked(keys).0.err(), Some(why), "{keys:?}");
        }
    }

    #[test]
    fn only_a_dm_of_nothing_but_enough_digits_may_be_a_pin() {
        for yes in [
            "482913",
            " 482913\n",
            "４８２９１３",
            "1234567890123456789012",
        ] {
            assert!(may_be_one(yes), "{yes}");
        }
        for no in ["48291", "482913 です", "", "４８２", "#482913"] {
            assert!(!may_be_one(no), "{no}");
        }
    }
}
