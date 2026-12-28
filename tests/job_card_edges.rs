//! kureha#319, beside `job_card.rs`: a card whose message is to be given up and is not yet, what a press
//! says when a stop holds as well or its task breaks off, and a desk that was never set. Stand-ins only; every text is made up; no case needs a port.

use jiff::Timestamp;
use jiff::tz::{self, TimeZone};
use kureha::bot::desk::{Caller, Limits, Settings};
use kureha::bot::job::Jobs;
use kureha::bot::no_model::Why;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

const WHO: &str = include_str!("fixtures/desk/who.json");
const WAITING: &str = include_str!("fixtures/desk/ask-waiting.json");
/// The folder of the captures.
const F: &str = "/home/example/.local/share/shirabe";
const DM: u64 = 1001;
const TAKE: &str = "kureha:lookup:take:";
const NO: &str = "kureha:lookup:no:";
const ALREADY: &str = "この調べものは、もう押されています。いまの状態はカードにあります。";
const OLD: &str = "このボタンはもう使えません。いちばん新しいカードのボタンを押してください。";

/// Longer than the loop sleeps.
const WAKE: u64 = 32;

#[derive(Default)]
struct StandIn {
    /// The cards sent, as their components.
    cards: Mutex<Vec<String>>,
    replies: Mutex<Vec<String>>,
    /// The next edit gets no clear answer.
    edit_fails: AtomicBool,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn send_laid(&self, _: u64, _: Laid) -> Result<(), LaidError> {
        Ok(())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let mut cards = self.cards.lock().unwrap();
        cards.push(msg.components.to_string());
        Ok(Some(cards.len() as u64))
    }
    async fn edit_laid(&self, _: u64, _: u64, _: Laid) -> Result<(), LaidError> {
        match self.edit_fails.swap(false, Ordering::SeqCst) {
            true => Err(LaidError::Failed("no answer".to_string())),
            false => Ok(()),
        }
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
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

struct Rig {
    root: PathBuf,
    discord: Arc<StandIn>,
    bot: Bot<StandIn, Silent>,
    task: JoinHandle<()>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn on(root: &std::path::Path) -> Settings {
    Settings::On {
        command: vec![root.join("desk").display().to_string()],
        limits: Limits {
            job_minutes: 20,
            job_cost_micros: 1_000_000,
            wait_hours: 24,
            month_cost_micros: 30_000_000,
            currency: "USD".to_string(),
            stop_work_minutes: 30,
            stop_hours: 26,
        },
    }
}

fn rig(name: &str) -> Rig {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("job-card-edges-{name}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("who"), WHO).unwrap();
    std::fs::write(root.join("ask"), WAITING).unwrap();
    // Notes each verb and prints the answer it has for it. Written under another name: no other
    // test's child holds the command open for writing.
    let text = format!(
        "#!/bin/sh\ncd '{}' || exit 9\necho \"$1\" >> runs\ncat > /dev/null\n\
         [ \"$1\" = ask ] && : > asked\ncat \"$1\"\n",
        root.display()
    );
    std::fs::write(root.join("new"), text).unwrap();
    let mode = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(root.join("new"), mode).unwrap();
    std::fs::rename(root.join("new"), root.join("desk")).unwrap();
    let conn = store::open(&root.join("kureha.db")).unwrap();
    conn.execute(
        "INSERT INTO desk_folder (account, path, at) VALUES (1, ?1, '2026-01-01T00:00:00Z')",
        [F],
    )
    .unwrap();
    let settings = on(&root);
    start(root, Arc::default(), settings)
}

fn start(root: PathBuf, discord: Arc<StandIn>, settings: Settings) -> Rig {
    let path = root.join("kureha.db");
    let log = Arc::new(Quiet);
    let config = Config {
        person: 1,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let zone = TimeZone::fixed(tz::offset(9));
    // The deadline of a call: only a hang reaches it.
    let caller = Caller::within(log.clone(), Duration::from_secs(120));
    let jobs = Jobs::new(&path, settings, zone.clone(), caller, log.clone()).unwrap();
    // While `breaks` is there, the first look at the clock after an `ask` ran panics, once.
    let (breaks, asked) = (root.join("breaks"), root.join("asked"));
    let jobs = Arc::new(jobs.with_clock(move || {
        if asked.exists() && std::fs::remove_file(&breaks).is_ok() {
            panic!("a made-up fault");
        }
        Wall.now()
    }));
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), Silent, log, events);
    bot.set_clock(Arc::new(Wall));
    bot.set_time_zone(zone);
    bot.set_look_ups(jobs);
    let looper = bot.clone();
    let task = tokio::spawn(async move { looper.look_up_loop().await });
    Rig {
        root,
        discord,
        bot,
        task,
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
    async fn restart(self, settings: impl FnOnce(&Rig) -> Settings) -> Rig {
        let (root, discord, settings) = (self.root.clone(), self.discord.clone(), settings(&self));
        drop(self);
        settle(1).await;
        let rig = start(root, discord, settings);
        settle(2).await;
        rig
    }

    async fn say(&self, text: &str) {
        let message = Incoming::Message {
            channel: DM,
            guild: None,
            author: 1,
            text: text.into(),
        };
        self.bot.handle(message).await.unwrap();
        settle(2).await;
    }

    /// Presses and gives the one reply, if any.
    async fn press(&self, custom_id: &str) -> Option<String> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::SeqCst);
        let press = Incoming::Button {
            author: 1,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id,
                token: format!("t{id}"),
            },
            custom_id: custom_id.to_string(),
        };
        self.bot.handle(press).await.unwrap();
        settle(2).await;
        let mut replies = std::mem::take(&mut *self.discord.replies.lock().unwrap());
        assert!(replies.len() <= 1, "{replies:?}");
        replies.pop()
    }

    fn cards(&self) -> usize {
        self.discord.cards.lock().unwrap().len()
    }

    /// The id of the newest card's button that begins with `prefix`.
    fn id(&self, prefix: &str) -> String {
        let cards = self.discord.cards.lock().unwrap();
        let card = cards.last().expect("no card");
        let from = card.find(prefix).expect("no such button");
        let id = &card[from..];
        id[..id.find('"').unwrap()].to_string()
    }

    fn runs(&self, verb: &str) -> usize {
        let runs = std::fs::read_to_string(self.root.join("runs")).unwrap_or_default();
        runs.lines().filter(|l| *l == verb).count()
    }

    fn db(&self) -> Connection {
        store::open(&self.root.join("kureha.db")).unwrap()
    }

    fn sql(&self, sql: &str) {
        self.db().execute_batch(sql).unwrap();
    }

    /// No message can be given up from here on; every other write goes through.
    fn keeps_messages(&self) {
        self.sql(
            "CREATE TRIGGER fails BEFORE UPDATE ON job_card
             WHEN OLD.message_id IS NOT NULL AND NEW.message_id IS NULL
             BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;",
        );
    }

    fn state(&self) -> String {
        let db = self.db();
        db.query_row("SELECT state FROM job", [], |r| r.get(0))
            .unwrap()
    }

    /// The old card's buttons do nothing; once the write goes through, a new card's do.
    async fn only_a_new_card_counts(&self, take: &str, no: &str) {
        assert_eq!(self.press(take).await.as_deref(), Some(OLD));
        assert_eq!(self.press(no).await.as_deref(), Some(OLD));
        assert_eq!((self.runs("ask"), self.cards()), (0, 1));
        assert_eq!(self.state(), "offered");

        self.sql("DROP TRIGGER fails;");
        settle(WAKE).await;
        assert_eq!(self.cards(), 2);
        assert_eq!(self.press(take).await.as_deref(), Some(OLD));
        assert_eq!(self.runs("ask"), 0);
        assert_eq!(self.press(&self.id(TAKE)).await, None);
        assert_eq!(self.runs("ask"), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_message_that_could_not_be_given_up_yet_has_dead_buttons() {
    let r = rig("lost");
    r.say("調べて：灯台の高さ").await;
    let (take, no) = (r.id(TAKE), r.id(NO));
    r.keeps_messages();
    // The card is to show something else, and the edit gets no clear answer.
    r.discord.edit_fails.store(true, Ordering::SeqCst);
    r.sql("UPDATE job_card SET note = 'x', note_at = '2026-12-26T05:05:00Z';");
    settle(WAKE).await;
    assert!(!r.discord.edit_fails.load(Ordering::SeqCst), "it was asked");
    r.only_a_new_card_counts(&take, &no).await;
}

#[tokio::test(start_paused = true)]
async fn an_edit_an_earlier_run_left_open_has_dead_buttons_from_the_start() {
    let r = rig("cut");
    r.say("調べて：灯台の高さ").await;
    let (take, no) = (r.id(TAKE), r.id(NO));
    r.keeps_messages();
    // As the end of a run leaves it between an edit and its answer.
    r.sql("UPDATE job_card SET drawn = NULL;");
    let r = r.restart(|r| on(&r.root)).await;
    r.only_a_new_card_counts(&take, &no).await;
}

#[tokio::test(start_paused = true)]
async fn with_the_desk_never_set_nothing_of_a_look_up_happens() {
    let r = rig("never");
    let r = r.restart(|_| Settings::Unset).await;
    r.say("調べて：灯台の高さ").await;
    settle(WAKE).await;
    let rows = |table: &str| -> i64 {
        let sql = format!("SELECT count(*) FROM {table}");
        r.db().query_row(&sql, [], |r| r.get(0)).unwrap()
    };
    assert_eq!((r.cards(), rows("job"), rows("job_card")), (0, 0, 0));
    assert!(!r.root.join("runs").exists(), "the desk was started");
}

/// kureha#373: a stop and a resume between a message's arrival and the look whether it asks for a look-up.
#[tokio::test(start_paused = true)]
async fn a_stop_right_after_the_arrival_holds_a_look_up_also_with_a_resume() {
    use kureha::bot::request::{NotStarted, Receiver, Waiting, Words};

    /// Its words are asked for in between; the stop and the resume are done there, once.
    struct Between(Arc<Children>, AtomicBool);

    impl Receiver for Between {
        fn words(&self) -> Words {
            if !self.1.swap(true, Ordering::SeqCst) {
                self.0.set_open(false);
                self.0.set_open(true);
            }
            let word = |w: &str| w.to_string();
            Words {
                word: word("desk"),
                name: word("机"),
                then: word("読みます。"),
                care: word("見てください。"),
            }
        }
        fn start(
            &self,
            _: &str,
            _: &str,
            _: &mut dyn FnMut() -> bool,
        ) -> Result<Box<dyn Waiting>, NotStarted> {
            unreachable!("no request for new work is made here")
        }
    }

    let r = rig("arrival");
    let between = Between(r.bot.children().clone(), AtomicBool::new(false));
    r.bot.set_receiver(Some(Arc::new(between)));
    let jobs = || -> i64 {
        let db = r.db();
        db.query_row("SELECT count(*) FROM job", [], |r| r.get(0))
            .unwrap()
    };
    r.say("調べて：灯台の高さ").await;
    assert_eq!((r.cards(), jobs()), (0, 0));
    // The next one gets its card.
    r.say("調べて：灯台の高さ").await;
    assert_eq!((r.cards(), jobs()), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn a_press_that_breaks_off_after_the_start_points_to_the_card() {
    let r = rig("breaks");
    r.say("調べて：灯台の高さ").await;
    let take = r.id(TAKE);
    std::fs::write(r.root.join("breaks"), "").unwrap();
    assert_eq!(r.press(&take).await.as_deref(), Some(ALREADY));
    assert!(!r.root.join("breaks").exists(), "it broke off");
    assert_eq!(r.press(&take).await.as_deref(), Some(ALREADY));
    assert_eq!(r.runs("ask"), 1);
}

#[tokio::test(start_paused = true)]
async fn what_holds_for_the_whole_run_is_told_before_a_stop() {
    let r = rig("off-and-stopped");
    r.say("調べて：灯台の高さ").await;
    let take = r.id(TAKE);
    let r = r.restart(|_| Settings::Unset).await;
    r.say("停止").await;
    let words = r.press(&take).await.unwrap_or_default();
    assert!(words.contains("KUREHA_DESK がありません"), "{words}");
    assert_eq!((r.runs("who"), r.runs("ask")), (1, 0));

    let r = rig("no-model-and-stopped");
    r.say("調べて：灯台の高さ").await;
    r.bot.children().set_no_model(Why::NotThere);
    r.say("停止").await;
    let words = r.press(&r.id(TAKE)).await.unwrap_or_default();
    assert!(words.contains("KUREHA_DESK_DIR に書いた場所に"), "{words}");
    assert_eq!((r.runs("who"), r.runs("ask")), (1, 0));
}
