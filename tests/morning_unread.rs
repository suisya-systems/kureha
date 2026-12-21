//! kureha#150: the morning list says which mails kureha could not read and so did not judge
//! (the rows marked `needs_reply_judged` with `outcome=undecodable`, kureha#144): a heading with
//! their number, and up to five lines in the form of a needs-reply line (subject, sender, day),
//! then "and N more". A thread counts while its newest message is not the person's, has a kept
//! body, is at most seven days old and was judged undecodable. The line shows nothing of the body.
//!
//! The bot runs on a runtime with tokio's paused time; the person's zone is UTC+9 and the list
//! goes out at 09:00 on 2026-12-19.

use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::Error;
use kureha::bot::awaited;
use kureha::bot::needs_reply::{self, Unread};
use kureha::bot::text::Text;
use kureha::bot::{Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Outgoing, Source};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const ME: &str = "me@example.com";
const BODY: &str = "SECRET-BODY-TEXT";

fn heading(n: usize) -> String {
    format!(
        "読めずに判断できなかったメール {n}件（本文を読み取れなかったため、返信が必要か確認していません）"
    )
}

struct StandIn {
    sent: Mutex<Vec<(u64, Outgoing)>>,
}

impl StandIn {
    fn dms(&self) -> Vec<String> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(c, _)| *c == DM)
            .map(|(_, m)| m.text.clone())
            .collect()
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push((channel, msg));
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

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// A model that answers one fixed text.
struct Says(&'static str);
impl Model for Says {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok(self.0.to_string())
    }
}

struct TestClock {
    base: Timestamp,
    start: tokio::time::Instant,
}

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        let elapsed = SignedDuration::try_from(self.start.elapsed()).unwrap();
        self.base.checked_add(elapsed).unwrap()
    }
}

/// makiba's screen: `Entries(n)` answer entries, or unreadable.
enum Screen {
    Entries(i64),
    Down,
}

impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        let Screen::Entries(n) = self else {
            return Err(Error::Command("makiba is down".into()));
        };
        let entries: Vec<String> = (1..=*n)
            .map(|id| {
                format!(
                    r#"{{"id": {id}, "version": "v{id}", "task_id": "r1", "project": "p", "age_s": 60, "recommended_answer": "yes"}}"#
                )
            })
            .collect();
        Ok(format!(
            r#"{{"interface": 3, "model": {{"answers": {{"entries": [{}]}}}}}}"#,
            entries.join(",")
        ))
    }
}

/// A message in a Maildir fixture: id, sender, subject, date (RFC 2822), the id of the message it
/// answers, and whether its body can be decoded.
struct Mail {
    id: String,
    from: &'static str,
    subject: String,
    date: &'static str,
    answers: Option<String>,
    readable: bool,
}

fn mail(id: &str, subject: &str, date: &'static str, readable: bool) -> Mail {
    Mail {
        id: id.to_string(),
        from: "Bob <bob@example.com>",
        subject: subject.to_string(),
        date,
        answers: None,
        readable,
    }
}

fn maildir(name: &str, mails: &[Mail]) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("morning-unread-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("cur")).unwrap();
    std::fs::create_dir_all(dir.join("new")).unwrap();
    for m in mails {
        let refs = m
            .answers
            .as_ref()
            .map(|r| format!("References: <{r}>\r\nIn-Reply-To: <{r}>\r\n"))
            .unwrap_or_default();
        let charset = if m.readable {
            "utf-8"
        } else {
            "x-unknown-charset"
        };
        let text = format!(
            "From: {}\r\nTo: {ME}\r\nSubject: {}\r\nDate: {}\r\nMessage-ID: <{}>\r\n{refs}\
             MIME-Version: 1.0\r\nContent-Type: text/plain; charset={charset}\r\n\r\n{BODY}\r\n",
            m.from, m.subject, m.date, m.id
        );
        std::fs::write(dir.join("cur").join(format!("{}:2,S", m.id)), text).unwrap();
    }
    dir
}

fn db_path(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("morning-unread-db-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.join("kureha.db")
}

/// Runs the bot's mail loop, then its morning loop, over `mails` and `screen`, to a little after
/// the list time (09:00, 2026-12-19), and returns the texts sent to the person. The model says
/// `answer` to whatever it is asked.
fn run(name: &str, mails: &[Mail], answer: &'static str, screen: Screen) -> Vec<String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let dir = maildir(name, mails);
    let path = db_path(name);
    let texts = rt.block_on(async move {
        let events = Arc::new(EventLog::open(&path).unwrap());
        let discord = Arc::new(StandIn {
            sent: Mutex::new(Vec::new()),
        });
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        };
        let bot = Bot::with_events(
            config,
            discord.clone(),
            Says(answer),
            Arc::new(Quiet),
            events,
        );
        // 08:00 on 2026-12-19 in the person's zone.
        bot.set_clock(Arc::new(TestClock {
            base: "2026-12-18T23:00:00Z".parse().unwrap(),
            start: tokio::time::Instant::now(),
        }));
        bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
        bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
        bot.set_awaited(awaited::Settings {
            mail_dir: Some(dir),
            self_addrs: vec![ME.to_string()],
            days: 3,
        });
        // A pass judges five threads at most, so the loop goes round often.
        bot.set_mail_interval(Duration::from_secs(60));
        bot.set_handover_model(Some("m1".to_string()));
        // The entries are announced before the mail loop starts, so the two never write at once.
        let source = Arc::new(screen);
        if let Screen::Entries(n) = *source
            && n > 0
        {
            let mut conn = store::open(&path).unwrap();
            assert_eq!(
                bot.announce_pending(&source, &mut conn).await.unwrap(),
                n as usize
            );
        }
        let mailer = bot.clone();
        tokio::spawn(async move { mailer.mail_loop().await });
        // The mail loop judges the mail before the list time.
        tokio::time::sleep(Duration::from_secs(600)).await;
        let looper = bot.clone();
        let reader = source.clone();
        tokio::spawn(async move { looper.morning_loop(reader).await });
        tokio::time::sleep(Duration::from_secs(4000)).await;
        discord.dms()
    });
    rt.shutdown_background();
    texts
}

fn list_with<'a>(texts: &'a [String], what: &str) -> &'a String {
    let found: Vec<_> = texts.iter().filter(|t| t.contains(what)).collect();
    assert_eq!(found.len(), 1, "{texts:?}");
    found[0]
}

#[test]
fn each_unreadable_mail_is_named_newest_first_after_the_pending_entries() {
    let mails = [
        mail(
            "u1@example.com",
            "Re: Invoice 7",
            "Thu, 17 Dec 2026 10:00:00 +0900",
            false,
        ),
        mail(
            "u2@example.com",
            "Photos",
            "Fri, 18 Dec 2026 10:00:00 +0900",
            false,
        ),
    ];
    let texts = run(
        "named",
        &mails,
        r#"{"needs_reply": true}"#,
        Screen::Entries(1),
    );
    let list = list_with(&texts, "読めずに");
    let lines: Vec<&str> = list.lines().collect();
    let at = lines
        .iter()
        .position(|l| *l == heading(2))
        .unwrap_or_else(|| panic!("no heading in {list}"));
    assert_eq!(
        lines[at + 1],
        "・Photos (bob@example.com) — 12月18日に受信",
        "{list}"
    );
    assert_eq!(
        lines[at + 2],
        "・Invoice 7 (bob@example.com) — 12月17日に受信",
        "{list}"
    );
    assert!(list.find("#1 ").expect("the pending entry") < list.find("読めずに").unwrap());
    assert!(list.ends_with(&Text::PendingFooter.render()), "{list}");
    assert!(!list.contains(BODY), "{list}");
}

#[test]
fn an_unread_only_list_goes_out_when_makiba_is_empty_or_down() {
    let mails = [mail(
        "u1@example.com",
        "Photos",
        "Fri, 18 Dec 2026 10:00:00 +0900",
        false,
    )];
    for (name, screen) in [
        ("alone-empty", Screen::Entries(0)),
        ("alone-down", Screen::Down),
    ] {
        let texts = run(name, &mails, r#"{"needs_reply": true}"#, screen);
        let list = list_with(&texts, "読めずに");
        assert_eq!(
            *list,
            format!(
                "{}\n・Photos (bob@example.com) — 12月18日に受信",
                heading(1)
            ),
            "{name}"
        );
    }
}

#[test]
fn seven_unreadable_mails_are_five_lines_and_a_more_line() {
    let days = [
        "Sat, 12 Dec 2026 10:00:00 +0900",
        "Sun, 13 Dec 2026 10:00:00 +0900",
        "Mon, 14 Dec 2026 10:00:00 +0900",
        "Tue, 15 Dec 2026 10:00:00 +0900",
        "Wed, 16 Dec 2026 10:00:00 +0900",
        "Thu, 17 Dec 2026 10:00:00 +0900",
        "Fri, 18 Dec 2026 10:00:00 +0900",
    ];
    let mails: Vec<Mail> = days
        .iter()
        .enumerate()
        .map(|(n, d)| {
            mail(
                &format!("m{n}@example.com"),
                &format!("Subject {n}"),
                d,
                false,
            )
        })
        .collect();
    let texts = run(
        "seven",
        &mails,
        r#"{"needs_reply": true}"#,
        Screen::Entries(0),
    );
    let list = list_with(&texts, "読めずに");
    let lines: Vec<&str> = list.lines().collect();
    assert_eq!(lines[0], heading(7), "{list}");
    assert_eq!(lines.len(), 7, "{list}");
    assert!(lines[1].starts_with("・Subject 6 "), "{list}");
    assert!(lines[5].starts_with("・Subject 2 "), "{list}");
    assert_eq!(lines[6], "…ほか2件", "{list}");
}

#[test]
fn no_unreadable_mail_means_no_section() {
    // A readable mail the model judges as needing no reply: nothing could not be read.
    let mails = [mail(
        "r1@example.com",
        "Lunch",
        "Fri, 18 Dec 2026 10:00:00 +0900",
        true,
    )];
    let texts = run(
        "none",
        &mails,
        r#"{"needs_reply": false}"#,
        Screen::Entries(1),
    );
    assert!(!texts.is_empty(), "the pending list still goes out");
    assert!(texts.iter().all(|t| !t.contains("読めずに")), "{texts:?}");
}

#[test]
fn a_crowded_list_with_three_mail_sections_stays_within_the_limit() {
    // Sixty pending entries; a matter (a readable mail judged as needing a reply); an awaited
    // thread; and seven mails that could not be read, with long subjects.
    let long = "S".repeat(300);
    let mut mails = vec![
        mail(
            "r1@example.com",
            &long,
            "Fri, 18 Dec 2026 09:00:00 +0900",
            true,
        ),
        Mail {
            from: ME,
            ..mail(
                "w1@example.com",
                "Waiting",
                "Sun, 13 Dec 2026 09:00:00 +0900",
                true,
            )
        },
    ];
    for n in 0..7 {
        mails.push(mail(
            &format!("{n}-{}@example.com", "k".repeat(150)),
            &format!("{long}{n}"),
            "Fri, 18 Dec 2026 10:00:00 +0900",
            false,
        ));
    }
    let texts = run(
        "crowded",
        &mails,
        r#"{"needs_reply": true}"#,
        Screen::Entries(60),
    );
    let list = list_with(&texts, "読めずに");
    assert!(list.chars().count() <= 2000, "{}", list.chars().count());
    for first in [
        "返信が必要なメール",
        "読めずに判断できなかったメール",
        "返信待ち",
    ] {
        assert!(list.contains(first), "{first} is missing: {list}");
    }
    assert!(list.ends_with(&Text::PendingFooter.render()), "{list}");
}

// The count is from the record: `undecodable_rows` over rows and events written by hand.

fn record(name: &str) -> EventLog {
    EventLog::open(&db_path(&format!("rec-{name}"))).unwrap()
}

fn now() -> Timestamp {
    "2026-12-19T00:00:00Z".parse().unwrap()
}

/// A row of `thread` from `from` on `date`, with a subject; returns its id.
fn put(c: &Connection, thread: &str, from: &str, date: &str, subject: &str, n: u32) -> i64 {
    let detail = serde_json::json!({
        "thread": thread, "from": from, "date": date, "subject": subject
    });
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, ?2, 'x', ?3, ?4)",
        params![format!("ref{n}"), format!("v{n}"), detail.to_string(), date],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn mark(c: &Connection, row: i64, outcome: &str) {
    store::append(
        c,
        now(),
        needs_reply::JUDGED,
        &format!("mail-row@{row}"),
        &format!("thread=t outcome={outcome} handed="),
    )
    .unwrap();
}

fn rows(log: &EventLog) -> Vec<Unread> {
    log.with_conn(|c| needs_reply::undecodable_rows(c, 1, &[ME.to_string()], now()))
        .unwrap()
}

#[test]
fn a_thread_counts_only_while_its_newest_message_is_unread_and_not_the_persons() {
    let log = record("rules");
    let bob = "bob@example.com";
    log.with_conn(|c| {
        // Counted.
        let a = put(c, "a", bob, "2026-12-18T09:00:00Z", "Re: Counted", 1);
        mark(c, a, "undecodable");
        // Answered by the person later.
        let b = put(c, "b", bob, "2026-12-17T09:00:00Z", "Answered", 2);
        mark(c, b, "undecodable");
        put(c, "b", ME, "2026-12-18T09:00:00Z", "Re: Answered", 3);
        // Superseded by a newer message.
        let d = put(c, "d", bob, "2026-12-16T09:00:00Z", "Superseded", 4);
        mark(c, d, "undecodable");
        put(c, "d", bob, "2026-12-18T09:00:00Z", "Superseded", 5);
        // Older than seven days.
        let e = put(c, "e", bob, "2026-12-10T09:00:00Z", "Old", 6);
        mark(c, e, "undecodable");
        // Judged, but not as unreadable mail.
        let f = put(c, "f", bob, "2026-12-18T09:00:00Z", "Unreadable answer", 7);
        mark(c, f, "unreadable");
        // Its body expired (forgotten).
        let g = put(c, "g", bob, "2026-12-18T09:00:00Z", "Forgotten", 8);
        mark(c, g, "undecodable");
        c.execute(
            "UPDATE source_observation SET body_expired_at = '2026-12-18T10:00:00Z' WHERE id = ?1",
            [g],
        )
        .unwrap();
        // Not judged at all.
        put(c, "h", bob, "2026-12-18T09:00:00Z", "Not judged", 9);
    });
    let list = rows(&log);
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].thread, "a");
    assert_eq!(list[0].subject.as_deref(), Some("Counted"));
    assert_eq!(list[0].from, bob);
    // With no address of the person's own, nothing is listed.
    let none = log
        .with_conn(|c| needs_reply::undecodable_rows(c, 1, &[], now()))
        .unwrap();
    assert!(none.is_empty());
}
