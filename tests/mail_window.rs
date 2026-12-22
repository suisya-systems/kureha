//! kureha#232: mail whose `Date` is older than the window (30 days unless set otherwise) is not
//! stored when it is first read, and a thread whose newest message is older is not listed as
//! awaited. A row already in the record stays.

use jiff::Timestamp;
use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use kureha::Error;
use kureha::bot::awaited::{self, Settings};
use kureha::bot::{Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Outgoing, Source, mail};
use kureha::store::{self, EventLog};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ME: &str = "me@example.com";

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

/// A fresh Maildir folder of the test.
fn maildir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mail-window-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("cur")).unwrap();
    std::fs::create_dir_all(dir.join("new")).unwrap();
    dir
}

/// A message the person wrote, the first of its own thread; `date` is the `Date` header's value.
fn put(dir: &Path, id: &str, date: &str) {
    let text = format!(
        "From: {ME}\r\nSubject: About {id}\r\nDate: {date}\r\n\
         Message-ID: <{id}@example.com>\r\n\r\nWill you come?\r\n"
    );
    std::fs::write(dir.join("cur").join(format!("{id}:2,S")), text).unwrap();
}

#[test]
fn a_thread_older_than_the_window_is_not_listed_as_awaited() {
    let dir = maildir("listed");
    let conn = store::open(&dir.join("kureha.db")).unwrap();
    let stored = || -> Vec<String> {
        conn.prepare("SELECT source_ref FROM source_observation ORDER BY source_ref")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };

    // Within the window when it is read, past it at the second read.
    put(&dir, "aged", "Sat, 31 Oct 2026 09:00:00 +0000");
    mail::read(&conn, 1, &dir, at("2026-11-01T09:00:00Z")).unwrap();

    put(&dir, "ancient", "Thu, 1 Jan 2026 09:00:00 +0000");
    put(&dir, "recent", "Thu, 10 Dec 2026 09:00:00 +0000");
    put(&dir, "undated", "some day");
    let now = at("2026-12-20T09:00:00Z");
    mail::read(&conn, 1, &dir, now).unwrap();

    assert_eq!(stored(), ["aged", "recent", "undated"]);
    let list = awaited::awaited(&conn, 1, now, 3, &[ME.to_string()]).unwrap();
    let threads: Vec<&str> = list.iter().map(|a| a.thread.as_str()).collect();
    assert_eq!(threads, ["recent@example.com"]);
}

struct StandIn(Mutex<Vec<String>>);

impl Discord for StandIn {
    async fn send(&self, _channel: u64, msg: Outgoing) -> Result<(), String> {
        self.0.lock().unwrap().push(msg.text);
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

#[derive(Clone)]
struct NoModel;
impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Err(ModelError::Failed("not used".into()))
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Fixed(Timestamp);
impl Clock for Fixed {
    fn now(&self) -> Timestamp {
        self.0
    }
}

/// A makiba that cannot be read: the morning list then holds the mail sections alone.
struct Down;
impl Source for Down {
    fn read(&self) -> Result<String, Error> {
        Err(Error::Command("down".into()))
    }
}

#[test]
fn the_window_the_bot_is_given_holds_for_the_read_and_the_morning_list() {
    let dir = maildir("set");
    let path = dir.join("kureha.db");
    // In the record from an earlier read, 15 days old at the list.
    put(&dir, "stored", "Sat, 5 Dec 2026 09:00:00 +0000");
    {
        let conn = store::open(&path).unwrap();
        mail::read(&conn, 1, &dir, at("2026-12-06T09:00:00Z")).unwrap();
    }
    put(&dir, "unread", "Fri, 4 Dec 2026 09:00:00 +0000");
    put(&dir, "recent", "Mon, 14 Dec 2026 09:00:00 +0000");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let discord = Arc::new(StandIn(Mutex::new(Vec::new())));
    runtime.block_on(async {
        let bot = Bot::with_events(
            Config {
                person: 1,
                defer_after: Duration::from_secs(3),
                stop_limit: Duration::from_secs(5),
            },
            discord.clone(),
            NoModel,
            Arc::new(Quiet),
            Arc::new(EventLog::open(&path).unwrap()),
        );
        bot.set_clock(Arc::new(Fixed(at("2026-12-20T09:00:00Z"))));
        bot.set_time_zone(TimeZone::fixed(tz::offset(0)));
        bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
        bot.set_awaited(Settings {
            mail_dir: Some(dir.clone()),
            self_addrs: vec![ME.to_string()],
            days: 3,
        });
        bot.set_mail_window(10);
        tokio::spawn(async move { bot.morning_loop(Arc::new(Down)).await });
        // The time cap only catches a hang.
        for _ in 0..10_000 {
            if !discord.0.lock().unwrap().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("watchdog: no morning list");
    });
    runtime.shutdown_background();

    let sent = discord.0.lock().unwrap().join("\n");
    assert!(sent.contains("About recent"), "{sent}");
    assert!(!sent.contains("About stored"), "{sent}");
    assert!(!sent.contains("About unread"), "{sent}");
    let conn = store::open(&path).unwrap();
    let count: i64 = conn
        .query_row("SELECT count(*) FROM source_observation", [], |r| r.get(0))
        .unwrap();
    // `stored` stays, and `unread` never came in.
    assert_eq!(count, 2);
}
