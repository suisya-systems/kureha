//! kureha#157: a draft's approval DM that Discord refuses is sent again with the outbox's doubling
//! wait, with its buttons and naming the same `approval_offered` record, until Discord accepts
//! it, a stop cancels it, or the draft no longer waits. An accepted offer is not sent again.
//!
//! The clock is paused, so the retry waits pass at once. Made-up mail only.

use jiff::Timestamp;
use kureha::bot::approval;
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

/// The outbox's first retry wait.
const DEFAULT_RETRY_DELAY: Duration = Duration::from_secs(30);
const PERSON: u64 = 7;
const DM: u64 = 1000 + PERSON;
const TO: &str = "[\"bob.orchard@example.org\"]";
/// Far past every retry wait (the longest is 64 times the first).
const LONG: Duration = Duration::from_secs(24 * 60 * 60);

fn now() -> Timestamp {
    "2026-12-21T09:00:00Z".parse().unwrap()
}

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("approval-retry-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn conn(path: &Path) -> Connection {
    Connection::open(path).unwrap()
}

/// One mail, its open matter and one draft of `body`; returns (matter, draft).
fn setup(path: &Path, n: u32, body: &str) -> (i64, i64) {
    let c = conn(path);
    let detail = serde_json::json!({ "thread": format!("t{n}"), "subject": "Plums" }).to_string();
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', 'When?', ?2, ?3)",
        params![format!("<p{n}@example.org>"), detail, now().to_string()],
    )
    .unwrap();
    let row = c.last_insert_rowid();
    c.execute(
        "INSERT INTO matter (account, kind, summary, state, written_by, created_at,
                             source_observation_id)
         VALUES (1, 'needs_reply', 'reply', 'open', 'ai', ?1, ?2)",
        params![now().to_string(), row],
    )
    .unwrap();
    let matter = c.last_insert_rowid();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, ?3, 'v1', ?4)",
        params![matter, body, TO, now().to_string()],
    )
    .unwrap();
    (matter, c.last_insert_rowid())
}

/// The refs of the events of `kind`, oldest first.
fn events(path: &Path, kind: &str) -> Vec<String> {
    let c = conn(path);
    let mut stmt = c
        .prepare("SELECT \"ref\" FROM event WHERE kind = ?1 ORDER BY id")
        .unwrap();
    stmt.query_map([kind], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// Refuses the next `refuse` sends of a DM with buttons, and the next `refuse_open` openings of
/// the DM channel.
#[derive(Default)]
struct StandIn {
    refuse: AtomicUsize,
    refuse_open: AtomicUsize,
    tried: Mutex<Vec<(Instant, Outgoing)>>,
    accepted: Mutex<Vec<(u64, Outgoing)>>,
}

impl StandIn {
    fn tried(&self) -> Vec<(Instant, Outgoing)> {
        self.tried.lock().unwrap().clone()
    }
    /// The accepted DMs with buttons: the offers.
    fn offers(&self) -> Vec<(u64, Outgoing)> {
        let all = self.accepted.lock().unwrap().clone();
        all.into_iter()
            .filter(|(_, m)| !m.buttons.is_empty())
            .collect()
    }
}

fn take(n: &AtomicUsize) -> bool {
    n.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        if !msg.buttons.is_empty() {
            self.tried
                .lock()
                .unwrap()
                .push((Instant::now(), msg.clone()));
            if take(&self.refuse) {
                return Err("refused".to_string());
            }
        }
        self.accepted.lock().unwrap().push((channel, msg));
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        if take(&self.refuse_open) {
            return Err("refused".to_string());
        }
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

fn bot(path: &Path, refuse: usize) -> (Bot<StandIn, NoModel>, Arc<StandIn>) {
    let discord = Arc::new(StandIn::default());
    discord.refuse.store(refuse, Ordering::SeqCst);
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        NoModel,
        Arc::new(Quiet),
        events,
    );
    (bot, discord)
}

/// Waits until `f` holds; the wall-clock cap is only a hang watchdog.
async fn until(mut f: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(30), "waited too long");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_refused_offer_is_sent_again_until_discord_accepts_it() {
    let path = db("again");
    let (_, d) = setup(&path, 1, "the draft");
    let (bot, discord) = bot(&path, 3);
    assert!(approval::offer(&bot, d).await.unwrap());
    until(|| !discord.offers().is_empty()).await;
    tokio::time::sleep(LONG).await;

    let tried = discord.tried();
    assert_eq!(
        tried.len(),
        4,
        "one send per wait, none after the accepted one"
    );
    for (n, pair) in tried.windows(2).enumerate() {
        let waited = pair[1].0 - pair[0].0;
        let want = DEFAULT_RETRY_DELAY * (1 << n);
        assert!(
            waited >= want && waited < want + Duration::from_secs(1),
            "wait {n}: {waited:?}"
        );
        assert_eq!(pair[1].1.text, pair[0].1.text);
        assert_eq!(pair[1].1.buttons, pair[0].1.buttons);
    }
    assert!(
        tried[0].1.buttons[0]
            .custom_id
            .starts_with("kureha:approve:"),
        "{:?}",
        tried[0].1.buttons
    );
    assert_eq!(events(&path, "approval_offered").len(), 1);
    assert_eq!(events(&path, "send_failed"), vec![format!("draft@{d}"); 3]);
}

#[tokio::test(start_paused = true)]
async fn an_accepted_offer_is_not_sent_again_at_the_next_start() {
    let path = db("start");
    let (_, first) = setup(&path, 1, "first draft");
    let (bot1, discord) = bot(&path, 0);
    assert!(approval::offer(&bot1, first).await.unwrap());
    until(|| !events(&path, "approval_offer_sent").is_empty()).await;
    drop(discord);

    // A second draft that no offer of was accepted. Drafts are offered oldest first, so the
    // first one, if it were offered again, would come before it.
    setup(&path, 2, "second draft");
    let (bot2, discord) = bot(&path, 1);
    let page = tokio::spawn(approval::run(bot2.clone(), path.clone()));
    until(|| !discord.offers().is_empty()).await;
    tokio::time::sleep(LONG).await;
    let offers = discord.offers();
    assert_eq!(offers.len(), 1, "{offers:?}");
    assert!(offers[0].1.text.contains("second draft"), "{offers:?}");
    page.abort();
}

#[tokio::test(start_paused = true)]
async fn a_second_offer_of_a_waiting_draft_is_accepted_once() {
    let path = db("twice");
    let (_, d) = setup(&path, 1, "the draft");
    let (bot, discord) = bot(&path, 2);
    assert!(approval::offer(&bot, d).await.unwrap());
    assert!(approval::offer(&bot, d).await.unwrap());
    until(|| !discord.offers().is_empty()).await;
    tokio::time::sleep(LONG).await;
    assert_eq!(discord.offers().len(), 1);
}

/// Offers a draft that Discord keeps refusing, runs `end` after the first refusal, and checks
/// that no further send is tried.
async fn ends(name: &str, end: impl AsyncFnOnce(&Bot<StandIn, NoModel>, &Path, i64, i64)) {
    let path = db(name);
    let (m, d) = setup(&path, 1, "the draft");
    let (bot, discord) = bot(&path, usize::MAX);
    assert!(approval::offer(&bot, d).await.unwrap());
    until(|| !events(&path, "send_failed").is_empty()).await;
    end(&bot, &path, m, d).await;
    tokio::time::sleep(LONG).await;
    assert_eq!(discord.tried().len(), 1, "{name}");
    assert!(events(&path, "approval_offer_sent").is_empty(), "{name}");
}

#[tokio::test(start_paused = true)]
async fn a_stop_ends_the_retries() {
    ends("stop", async |bot, _, _, _| {
        bot.handle(Incoming::Message {
            author: PERSON,
            guild: None,
            channel: DM,
            text: "停止".to_string(),
        })
        .await
        .unwrap();
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_draft_that_no_longer_waits_is_not_sent_again() {
    ends("dismissed", async |_, path, m, _| {
        conn(path)
            .execute(
                "UPDATE matter SET state = 'dropped', closed_at = ?2 WHERE id = ?1",
                params![m, now().to_string()],
            )
            .unwrap();
    })
    .await;
    ends("newer-source", async |_, path, _, _| {
        conn(path)
            .execute(
                "INSERT INTO source_observation
                     (account, source, source_ref, version, body, detail, observed_at)
                 VALUES (1, 'mail', '<p1@example.org>', 'v2', 'So?', '{}', ?1)",
                [now().to_string()],
            )
            .unwrap();
    })
    .await;
    // Forget deleted what the DM shows.
    ends("forgotten", async |_, path, _, d| {
        assert_eq!(approval::forget_shown(&conn(path), d).unwrap(), 1);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn an_offer_is_sent_when_the_dm_channel_opens_later() {
    let path = db("channel");
    let (_, d) = setup(&path, 1, "the draft");
    let (bot, discord) = bot(&path, 0);
    discord.refuse_open.store(2, Ordering::SeqCst);
    assert!(approval::offer(&bot, d).await.unwrap());
    until(|| !discord.offers().is_empty()).await;
    assert_eq!(discord.offers()[0].0, DM);
}
