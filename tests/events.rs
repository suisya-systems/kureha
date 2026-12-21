//! kureha#32: what kureha does is written to the `event` table of its own DB, append-only.

use jiff::Timestamp;
use kureha::Error;
use kureha::bot::{Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Incoming, Outgoing, Source};
use kureha::store::{self, EventLog};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;

struct StandIn {
    fail_send: AtomicBool,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
        if self.fail_send.load(Ordering::SeqCst) {
            Err("discord is down".into())
        } else {
            Ok(())
        }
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
        Err(ModelError::Failed("not used".into()))
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Pending(Mutex<String>);
impl Source for Pending {
    fn read(&self) -> Result<String, Error> {
        Ok(self.0.lock().unwrap().clone())
    }
}

fn screen() -> String {
    r#"{"interface": 3, "model": {"answers": {"entries": [
        {"id": 7, "version": "v7", "task_id": "r1-11", "project": "a", "age_s": 60, "recommended_answer": "yes"}
    ]}}}"#
        .to_string()
}

fn fresh_db(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.db"));
    let _ = std::fs::remove_file(&path);
    path
}

fn setup(name: &str, fail_send: bool) -> (Bot<StandIn, NoModel>, rusqlite::Connection, PathBuf) {
    let path = fresh_db(name);
    let conn = store::open(&path).unwrap();
    let events = Arc::new(EventLog::open(&path).unwrap());
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let discord = Arc::new(StandIn {
        fail_send: AtomicBool::new(fail_send),
    });
    let bot = Bot::with_events(config, discord, NoModel, Arc::new(Quiet), events);
    (bot, conn, path)
}

/// The events so far, leaving out the model calls (kureha#40): these tests are about the
/// notice's own events.
fn own_events(conn: &rusqlite::Connection) -> Vec<store::Event> {
    store::events(conn, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind != "model_call")
        .collect()
}

/// The kinds of the events so far, waiting up to 10 s for `want` of them.
async fn kinds(conn: &rusqlite::Connection, want: usize) -> Vec<String> {
    for _ in 0..200 {
        if own_events(conn).len() >= want {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    own_events(conn).into_iter().map(|e| e.kind).collect()
}

#[tokio::test]
async fn one_new_entry_leaves_recorded_queued_sent_in_order() {
    let (bot, mut conn, _) = setup("events_order", false);
    let source = Arc::new(Pending(Mutex::new(screen())));
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
    assert_eq!(
        kinds(&conn, 3).await,
        vec!["observation_recorded", "notice_queued", "notice_sent"]
    );

    let events = own_events(&conn);
    assert_eq!(events[0].reference, "answer:7");
    // The queued and sent events name the same notice.
    assert_eq!(events[1].reference, events[2].reference);
    assert!(
        events
            .windows(2)
            .all(|w| w[0].id < w[1].id && w[0].at <= w[1].at)
    );

    // Seen again: nothing new is recorded, so no event is written.
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 0);
    assert_eq!(own_events(&conn).len(), 3);
}

#[tokio::test]
async fn a_failed_send_and_a_stop_leave_events() {
    let (bot, mut conn, _) = setup("events_failed_stop", true);
    let source = Arc::new(Pending(Mutex::new(screen())));
    bot.announce_pending(&source, &mut conn).await.unwrap();
    assert_eq!(
        kinds(&conn, 3).await,
        vec!["observation_recorded", "notice_queued", "send_failed"]
    );
    let failed = &own_events(&conn)[2];
    assert!(
        failed.detail.contains("discord is down"),
        "{}",
        failed.detail
    );

    bot.handle(Incoming::Message {
        channel: 1001,
        guild: None,
        author: PERSON,
        text: "stop".into(),
    })
    .await
    .unwrap();
    let all = kinds(&conn, 4).await;
    assert_eq!(all.last().map(String::as_str), Some("stop"));
}

#[test]
fn the_first_event_after_start_is_recorded_and_since_filters_by_absolute_time() {
    let path = fresh_db("events_since");
    let conn = store::open(&path).unwrap();
    let log = EventLog::open(&path).unwrap();
    log.record("start", "bot", "");
    let all = store::events(&conn, None).unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].kind, "start");
    let after: Timestamp = "2999-01-01T00:00:00Z".parse().unwrap();
    assert!(store::events(&conn, Some(after)).unwrap().is_empty());
    let before: Timestamp = "2000-01-01T00:00:00Z".parse().unwrap();
    assert_eq!(store::events(&conn, Some(before)).unwrap().len(), 1);
}

#[test]
fn the_event_table_refuses_update_and_delete() {
    let path = fresh_db("events_append_only");
    let conn = store::open(&path).unwrap();
    EventLog::open(&path).unwrap().record("start", "bot", "");
    assert!(conn.execute("UPDATE event SET kind = 'x'", []).is_err());
    assert!(conn.execute("DELETE FROM event", []).is_err());
    assert_eq!(store::events(&conn, None).unwrap().len(), 1);
}

#[test]
fn no_code_of_the_crate_updates_or_deletes_an_event() {
    fn scan(dir: &std::path::Path, hits: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scan(&path, hits);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap().to_lowercase();
                let words: Vec<&str> = text.split_whitespace().collect();
                for w in words.windows(3) {
                    let bad = (w[0] == "update" && w[1] == "event")
                        || (w[0] == "delete"
                            && w[1] == "from"
                            && w[2].trim_matches('"') == "event")
                        || (w[0] == "replace"
                            && w[1] == "into"
                            && w[2].trim_matches('"') == "event")
                        || (w[0] == "drop" && w[1] == "table" && w[2].trim_matches('"') == "event");
                    if bad {
                        hits.push(format!("{}: {}", path.display(), w.join(" ")));
                    }
                }
            }
        }
    }
    let mut hits = Vec::new();
    scan(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut hits,
    );
    assert!(hits.is_empty(), "{hits:?}");
}
