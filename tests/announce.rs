//! kureha#13: the bot DMs the person the ordered pending list when makiba has a new pending
//! entry. A stand-in Discord and a stand-in pending source; no network.

use kureha::bot::{Bot, Config, Discord, InteractionRef, Log, Outgoing, Source};
use kureha::bot::{Children, Model, ModelError};
use kureha::{Error, store};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

const PERSON: u64 = 1;
const OTHER: u64 = 2;
/// The DM channel of a user in the stand-in: 1000 + the user id.
fn dm_of(user: u64) -> u64 {
    1000 + user
}

struct StandIn(mpsc::UnboundedSender<(u64, Outgoing)>);

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        let _ = self.0.send((channel, msg));
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(dm_of(user))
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

/// A source whose output the test changes.
struct Pending(Mutex<String>);
impl Source for Pending {
    fn read(&self) -> Result<String, Error> {
        Ok(self.0.lock().unwrap().clone())
    }
}

fn screen(entries: &[(i64, &str)]) -> String {
    let list: Vec<String> = entries
        .iter()
        .map(|(id, task)| {
            format!(
                r#"{{"id": {id}, "task_id": "{task}", "project": "a", "age_s": 60, "recommended_answer": "yes"}}"#
            )
        })
        .collect();
    format!(
        r#"{{"interface": 2, "answers": {{"entries": [{}]}},
            "ready": {{"not_ready": [
              {{"ref": "a#30", "kind": "held", "reason": "held by a#11 still open"}}
            ]}}}}"#,
        list.join(",")
    )
}

fn setup() -> (
    Bot<StandIn, NoModel>,
    mpsc::UnboundedReceiver<(u64, Outgoing)>,
    rusqlite::Connection,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::new(config, Arc::new(StandIn(tx)), NoModel, Arc::new(Quiet));
    (
        bot,
        rx,
        store::open(std::path::Path::new(":memory:")).unwrap(),
    )
}

async fn next(rx: &mut mpsc::UnboundedReceiver<(u64, Outgoing)>) -> (u64, Outgoing) {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("watchdog: no send within 10 s")
        .unwrap()
}

async fn quiet(rx: &mut mpsc::UnboundedReceiver<(u64, Outgoing)>) {
    tokio::time::sleep(Duration::from_millis(300)).await;
    if let Ok(sent) = rx.try_recv() {
        panic!("unexpected send: {sent:?}");
    }
}

#[tokio::test]
async fn a_new_entry_sends_one_dm_with_the_ordered_list_and_its_unblocks() {
    let (bot, mut rx, mut conn) = setup();
    let source = Arc::new(Pending(Mutex::new(screen(&[(1, "r1-11"), (2, "r1-12")]))));
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 2);
    let (channel, msg) = next(&mut rx).await;
    assert_eq!(channel, dm_of(PERSON));
    assert_ne!(channel, dm_of(OTHER));
    assert!(msg.buttons.is_empty(), "no approve, decline or stop button");
    assert!(msg.text.chars().count() <= 2000);
    assert!(msg.text.contains("makiba answer"), "{}", msg.text);
    // Ranked: r1-11 unblocks a#30 and sorts before r1-12.
    let first = msg.text.find("r1-11").expect("r1-11 listed");
    let second = msg.text.find("r1-12").expect("r1-12 listed");
    assert!(first < second, "{}", msg.text);
    assert!(msg.text.contains("affects: 1"), "{}", msg.text);
    assert!(
        msg.text.contains("alone makes startable: 1"),
        "{}",
        msg.text
    );
    quiet(&mut rx).await;
}

#[tokio::test]
async fn the_same_entry_seen_again_sends_nothing_and_a_new_one_sends_one_message() {
    let (bot, mut rx, mut conn) = setup();
    let source = Arc::new(Pending(Mutex::new(screen(&[(1, "r1-11")]))));
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
    next(&mut rx).await;
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 0);
    quiet(&mut rx).await;

    *source.0.lock().unwrap() = screen(&[(1, "r1-11"), (3, "r1-13"), (4, "r1-14")]);
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 2);
    let (channel, msg) = next(&mut rx).await;
    assert_eq!(channel, dm_of(PERSON));
    assert!(msg.text.contains("r1-13") && msg.text.contains("r1-14"));
    quiet(&mut rx).await;
}

#[tokio::test]
async fn nothing_is_sent_to_anyone_but_the_person() {
    let (bot, mut rx, mut conn) = setup();
    let source = Arc::new(Pending(Mutex::new(screen(&[(1, "r1-11")]))));
    bot.announce_pending(&source, &mut conn).await.unwrap();
    *source.0.lock().unwrap() = screen(&[(1, "r1-11"), (2, "r1-12")]);
    bot.announce_pending(&source, &mut conn).await.unwrap();
    for _ in 0..2 {
        assert_eq!(next(&mut rx).await.0, dm_of(PERSON));
    }
    quiet(&mut rx).await;
}

#[tokio::test]
async fn a_long_list_is_cut_to_one_message() {
    let (bot, mut rx, mut conn) = setup();
    let many: Vec<(i64, String)> = (1..=60).map(|i| (i, format!("r1-{i}"))).collect();
    let refs: Vec<(i64, &str)> = many.iter().map(|(i, t)| (*i, t.as_str())).collect();
    let source = Arc::new(Pending(Mutex::new(screen(&refs))));
    bot.announce_pending(&source, &mut conn).await.unwrap();
    let (_, msg) = next(&mut rx).await;
    assert!(msg.text.chars().count() <= 2000);
    assert!(msg.text.contains("more"), "{}", msg.text);
    assert!(msg.text.contains("makiba answer"));
    quiet(&mut rx).await;
}
