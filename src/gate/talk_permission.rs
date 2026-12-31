//! The person's permission to ask an AI outside in a talk (`docs/talk.md`, kureha#354): how it is given,
//! told and ended. Nothing uses it yet.
//!
//! This file alone writes the table `talk_permission`.
//!
//! - **Given on the local page only.** `kureha talk offer` writes an offer, which allows nothing. The
//!   person's press on the approval page makes it the permission: [`give`], which that page alone calls,
//!   with the offer that its form showed. No text of the DM, no button of Discord and no answer of a model
//!   reaches it.
//! - **It holds what it showed**: the desk, its folder, the currency, each limit and the last day.
//! - **It is told.** [`tell`] sends the DM about it, and before Discord took that one it is not in force.
//! - **An ended row is never opened again.** A withdrawal, an older record that was put back and a newer
//!   permission end it, and so does its day, which is written down by whoever acts on it first, so that a
//!   clock that is set back opens nothing.
//! - **[`TERMS`]** is the number of what the page said that a permission lets out. One given under other
//!   terms counts for nothing.

use super::desk::{self, Caller, Settings};
use super::job::{self, Held};
use super::layout::{Dm, said};
use super::money::{format_micros, parse_micros};
use super::text::laid;
use super::{Bot, Discord, Inner, Model, answer_while, approval, page, stop};
use crate::{Error, doctor, launchd, store};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;

/// The one account there is (see `docs/design-concept.md`: every row carries its account).
const ACCOUNT: i64 = 1;
/// What may be asked about: what was said in the DM.
const KIND: &str = "talk";
/// What the page says now: that nothing goes out yet. A change of what a permission lets out takes the
/// next number.
const TERMS: i64 = 1;

/// The words that bring the link to the page, and that end the permission.
const LINK_WORD: &str = "外に聞く許可";
const END_WORD: &str = "外に聞かない";

/// How often [`tell`] looks, and the longest one try takes.
const LOOK: Duration = Duration::from_secs(5);
const TRY: Duration = Duration::from_secs(30);

// ---- the record

/// The bounds of a permission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Bounds {
    pub(super) desk: String,
    pub(super) folder: String,
    currency: String,
    minutes: i64,
    cost_micros: i64,
    month_micros: i64,
    chars: i64,
    /// In the person's zone as the offer was made.
    last_day: String,
}

impl Bounds {
    /// The limits, a line each, in the words of the text table.
    pub(super) fn lines(&self) -> Vec<String> {
        let amount = |micros| format!("{} {}", format_micros(micros), self.currency);
        vec![
            laid("talk_last_day", &[("day", self.last_day.clone())]),
            laid(
                "talk_each",
                &[
                    ("minutes", self.minutes.to_string()),
                    ("cost", amount(self.cost_micros)),
                ],
            ),
            laid("talk_month", &[("cost", amount(self.month_micros))]),
            laid("talk_chars", &[("n", self.chars.to_string())]),
        ]
    }
}

/// An offer as a page showed it: a press gives this one, and no other that has its number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Offer {
    pub(super) id: i64,
    terms: i64,
    pub(super) bounds: Bounds,
    /// Until when it can be pressed, and until when the permission holds.
    offer_until: Timestamp,
    until: Timestamp,
}

/// A row that has not ended.
struct Row {
    offer: Offer,
    given: bool,
    told: bool,
}

impl Row {
    fn over(&self, now: Timestamp) -> bool {
        let until = match self.given {
            true => self.offer.until,
            false => self.offer.offer_until,
        };
        now >= until
    }
}

/// The rows that have not ended, also those whose day is over.
fn open(conn: &Connection) -> Result<Vec<Row>, Error> {
    let mut stmt = conn.prepare(
        "SELECT id, terms, desk, folder, currency, minutes, cost_micros, month_micros, chars, last_day,
                offer_until, until, given_at IS NOT NULL, told_at IS NOT NULL
         FROM talk_permission WHERE account = ?1 AND kind = ?2 AND ended_at IS NULL ORDER BY id",
    )?;
    let mut rows = stmt.query(params![ACCOUNT, KIND])?;
    let mut all = Vec::new();
    while let Some(r) = rows.next()? {
        let bounds = Bounds {
            desk: r.get(2)?,
            folder: r.get(3)?,
            currency: r.get(4)?,
            minutes: r.get(5)?,
            cost_micros: r.get(6)?,
            month_micros: r.get(7)?,
            chars: r.get(8)?,
            last_day: r.get(9)?,
        };
        let offer = Offer {
            id: r.get(0)?,
            terms: r.get(1)?,
            bounds,
            offer_until: store::parse_time(&r.get::<_, String>(10)?)?,
            until: store::parse_time(&r.get::<_, String>(11)?)?,
        };
        all.push(Row {
            offer,
            given: r.get(12)?,
            told: r.get(13)?,
        });
    }
    Ok(all)
}

/// Why a row ended.
#[derive(Debug, Clone, Copy)]
enum Why {
    Day,
    Word,
    Command,
    Newer,
    PutBack,
}

impl Why {
    fn name(self) -> &'static str {
        match self {
            Why::Day => "day",
            Why::Word => "word",
            Why::Command => "command",
            Why::Newer => "newer",
            Why::PutBack => "put_back",
        }
    }
}

fn end(conn: &Connection, id: i64, why: Why, now: Timestamp) -> Result<(), Error> {
    conn.execute(
        "UPDATE talk_permission SET ended_at = ?2, ended_why = ?3 WHERE id = ?1 AND ended_at IS NULL",
        params![id, now.to_string(), why.name()],
    )?;
    Ok(())
}

/// The rows that still stand at `now`; the end of each other one is written.
fn standing(conn: &Connection, now: Timestamp) -> Result<Vec<Row>, Error> {
    let mut stand = Vec::new();
    for row in open(conn)? {
        match row.over(now) {
            true => end(conn, row.offer.id, Why::Day, now)?,
            false => stand.push(row),
        }
    }
    Ok(stand)
}

/// Runs `f` in one transaction that has the write lock from its beginning.
fn write<T>(
    conn: &Connection,
    f: impl FnOnce(&Transaction) -> Result<T, Error>,
) -> Result<T, Error> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let out = f(&tx)?;
    tx.commit()?;
    Ok(out)
}

/// Writes an offer, in the place of one that waits; a permission that was given stays. Its number.
fn make(conn: &Connection, of: &Offer, now: Timestamp) -> Result<i64, Error> {
    write(conn, |tx| {
        for row in standing(tx, now)?.iter().filter(|r| !r.given) {
            end(tx, row.offer.id, Why::Newer, now)?;
        }
        let b = &of.bounds;
        tx.execute(
            "INSERT INTO talk_permission (account, kind, terms, desk, folder, currency, minutes,
                 cost_micros, month_micros, chars, last_day, made_at, offer_until, until)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                ACCOUNT,
                KIND,
                of.terms,
                b.desk,
                b.folder,
                b.currency,
                b.minutes,
                b.cost_micros,
                b.month_micros,
                b.chars,
                b.last_day,
                now.to_string(),
                of.offer_until.to_string(),
                of.until.to_string(),
            ],
        )?;
        Ok(tx.last_insert_rowid())
    })
}

/// The offer that can be pressed at `now`. It writes nothing.
pub(super) fn waiting(conn: &Connection, now: Timestamp) -> Result<Option<Offer>, Error> {
    let mut rows = open(conn)?.into_iter();
    let row = rows.find(|r| !r.given && !r.over(now) && r.offer.terms == TERMS);
    Ok(row.map(|r| r.offer))
}

/// The number of the permission that a press would end. It writes nothing.
pub(super) fn given(conn: &Connection, now: Timestamp) -> Result<Option<i64>, Error> {
    let mut rows = open(conn)?.into_iter();
    let row = rows.find(|r| r.given && !r.over(now));
    Ok(row.map(|r| r.offer.id))
}

/// The person's press on the page that showed `shown` makes it the permission, in the place of the one
/// before. False, with nothing given, when that offer no longer waits just as it was shown. `now` is
/// asked once the write lock is there.
///
/// For that page alone (`approval.rs`): nothing else gives a permission.
pub(super) fn give(
    conn: &Connection,
    shown: &Offer,
    now: impl Fn() -> Timestamp,
) -> Result<bool, Error> {
    write(conn, |tx| {
        let now = now();
        let rows = standing(tx, now)?;
        let waits = |r: &Row| !r.given && r.offer == *shown && r.offer.terms == TERMS;
        if !rows.iter().any(waits) {
            return Ok(false);
        }
        for row in rows.iter().filter(|r| r.given) {
            end(tx, row.offer.id, Why::Newer, now)?;
        }
        tx.execute(
            "UPDATE talk_permission SET given_at = ?2 WHERE id = ?1",
            params![shown.id, now.to_string()],
        )?;
        Ok(true)
    })
}

/// What a withdrawal ended.
struct Withdrawn {
    permission: bool,
    offer: bool,
}

/// Ends all that has not ended: an offer, and a permission, told or not.
fn withdraw(conn: &Connection, why: Why, now: Timestamp) -> Result<Withdrawn, Error> {
    write(conn, |tx| {
        let rows = standing(tx, now)?;
        for row in &rows {
            end(tx, row.offer.id, why, now)?;
        }
        Ok(Withdrawn {
            permission: rows.iter().any(|r| r.given),
            offer: rows.iter().any(|r| !r.given),
        })
    })
}

/// The same for a start that finds an older record put back, in its transaction (`put_back.rs`): the
/// person may have withdrawn since what that record still holds. A row that does not read ends too.
pub(super) fn end_put_back(conn: &Connection, now: Timestamp) -> Result<(), Error> {
    conn.execute(
        "UPDATE talk_permission SET ended_at = ?2, ended_why = ?3 WHERE account = ?1 AND ended_at IS NULL",
        params![ACCOUNT, now.to_string(), Why::PutBack.name()],
    )?;
    Ok(())
}

/// The permission that the person was not told of yet. `now` is asked once the write lock is there, since
/// the wait for it can go past the last day.
fn untold(conn: &Connection, now: impl Fn() -> Timestamp) -> Result<Option<Offer>, Error> {
    // Nearly always there is nothing. Then nothing is locked for a write, and no clock is read.
    if open(conn)?.is_empty() {
        return Ok(None);
    }
    let rows = write(conn, |tx| standing(tx, now()))?;
    let row = rows.into_iter().find(|r| r.given && !r.told);
    Ok(row.map(|r| r.offer))
}

/// Discord took the DM about permission `id`. One that ended meanwhile, by its day too, is not marked.
fn told(conn: &Connection, id: i64, now: impl Fn() -> Timestamp) -> Result<(), Error> {
    write(conn, |tx| {
        let now = now();
        standing(tx, now)?;
        tx.execute(
            "UPDATE talk_permission SET told_at = ?2
             WHERE id = ?1 AND given_at IS NOT NULL AND told_at IS NULL AND ended_at IS NULL",
            params![id, now.to_string()],
        )?;
        Ok(())
    })
}

// ---- the DM

/// One of this module's words, said in the DM as a whole message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Word {
    Link,
    End,
}

pub(super) fn word(text: &str) -> Option<Word> {
    match text.trim() {
        LINK_WORD => Some(Word::Link),
        END_WORD => Some(Word::End),
        _ => None,
    }
}

/// Answers `word`, whatever the gate. No model is asked, and the message is not recorded.
pub(super) async fn answer<D: Discord, M: Model>(
    inner: Arc<Inner<D, M>>,
    channel: u64,
    word: Word,
) {
    let decide = || match word {
        Word::Link => link(&inner),
        Word::End => ended(&inner),
    };
    let Some((turn, dm)) = inner.outbox.replies.turn_for(|| Some(decide())) else {
        return;
    };
    super::send_direct(&inner, turn, channel, dm).await;
}

fn link<D, M>(inner: &Inner<D, M>) -> Dm {
    let Some(events) = &inner.events else {
        return said::talk_word("talk_unread");
    };
    match events.with_conn(|c| waiting(c, inner.now())) {
        Ok(Some(_)) => match approval::talk_link(events) {
            Some(url) => said::talk_link(page::forwarded(inner), &url),
            None => said::talk_word("talk_no_page"),
        },
        Ok(None) => said::talk_word("talk_no_offer"),
        Err(e) => {
            inner
                .log
                .line(&format!("the offer to talk outside could not be read: {e}"));
            said::talk_word("talk_unread")
        }
    }
}

fn ended<D, M>(inner: &Inner<D, M>) -> Dm {
    let Some(events) = &inner.events else {
        return said::talk_word("talk_not_ended");
    };
    match events.with_conn(|c| withdraw(c, Why::Word, inner.now())) {
        Ok(of) => said::talk_word(withdrawn_words(&of)),
        Err(e) => {
            inner.log.line(&format!(
                "the permission to talk outside was not ended: {e}"
            ));
            said::talk_word("talk_not_ended")
        }
    }
}

fn withdrawn_words(of: &Withdrawn) -> &'static str {
    match of {
        Withdrawn {
            permission: true, ..
        } => "talk_ended",
        Withdrawn { offer: true, .. } => "talk_offer_ended",
        _ => "talk_none_to_end",
    }
}

/// Tells the person of a permission that was given, and writes down that Discord took it; ends with the
/// bot. It looks into the record, since a press on the page writes there alone. While the gate is closed
/// it waits. A DM whose answer was lost goes twice.
pub(super) async fn tell<D: Discord, M: Model>(bot: Weak<Inner<D, M>>) {
    let mut taken = None;
    let mut failed = None;
    loop {
        tokio::time::sleep(LOOK).await;
        let Some(inner) = bot.upgrade() else {
            return;
        };
        let bot = Bot { inner };
        let why = match tokio::time::timeout(TRY, once(&bot, &mut taken)).await {
            Ok(done) => done.err(),
            Err(_) => Some("no answer in time".to_string()),
        };
        // Said once, not at each look.
        if let Some(why) = &why
            && failed.as_ref() != Some(why)
        {
            bot.inner.log.line(&format!(
                "the permission to talk outside could not be told yet: {why}"
            ));
        }
        failed = why;
    }
}

/// One look. `taken`: the permission whose DM Discord took in this run.
async fn once<D: Discord, M: Model>(
    bot: &Bot<D, M>,
    taken: &mut Option<i64>,
) -> Result<(), String> {
    let Some(events) = &bot.inner.events else {
        return Ok(());
    };
    let look = || {
        let found = events.with_conn(|c| untold(c, || bot.inner.now()));
        found.map_err(|e| e.to_string())
    };
    let Some(offer) = look()? else {
        return Ok(());
    };
    if *taken != Some(offer.id) {
        if !bot.inner.children.is_open() {
            return Ok(());
        }
        let Some(channel) = bot.dm_channel().await else {
            return Err("the DM is not open".to_string());
        };
        let mut turn = bot.inner.outbox.replies.turn();
        turn.come().await;
        // A stop, a withdrawal or a newer one may have come meanwhile, also while Discord does not answer
        // for the layout.
        let holds = || {
            // The gate last: the record can keep one waiting, and nothing waits between the gate and the
            // call.
            let same = look().is_ok_and(|now| now.as_ref() == Some(&offer));
            same && bot.inner.children.is_open()
        };
        if !holds() {
            return Ok(());
        }
        let dm = said::talk_given(&offer.bounds);
        if !answer_while(&bot.inner, &stop::Origin::Channel(channel), dm, holds).await? {
            return Ok(());
        }
        *taken = Some(offer.id);
    }
    let written = events.with_conn(|c| told(c, offer.id, || bot.inner.now()));
    written.map_err(|e| e.to_string())
}

// ---- the commands

/// The settings of a command: what the shell sets, and else what the service's settings file does.
struct Service {
    file: Vec<(String, String)>,
    record: PathBuf,
}

impl Service {
    /// The file is read once. One that is there and does not read ends the command: a withdrawal in
    /// another record than the service's would be worse than none.
    fn read() -> Result<Service, Error> {
        let file = match doctor::service_env_file() {
            Ok(path) => match std::fs::symlink_metadata(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                _ => Some(launchd::read_env_file(&path)?),
            },
            Err(_) => None,
        };
        let shell = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
        let (record, file) = match file {
            Some(file) if shell("KUREHA_DB").is_none() => {
                let get = |name: &str| {
                    let set = last(&file, name);
                    let home = || (name == "HOME").then(|| shell(name)).flatten();
                    set.or_else(home).filter(|v| !v.is_empty())
                };
                let record = store::db_path_by(&get)?;
                if !record.is_absolute() {
                    return Err(Error::Config(
                        "サービスの設定ファイルにある記録の場所（KUREHA_DB、XDG_STATE_HOME、HOME）が、/ から始まるパスではありません。どの記録か決められないため、何もしていません".into(),
                    ));
                }
                (record, file)
            }
            file => (store::db_path()?, file.unwrap_or_default()),
        };
        Ok(Service { file, record })
    }

    /// One set to nothing in the shell is set: the file does not override it.
    fn get(&self, name: &str) -> Option<OsString> {
        std::env::var_os(name).or_else(|| last(&self.file, name))
    }

    fn desk(&self, now: Timestamp) -> Settings {
        desk::read(&|name| self.get(name), now)
    }

    fn zone(&self) -> Result<TimeZone, Error> {
        match self.get("KUREHA_TIME_ZONE").filter(|v| !v.is_empty()) {
            None => Ok(TimeZone::system()),
            Some(name) => TimeZone::get(name.to_string_lossy().trim()).map_err(|e| {
                Error::Config(format!("KUREHA_TIME_ZONE is not a known time zone: {e}"))
            }),
        }
    }

    fn open(&self) -> Result<Connection, Error> {
        println!("記録：{}", self.record.display());
        store::open_existing(&self.record)?.ok_or_else(|| {
            Error::Command("ここに kureha の記録がないため、何もしていません".into())
        })
    }
}

/// The value the service takes: that of the last line of a name.
fn last(file: &[(String, String)], name: &str) -> Option<OsString> {
    let line = file.iter().rev().find(|(n, _)| n == name)?;
    Some(OsString::from(&line.1))
}

fn print_bounds(of: &Bounds) {
    // The folder is the desk's word: no character of it may steer the terminal.
    let folder = of.folder.escape_debug().to_string();
    let desk = laid(
        "talk_desk",
        &[("desk", of.desk.clone()), ("folder", folder)],
    );
    for line in of.lines().into_iter().chain([desk]) {
        println!("  {line}");
    }
    for word in ["talk_amounts", "talk_not_used"] {
        println!("  {}", laid(word, &[]));
    }
}

const FLAGS: [&str; 5] = ["--days", "--minutes", "--cost", "--month", "--chars"];

/// The five values of an offer, in the order of [`FLAGS`]; every one that is missing or wrong is named.
fn values(args: &[String]) -> Result<[i64; 5], Error> {
    let wrong = |why: String| Error::Command(format!("{why}。何も申し出ていません"));
    let mut given: [Option<&String>; 5] = [None; 5];
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let Some(at) = FLAGS.iter().position(|f| f == flag) else {
            return Err(wrong(format!("{flag:?} は読めません")));
        };
        if given[at].is_some() {
            return Err(wrong(format!("{flag} が2つあります")));
        }
        let value = rest.next();
        given[at] = Some(value.ok_or_else(|| wrong(format!("{flag} の値がありません")))?);
    }
    let mut out = [0; 5];
    let mut causes = Vec::new();
    for (at, flag) in FLAGS.into_iter().enumerate() {
        let money = matches!(flag, "--cost" | "--month");
        match given[at]
            .ok_or("がありません")
            .and_then(|v| value(v, money))
        {
            Ok(n) => out[at] = n,
            Err(why) => causes.push(format!("{flag} {why}")),
        }
    }
    match causes.is_empty() {
        true => Ok(out),
        false => Err(wrong(causes.join("、"))),
    }
}

/// A whole number above zero, or an amount above zero in micros.
fn value(text: &str, money: bool) -> Result<i64, &'static str> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (minus, size) = match text.strip_prefix('-') {
        Some(size) => (true, size),
        None => (false, text),
    };
    let reads = match size.split_once('.') {
        Some((whole, part)) => money && digits(whole) && digits(part) && part.len() <= 6,
        None => digits(size),
    };
    if !reads {
        return Err("が読めません");
    }
    if minus {
        return Err("が負の数です");
    }
    let n = match money {
        true => parse_micros(size),
        false => size.parse().ok(),
    };
    match n {
        Some(0) => Err("がゼロです"),
        Some(n) => Ok(n),
        None => Err("が大きすぎます"),
    }
}

/// Why the desk set now cannot be asked, in the person's words.
fn no_desk(settings: &Settings, held: Held) -> String {
    match (settings, held) {
        (Settings::Unset, _) => {
            format!("調べもの係の設定（{}）がありません", desk::COMMAND)
        }
        (Settings::Off { causes, .. }, _) => {
            format!("調べもの係の設定が使えません：{}", desk::told(causes, true))
        }
        (_, Held::NoAnswer) => "調べもの係（KUREHA_DESK）が答えません".to_string(),
        (_, Held::CeilingCurrency) => format!(
            "調べもの係の通貨が、設定（{}）と違います",
            desk::CURRENCY
        ),
        (_, Held::FolderNotKept) => "調べもの係のフォルダが、kureha のモデルから守られていません。KUREHA_DESK_DIR をそのフォルダにして、kureha を再起動してください".to_string(),
        (_, held) => format!("調べもの係を使えません：{held:?}"),
    }
}

/// `kureha talk offer`: asks the desk who it is and writes the offer.
pub fn offer(args: &[String], caller: &Caller) -> Result<(), Error> {
    let [days, minutes, cost_micros, month_micros, chars] = values(args)?;
    let service = Service::read()?;
    let zone = service.zone()?;
    let conn = service.open()?;
    let now = Timestamp::now();
    let settings = service.desk(now);
    let who = job::ready_desk(&conn, &settings, caller).map_err(|held| {
        let why = no_desk(&settings, held);
        Error::Command(format!("{why}。何も申し出ていません"))
    })?;
    let far = |_| Error::Command("--days が大きすぎます。何も申し出ていません".into());
    // Read again: the desk may have taken a while to answer.
    let now = Timestamp::now();
    let today = zone.to_datetime(now).date();
    let span = jiff::Span::new().try_days(days).map_err(far)?;
    let last_day = today.checked_add(span).map_err(far)?;
    // The moment at which a day is over.
    let over = |day: jiff::civil::Date| {
        let next = day.checked_add(1.day())?;
        zone.to_timestamp(next.at(0, 0, 0, 0))
    };
    let of = Offer {
        id: 0,
        terms: TERMS,
        bounds: Bounds {
            desk: who.desk,
            folder: who.folder,
            currency: who.most.currency,
            minutes,
            cost_micros,
            month_micros,
            chars,
            last_day: last_day.to_string(),
        },
        offer_until: over(today).map_err(far)?,
        until: over(last_day).map_err(far)?,
    };
    let id = make(&conn, &of, now)?;
    println!("申し出 #{id} を書きました。まだ、何も許可していません。");
    print_bounds(&of.bounds);
    println!(
        "許可するには、今日のうちに DM で「{LINK_WORD}」と送り、届いたリンクの画面で押してください。"
    );
    Ok(())
}

/// `kureha talk end`. It reads no setting but where the record is.
pub fn end_by_command() -> Result<(), Error> {
    let conn = Service::read()?.open()?;
    let of = withdraw(&conn, Why::Command, Timestamp::now())?;
    println!("{}", laid(withdrawn_words(&of), &[]));
    Ok(())
}

/// `kureha talk`: what is in force, or why nothing is.
pub fn show(caller: &Caller) -> Result<(), Error> {
    let service = Service::read()?;
    let conn = service.open()?;
    let now = Timestamp::now();
    let rows = write(&conn, |tx| standing(tx, now))?;
    if let Some(row) = rows.iter().find(|r| r.given) {
        let (id, bounds) = (row.offer.id, &row.offer.bounds);
        match unusable(&service, &conn, row, caller) {
            None => println!("外に聞く許可 #{id} は有効です。"),
            Some(why) => println!("外に聞く許可 #{id} は、いまは使えません：{why}"),
        }
        print_bounds(bounds);
        println!(
            "終わらせるには、DM で「{END_WORD}」と送るか、`kureha talk end` を実行してください。"
        );
    } else {
        println!("外に聞く許可はありません。{}", last_ended(&conn)?);
    }
    if let Some(row) = rows.iter().find(|r| !r.given) {
        println!(
            "申し出 #{} が、画面で押されるのを待っています。DM で「{LINK_WORD}」と送ると、リンクが届きます。",
            row.offer.id
        );
        print_bounds(&row.offer.bounds);
    }
    Ok(())
}

/// Why the permission `row` cannot be used now.
fn unusable(service: &Service, conn: &Connection, row: &Row, caller: &Caller) -> Option<String> {
    if row.offer.terms != TERMS {
        return Some("いまの kureha とは違う条件で許可されたものです".to_string());
    }
    if !row.told {
        return Some("まだ DM でお知らせできていません".to_string());
    }
    let settings = service.desk(Timestamp::now());
    let who = match job::ready_desk(conn, &settings, caller) {
        Ok(who) => who,
        Err(held) => {
            let why = no_desk(&settings, held);
            return Some(format!("許可した調べもの係と比べられません。{why}"));
        }
    };
    let bounds = &row.offer.bounds;
    let other = [
        (
            who.desk != bounds.desk,
            "いまの調べもの係は、許可したものと別です",
        ),
        (
            who.folder != bounds.folder,
            "調べもの係のフォルダが、許可したときと違います",
        ),
        (
            who.most.currency != bounds.currency,
            "通貨が、許可したときと違います",
        ),
    ];
    let first = other.into_iter().find(|(is, _)| *is);
    first.map(|(_, why)| why.to_string())
}

/// How the newest row that ended did, in a sentence.
fn last_ended(conn: &Connection) -> Result<String, Error> {
    let mut stmt = conn.prepare(
        "SELECT id, given_at IS NOT NULL, ended_why FROM talk_permission
         WHERE account = ?1 AND kind = ?2 AND ended_at IS NOT NULL ORDER BY id DESC LIMIT 1",
    )?;
    let mut rows = stmt.query(params![ACCOUNT, KIND])?;
    let Some(r) = rows.next()? else {
        return Ok("まだ一度も許可していません。".to_string());
    };
    let what = if r.get(1)? { "許可" } else { "申し出" };
    let why = match r.get::<_, String>(2)?.as_str() {
        "day" => "期限が過ぎて終わりました",
        "word" => "DM の言葉で終わりました",
        "command" => "`kureha talk end` で終わりました",
        "newer" => "新しいものに替わって終わりました",
        "put_back" => "古い記録が戻されたため終わりました",
        _ => "終わりました",
    };
    Ok(format!("最後の{what} #{} は、{why}。", r.get::<_, i64>(0)?))
}
