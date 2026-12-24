//! kureha#274, beside its declared test (`dm_layout_drafts.rs`): the answer to a press of the
//! send button says how the send stands now, and one that may have arrived is not given twice.

use jiff::Timestamp;
use kureha::bot::gate::{Submitted, submit};
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 7;

#[derive(Default)]
struct Double {
    /// The laid-out answers, the plain ones, and the laid-out DMs.
    answers: Mutex<Vec<Value>>,
    followups: Mutex<Vec<String>>,
    dms: Mutex<Vec<Value>>,
    /// An answer gets no reply of Discord's: it may have arrived.
    silent: AtomicBool,
}

impl Discord for Double {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        panic!("a plain DM: {msg:?}");
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        self.dms.lock().unwrap().push(msg.components);
        Ok(Some(501))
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
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.followups.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn answer_deferred(&self, _: &InteractionRef, msg: Laid) -> Result<(), LaidError> {
        self.answers.lock().unwrap().push(msg.components);
        match self.silent.load(Ordering::SeqCst) {
            true => Err(LaidError::Failed("no answer".into())),
            false => Ok(()),
        }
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

/// A record with one approved reply (approval 1), and a bot on it.
fn rig(name: &str) -> (Connection, Bot<Double, NoModel>, Arc<Double>) {
    let path =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dm-layout-answers-{name}.db"));
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    let c = store::open(&path).unwrap();
    let detail = json!({"thread": "t1", "from": "ann@example.com", "subject": "会議"}).to_string();
    let when = "2026-12-20T09:00:00Z";
    for (sql, value) in [
        (
            "INSERT INTO source_observation
                 (id, account, source, source_ref, version, body, detail, observed_at)
             VALUES (1, 1, 'mail', '<m1@example.com>', 'v1', '3 時からです。', ?2, ?1)",
            detail.as_str(),
        ),
        (
            "INSERT INTO matter (id, account, kind, summary, source_observation_id, state,
                                 written_by, created_at)
             VALUES (1, 1, 'needs_reply', ?2, 1, 'open', 'ai', ?1)",
            "会議",
        ),
        (
            "INSERT INTO draft (id, account, matter_id, body, recipients, source_version,
                                written_at)
             VALUES (1, 1, 1, ?2, '[\"ann@example.com\"]', 'v1', ?1)",
            "伺います。",
        ),
        (
            "INSERT INTO approval (id, account, draft_id, body, recipients, source_version, by, at)
             VALUES (1, 1, 1, ?2, '[\"ann@example.com\"]', 'v1', 'screen', ?1)",
            "伺います。",
        ),
        (
            "INSERT INTO approval_shown (id, account, draft_id, kind, body, recipients,
                                         source_version, at)
             VALUES (1, 1, 1, 'bound', ?2, '[\"ann@example.com\"]', 'v1', ?1)",
            "伺います。",
        ),
    ] {
        c.execute(sql, params![when, value]).unwrap();
    }
    let shown = json!({"shown": 1}).to_string();
    store::append(&c, when.parse().unwrap(), "approval_bound", "1", &shown).unwrap();
    let discord = Arc::new(Double::default());
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), NoModel, Arc::new(Quiet), events);
    (c, bot, discord)
}

async fn press_send(bot: &Bot<Double, NoModel>) {
    bot.handle(Incoming::Button {
        author: PERSON,
        guild: None,
        channel: 1007,
        interaction: InteractionRef {
            id: 77,
            token: "tok77".into(),
        },
        custom_id: "kureha:send:1".into(),
    })
    .await
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_second_press_says_how_the_send_stands_now() {
    for (state, told) in [
        ("waiting", "🟡 受付済み"),
        ("sent", "⚪ 記録済み"),
        ("unknown", "🟠 結果不明"),
        ("failed", "🟠 結果不明"),
        ("cancelled", "⚪ 取り消し済み"),
    ] {
        let (c, bot, discord) = rig(state);
        let Submitted::Queued { number, .. } = submit(&c, 1, Timestamp::now()).unwrap() else {
            panic!("not queued");
        };
        c.execute("UPDATE send SET state = ?1", [state]).unwrap();
        press_send(&bot).await;
        let answers = discord.answers.lock().unwrap().clone();
        assert_eq!(answers.len(), 1);
        let text = answers[0][0]["components"][0]["content"].as_str().unwrap();
        assert!(
            text.starts_with(&format!("-# {told} ・ 送信 #{number}\n")),
            "{state}: {text}"
        );
        let cancel = answers[0].to_string().contains("kureha:send-cancel:");
        assert_eq!(cancel, state == "waiting", "{state}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_may_have_arrived_is_not_given_twice_and_the_cancel_goes_as_a_dm() {
    let (c, bot, discord) = rig("silent");
    discord.silent.store(true, Ordering::SeqCst);
    press_send(&bot).await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(discord.answers.lock().unwrap().len(), 1);
    assert!(discord.followups.lock().unwrap().is_empty());
    let dms = discord.dms.lock().unwrap().clone();
    assert_eq!(dms.len(), 1, "{dms:?}");
    assert!(dms[0].to_string().contains("kureha:send-cancel:1"));
    let refused: i64 = c
        .query_row(
            "SELECT count(*) FROM event WHERE kind = 'layout_refused'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(refused, 0);
}
