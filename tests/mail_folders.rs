//! kureha#231: `KUREHA_MAIL_DIR` names more than one Maildir folder, so the person's own replies
//! are seen where their sent mail is in a folder of its own. A message that stands in two folders
//! takes part once, a folder that cannot be read is named and hides nothing of the others, and
//! no folder is ever written to.
//!
//! Time is paused, and each wait is on a mark (a row in the record, a DM the stand-in took); the
//! time cap only catches a hang.

use jiff::Timestamp;
use kureha::Error;
use kureha::bot::awaited::{self, Settings};
use kureha::bot::{Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Outgoing, forget, mail};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ME: &str = "me@example.com";
const BOB: &str = "bob@example.com";
const EVERY: Duration = Duration::from_secs(60);
const LIMIT: Duration = Duration::from_secs(120);

fn now() -> Timestamp {
    "2026-12-20T09:00:00Z".parse().unwrap()
}

struct StandIn(Mutex<Vec<String>>);

impl StandIn {
    /// The DMs that hold `text`.
    fn holding(&self, text: &str) -> Vec<String> {
        let sent = self.0.lock().unwrap();
        sent.iter().filter(|t| t.contains(text)).cloned().collect()
    }
}

impl Discord for StandIn {
    async fn send(&self, _channel: u64, msg: Outgoing) -> Result<(), String> {
        self.0.lock().unwrap().push(msg.text);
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

/// Judges every thread as needing a reply, and writes no draft.
#[derive(Clone, Default)]
struct Judge(Arc<Mutex<usize>>);

impl Model for Judge {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        if !prompt.starts_with("You judge whether") {
            return Err(ModelError::Failed("not used".into()));
        }
        *self.0.lock().unwrap() += 1;
        Ok(r#"{"needs_reply": true}"#.to_string())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Fixed;
impl Clock for Fixed {
    fn now(&self) -> Timestamp {
        now()
    }
}

/// A fresh folder of the test, with nothing in it.
fn root(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mail-folders-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn maildir(dir: &Path) {
    std::fs::create_dir_all(dir.join("cur")).unwrap();
    std::fs::create_dir_all(dir.join("new")).unwrap();
}

/// A message of the thread `thread` (its first message when `id` is the same).
fn message(id: &str, thread: &str, from: &str, day: u8) -> String {
    let references = if id == thread {
        String::new()
    } else {
        format!("References: <{thread}@example.com>\r\n")
    };
    format!(
        "From: {from}\r\nSubject: About {thread}\r\nDate: {day} Dec 2026 09:00:00 +0000\r\n\
         Message-ID: <{id}@example.com>\r\n{references}\r\nWill you come?\r\n"
    )
}

fn put(dir: &Path, file: &str, text: &str) {
    std::fs::write(dir.join("cur").join(format!("{file}:2,S")), text).unwrap();
}

/// The value of the setting for `dirs`.
fn setting(dirs: &[&Path]) -> PathBuf {
    let dirs: Vec<&str> = dirs.iter().map(|d| d.to_str().unwrap()).collect();
    PathBuf::from(dirs.join(","))
}

/// A bot over the record in `root`, with its mail timer running on what `setting` names.
fn start(root: &Path, setting: PathBuf) -> (Arc<StandIn>, Judge, PathBuf) {
    let path = root.join("kureha.db");
    let discord = Arc::new(StandIn(Mutex::new(Vec::new())));
    let judge = Judge::default();
    let bot = Bot::with_events(
        Config {
            person: 1,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        judge.clone(),
        Arc::new(Quiet),
        Arc::new(EventLog::open(&path).unwrap()),
    );
    bot.set_clock(Arc::new(Fixed));
    bot.set_unreadable_limit(LIMIT);
    bot.set_mail_interval(EVERY);
    bot.set_handover_model(Some("m1".to_string()));
    bot.set_awaited(Settings {
        mail_dir: Some(setting),
        self_addrs: vec![ME.to_string()],
        days: 3,
    });
    tokio::spawn(async move { bot.mail_loop().await });
    (discord, judge, path)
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

fn count(path: &Path, sql: &str) -> i64 {
    let conn = store::open(path).unwrap();
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

const MESSAGES: &str = "SELECT count(*) FROM source_observation";
const OPEN: &str = "SELECT count(*) FROM matter WHERE state = 'open'";
const DONE: &str = "SELECT count(*) FROM matter WHERE state = 'done'";

/// Every file below `dir`, with its content.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.push((path.clone(), Vec::new()));
            out.extend(files(&path));
        } else {
            let content = std::fs::read(&path).unwrap();
            out.push((path, content));
        }
    }
    out.sort();
    out
}

#[test]
fn a_reply_in_the_sent_folder_closes_the_matter() {
    let root = root("closes");
    let (inbox, sent) = (root.join("inbox"), root.join("sent"));
    maildir(&inbox);
    maildir(&sent);
    put(&inbox, "1.host", &message("ask", "ask", BOB, 18));
    // A thread the person wrote last, days ago: only the sent folder shows it.
    put(&sent, "1.sent", &message("mine", "mine", ME, 10));
    block_on(async {
        let (_discord, _judge, path) = start(&root, setting(&[&inbox, &sent]));
        until("the matter", || count(&path, OPEN) == 1).await;

        let conn = store::open(&path).unwrap();
        let list = awaited::awaited(&conn, 1, now(), 3, &[ME.to_string()]).unwrap();
        let threads: Vec<&str> = list.iter().map(|a| a.thread.as_str()).collect();
        assert_eq!(threads, ["mine@example.com"]);

        put(&sent, "2.sent", &message("answer", "ask", ME, 19));
        until("the matter to close", || count(&path, DONE) == 1).await;
        assert_eq!(count(&path, OPEN), 0);
    });
}

#[test]
fn a_message_in_two_folders_takes_part_once_and_no_folder_is_written() {
    let root = root("once");
    let (inbox, archive) = (root.join("inbox"), root.join("archive"));
    maildir(&inbox);
    maildir(&archive);
    let text = message("ask", "ask", BOB, 18);
    put(&inbox, "1.host", &text);
    // The copy has a name of its own and one more header line, so other bytes.
    put(&archive, "9.other", &format!("X-Copy: yes\r\n{text}"));
    // Another message whose file has the name of the first one's.
    put(&archive, "1.host", &message("two", "two", BOB, 17));
    let before = (files(&inbox), files(&archive));
    block_on(async {
        let (_discord, judge, path) = start(&root, setting(&[&inbox, &archive]));
        until("both matters", || count(&path, OPEN) == 2).await;
        tokio::time::sleep(EVERY * 5).await;
        assert_eq!(count(&path, MESSAGES), 2);
        assert_eq!(count(&path, OPEN), 2);
        assert_eq!(*judge.0.lock().unwrap(), 2);
    });
    assert_eq!((files(&inbox), files(&archive)), before);
}

#[test]
fn a_forgotten_message_is_not_read_in_again_from_its_copy() {
    let root = root("forgotten");
    let (inbox, archive) = (root.join("inbox"), root.join("archive"));
    maildir(&inbox);
    maildir(&archive);
    let text = message("ask", "ask", BOB, 18);
    put(&inbox, "1.host", &text);
    put(&archive, "9.other", &format!("X-Copy: yes\r\n{text}"));
    block_on(async {
        let (_discord, _judge, path) = start(&root, setting(&[&inbox, &archive]));
        until("the matter", || count(&path, OPEN) == 1).await;
        let mut conn: Connection = store::open(&path).unwrap();
        forget::forget(&mut conn, 1, mail::SOURCE, "1.host", now()).unwrap();
        // The first copy is gone from its folder too, so only the other one could bring it back.
        std::fs::remove_file(inbox.join("cur/1.host:2,S")).unwrap();
        put(&inbox, "2.host", &message("later", "later", BOB, 19));
        until("a later read", || count(&path, MESSAGES) > 0).await;
        tokio::time::sleep(EVERY * 3).await;
        assert_eq!(count(&path, MESSAGES), 1);
    });
}

#[test]
fn a_folder_that_cannot_be_read_is_named_and_the_others_are_read() {
    let root = root("unreadable");
    let (inbox, sent) = (root.join("inbox"), root.join("sent"));
    maildir(&inbox);
    put(&inbox, "1.host", &message("ask", "ask", BOB, 18));
    block_on(async {
        // The folder that fails comes first, so it does not end the read.
        let (discord, _judge, path) = start(&root, setting(&[&sent, &inbox]));
        let (sent_name, inbox_name) = (sent.to_str().unwrap(), inbox.to_str().unwrap());
        until("the warning", || !discord.holding(mail::SETTING).is_empty()).await;
        tokio::time::sleep(EVERY * 5).await;
        let told = discord.holding(mail::SETTING);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains(sent_name), "{told:?}");
        assert!(!told[0].contains(inbox_name), "{told:?}");
        assert!(told[0].contains("メールフォルダ"), "{told:?}");
        assert_eq!(count(&path, MESSAGES), 1);

        // "Last read at" is kept for the folder that was read, and none says the other was.
        let conn = store::open(&path).unwrap();
        let read: Vec<String> = conn
            .prepare("SELECT connector FROM connector_read")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(read.len(), 1, "{read:?}");
        assert!(read[0].contains(inbox_name), "{read:?}");

        // The other folder fails later: it is told too, by its own name.
        std::fs::rename(&inbox, root.join("away")).unwrap();
        until("the second warning", || {
            discord.holding(mail::SETTING).len() == 2
        })
        .await;
        assert!(discord.holding(mail::SETTING)[1].contains(inbox_name));

        // One reads again: the DM names it, and only it.
        maildir(&sent);
        until("the recovery", || !discord.holding("また読める").is_empty()).await;
        tokio::time::sleep(EVERY * 3).await;
        let back = discord.holding("また読める");
        assert_eq!(back.len(), 1, "{back:?}");
        assert!(back[0].contains(sent_name), "{back:?}");
    });
}

#[test]
fn one_folder_with_a_comma_in_its_name_stays_one() -> Result<(), Error> {
    let root = root("comma");
    let dir = root.join("mail, old");
    maildir(&dir);
    put(&dir, "1.host", &message("ask", "ask", BOB, 18));
    block_on(async {
        let (discord, _judge, path) = start(&root, dir.clone());
        until("the matter", || count(&path, OPEN) == 1).await;
        tokio::time::sleep(EVERY * 5).await;
        assert!(discord.holding(mail::SETTING).is_empty());
        let conn = store::open(&path)?;
        let read = kureha::bot::connector::read_back(&conn, 1, mail::CONNECTOR)?;
        assert_eq!(read.and_then(|r| r.last_read_at), Some(now()));
        Ok(())
    })
}
