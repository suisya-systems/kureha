//! kureha#138: every message leaves the bot through one place that holds it within Discord's
//! length limit, so a text over it is cut with a mark there, whatever built it. Without that, a
//! message Discord refuses is refused again at every retry and the person is not told.

use jiff::Timestamp;
use kureha::bot::bound::{Bounded, MESSAGE_LIMIT};
use kureha::bot::{Bot, Button, Children, Config, Discord, InteractionRef, Log};
use kureha::bot::{Model, ModelError, Outgoing};
use kureha::store::{self, EventLog};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;

/// Records every text handed to it, by the call that carried it.
#[derive(Default)]
struct Recorder(Mutex<Vec<(&'static str, Outgoing)>>);

impl Recorder {
    fn put(&self, call: &'static str, msg: Outgoing) {
        self.0.lock().unwrap().push((call, msg));
    }
    fn all(&self) -> Vec<(&'static str, Outgoing)> {
        self.0.lock().unwrap().clone()
    }
}

impl Discord for Recorder {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.put("send", msg);
        Ok(())
    }
    async fn send_note(&self, _: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        self.put("send_note", msg);
        Ok(Some(501))
    }
    async fn edit(&self, _: u64, _: u64, msg: Outgoing) -> Result<(), String> {
        self.put("edit", msg);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.put("respond", msg);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.put("followup", msg);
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

fn config() -> Config {
    Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    }
}

fn fresh_db(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dm-length-{name}.db"));
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    path
}

fn texts() -> Vec<(&'static str, String)> {
    vec![
        ("ascii", "x".repeat(5000)),
        ("multibyte", "あ".repeat(4000)),
        ("astral", "😀".repeat(2500)),
        ("one over", "y".repeat(MESSAGE_LIMIT + 1)),
    ]
}

fn button() -> Button {
    Button {
        custom_id: "kureha:stop".into(),
        label: "stop".into(),
    }
}

async fn wait_for(rec: &Recorder, n: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while rec.all().len() < n {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("watchdog: the sends did not all arrive within 10 s");
}

fn assert_held(sent: &[(&'static str, Outgoing)]) {
    for (call, msg) in sent {
        assert!(
            msg.text.chars().count() <= MESSAGE_LIMIT,
            "{call}: {} characters",
            msg.text.chars().count()
        );
    }
}

#[tokio::test]
async fn the_bot_hands_the_service_nothing_over_the_limit() {
    let rec = Arc::new(Recorder::default());
    let bot = Bot::new(config(), rec.clone(), NoModel, Arc::new(Quiet));
    let mut n = 0;
    for (_, text) in texts() {
        // A plain message, and one that carries a button.
        for buttons in [Vec::new(), vec![button()]] {
            let msg = Outgoing {
                text: text.clone(),
                buttons,
            };
            assert!(bot.outbox().enqueue(1000 + PERSON, msg));
            n += 1;
        }
    }
    wait_for(&rec, n).await;
    let sent = rec.all();
    assert_eq!(sent.len(), n);
    assert_held(&sent);
    for (_, msg) in &sent {
        assert!(msg.text.ends_with('…'), "a cut text carries a mark");
    }
    assert!(
        sent.iter().any(|(_, m)| !m.buttons.is_empty()),
        "the buttons stay"
    );
}

#[tokio::test]
async fn a_text_within_the_limit_is_untouched() {
    let rec = Arc::new(Recorder::default());
    let bot = Bot::new(config(), rec.clone(), NoModel, Arc::new(Quiet));
    let text = "あ".repeat(MESSAGE_LIMIT);
    assert!(bot.outbox().enqueue(
        1000 + PERSON,
        Outgoing {
            text: text.clone(),
            buttons: Vec::new()
        }
    ));
    wait_for(&rec, 1).await;
    assert_eq!(rec.all()[0].1.text, text);
}

#[tokio::test]
async fn a_queued_notice_over_the_limit_is_cut_where_it_leaves() {
    // The notice row a builder wrote with no bound, as an earlier run left it `queued`: it would
    // be refused at every start. It goes out cut, with its put-off buttons.
    let path = fresh_db("queued");
    let mut conn = store::open(&path).unwrap();
    let entries = kureha::screen::parse(
        r#"{"interface": 3, "model": {"answers": {"entries": [{"id": 7, "version": "v7", "task_id": "r1-7", "project": "a", "age_s": 60}]}}}"#,
    )
    .unwrap();
    let body = "長い".repeat(3000);
    store::record_and_queue(
        &mut conn,
        &entries,
        Timestamp::now(),
        true,
        |_| "one new".to_string(),
        |_| body.clone(),
    )
    .unwrap();
    let rec = Arc::new(Recorder::default());
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config(), rec.clone(), NoModel, Arc::new(Quiet), events);
    assert_eq!(bot.resend_queued(&mut conn).await.unwrap(), Some(1));
    wait_for(&rec, 1).await;
    let sent = rec.all();
    assert_held(&sent);
    assert!(sent[0].1.text.starts_with("長い"));
    assert!(!sent[0].1.buttons.is_empty(), "its buttons stay");
}

#[tokio::test]
async fn every_call_that_carries_text_holds_the_limit() {
    let rec = Arc::new(Recorder::default());
    let bounded = Bounded(rec.clone());
    let i = InteractionRef {
        id: 1,
        token: "t".into(),
    };
    for (_, text) in texts() {
        let msg = || Outgoing {
            text: text.clone(),
            buttons: vec![button()],
        };
        bounded.send(1, msg()).await.unwrap();
        bounded.send_note(1, msg()).await.unwrap();
        bounded.edit(1, 2, msg()).await.unwrap();
        bounded.respond(&i, msg()).await.unwrap();
        bounded.followup(&i, msg()).await.unwrap();
    }
    let sent = rec.all();
    assert_eq!(sent.len(), 5 * texts().len());
    assert_held(&sent);
}
