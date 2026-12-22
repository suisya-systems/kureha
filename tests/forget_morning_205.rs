//! kureha#205: a forget empties the morning lists already sent, whose rows hold the subject and the
//! sender of a mail. The list is not made again. Its put-off buttons stay on the DM, since the text
//! to edit it to is gone; a press for an entry that is gone is answered so and changes nothing. A
//! mail forgotten while a list is being made is not in it.
//!
//! The bot runs on tokio's paused clock. All mail here is made up.

use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use kureha::bot::text::Text;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError,
    Outgoing, Source, forget,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 7;
const SUBJECT: &str = "春の旅行";
const SENDER: &str = "bob@example.com";

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("forget-morning-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    let c = store::open(&path).unwrap();
    // Mail 1 is forgotten later, mail 2 stays; each has an open matter.
    for (n, subject, from) in [(1, SUBJECT, SENDER), (2, "会議", "ann@example.com")] {
        let detail = serde_json::json!({
            "thread": format!("t{n}"), "from": from, "subject": subject,
            "date": "2026-12-20T08:00:00Z",
        });
        c.execute(
            "INSERT INTO source_observation
                 (account, source, source_ref, version, body, detail, observed_at)
             VALUES (1, 'mail', ?1, 'v1', 'hello', ?2, '2026-12-20T08:00:00Z')",
            params![format!("<m{n}@example.com>"), detail.to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                                 created_at)
             VALUES (1, 'needs_reply', ?1, ?2, 'open', 'ai', '2026-12-20T08:00:00Z')",
            params![subject, c.last_insert_rowid()],
        )
        .unwrap();
    }
    path
}

fn conn(path: &Path) -> Connection {
    let c = Connection::open(path).unwrap();
    c.busy_timeout(Duration::from_secs(10)).unwrap();
    c
}

fn forget_one(path: &Path) {
    forget::forget(
        &mut conn(path),
        1,
        "mail",
        "<m1@example.com>",
        Timestamp::now(),
    )
    .unwrap();
}

fn count(path: &Path, sql: &str) -> i64 {
    conn(path).query_row(sql, [], |r| r.get(0)).unwrap()
}

/// The notice rows, of any state, that hold `text`.
fn rows_with(path: &Path, text: &str) -> i64 {
    conn(path)
        .query_row(
            "SELECT count(*) FROM notice WHERE instr(body, ?1) > 0",
            [text],
            |r| r.get(0),
        )
        .unwrap()
}

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<Outgoing>>,
    edits: Mutex<Vec<String>>,
    followups: Mutex<Vec<String>>,
}

impl StandIn {
    /// The DMs that name a mail.
    fn lists(&self) -> Vec<Outgoing> {
        let mut all = self.sent.lock().unwrap().clone();
        all.retain(|m| m.text.contains("会議"));
        all
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push(msg);
        Ok(())
    }
    async fn send_note(&self, _: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        let mut sent = self.sent.lock().unwrap();
        sent.push(msg);
        Ok(Some(sent.len() as u64))
    }
    async fn edit(&self, _: u64, _: u64, msg: Outgoing) -> Result<(), String> {
        self.edits.lock().unwrap().push(msg.text);
        Ok(())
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

struct Ticking {
    base: Timestamp,
    start: tokio::time::Instant,
}

impl Clock for Ticking {
    fn now(&self) -> Timestamp {
        self.base + SignedDuration::try_from(self.start.elapsed()).unwrap()
    }
}

/// makiba's screen, with entry 7 while `pending`; a read forgets mail 1 first when `forgets` names
/// the database, once.
struct Screen {
    pending: AtomicBool,
    forgets: Mutex<Option<PathBuf>>,
}

impl Source for Screen {
    fn read(&self) -> Result<String, kureha::Error> {
        if let Some(path) = self.forgets.lock().unwrap().take() {
            forget_one(&path);
        }
        let entry = match self.pending.load(Ordering::SeqCst) {
            true => {
                r#"{"id": 7, "version": "v7", "task_id": "r1", "project": "p", "age_s": 60, "recommended_answer": "yes"}"#
            }
            false => "",
        };
        Ok(format!(
            r#"{{"interface": 3, "model": {{"answers": {{"entries": [{entry}]}}}}}}"#
        ))
    }
}

/// A bot whose clock starts just after the list time.
fn make_bot(path: &Path) -> (Bot<StandIn, NoModel>, Arc<StandIn>) {
    let discord = Arc::new(StandIn::default());
    let bot = Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        NoModel,
        Arc::new(Quiet),
        Arc::new(EventLog::open(path).unwrap()),
    );
    bot.set_clock(Arc::new(Ticking {
        base: "2026-12-20T09:01:00Z".parse().unwrap(),
        start: tokio::time::Instant::now(),
    }));
    bot.set_time_zone(TimeZone::UTC);
    bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    (bot, discord)
}

async fn a_while() {
    tokio::time::sleep(Duration::from_secs(600)).await;
}

#[tokio::test(start_paused = true)]
async fn a_sent_morning_list_is_emptied_and_its_buttons_do_nothing_harmful() {
    let path = db("sent");
    let (bot, discord) = make_bot(&path);
    let screen = Arc::new(Screen {
        pending: AtomicBool::new(true),
        forgets: Mutex::new(None),
    });
    let mut c = store::open(&path).unwrap();
    assert_eq!(bot.announce_pending(&screen, &mut c).await.unwrap(), 1);
    let (looper, source) = (bot.clone(), screen.clone());
    let running = tokio::spawn(async move { looper.morning_loop(source).await });
    a_while().await;
    let lists = discord.lists();
    assert_eq!(lists.len(), 1, "{lists:?}");
    assert!(lists[0].text.contains(SUBJECT), "{lists:?}");
    assert_eq!(lists[0].buttons.len(), 2, "{lists:?}");
    assert_eq!(
        (rows_with(&path, SUBJECT), rows_with(&path, SENDER)),
        (1, 1)
    );

    forget_one(&path);
    assert_eq!(
        (rows_with(&path, SUBJECT), rows_with(&path, SENDER)),
        (0, 0)
    );
    assert_eq!(
        count(&path, "SELECT count(*) FROM notice WHERE state = 'dropped'"),
        0
    );
    // It is not made again.
    a_while().await;
    assert_eq!(discord.lists().len(), 1);

    // The entry goes: the pending DM loses its buttons, the emptied list is not edited.
    screen.pending.store(false, Ordering::SeqCst);
    bot.announce_pending(&screen, &mut c).await.unwrap();
    a_while().await;
    let edits = discord.edits.lock().unwrap().clone();
    assert_eq!(edits.len(), 1, "{edits:?}");
    assert!(!edits[0].is_empty());

    // A press on each button left there says the entry is gone, and writes nothing but that the
    // person pressed it (kureha#234).
    let acts = "SELECT count(*) FROM event WHERE kind = 'person_act'";
    let others = "SELECT count(*) FROM event WHERE kind <> 'person_act'";
    let (acts_before, others_before) = (count(&path, acts), count(&path, others));
    for (n, button) in lists[0].buttons.iter().enumerate() {
        bot.handle(Incoming::Button {
            author: PERSON,
            guild: None,
            channel: 1000 + PERSON,
            interaction: InteractionRef {
                id: 900 + n as u64,
                token: "t".into(),
            },
            custom_id: button.custom_id.clone(),
        })
        .await
        .unwrap();
    }
    a_while().await;
    running.abort();
    assert_eq!(
        *discord.followups.lock().unwrap(),
        vec![Text::LaterGone.render(); 2]
    );
    assert_eq!(count(&path, "SELECT count(*) FROM promise"), 0);
    assert_eq!(count(&path, others), others_before);
    assert_eq!(count(&path, acts), acts_before + 2);
    assert_eq!(discord.edits.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_mail_forgotten_while_a_list_is_made_is_not_in_it() {
    let path = db("meanwhile");
    let (bot, discord) = make_bot(&path);
    // The list's mail is read before makiba is: the forget comes between.
    let screen = Arc::new(Screen {
        pending: AtomicBool::new(false),
        forgets: Mutex::new(Some(path.clone())),
    });
    let running = tokio::spawn(async move { bot.morning_loop(screen).await });
    a_while().await;
    running.abort();
    let lists = discord.lists();
    assert_eq!(lists.len(), 1, "{lists:?}");
    assert!(!lists[0].text.contains(SUBJECT), "{lists:?}");
    assert_eq!(rows_with(&path, SUBJECT), 0);
}
