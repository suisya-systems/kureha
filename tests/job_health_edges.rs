//! Edges of kureha#321's DMs (`tests/job_health.rs`): a warning that nothing is left to ask for, one
//! that Discord takes after that, and a DM whose mark the record refuses.
//!
//! The desk is a shell script that prints what a test puts beside it. No case needs a port.

use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::bot::desk::{self, Caller, Settings};
use kureha::bot::job::Jobs;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing, gate,
};
use kureha::store::{self, EventLog};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

const WHO: &str = include_str!("fixtures/desk/who.json");
const ASKED: &str = include_str!("fixtures/desk/ask-waiting.json");
const WAITING: &str = include_str!("fixtures/desk/show-waiting.json");
const DONE: &str = include_str!("fixtures/desk/show-done.json");
const ENDED: &str = include_str!("fixtures/desk/show-cancelled.json");

const PERSON: u64 = 1;
const DM: u64 = 1001;

#[derive(Default)]
struct StandIn {
    messages: Mutex<Vec<(String, Vec<String>)>>,
    /// The next DM about the desk waits until [`StandIn::go`], and is then taken.
    holds: AtomicBool,
    go: Notify,
}

fn is_ours(text: &str) -> bool {
    !text.contains("調べもの #")
        && (text.starts_with("調べもの係の")
            || text.starts_with("調べものは、いま使えません（ほかの機能"))
}

fn words(parts: &Value, text: &mut String, buttons: &mut Vec<String>) {
    for p in parts.as_array().into_iter().flatten() {
        if let Some(content) = p["content"].as_str() {
            text.push_str(content);
        }
        if p["type"] == 2 {
            buttons.push(p["custom_id"].as_str().unwrap().to_string());
        }
        words(&p["components"], text, buttons);
    }
}

impl StandIn {
    async fn take(&self, text: String, buttons: Vec<String>) -> Option<u64> {
        if is_ours(&text) && self.holds.swap(false, Ordering::SeqCst) {
            self.go.notified().await;
        }
        let mut messages = self.messages.lock().unwrap();
        messages.push((text, buttons));
        Some(messages.len() as u64)
    }

    async fn laid(&self, msg: &Laid) -> Option<u64> {
        let (mut text, mut buttons) = (String::new(), Vec::new());
        words(&msg.components, &mut text, &mut buttons);
        self.take(text, buttons).await
    }

    async fn plain(&self, msg: Outgoing) -> Option<u64> {
        let buttons = msg.buttons.into_iter().map(|b| b.custom_id).collect();
        self.take(msg.text, buttons).await
    }

    /// The first words of each DM about the desk.
    fn ours(&self) -> Vec<String> {
        let all = self.messages.lock().unwrap();
        all.iter()
            .filter(|m| is_ours(&m.0))
            .map(|m| m.0.chars().take(12).collect())
            .collect()
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.plain(msg).await;
        Ok(())
    }
    async fn send_note(&self, _: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        Ok(self.plain(msg).await)
    }
    async fn edit(&self, _: u64, _: u64, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        self.laid(&msg).await;
        Ok(())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        Ok(self.laid(&msg).await)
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

#[derive(Clone, Default)]
struct Quiet;

impl Model for Quiet {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok("an answer".to_string())
    }
}

impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Wall(Arc<Mutex<Timestamp>>);

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

struct Rig {
    root: PathBuf,
    now: Arc<Mutex<Timestamp>>,
    discord: Arc<StandIn>,
    jobs: Arc<Jobs>,
    bot: Bot<StandIn, Quiet>,
}

/// A run of the bot with its loops, on a new record; `cost` is the cost limit of a look-up, and
/// `sql` runs on the record before.
async fn rig(name: &str, cost: &str, sql: &str) -> Rig {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("job-health-edges-{name}"));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("desk");
    std::fs::create_dir_all(&dir).unwrap();
    let text = format!(
        "#!/bin/sh\ncd '{}' || exit 9\ncat > /dev/null\ncat \"$1\"\n",
        dir.display()
    );
    std::fs::write(dir.join("new"), text).unwrap();
    let mode = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(dir.join("new"), mode).unwrap();
    std::fs::rename(dir.join("new"), dir.join("desk")).unwrap();
    for (verb, answer) in [("who", WHO), ("ask", ASKED), ("show", WAITING)] {
        std::fs::write(dir.join(verb), answer).unwrap();
    }
    let path = root.join("kureha.db");
    let conn = store::open(&path).unwrap();
    conn.execute(
        "INSERT INTO desk_folder (account, path, at)
         VALUES (1, '/home/example/.local/share/shirabe', '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();
    conn.execute_batch(sql).unwrap();
    let command = json!([dir.join("desk").display().to_string()]).to_string();
    let set = [
        (desk::COMMAND, command.as_str()),
        (desk::JOB_MINUTES, "20"),
        (desk::JOB_COST, cost),
        (desk::WAIT_HOURS, "24"),
        (desk::MONTH_COST, "30.00"),
        (desk::CURRENCY, "USD"),
        (desk::STOP_WORK_MINUTES, "30"),
        (desk::STOP_HOURS, "26"),
    ];
    let get = |name: &str| {
        set.iter()
            .find(|s| s.0 == name)
            .map(|s| OsString::from(s.1))
    };
    let settings: Settings = desk::read(&get, "2026-12-26T05:05:00Z".parse().unwrap());
    let now: Arc<Mutex<Timestamp>> = Arc::new(Mutex::new("2026-12-26T05:05:00Z".parse().unwrap()));
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let zone = TimeZone::fixed(tz::offset(9));
    let caller = Caller::within(Arc::new(Quiet), Duration::from_secs(120));
    let jobs = Jobs::new(&path, settings, zone.clone(), caller, Arc::new(Quiet)).unwrap();
    let clock = now.clone();
    let jobs = Arc::new(jobs.with_clock(move || *clock.lock().unwrap()));
    let events = Arc::new(EventLog::open(&path).unwrap());
    let discord: Arc<StandIn> = Arc::default();
    let bot = Bot::with_events(config, discord.clone(), Quiet, Arc::new(Quiet), events);
    bot.set_clock(Arc::new(Wall(now.clone())));
    bot.set_time_zone(zone);
    bot.set_unreadable_limit(Duration::from_secs(120));
    bot.set_look_ups(jobs.clone());
    let looper = bot.clone();
    tokio::spawn(async move { looper.look_up_loop().await });
    tokio::spawn(gate::run(bot.clone()));
    settle(3).await;
    Rig {
        root,
        now,
        discord,
        jobs,
        bot,
    }
}

/// Lets `secs` of the paused clock pass; the blocking pool gets a real moment at each.
async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2))).await;
    }
}

impl Rig {
    async fn say(&self, text: &str) {
        let message = Incoming::Message {
            channel: DM,
            guild: None,
            author: PERSON,
            text: text.into(),
        };
        self.bot.handle(message).await.unwrap();
        settle(3).await;
    }

    /// Asks for a look-up and hands it over by the card's first button.
    async fn hand_over(&self) {
        self.say("調べて：灯台の高さ").await;
        let custom_id = {
            let all = self.discord.messages.lock().unwrap();
            let card = all.iter().rev().find(|m| m.0.contains("**調べもの #"));
            card.expect("no card").1[0].clone()
        };
        let press = Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id: 1,
                token: "t".to_string(),
            },
            custom_id,
        };
        self.bot.handle(press).await.unwrap();
        settle(3).await;
    }

    /// 31 seconds later `verb` answers `answer`, with the service last alive `age` seconds before.
    async fn pass(&self, verb: &str, answer: &str, age: Option<i64>) {
        *self.now.lock().unwrap() += SignedDuration::from_secs(31);
        let mut answer = answer.to_string();
        if let Some(age) = age {
            let at = self.now.lock().unwrap().as_second() - age;
            let mut all: Value = serde_json::from_str(&answer).unwrap();
            all["job"]["runner_seen_at"] = json!(at);
            answer = all.to_string();
        }
        std::fs::write(self.root.join("desk").join(verb), answer).unwrap();
        let jobs = self.jobs.clone();
        let look = move || {
            for thread in jobs.pass().unwrap() {
                thread.join().unwrap();
            }
        };
        tokio::task::spawn_blocking(look).await.unwrap();
        settle(3).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_final_answer_voids_the_warning_before_any_other_look_at_the_jobs() {
    let rig = rig("final", "1.00", "").await;
    rig.hand_over().await;
    rig.say("停止").await;
    let mut not_final: Value = serde_json::from_str(ENDED).unwrap();
    not_final["job"]["cost_final"] = json!(false);
    rig.pass("cancel", &not_final.to_string(), Some(500)).await;
    // An ended job is asked about hourly. This answer confirms that the service does not run, and
    // leaves nothing to ask.
    *rig.now.lock().unwrap() += SignedDuration::from_secs(3700);
    rig.pass("show", ENDED, Some(500)).await;
    let final_cost: i64 = store::open(&rig.root.join("kureha.db"))
        .unwrap()
        .query_row("SELECT cost_final FROM job", [], |r| r.get(0))
        .unwrap();
    assert_eq!(final_cost, 1);
    rig.say("再開").await;
    settle(60).await;
    assert_eq!(rig.discord.ours(), [""; 0]);
}

#[tokio::test(start_paused = true)]
async fn a_warning_taken_after_the_job_ended_still_has_its_recovery() {
    let rig = rig("in-flight", "1.00", "").await;
    rig.hand_over().await;
    rig.discord.holds.store(true, Ordering::SeqCst);
    for _ in 0..5 {
        rig.pass("show", "nonsense", None).await;
    }
    rig.pass("show", DONE, None).await;
    // Nothing is left to ask about from here on.
    rig.pass("show", DONE, None).await;
    assert_eq!(rig.discord.ours(), [""; 0]);
    rig.discord.go.notify_one();
    settle(60).await;
    assert_eq!(rig.discord.ours().len(), 2, "{:?}", rig.discord.ours());
}

#[tokio::test(start_paused = true)]
async fn a_stop_before_the_refused_mark_is_written_sends_no_second_dm() {
    let refuses = "CREATE TRIGGER fails BEFORE UPDATE ON notice WHEN NEW.state = 'sent'
                   BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;";
    let rig = rig("unmarked-stop", "0", refuses).await;
    assert_eq!(rig.discord.ours().len(), 1);
    rig.say("停止").await;
    rig.say("再開").await;
    settle(30).await;
    assert_eq!(rig.discord.ours().len(), 1, "while the mark is refused");
    let conn = store::open(&rig.root.join("kureha.db")).unwrap();
    conn.execute_batch("DROP TRIGGER fails;").unwrap();
    settle(30).await;
    assert_eq!(rig.discord.ours().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_dm_whose_mark_the_record_refuses_is_not_sent_again() {
    let refuses = "CREATE TRIGGER fails BEFORE UPDATE ON notice WHEN NEW.state = 'sent'
                   BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;";
    let rig = rig("unmarked", "0", refuses).await;
    settle(60).await;
    assert_eq!(rig.discord.ours().len(), 1);
    let conn = store::open(&rig.root.join("kureha.db")).unwrap();
    conn.execute_batch("DROP TRIGGER fails;").unwrap();
    settle(60).await;
    assert_eq!(rig.discord.ours().len(), 1);
    let sent: i64 = conn
        .query_row(
            "SELECT count(*) FROM notice WHERE state = 'sent'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sent, 1);
}
