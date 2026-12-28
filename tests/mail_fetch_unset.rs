//! kureha#361: what stands beside `mail_fetch_status.rs`. kureha itself knows no host and no
//! permission of Google's; mail in the form an outside program is to write it
//! (`docs/google-read.md`, section 2) is read as any mail is; and a DM about a time that stands
//! still never gives a reason that no longer holds, also when the status file stops naming a good
//! fetch or the record cannot be asked. That the DM about 24 hours without new mail still comes with
//! no status file is held by `mail_silent.rs`.
//!
//! Time is paused, and each wait is on a mark; the time cap only catches a hang. All samples are
//! made up.

use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use kureha::bot::awaited::Settings;
use kureha::bot::{Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Outgoing, awaited, connector, mail, mail_fetch, needs_reply};
use kureha::store::{self, EventLog};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);
const STALE: &str = "メールを、しばらく取ってこられていません";
const UNREACHABLE: &str = "メールのサービスにつながりませんでした。";
const SIGNED_OUT: &str = "メールのアカウントにログインできませんでした。";
const NOT_KNOWN: &str = "理由は分かっていません。";

fn rust_files(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            into.push(path);
        }
    }
}

#[test]
fn the_source_names_no_host_and_no_permission_of_google() {
    let mut files = Vec::new();
    rust_files(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    assert!(files.len() > 50, "the search of src/ found {}", files.len());
    for path in files {
        let text = std::fs::read_to_string(&path).unwrap().to_lowercase();
        for name in ["googleapis", "google.com", "gmail", "gwscli"] {
            assert!(!text.contains(name), "{} names {name}", path.display());
        }
    }
}

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<String>>,
    refuse: AtomicBool,
    refused: AtomicUsize,
}

impl StandIn {
    fn stale(&self) -> Vec<String> {
        let sent = self.sent.lock().unwrap();
        sent.iter().filter(|t| t.contains(STALE)).cloned().collect()
    }
}

impl Discord for StandIn {
    async fn send(&self, _channel: u64, msg: Outgoing) -> Result<(), String> {
        if self.refuse.load(Ordering::SeqCst) {
            self.refused.fetch_add(1, Ordering::SeqCst);
            return Err("refused".into());
        }
        self.sent.lock().unwrap().push(msg.text);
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
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
}

/// A model that says every thread needs a reply, and keeps what it was asked.
#[derive(Clone, Default)]
struct Yes(Arc<Mutex<Vec<String>>>);
impl Model for Yes {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.0.lock().unwrap().push(prompt);
        Ok(r#"{"needs_reply": true}"#.to_string())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct At(Mutex<Timestamp>);
impl Clock for At {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

fn t0() -> Timestamp {
    "2026-12-20T13:00:00Z".parse().unwrap()
}

fn after(minutes: i64) -> Timestamp {
    t0() + SignedDuration::from_mins(minutes)
}

/// The record, an empty mail folder and the place of the status file, fresh.
struct World {
    db: PathBuf,
    folder: PathBuf,
    status: PathBuf,
}

impl World {
    fn new(name: &str) -> World {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mail-unset-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        let folder = root.join("mail");
        for sub in ["cur", "new"] {
            std::fs::create_dir_all(folder.join(sub)).unwrap();
        }
        World {
            db: root.join("kureha.db"),
            folder,
            status: root.join("mail.json"),
        }
    }

    /// The file names a good fetch at [`t0`], and that later ones did not reach the service.
    fn says_unreachable(&self) {
        let last_good = t0().to_string();
        let file =
            serde_json::json!({"interface": 1, "last_good": last_good, "failing": "unreachable"});
        std::fs::write(&self.status, file.to_string()).unwrap();
    }

    fn start(&self, model: Yes, status: bool) -> Running {
        let discord = Arc::new(StandIn::default());
        let bot = Bot::with_events(
            Config {
                person: 1,
                defer_after: Duration::from_secs(3),
                stop_limit: Duration::from_secs(5),
            },
            discord.clone(),
            model,
            Arc::new(Quiet),
            Arc::new(EventLog::open(&self.db).unwrap()),
        );
        let clock = Arc::new(At(Mutex::new(t0())));
        bot.set_clock(clock.clone());
        bot.set_time_zone(TimeZone::UTC);
        bot.set_mail_interval(EVERY);
        bot.set_awaited(Settings {
            mail_dir: Some(self.folder.clone()),
            self_addrs: vec!["me@example.com".into()],
            days: 3,
        });
        bot.set_mail_status(status.then(|| self.status.clone()));
        let looper = bot.clone();
        let mail = tokio::spawn(async move { looper.mail_loop().await });
        Running {
            discord,
            clock,
            bot,
            mail,
            db: self.db.clone(),
        }
    }
}

struct Running {
    discord: Arc<StandIn>,
    clock: Arc<At>,
    bot: Bot<StandIn, Yes>,
    mail: tokio::task::JoinHandle<()>,
    db: PathBuf,
}

impl Running {
    async fn look_at(&self, now: Timestamp) {
        *self.clock.0.lock().unwrap() = now;
        until("a read of the folder", || {
            let conn = store::open(&self.db).unwrap();
            let read = connector::read_back(&conn, 1, mail::CONNECTOR).unwrap();
            read.and_then(|r| r.last_read_at) == Some(now)
        })
        .await;
        tokio::time::sleep(EVERY * 3).await;
    }

    /// A DM waits: Discord took none of its tries.
    async fn waiting(&self) {
        self.discord.refuse.store(true, Ordering::SeqCst);
        self.look_at(after(61)).await;
        until("a refused DM", || {
            self.discord.refused.load(Ordering::SeqCst) > 0
        })
        .await;
    }
}

fn block_on<F: Future>(f: F) -> F::Output {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let out = rt.block_on(f);
    rt.shutdown_background();
    out
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(EVERY).await;
    }
}

/// The file first names a good fetch and `unreachable`, then no good fetch: what is told of the time
/// that stands still gives the reason of now, whether its DM waited or comes due only then.
#[test]
fn a_file_that_stops_naming_a_good_fetch_takes_its_old_reason_along() {
    let signed_out = r#"{"interface":1,"last_good":null,"failing":"signed_out"}"#;
    for (name, file, reason) in [
        ("never", Some(signed_out), SIGNED_OUT),
        ("broken", Some("{"), NOT_KNOWN),
        ("missing", None, NOT_KNOWN),
    ] {
        for waits in [true, false] {
            let world = World::new(&format!("reset-{name}-{waits}"));
            block_on(async {
                world.says_unreachable();
                let bot = world.start(Yes::default(), true);
                bot.look_at(t0()).await;
                if waits {
                    bot.waiting().await;
                }
                match file {
                    Some(file) => std::fs::write(&world.status, file).unwrap(),
                    None => std::fs::remove_file(&world.status).unwrap(),
                }
                bot.look_at(after(70)).await;
                bot.discord.refuse.store(false, Ordering::SeqCst);
                until("the DM", || !bot.discord.stale().is_empty()).await;
                tokio::time::sleep(HOUR).await;
                let told = bot.discord.stale();
                assert_eq!(told.len(), 1, "{name} {waits}: {told:?}");
                assert!(told[0].contains(reason), "{name} {waits}: {told:?}");
                assert!(!told[0].contains(UNREACHABLE), "{name} {waits}: {told:?}");
                // The time of the last good fetch is still known.
                assert!(told[0].contains("12月20日 13:00"), "{told:?}");
            });
        }
    }
}

/// The record cannot say whether the reason still holds: the DM is not sent, and a later look tells
/// what holds then.
#[test]
fn a_reason_that_cannot_be_checked_is_not_sent() {
    let world = World::new("unchecked");
    block_on(async {
        world.says_unreachable();
        let bot = world.start(Yes::default(), true);
        bot.look_at(t0()).await;
        bot.waiting().await;
        bot.mail.abort();
        let conn = store::open(&world.db).unwrap();
        conn.execute_batch("ALTER TABLE connector_read RENAME TO away")
            .unwrap();
        bot.discord.refuse.store(false, Ordering::SeqCst);
        tokio::time::sleep(HOUR).await;
        let told = bot.discord.stale();
        assert!(told.is_empty(), "{told:?}");

        conn.execute_batch("ALTER TABLE away RENAME TO connector_read")
            .unwrap();
        connector::record_read(&conn, 1, mail_fetch::CONNECTOR, Some("signed_out"), t0()).unwrap();
        bot.bot.tell_stale().await;
        until("the DM", || !bot.discord.stale().is_empty()).await;
        assert!(bot.discord.stale()[0].contains(SIGNED_OUT));
    });
}

/// Refuses each `write` to the row of the status file, while it still reads.
fn refuse(conn: &rusqlite::Connection, write: &str) {
    conn.execute_batch(&format!(
        "CREATE TRIGGER refuse BEFORE {write} ON connector_read
         WHEN OLD.connector = '{}' BEGIN SELECT RAISE(ABORT, 'refused'); END",
        mail_fetch::CONNECTOR
    ))
    .unwrap();
}

/// What the file says now could not be written down: the row's old reason is not told, neither by a
/// DM that waits nor by a new one, until the row holds what the file says.
#[test]
fn a_reason_that_could_not_be_written_down_is_not_replaced_by_the_old_one() {
    for waits in [true, false] {
        let world = World::new(&format!("unwritten-{waits}"));
        block_on(async {
            world.says_unreachable();
            let bot = world.start(Yes::default(), true);
            bot.look_at(t0()).await;
            if waits {
                bot.waiting().await;
            }
            let conn = store::open(&world.db).unwrap();
            refuse(&conn, "UPDATE");
            let signed_out =
                r#"{"interface":1,"last_good":"2026-12-20T13:00:00Z","failing":"signed_out"}"#;
            std::fs::write(&world.status, signed_out).unwrap();
            bot.look_at(after(70)).await;
            bot.discord.refuse.store(false, Ordering::SeqCst);
            tokio::time::sleep(HOUR).await;
            let told = bot.discord.stale();
            assert!(told.is_empty(), "{waits}: {told:?}");

            conn.execute_batch("DROP TRIGGER refuse").unwrap();
            until("the DM", || !bot.discord.stale().is_empty()).await;
            tokio::time::sleep(HOUR).await;
            let told = bot.discord.stale();
            assert_eq!(told.len(), 1, "{waits}: {told:?}");
            assert!(told[0].contains(SIGNED_OUT), "{waits}: {told:?}");
        });
    }
}

/// The setting is gone and its row could not be taken away: nothing is told of it all the same.
#[test]
fn a_row_that_could_not_be_removed_is_not_told_without_the_setting() {
    let world = World::new("unremoved");
    block_on(async {
        world.says_unreachable();
        let bot = world.start(Yes::default(), true);
        bot.look_at(t0()).await;
    });
    let conn = store::open(&world.db).unwrap();
    refuse(&conn, "DELETE");
    block_on(async {
        let bot = world.start(Yes::default(), false);
        bot.look_at(after(61)).await;
        let read = connector::read_back(&conn, 1, mail_fetch::CONNECTOR).unwrap();
        assert!(read.is_some(), "the row was to stay");
        let told = bot.discord.sent.lock().unwrap().clone();
        assert!(told.is_empty(), "{told:?}");
    });
}

/// One message as the outside program writes it: Gmail's ids stand in for the sender's own.
fn put(folder: &Path, id: &str, thread: &str, from: &str, to: &str, date: &str) {
    let text = format!(
        "From: {from}\r\nTo: {to}\r\nDate: {date}\r\nSubject: Made-up {thread}\r\n\
         Message-ID: <{id}@gmail.invalid>\r\nReferences: <{thread}@gmail.invalid>\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\r\nThe made-up text of {id}.\r\n"
    );
    std::fs::write(folder.join("cur").join(id), text).unwrap();
}

#[test]
fn mail_in_the_outside_programs_form_is_awaited_or_asks_for_a_reply() {
    let world = World::new("form");
    let (me, other) = ("me@example.com", "bob@example.com");
    // One thread ends with the person's mail, the other with the other party's.
    let morning = "Sun, 20 Dec 2026 09:00:00 +0000";
    let noon = "Sun, 20 Dec 2026 12:00:00 +0000";
    put(&world.folder, "m1", "t-mine", other, me, morning);
    put(&world.folder, "m2", "t-mine", me, other, noon);
    put(&world.folder, "m3", "t-theirs", me, other, morning);
    put(&world.folder, "m4", "t-theirs", other, me, noon);

    let model = Yes::default();
    block_on(async {
        let bot = world.start(model.clone(), false);
        bot.look_at(t0()).await;
    });
    // The model was asked about the one thread, with its two messages and none of the other's.
    let asked = model.0.lock().unwrap().clone();
    let first = asked.first().expect("the model was asked");
    for (id, there) in [("m1", false), ("m2", false), ("m3", true), ("m4", true)] {
        let text = format!("The made-up text of {id}.");
        assert_eq!(first.contains(&text), there, "{text}: {first}");
    }
    let conn = store::open(&world.db).unwrap();
    let matters = needs_reply::open_matters(&conn, 1).unwrap();
    let subjects: Vec<_> = matters.iter().map(|m| m.subject.as_deref()).collect();
    assert_eq!(subjects, [Some("Made-up t-theirs")]);

    let later = after(4 * 24 * 60);
    let awaited = awaited::awaited(&conn, 1, later, 3, &[me.to_string()]).unwrap();
    let subjects: Vec<_> = awaited.iter().map(|a| a.subject.as_deref()).collect();
    assert_eq!(subjects, [Some("Made-up t-mine")]);
}
