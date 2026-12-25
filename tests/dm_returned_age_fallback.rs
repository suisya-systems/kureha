//! kureha#287: the age of a returned entry also where its layout cannot be used: a refused layout
//! whose plain stand-in goes late, a card stored before the time of the request was kept, and an
//! entry makiba states no time for.
//!
//! The bot runs on tokio's paused clock. All entries here are made up.

use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing, Source,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 7;
const DM: u64 = 1007;
const RETURNED: &str = "後回しにした判断待ちの時間になりました";

/// Keeps what it took. With `refuse`, the layout of a returned entry is refused; while `down`,
/// its plain form fails to send.
#[derive(Default)]
struct StandIn {
    plain: Mutex<Vec<String>>,
    laid: Mutex<Vec<String>>,
    edited: Mutex<Vec<String>>,
    refuse: AtomicBool,
    down: AtomicBool,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        if msg.text.contains(RETURNED) {
            if self.down.load(Ordering::SeqCst) {
                return Err("down".into());
            }
            self.plain.lock().unwrap().push(msg.text);
        }
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(drop)
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let text = msg.components.to_string();
        if text.contains(RETURNED) && self.refuse.load(Ordering::SeqCst) {
            return Err(LaidError::Refused("no".into()));
        }
        let mut laid = self.laid.lock().unwrap();
        laid.push(text);
        Ok(Some(laid.len() as u64))
    }
    async fn edit_laid(&self, _: u64, _: u64, msg: Laid) -> Result<(), LaidError> {
        let mut edited = self.edited.lock().unwrap();
        edited.push(msg.components.to_string());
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

struct NoProposal;
impl Model for NoProposal {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok("[]".into())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Ticking(tokio::time::Instant);
impl Clock for Ticking {
    fn now(&self) -> Timestamp {
        let base: Timestamp = "2026-12-24T08:00:00Z".parse().unwrap();
        base + SignedDuration::try_from(self.0.elapsed()).unwrap()
    }
}

/// makiba's screen as last set.
struct Screen(Mutex<Vec<Value>>);

impl Source for Screen {
    fn read(&self) -> Result<String, kureha::Error> {
        let entries = self.0.lock().unwrap().clone();
        Ok(json!({"interface": 3, "model": {"answers": {"entries": entries}}}).to_string())
    }
}

struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    screen: Arc<Screen>,
    bot: Bot<StandIn, NoProposal>,
}

/// One entry, asked at `asked_at` when makiba states it, announced and put off for an hour.
/// makiba is not read again unless the test does.
async fn put_off(name: &str, asked_at: Option<&str>) -> Rig {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dm-fallback-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    let discord = Arc::new(StandIn::default());
    let bot = Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        NoProposal,
        Arc::new(Quiet),
        Arc::new(EventLog::open(&path).unwrap()),
    );
    bot.set_clock(Arc::new(Ticking(tokio::time::Instant::now())));
    bot.set_time_zone(TimeZone::UTC);
    bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    let mut entry = json!({
        "id": 1, "version": "v1", "task_id": "task-1", "project": "p", "age_s": 60,
        "recommended_answer": "yes", "heading": null,
        "plain": {"question": "並べますか？", "if_yes": null, "if_no": null,
                  "recommend": null, "why": null, "background": null},
    });
    if let Some(at) = asked_at {
        entry["asked_at"] = json!(at);
    }
    let rig = Rig {
        path,
        discord,
        screen: Arc::new(Screen(Mutex::new(vec![entry]))),
        bot,
    };
    rig.announce().await;
    rig.bot
        .handle(Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id: 90,
                token: "t".into(),
            },
            custom_id: "kureha:later:1h:1".into(),
        })
        .await
        .unwrap();
    rig
}

impl Rig {
    fn conn(&self) -> Connection {
        let c = Connection::open(&self.path).unwrap();
        c.busy_timeout(Duration::from_secs(10)).unwrap();
        c
    }

    async fn announce(&self) {
        let mut c = self.conn();
        self.bot
            .announce_pending(&self.screen, &mut c)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    }

    fn returning(&self) -> tokio::task::JoinHandle<()> {
        let bot = self.bot.clone();
        tokio::spawn(async move { bot.promise_loop().await })
    }
}

async fn hours(n: u64) {
    tokio::time::sleep(Duration::from_secs(n * 60 * 60)).await;
}

const ASKED: Option<&str> = Some("2026-12-24T07:59:00Z");

#[tokio::test(start_paused = true)]
async fn the_stand_in_of_a_refused_layout_counts_its_age_to_the_send() {
    let rig = put_off("refused", ASKED).await;
    rig.discord.refuse.store(true, Ordering::SeqCst);
    rig.discord.down.store(true, Ordering::SeqCst);
    let running = rig.returning();
    hours(3).await;
    assert!(rig.discord.plain.lock().unwrap().is_empty());
    rig.discord.down.store(false, Ordering::SeqCst);
    hours(1).await;
    running.abort();
    let plain = rig.discord.plain.lock().unwrap().clone();
    assert_eq!(plain.len(), 1, "{plain:?}");
    assert!(plain[0].contains("依頼 3時間前"), "{plain:?}");
}

#[tokio::test(start_paused = true)]
async fn a_card_stored_without_the_time_of_the_request_shows_no_old_age() {
    let rig = put_off("stored", ASKED).await;
    let running = rig.returning();
    hours(3).await;
    running.abort();
    // As a kureha before this change stored it.
    let changed = rig
        .conn()
        .execute(
            "UPDATE notice SET layout = json_remove(layout, '$.cards[0].asked')
             WHERE json_extract(layout, '$.cards[0].asked') IS NOT NULL",
            [],
        )
        .unwrap();
    assert_eq!(changed, 1);
    rig.screen.0.lock().unwrap().clear();
    rig.announce().await;
    let edited = rig.discord.edited.lock().unwrap().clone();
    assert!(
        edited.iter().any(|t| t.contains("依頼 時刻不明")),
        "{edited:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_entry_without_a_time_of_request_says_the_time_is_not_known() {
    let rig = put_off("unknown", None).await;
    let running = rig.returning();
    hours(3).await;
    running.abort();
    let laid = rig.discord.laid.lock().unwrap().clone();
    let returned: Vec<_> = laid.iter().filter(|t| t.contains(RETURNED)).collect();
    assert_eq!(returned.len(), 1, "{laid:?}");
    assert!(returned[0].contains("依頼 時刻不明"), "{returned:?}");
}
