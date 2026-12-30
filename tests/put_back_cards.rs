//! kureha#475: after an older record was put back, no card in Discord gets the words of the record again
//! before the resume, since they may be ones the person had forgotten meanwhile. A forget takes the words
//! off the cards of requests and of decisions; those are the ones looked at here.
//!
//! No receiver is set, so the loop ends the card of the request by itself. The decision was confirmed right
//! before the copy was made, and its card not edited yet. Every text is made up.

use kureha::bot::no_model::Why;
use kureha::bot::{
    Bot, Config, Discord, ForBot, Incoming, InteractionRef, Laid, LaidError, Log, Outgoing,
    StartedModel, request,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinSet;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const REQUESTED: &str = "made-up request";
const DECIDED: &str = "made-up decision";

/// The cards as they were put in place of an earlier one: the message, and all it shows.
#[derive(Default)]
struct Wire {
    edits: Mutex<Vec<(u64, String)>>,
}

impl Discord for Wire {
    async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        let shown = msg.components.to_string();
        self.edits.lock().unwrap().push((id, shown));
        Ok(())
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

/// Lets `secs` of the paused clock pass; the blocking pool gets a real moment at each.
async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(1))).await;
    }
}

fn start(db: &std::path::Path, wire: &Arc<Wire>) -> (Bot<Wire, StartedModel>, JoinSet<()>) {
    let events = Arc::new(EventLog::open(db).unwrap());
    events.record(store::kind::START, "bot", "");
    let isolated = ForBot::NoModel {
        why: Why::Unset,
        said: "made up".to_string(),
        person_key: None,
    };
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(60),
        stop_limit: Duration::from_secs(5),
    };
    let none = |_| panic!("a start with no model made one");
    let quiet = Arc::new(Quiet);
    let bot = kureha::bot::start(isolated, none, config, wire.clone(), db, quiet, events).unwrap();
    let mut loops = JoinSet::new();
    let b = bot.clone();
    loops.spawn(async move { b.request_loop().await });
    let b = bot.clone();
    loops.spawn(async move { b.decision_loop().await });
    (bot, loops)
}

/// A record that was put back, with the card of a request (message 21) and of a decision (message 22).
fn put_back(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("put-back-cards-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("kureha.db");
    let conn = store::open(&db).unwrap();
    // Not new, and with no mark: an older record.
    conn.execute(
        "INSERT INTO event (at, kind, ref, detail) VALUES ('2026-12-26T00:00:00Z', 'used', '', '')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO request
             (account, receiver, key, text, taken_out, state, why, state_at, run, made_at, name,
              channel, message_id, form, drawn)
         VALUES (1, 'r', 'k', ?1, 0, 'offered', '', '2026-12-26T00:00:00Z', '',
                 '2026-12-26T00:00:00Z', 'a.b', ?2, 21, 'laid', 'offered::text')",
        rusqlite::params![REQUESTED, DM as i64],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO decision
             (account, title, what, why, words, decided_on, drafted_by, state, made_at, confirmed_at,
              name, channel, message_id, form, drawn, adrift, owed)
         VALUES (1, ?1, 'x', '', '[]', '2026-12-26', 'kureha/ai', 'confirmed',
                 '2026-12-26T00:00:00Z', '2026-12-26T00:01:00Z', 'c.d', ?2, 22, 'laid', 'draft', 0, '')",
        rusqlite::params![DECIDED, DM as i64],
    )
    .unwrap();
    db
}

async fn resume(bot: &Bot<Wire, StartedModel>) {
    let said = Incoming::Message {
        channel: DM,
        guild: None,
        author: PERSON,
        text: "再開".to_string(),
    };
    bot.handle(said).await.unwrap();
    assert!(bot.children().is_open());
}

#[tokio::test(start_paused = true)]
async fn no_card_gets_its_words_again_before_the_resume() {
    let db = put_back("held");
    let wire = Arc::new(Wire::default());
    let (bot, _loops) = start(&db, &wire);
    settle(120).await;
    assert_eq!(*wire.edits.lock().unwrap(), []);

    resume(&bot).await;
    settle(120).await;
    let edits = wire.edits.lock().unwrap();
    for (message, words) in [(21, REQUESTED), (22, DECIDED)] {
        let of: Vec<_> = edits.iter().filter(|(id, _)| *id == message).collect();
        assert_eq!(of.len(), 1, "{edits:#?}");
        assert!(of[0].1.contains(words), "{edits:#?}");
    }
}

/// What the person has forgotten again before the resume is off its card at once, and never comes back.
#[tokio::test(start_paused = true)]
async fn a_forget_before_the_resume_takes_the_words_off_the_card() {
    let db = put_back("forgotten");
    let wire = Arc::new(Wire::default());
    let (bot, _loops) = start(&db, &wire);
    settle(40).await;
    let all = "2027-12-26T00:00:00Z".parse().unwrap();
    let conn: Connection = store::open(&db).unwrap();
    request::forget_before(&conn, all, jiff::Timestamp::now()).unwrap();
    settle(120).await;
    assert_eq!(wire.edits.lock().unwrap().len(), 1, "still stopped");
    resume(&bot).await;
    settle(120).await;
    let edits = wire.edits.lock().unwrap();
    assert!(edits.iter().any(|(id, _)| *id == 21));
    assert!(!edits.iter().any(|(_, shown)| shown.contains(REQUESTED)));
}
