//! kureha#205: a forgotten mail leaves nothing of itself in the gate's offer DMs. The warning in an
//! offer quotes the mail; the `notice` row never keeps that quote, a forget empties the rows that
//! name the mail's subject, and a DM still queued at the forget never goes out as it was: an offer
//! that still stands, and today's morning list, are made again from what is left.
//!
//! The bot runs on tokio's paused clock. All mail here is made up.

use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use kureha::bot::checks::{Check, Checks, Mutator, Sample, Verdict};
use kureha::bot::gate::{self, Dispatched, Submitted, dispatch_due, shown, submit};
use kureha::bot::page::{self, Tokens};
use kureha::bot::sender::DryRunSender;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError, Outgoing,
    Source, forget,
};
use kureha::store::{self, EventLog};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, params};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ANN: &str = "ann@example.com";
const KIND: &str = "Mail/Reply/1/OriginalParty/no-attachment/no-link";
const PERSON: u64 = 7;
/// In the text of the mail that is forgotten, and in what the check says of a draft made from it.
const SECRET: &str = "すみれの間";
/// The subject of the mail that is forgotten.
const SUBJECT: &str = "春の旅行";
const WARNING: &str = "この返信には検査の警告があります。";

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("forget-offer-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn conn(path: &Path) -> Connection {
    let c = Connection::open(path).unwrap();
    c.busy_timeout(Duration::from_secs(10)).unwrap();
    c
}

fn at(minutes: i64) -> Timestamp {
    "2026-12-20T10:00:00Z".parse::<Timestamp>().unwrap() + SignedDuration::from_mins(minutes)
}

fn numbers(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|n| !n.is_empty())
        .collect()
}

/// Refuses a body with a number its source does not hold, and quotes the source.
struct QuotingCheck;

impl Check for QuotingCheck {
    fn name(&self) -> &'static str {
        "数字"
    }
    fn kind(&self) -> &str {
        KIND
    }
    fn catches(&self) -> &'static [Mutator] {
        &[Mutator::ChangeNumber]
    }
    fn judge(&self, d: &Sample) -> Verdict {
        let source = numbers(&d.source);
        match numbers(&d.body).iter().find(|n| !source.contains(n)) {
            Some(n) => Verdict::Refuse(format!("{n} は次の文にありません: {}", d.source.trim())),
            None => Verdict::Pass,
        }
    }
}

// ---- the record ----

/// Mail `n`, in a thread of its own, with its open matter. Returns (row id, matter id).
fn mail(c: &Connection, n: u32, subject: &str, text: &str) -> (i64, i64) {
    let detail = serde_json::json!({
        "thread": format!("t{n}"), "from": ANN, "subject": subject, "date": "2026-12-20T09:00:00Z",
    });
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', ?2, ?3, '2026-12-20T09:00:00Z')",
        params![
            format!("<m{n}@example.com>"),
            format!("Content-Type: text/plain; charset=utf-8\n\n{text}\n"),
            detail.to_string()
        ],
    )
    .unwrap();
    let row = c.last_insert_rowid();
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', ?1, ?2, 'open', 'ai', '2026-12-20T09:00:00Z')",
        params![subject, row],
    )
    .unwrap();
    (row, c.last_insert_rowid())
}

/// A draft `body` for `matter` written from the mails `from`, approved by the person as it is,
/// the way `approval.rs` binds it. Returns the approval's id.
fn approved(c: &Connection, matter: i64, from: &[i64], body: &str) -> i64 {
    let to = serde_json::json!([ANN]).to_string();
    let when = "2026-12-20T09:40:00Z";
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, ?3, 'v1', '2026-12-20T09:30:00Z')",
        params![matter, body, to],
    )
    .unwrap();
    let draft = c.last_insert_rowid();
    for row in from {
        c.execute(
            "INSERT INTO draft_source (account, draft_id, source_observation_id)
             VALUES (1, ?1, ?2)",
            params![draft, row],
        )
        .unwrap();
    }
    c.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
         VALUES (1, ?1, ?2, ?3, 'v1', 'screen', ?4)",
        params![draft, body, to, when],
    )
    .unwrap();
    let approval = c.last_insert_rowid();
    c.execute(
        "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, source_version, at)
         VALUES (1, ?1, 'bound', ?2, ?3, 'v1', ?4)",
        params![draft, body, to, when],
    )
    .unwrap();
    store::append(
        c,
        when.parse().unwrap(),
        "approval_bound",
        &approval.to_string(),
        &serde_json::json!({ "shown": c.last_insert_rowid() }).to_string(),
    )
    .unwrap();
    approval
}

/// A real past draft, so that the check is in use.
fn past(c: &Connection) {
    let (row, matter) = mail(c, 100, "予定", "3 名でいかがですか。");
    let approval = approved(c, matter, &[row], "3 名で伺います。");
    let Submitted::Queued { number, .. } = submit(c, approval, at(0)).unwrap() else {
        panic!("not queued");
    };
    shown(c, number, at(0)).unwrap();
    assert_eq!(
        dispatch_due(c, &DryRunSender, at(5)).unwrap(),
        vec![Dispatched::Delivered(number)]
    );
}

/// The mail to forget (1) with a refused draft, and mail 2 with a refused draft written from both.
fn two_refused(c: &Connection) {
    past(c);
    let (one, matter) = mail(c, 1, SUBJECT, &format!("{SECRET}に 3 時はどうですか。"));
    approved(c, matter, &[one], "4 時に伺います。");
    let (two, matter) = mail(c, 2, "会議", "3 時からです。");
    approved(c, matter, &[one, two], "5 時に伺います。");
}

fn forget_one(c: &mut Connection) {
    forget::forget(c, 1, "mail", "<m1@example.com>", Timestamp::now()).unwrap();
}

/// Every table that has a text value containing `text`.
fn holding(c: &Connection, text: &str) -> Vec<String> {
    let tables: Vec<String> = c
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(tables.iter().any(|t| t == "notice"));
    tables
        .into_iter()
        .filter(|table| {
            let mut stmt = c.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
            let columns = stmt.column_count();
            let mut rows = stmt.query([]).unwrap();
            let mut found = false;
            while let Some(row) = rows.next().unwrap() {
                found |= (0..columns).any(|i| match row.get_ref(i).unwrap() {
                    ValueRef::Text(t) | ValueRef::Blob(t) => {
                        String::from_utf8_lossy(t).contains(text)
                    }
                    _ => false,
                });
            }
            found
        })
        .collect()
}

fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

// ---- the running bot ----

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<String>>,
    /// Discord refuses every DM while set.
    down: AtomicBool,
    /// The texts it refused.
    refused: Mutex<Vec<String>>,
}

impl StandIn {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.sent.lock().unwrap())
    }
    fn refused_with(&self, text: &str) -> bool {
        self.refused
            .lock()
            .unwrap()
            .iter()
            .any(|t| t.contains(text))
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        if self.down.load(Ordering::SeqCst) {
            self.refused.lock().unwrap().push(msg.text);
            return Err("discord is down".into());
        }
        self.sent.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
}

struct NoModel;
impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Err(ModelError::Failed("no model here".into()))
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

fn make_bot(path: &Path, down: bool) -> (Bot<StandIn, NoModel>, Arc<StandIn>) {
    let discord = Arc::new(StandIn::default());
    discord.down.store(down, Ordering::SeqCst);
    let bot = Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        NoModel,
        Arc::new(Quiet),
        Arc::new(EventLog::open(path).unwrap()),
    );
    bot.set_checks(Checks::new(vec![Arc::new(QuotingCheck)]));
    (bot, discord)
}

/// Long enough on the paused clock for the outbox's longest wait before a retry.
async fn a_while() {
    tokio::time::sleep(Duration::from_secs(3600)).await;
}

#[tokio::test(start_paused = true)]
async fn a_forgotten_mail_leaves_nothing_of_the_warning_that_quoted_it() {
    let path = db("sent");
    let mut c = conn(&path);
    two_refused(&c);
    let (bot, discord) = make_bot(&path, false);
    gate::pass(&bot, true).await;
    a_while().await;
    // Both warnings reached the person, with the quote.
    let dms = discord.take();
    assert_eq!(dms.len(), 2, "{dms:?}");
    assert!(
        dms.iter()
            .all(|t| t.starts_with(WARNING) && t.contains(SECRET)),
        "{dms:?}"
    );
    assert_eq!(
        count(&c, "SELECT count(*) FROM notice WHERE state = 'sent'"),
        2
    );

    // The hard refusal of a higher step quotes it too.
    c.execute(
        "INSERT INTO kind_stage (account, kind, stage, since) VALUES (1, ?1, 'delayed', ?2)",
        params![KIND, at(0).to_string()],
    )
    .unwrap();
    let one = count(
        &c,
        "SELECT id FROM source_observation WHERE source_ref = '<m1@example.com>'",
    );
    let (three, matter) = mail(&c, 3, "見積", "3 時からです。");
    approved(&c, matter, &[one, three], "6 時に伺います。");
    gate::pass(&bot, false).await;
    a_while().await;
    let dms = discord.take();
    assert_eq!(dms.len(), 1, "{dms:?}");
    assert!(
        dms[0].starts_with("この返信は送信にできません") && dms[0].contains(SECRET),
        "{dms:?}"
    );

    forget_one(&mut c);
    assert_eq!(holding(&c, SECRET), Vec::<String>::new());
    assert_eq!(holding(&c, SUBJECT), Vec::<String>::new());
    // What was told of the other mails stays, with the check's name.
    assert_eq!(
        count(
            &c,
            "SELECT count(*) FROM notice WHERE body LIKE '%検査「数字」%'
               AND (body LIKE '%会議%' OR body LIKE '%見積%')"
        ),
        2
    );
}

#[tokio::test(start_paused = true)]
async fn an_offer_still_queued_does_not_go_out_with_a_forgotten_mails_text() {
    let path = db("queued");
    let mut c = conn(&path);
    two_refused(&c);
    let (bot, discord) = make_bot(&path, true);
    let running = tokio::spawn(gate::run(bot.clone()));
    a_while().await;
    assert!(discord.refused_with(SECRET));
    assert_eq!(
        count(&c, "SELECT count(*) FROM notice WHERE state = 'queued'"),
        2
    );

    forget_one(&mut c);
    assert_eq!(holding(&c, SECRET), Vec::<String>::new());
    assert_eq!(holding(&c, SUBJECT), Vec::<String>::new());

    discord.down.store(false, Ordering::SeqCst);
    a_while().await;
    a_while().await;
    running.abort();
    // The approval of the other mail still holds: it is offered again, once, without the quote.
    let dms = discord.take();
    assert_eq!(dms.len(), 1, "{dms:?}");
    assert!(
        dms[0].starts_with(WARNING) && dms[0].contains("会議"),
        "{dms:?}"
    );
    assert!(
        !dms[0].contains(SECRET) && !dms[0].contains(SUBJECT),
        "{dms:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_refusal_told_of_a_forgotten_mail_is_emptied_or_not_sent() {
    for down in [false, true] {
        let path = db(&format!("refusal-{down}"));
        let mut c = conn(&path);
        // A mail whose body expired: its draft is refused with no model call.
        let (row, _) = mail(&c, 1, SUBJECT, "3 時はどうですか。");
        c.execute(
            "UPDATE source_observation SET body = '', body_expired_at = '2026-12-20T12:00:00Z'
             WHERE id = ?1",
            [row],
        )
        .unwrap();
        let (bot, discord) = make_bot(&path, down);
        assert_eq!(bot.draft_matters().await.unwrap().told, 1);
        a_while().await;
        assert_eq!(discord.take().len(), usize::from(!down));
        assert_eq!(discord.refused_with(SUBJECT), down);
        assert!(holding(&c, SUBJECT).contains(&"notice".to_string()));

        forget_one(&mut c);
        assert_eq!(holding(&c, SUBJECT), Vec::<String>::new());
        discord.down.store(false, Ordering::SeqCst);
        a_while().await;
        assert_eq!(discord.take(), Vec::<String>::new());

        // The page of what was told today has no blank line for it.
        let tokens = Tokens::new();
        let r = page::respond(
            &path,
            &tokens,
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            &format!("GET /?t={} HTTP/1.1\r\n\r\n", tokens.issue()),
            Timestamp::now(),
            &TimeZone::UTC,
        );
        assert_eq!(r.status, 200);
        assert!(!r.body.contains("pre-wrap\"></li>"), "{}", r.body);
    }
}

struct Ticking {
    base: Timestamp,
    start: tokio::time::Instant,
}

impl Clock for Ticking {
    fn now(&self) -> Timestamp {
        self.base + SignedDuration::try_from(self.start.elapsed()).unwrap()
    }
}

struct Nothing;
impl Source for Nothing {
    fn read(&self) -> Result<String, kureha::Error> {
        Ok(r#"{"interface": 3, "model": {"answers": {"entries": []}}}"#.into())
    }
}

#[tokio::test(start_paused = true)]
async fn a_morning_list_still_queued_is_made_again_without_the_forgotten_mail() {
    let path = db("morning");
    let mut c = conn(&path);
    mail(&c, 1, SUBJECT, "3 時はどうですか。");
    mail(&c, 2, "会議", "4 時はどうですか。");
    let (bot, discord) = make_bot(&path, true);
    bot.set_clock(Arc::new(Ticking {
        base: "2026-12-20T09:01:00Z".parse().unwrap(),
        start: tokio::time::Instant::now(),
    }));
    bot.set_time_zone(TimeZone::UTC);
    bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    let looper = bot.clone();
    let running = tokio::spawn(async move { looper.morning_loop(Arc::new(Nothing)).await });
    a_while().await;
    assert!(discord.refused_with(SUBJECT));

    forget_one(&mut c);
    assert_eq!(holding(&c, SUBJECT), Vec::<String>::new());
    discord.down.store(false, Ordering::SeqCst);
    a_while().await;
    a_while().await;
    running.abort();
    let dms = discord.take();
    assert_eq!(dms.len(), 1, "{dms:?}");
    assert!(
        dms[0].contains("会議") && !dms[0].contains(SUBJECT),
        "{dms:?}"
    );
}
