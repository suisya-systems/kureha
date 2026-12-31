//! kureha#320, beside `job_page.rs`: a new card that comes between the frame of a job's end and its page.
//! Stand-ins only, and rows written by the test; every text is made up; no case needs a port.

use jiff::Timestamp;
use jiff::tz::{self, TimeZone};
use kureha::bot::desk::{Caller, Settings};
use kureha::bot::job::Jobs;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, InteractionRef, Laid, LaidError, Log, Model, ModelError,
    Outgoing,
};
use kureha::store::{self, EventLog};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DM: u64 = 1001;
const PAGE: &str = "A tower with a light.";

/// What each message is: a card, the frame of an end, or a page.
#[derive(Default)]
struct StandIn {
    messages: Mutex<Vec<String>>,
    /// The next plain message is not taken.
    fails: AtomicBool,
}

impl StandIn {
    fn took(&self, what: String) -> Option<u64> {
        let mut messages = self.messages.lock().unwrap();
        messages.push(what);
        Some(messages.len() as u64)
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.send_note(channel, msg).await.map(|_| ())
    }
    async fn send_note(&self, _: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        match self.fails.swap(false, Ordering::SeqCst) {
            true => Err("no answer".to_string()),
            false => Ok(self.took(msg.text)),
        }
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(|_| ())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let text = msg.components.to_string();
        let card = [1, 2].map(|id| (format!("**調べもの #{id}**"), format!("card {id}")));
        let mut all = card.into_iter();
        let what = match all.find(|(words, _)| text.contains(words)) {
            Some((_, card)) => card,
            None if text.contains("調べもの #1 のページが返ってきました") => {
                "frame 1".into()
            }
            None => text,
        };
        Ok(self.took(what))
    }
    async fn edit_laid(&self, _: u64, _: u64, _: Laid) -> Result<(), LaidError> {
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
}

struct Silent;

impl Model for Silent {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok("an answer".to_string())
    }
}

struct Quiet;

impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Wall;

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        "2026-12-26T05:05:00Z".parse().unwrap()
    }
}

/// Lets `secs` of the paused clock pass; the blocking pool gets a real moment at each.
async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2))).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_page_whose_part_failed_comes_with_its_frame_again_below_a_new_card() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("job-page-edges-between");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("kureha.db");
    // One job that is done, its card known; and one whose card was not sent yet.
    let conn = store::open(&path).unwrap();
    let row = |id: i64, state: &str, page: &str, ended: &str| {
        format!(
            "INSERT INTO job (id, account, key, request, state, made_at, minutes, cost_limit_micros,
                 currency, wait_hours, stop_work_minutes, stop_hours, desk, folder, command, called_at,
                 wait_from, taken, worked_seconds, cost_micros, cost_final, ended_at, page, asked_no)
             VALUES ({id}, 1, 'k{id}', 'a question', '{state}', '2026-12-26T05:00:00Z', 20, 1000000,
                 'USD', 24, 30, 26, 'd', '/f', '[\"/nowhere\"]', {ended}, {ended}, 1, 7, 250000, 1,
                 {ended}, {page}, 0);"
        )
    };
    let at = "'2026-12-26T05:00:00Z'";
    conn.execute_batch(&row(1, "done", &format!("'{PAGE}'"), at))
        .unwrap();
    conn.execute_batch(&row(2, "offered", "NULL", "NULL"))
        .unwrap();
    conn.execute(
        "INSERT INTO job_card (job_id, account, name, channel, message_id, form, drawn)
         VALUES (1, 1, 'n1', ?1, 77, 'laid', 'end:done::false'), (2, 1, 'n2', ?1, NULL, 'laid', NULL)",
        [DM as i64],
    )
    .unwrap();

    let discord = Arc::new(StandIn::default());
    discord.fails.store(true, Ordering::SeqCst);
    let log = Arc::new(Quiet);
    let zone = TimeZone::fixed(tz::offset(9));
    let caller = Caller::within(log.clone(), Duration::from_secs(120));
    let jobs = Jobs::new(&path, Settings::Unset, zone.clone(), caller, log.clone()).unwrap();
    let config = Config {
        person: 1,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), Silent, log, events);
    bot.set_clock(Arc::new(Wall));
    bot.set_time_zone(zone);
    bot.set_look_ups(Arc::new(jobs.with_clock(|| Wall.now())));
    let looper = bot.clone();
    let task = tokio::spawn(async move { looper.look_up_loop().await });
    settle(90).await;
    task.abort();
    let messages = discord.messages.lock().unwrap().clone();
    assert_eq!(messages, ["frame 1", "card 2", "frame 1", PAGE]);
}
