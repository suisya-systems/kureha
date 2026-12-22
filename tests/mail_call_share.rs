//! kureha#228: judging mail and writing drafts together take at most a share of the day's model
//! calls (120 of the default 200), so the person's own message is still answered on a day with
//! much mail. The count of the share survives a restart; mail past it is neither handed over nor
//! written as failed, is judged the next day, and the morning list says how many threads wait.
//!
//! The bot runs on a runtime with tokio's paused time; its clock starts at 08:00 on 2026-12-19 in
//! the person's zone (UTC+9). The day's count of calls is of the machine's own day, so the next
//! day is made by moving the calls written down to an earlier time. All mail here is made up.

use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::Error;
use kureha::bot::awaited;
use kureha::bot::{Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Incoming, Outgoing, Source};
use kureha::store::EventLog;
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const ME: &str = "me@example.com";
/// Mail's share of the default day's cap of 200.
const SHARE: usize = 120;
/// Long enough for the mail loop to ask about every thread of these tests, were it let.
const LONG: Duration = Duration::from_secs(50 * 60);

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

/// What the model was asked: how many threads to judge, drafts to write, and anything else.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Asked {
    judged: usize,
    drafts: usize,
    other: usize,
}

/// Judges every thread as `needs_reply`, writes a draft when asked for one, and answers anything
/// else with "the answer".
#[derive(Clone)]
struct Script {
    needs_reply: bool,
    asked: Arc<Mutex<Asked>>,
}

impl Script {
    fn new(needs_reply: bool) -> Self {
        Script {
            needs_reply,
            asked: Arc::default(),
        }
    }
    fn asked(&self) -> Asked {
        *self.asked.lock().unwrap()
    }
}

impl Model for Script {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        let mut asked = self.asked.lock().unwrap();
        if prompt.starts_with("You judge whether") {
            asked.judged += 1;
            Ok(serde_json::json!({ "needs_reply": self.needs_reply }).to_string())
        } else if prompt.starts_with("You write a draft") {
            asked.drafts += 1;
            Ok(serde_json::json!({ "body": "Yes, gladly." }).to_string())
        } else {
            asked.other += 1;
            Ok("the answer".to_string())
        }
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

/// makiba's screen with nothing pending.
struct Empty;
impl Source for Empty {
    fn read(&self) -> Result<String, Error> {
        Ok(r#"{"interface": 3, "model": {"answers": {"entries": []}}}"#.to_string())
    }
}

/// A Maildir with `threads` threads of one mail each, and a database beside it.
fn setup(name: &str, threads: usize) -> (PathBuf, PathBuf) {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mail-call-share-{name}"));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("mail");
    std::fs::create_dir_all(dir.join("cur")).unwrap();
    std::fs::create_dir_all(dir.join("new")).unwrap();
    for n in 0..threads {
        let text = format!(
            "From: Bob <bob@example.com>\r\nTo: {ME}\r\nSubject: Question {n}\r\n\
             Date: Fri, 18 Dec 2026 {:02}:{:02}:00 +0900\r\nMessage-ID: <m{n}@example.com>\r\n\
             MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nWill you come?\r\n",
            n / 60,
            n % 60
        );
        std::fs::write(dir.join("cur").join(format!("m{n}@example.com:2,S")), text).unwrap();
    }
    (dir, root.join("kureha.db"))
}

/// A bot on the database at `path`, as one start of the program makes it.
fn start(path: &Path, dir: &Path, model: Script) -> (Bot<StandIn, Script>, Arc<StandIn>) {
    let discord = Arc::new(StandIn {
        sent: Mutex::new(Vec::new()),
    });
    let bot = Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        model,
        Arc::new(Quiet),
        Arc::new(EventLog::open(path).unwrap()),
    );
    bot.set_clock(Arc::new(TestClock {
        base: "2026-12-18T23:00:00Z".parse().unwrap(),
        start: tokio::time::Instant::now(),
    }));
    bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
    bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    bot.set_awaited(awaited::Settings {
        mail_dir: Some(dir.to_path_buf()),
        self_addrs: vec![ME.to_string()],
        days: 3,
    });
    bot.set_mail_interval(Duration::from_secs(60));
    bot.set_handover_model(Some("m1".to_string()));
    (bot, discord)
}

/// Runs the bot's mail loop for [`LONG`], then ends it.
async fn read_mail(bot: &Bot<StandIn, Script>) {
    let mailer = bot.clone();
    let task = tokio::spawn(async move { mailer.mail_loop().await });
    tokio::time::sleep(LONG).await;
    task.abort();
    let _ = task.await;
}

fn count(path: &Path, sql: &str) -> usize {
    let n: i64 = Connection::open(path)
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap();
    n as usize
}

/// How many failures of either mail pass were written, or told to the person.
fn failures(path: &Path) -> usize {
    count(
        path,
        "SELECT count(*) FROM event
         WHERE kind IN ('needs_reply_failed', 'draft_failed', 'draft_told')",
    )
}

#[tokio::test(start_paused = true)]
async fn a_dm_is_answered_after_the_mail_used_its_share() {
    // More threads than the whole day's cap.
    let (dir, path) = setup("dm", 210);
    let model = Script::new(false);
    let (bot, discord) = start(&path, &dir, model.clone());
    read_mail(&bot).await;

    bot.handle(Incoming::Message {
        author: PERSON,
        guild: None,
        channel: DM,
        text: "Are you there?".to_string(),
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(discord.dms(), ["the answer"]);
    assert_eq!(
        model.asked(),
        Asked {
            judged: SHARE,
            drafts: 0,
            other: 1
        }
    );
}

#[tokio::test(start_paused = true)]
async fn judging_and_drafts_share_one_count_that_survives_a_restart() {
    let (dir, path) = setup("restart", 130);
    let first = Script::new(true);
    let (bot, _) = start(&path, &dir, first.clone());
    read_mail(&bot).await;
    let asked = first.asked();
    assert!(asked.judged > 0 && asked.drafts > 0, "{asked:?}");
    assert_eq!(asked.judged + asked.drafts, SHARE, "{asked:?}");
    drop(bot);

    let second = Script::new(true);
    let (bot, _) = start(&path, &dir, second.clone());
    read_mail(&bot).await;
    assert_eq!(second.asked(), Asked::default());
    // No waiting mail or matter was written, or told, as failed.
    assert_eq!(failures(&path), 0);
}

#[tokio::test(start_paused = true)]
async fn mail_past_the_share_is_not_handed_over_and_is_judged_the_next_day() {
    let (dir, path) = setup("next-day", 130);
    let first = Script::new(false);
    let (bot, _) = start(&path, &dir, first.clone());
    read_mail(&bot).await;
    assert_eq!(first.asked().judged, SHARE);
    assert_eq!(failures(&path), 0);
    // Each thread is one mail: only those the model was asked about were handed over.
    assert_eq!(count(&path, "SELECT count(*) FROM handover"), SHARE);
    drop(bot);

    // The calls so far were made on an earlier day.
    Connection::open(&path)
        .unwrap()
        .execute("UPDATE model_start SET at = '2020-01-01T00:00:00Z'", [])
        .unwrap();
    let second = Script::new(false);
    let (bot, _) = start(&path, &dir, second.clone());
    read_mail(&bot).await;
    assert_eq!(second.asked().judged, 130 - SHARE);
    assert_eq!(
        count(
            &path,
            "SELECT count(DISTINCT \"ref\") FROM event WHERE kind = 'needs_reply_judged'"
        ),
        130
    );
}

#[tokio::test(start_paused = true)]
async fn the_morning_list_says_how_many_threads_wait_only_when_the_share_is_used_up() {
    for (name, threads, waiting) in [("list", 130, Some(10)), ("list-none", 20, None)] {
        let (dir, path) = setup(name, threads);
        let (bot, discord) = start(&path, &dir, Script::new(false));
        read_mail(&bot).await;
        let lister = bot.clone();
        let task = tokio::spawn(async move { lister.morning_loop(Arc::new(Empty)).await });
        // Past the list time (09:00).
        tokio::time::sleep(Duration::from_secs(20 * 60)).await;
        task.abort();
        let dms = discord.dms();
        match waiting {
            Some(n) => {
                assert_eq!(dms.len(), 1, "{dms:?}");
                assert!(
                    dms[0].starts_with(&format!("まだ判断できていないメールのスレッド {n}件")),
                    "{dms:?}"
                );
            }
            // Every thread was judged and nothing is pending: nothing to list.
            None => assert!(dms.is_empty(), "{dms:?}"),
        }
    }
}
