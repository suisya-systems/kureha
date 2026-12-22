//! kureha#157: whether an approval DM is still due is asked again after the DM channel was opened,
//! so what is forgotten while it opens does not go out. Made-up mail only.

use kureha::bot::approval;
use kureha::bot::{
    Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Refuses the first opening of the DM channel (the one the offer makes), and forgets what draft
/// 1's DM shows during the second (the sender's).
struct StandIn {
    path: PathBuf,
    opened: AtomicUsize,
    sent: Mutex<Vec<Outgoing>>,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push(msg);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        if self.opened.load(Ordering::SeqCst) == 0 {
            self.opened.store(1, Ordering::SeqCst);
            return Err("refused".to_string());
        }
        let c = Connection::open(&self.path).unwrap();
        approval::forget_shown(&c, 1).unwrap();
        self.opened.store(2, Ordering::SeqCst);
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
        panic!("an approval asks no model");
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

#[tokio::test(start_paused = true)]
async fn a_draft_forgotten_while_the_dm_channel_opens_is_not_sent() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("approval-retry-open");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path)
        .unwrap()
        .execute_batch(
            "INSERT INTO source_observation
                 (account, source, source_ref, version, body, detail, observed_at)
             VALUES (1, 'mail', '<m1@example.com>', 'v1', 'hi', '{}', '2026-12-20T09:00:00Z');
             INSERT INTO matter (account, kind, summary, state, written_by, created_at,
                                 source_observation_id)
             VALUES (1, 'needs_reply', 's', 'open', 'ai', '2026-12-20T09:00:00Z', 1);
             INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
             VALUES (1, 1, 'the draft', '[\"a@example.com\"]', 'v1', '2026-12-20T09:00:00Z');",
        )
        .unwrap();
    let discord = Arc::new(StandIn {
        path: path.clone(),
        opened: AtomicUsize::new(0),
        sent: Mutex::new(Vec::new()),
    });
    let bot = Bot::with_events(
        Config {
            person: 7,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        NoModel,
        Arc::new(Quiet),
        Arc::new(EventLog::open(&path).unwrap()),
    );
    assert!(approval::offer(&bot, 1).await.unwrap());
    tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
    assert_eq!(discord.opened.load(Ordering::SeqCst), 2);
    assert!(discord.sent.lock().unwrap().is_empty());
}
