//! kureha#287: a returned entry tells its age as of the time it is shown, and a text that cannot
//! show a question points to makiba's own screen.
//!
//! The bot runs on tokio's paused clock. All entries here are made up.

use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use kureha::bot::text;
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

/// Takes layouts, and keeps what it took. While `down`, a returned entry fails to send.
#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<String>>,
    edited: Mutex<Vec<String>>,
    down: AtomicBool,
}

impl StandIn {
    fn returned(&self) -> Vec<String> {
        let sent = self.sent.lock().unwrap();
        sent.iter()
            .filter(|t| t.contains(RETURNED))
            .cloned()
            .collect()
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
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
        if text.contains(RETURNED) && self.down.load(Ordering::SeqCst) {
            return Err(LaidError::Failed("down".into()));
        }
        let mut sent = self.sent.lock().unwrap();
        sent.push(text);
        Ok(Some(sent.len() as u64))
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

/// One entry asked a minute before the start, announced and put off for an hour. makiba is not
/// read again unless the test does.
async fn put_off(name: &str) -> Rig {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dm-returned-age-{name}"));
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
    let entry = json!({
        "id": 1, "version": "v1", "task_id": "task-1", "project": "p", "age_s": 60,
        "asked_at": "2026-12-24T07:59:00Z", "recommended_answer": "yes", "heading": null,
        "plain": {"question": "並べますか？", "if_yes": null, "if_no": null,
                  "recommend": null, "why": null, "background": null},
    });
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
    async fn announce(&self) {
        let mut c = Connection::open(&self.path).unwrap();
        c.busy_timeout(Duration::from_secs(10)).unwrap();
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

#[tokio::test(start_paused = true)]
async fn a_returned_entry_counts_its_age_from_the_request() {
    let rig = put_off("read").await;
    let running = rig.returning();
    tokio::time::sleep(Duration::from_secs(65 * 60)).await;
    running.abort();
    let returned = rig.discord.returned();
    assert_eq!(returned.len(), 1, "{returned:?}");
    assert!(returned[0].contains("依頼 1時間前"), "{returned:?}");
}

#[tokio::test(start_paused = true)]
async fn a_returned_entry_sent_late_counts_its_age_to_the_send() {
    let rig = put_off("late").await;
    rig.discord.down.store(true, Ordering::SeqCst);
    let running = rig.returning();
    hours(3).await;
    assert!(rig.discord.returned().is_empty());
    rig.discord.down.store(false, Ordering::SeqCst);
    hours(1).await;
    running.abort();
    let returned = rig.discord.returned();
    assert_eq!(returned.len(), 1, "{returned:?}");
    // Sent between three and four hours after the start.
    assert!(returned[0].contains("依頼 3時間前"), "{returned:?}");
}

#[tokio::test(start_paused = true)]
async fn an_edit_of_a_returned_entry_counts_its_age_to_the_edit() {
    let rig = put_off("edit").await;
    let running = rig.returning();
    hours(3).await;
    running.abort();
    assert_eq!(rig.discord.returned().len(), 1);
    rig.screen.0.lock().unwrap().clear();
    rig.announce().await;
    let edited = rig.discord.edited.lock().unwrap().clone();
    // The DM that announced it is edited too, and keeps the age it was sent with.
    assert!(
        edited.iter().any(|t| t.contains("依頼 3時間前")),
        "{edited:?}"
    );
}

#[test]
fn a_text_that_cannot_show_a_question_points_to_makibas_screen() {
    let said = |name: &str| {
        let entry = text::table().iter().find(|e| e.name == name);
        entry.unwrap_or_else(|| panic!("no text {name}")).ja
    };
    for name in [
        "pending_more",
        "laid_unreadable",
        "laid_list_unreadable",
        "answer_least_waiting",
        "answer_least_unreadable",
        "laid_returned_unstated",
        "laid_returned_unread",
        "laid_returned_shared",
        "laid_returned_unreadable",
    ] {
        assert!(
            said(name).contains("makiba の画面"),
            "{name}: {}",
            said(name)
        );
    }
    for entry in text::table() {
        assert!(!entry.ja.contains("kureha order"), "{}", entry.name);
    }
}
