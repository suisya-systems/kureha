//! A stop word that is read back from the DM at a new session ends the look-ups outside as one that
//! arrives does (kureha#324), and the same word ends and tells them once, whichever way it came first.
//!
//! Driven through `Bot::handle_message`, `Bot::new_session`, `Jobs::pass` and the record, with stand-ins
//! for Discord and the model. The desk is a shell script that prints what `tests/fixtures/desk/` holds.
//! Every text is made up; no case needs a port.

use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::bot::desk::{self, Caller, Settings};
use kureha::bot::job::Jobs;
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError, Outgoing,
    Past,
};
use kureha::store::{self, EventLog};
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const CANCEL_WORKING: &str = include_str!("fixtures/desk/cancel-working.json");

const LATE: &str = "に送られた停止の言葉を、つながっていなかったため、遅れて受け取りました。";
const ENDS: &str = "外に頼んだ調べもの1件の中止を、調べもの係に頼みます。";
const ENDED: &str = "調べもの #1：停止で中止しました。ページは送りません。";

/// A job that the desk of the captures has.
const JOB: &str =
    "INSERT INTO job (account, key, request, state, made_at, minutes, cost_limit_micros,
         currency, wait_hours, stop_work_minutes, stop_hours, desk, folder, command, called_at,
         wait_from, taken, worked_seconds, cost_micros, cost_final, asked_no)
     VALUES (1, 'k', 'r', 'open', '2026-12-26T05:00:00Z', 20, 1000000, 'USD', 24, 30, 26,
         '0123456789abcdef0123456789abcdef', '/home/example/.local/share/shirabe', ?1,
         '2026-12-26T05:00:00Z', '2026-12-26T05:00:00Z', 1, 0, 0, 0, 0)";

/// The DM: what the person sent, and what kureha sent.
#[derive(Default)]
struct StandIn {
    past: Mutex<Vec<Past>>,
    sent: Mutex<Vec<String>>,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn newest_messages(&self, _: u64, _: Option<u64>) -> Result<Vec<Past>, String> {
        Ok(self.past.lock().unwrap().clone())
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

fn settings(command: &Path) -> Settings {
    let command = serde_json::json!([command]).to_string();
    let own = [
        (desk::COMMAND, command.as_str()),
        (desk::JOB_MINUTES, "20"),
        (desk::JOB_COST, "1.00"),
        (desk::WAIT_HOURS, "24"),
        (desk::MONTH_COST, "30.00"),
        (desk::CURRENCY, "USD"),
        (desk::STOP_WORK_MINUTES, "30"),
        (desk::STOP_HOURS, "26"),
    ];
    let get = |name: &str| -> Option<OsString> {
        let own = own.iter().find(|o| o.0 == name);
        own.map(|o| o.1.into())
    };
    desk::read(&get, "2026-12-26T05:05:00Z".parse().unwrap())
}

struct Rig {
    root: PathBuf,
    now: Arc<Mutex<Timestamp>>,
    discord: Arc<StandIn>,
    bot: Bot<StandIn, Silent>,
    jobs: Arc<Jobs>,
}

/// The first run, with one job under way.
fn rig(name: &str) -> Rig {
    let root =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("job-stop-read-back-{name}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("cancel"), CANCEL_WORKING).unwrap();
    // It notes its verb and prints the answer it has for it; without one it fails.
    let script = format!(
        "#!/bin/sh\ncd '{}' || exit 9\ncat > /dev/null\necho \"$1\" >> runs\ncat \"$1\"\n",
        root.display()
    );
    // Written under another name: no other test's child holds the command open for writing.
    std::fs::write(root.join("new"), script).unwrap();
    let mode = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(root.join("new"), mode).unwrap();
    std::fs::rename(root.join("new"), root.join("desk")).unwrap();
    let command = serde_json::json!([root.join("desk")]).to_string();
    let conn = store::open(&root.join("kureha.db")).unwrap();
    conn.execute(JOB, [command]).unwrap();
    let now = "2026-12-26T05:05:00Z".parse().unwrap();
    start(root, Arc::new(Mutex::new(now)), Arc::default())
}

/// A run of the bot. The thread that follows the jobs is the test's own [`Rig::pass`].
fn start(root: PathBuf, now: Arc<Mutex<Timestamp>>, discord: Arc<StandIn>) -> Rig {
    let (path, log) = (root.join("kureha.db"), Arc::new(Quiet));
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(1_000_000),
        stop_limit: Duration::from_secs(5),
    };
    let zone = TimeZone::fixed(tz::offset(9));
    // The deadline of a call: only a hang reaches it.
    let caller = Caller::within(log.clone(), Duration::from_secs(120));
    let set = settings(&root.join("desk"));
    let jobs = Jobs::new(&path, set, zone.clone(), caller, log.clone()).unwrap();
    let clock = now.clone();
    let jobs = Arc::new(jobs.with_clock(move || *clock.lock().unwrap()));
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), Silent, log, events);
    bot.set_time_zone(zone);
    bot.set_look_ups(jobs.clone());
    Rig {
        root,
        now,
        discord,
        bot,
        jobs,
    }
}

/// An id that Discord gives `seconds` after a fixed moment.
fn id(seconds: u64) -> u64 {
    (1_000_000 + seconds * 1_000) << 22
}

impl Rig {
    /// The person sends `text`; kureha is not connected.
    fn sends(&self, seconds: u64, text: &str) {
        self.discord.past.lock().unwrap().push(Past {
            id: id(seconds),
            author: PERSON,
            text: text.into(),
            edited: false,
        });
    }

    /// The message of that moment arrives, and is dealt with.
    async fn arrives(&self, seconds: u64, text: &str) {
        let message = Incoming::Message {
            author: PERSON,
            guild: None,
            channel: DM,
            text: text.into(),
        };
        self.bot.handle_message(id(seconds), message).await.unwrap();
    }

    /// A new session, and its look back at the DM.
    async fn session(&self) {
        self.bot.new_session().await.unwrap();
    }

    /// The next look of the thread that follows the jobs.
    fn pass(&self) {
        *self.now.lock().unwrap() += SignedDuration::from_secs(31);
        for thread in self.jobs.pass().unwrap() {
            thread.join().unwrap();
        }
    }

    /// The state of the job, whether it is marked as ended, and how often the desk was asked to cancel.
    fn job(&self) -> (String, bool, usize) {
        let conn = store::open(&self.root.join("kureha.db")).unwrap();
        let sql = "SELECT state, cancel_asked_at IS NOT NULL FROM job";
        let row = conn.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?)));
        let (state, marked) = row.unwrap();
        let runs = std::fs::read_to_string(self.root.join("runs")).unwrap_or_default();
        let cancels = runs.lines().filter(|verb| *verb == "cancel").count();
        (state, marked, cancels)
    }

    /// How many messages kureha sent, and how many of them say `words`.
    fn sent(&self, words: &str) -> (usize, usize) {
        let sent = self.discord.sent.lock().unwrap();
        let saying = sent.iter().filter(|m| m.contains(words)).count();
        (sent.len(), saying)
    }
}

/// The stop word of second 10 with a job under way; `heard`: it arrives before the session that reads it
/// back, otherwise after it.
async fn ends_once(name: &str, heard: bool) {
    let r = rig(name);
    r.sends(10, "停止");
    if heard {
        r.arrives(10, "停止").await;
    }
    r.session().await;
    assert!(!r.bot.children().is_open());
    assert_eq!(r.job(), ("open".to_string(), true, 0), "marked");
    assert_eq!(r.sent(ENDS), (1, 1));
    assert_eq!(r.sent(LATE), (1, usize::from(!heard)));
    r.pass();
    let over = ("cancelled".to_string(), true, 1);
    assert_eq!(r.job(), over);

    // The same word again is no second stop.
    if !heard {
        r.arrives(10, "停止").await;
    }
    r.session().await;
    r.pass();
    assert_eq!(r.job(), over);
    assert_eq!(r.sent(ENDS), (1, 1));

    // The resume tells of it once; no later session and no later run does.
    r.sends(20, "再開");
    r.arrives(20, "再開").await;
    assert_eq!(r.sent(ENDED), (2, 1));
    r.session().await;
    let r = start(r.root, r.now, r.discord);
    r.session().await;
    r.pass();
    assert!(r.bot.children().is_open());
    assert_eq!(r.sent(ENDED), (2, 1));
    assert_eq!(r.job(), over);
}

#[tokio::test]
async fn a_stop_that_is_read_back_ends_the_look_up_once() {
    ends_once("found", false).await;
}

#[tokio::test]
async fn a_stop_that_was_heard_ends_it_once_though_it_is_read_back() {
    ends_once("heard", true).await;
}
