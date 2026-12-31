//! kureha#275: the "working" note at its edges. Its work ends or is stopped while Discord is still
//! being asked to take it, or Discord never answers the edit that ends it: no stop button stays on
//! ended work, and nothing else waits for that edit.

use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog, kind};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

const PERSON: u64 = 1;
const DM: u64 = 1001;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Asked {
    Send(String),
    LaidNote,
    PlainNote(u64),
    /// The note's id, whether laid out, and whether a button is left.
    Edit(u64, bool, bool),
}

/// Discord, which takes or refuses each note only once `release` is notified, when it is held.
#[derive(Default)]
struct StandIn {
    refuse: AtomicBool,
    hold_laid: AtomicBool,
    hold_plain: AtomicBool,
    hang_edits: AtomicBool,
    hang_reply: AtomicBool,
    release: Notify,
    next: AtomicU64,
    asked: Mutex<Vec<Asked>>,
}

impl StandIn {
    fn asked(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }
    fn put(&self, asked: Asked) {
        self.asked.lock().unwrap().push(asked);
    }
    fn count(&self, f: impl Fn(&Asked) -> bool) -> usize {
        self.asked().iter().filter(|a| f(a)).count()
    }
    async fn until(&self, what: &str, f: impl Fn(&[Asked]) -> bool) {
        let start = std::time::Instant::now();
        while !f(&self.asked()) {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "never: {what}; asked: {:?}",
                self.asked()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    async fn edited(&self) {
        if self.hang_edits.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.put(Asked::Send(msg.text));
        Ok(())
    }
    async fn send_note(&self, _: u64, _: Outgoing) -> Result<Option<u64>, String> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        self.put(Asked::PlainNote(id));
        if self.hold_plain.load(Ordering::SeqCst) {
            self.release.notified().await;
        }
        Ok(Some(id))
    }
    /// The first layout of a reply is never answered for while `hang_reply` is set.
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        if self.hang_reply.swap(false, Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        self.put(Asked::Send(msg.plain.text));
        Ok(())
    }
    async fn send_laid_note(&self, _: u64, _: Laid) -> Result<Option<u64>, LaidError> {
        self.put(Asked::LaidNote);
        if self.hold_laid.load(Ordering::SeqCst) {
            self.release.notified().await;
        }
        if self.refuse.load(Ordering::SeqCst) {
            return Err(LaidError::Refused("Invalid Form Body".into()));
        }
        Ok(Some(self.next.fetch_add(1, Ordering::SeqCst)))
    }
    async fn edit(&self, _: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        self.put(Asked::Edit(id, false, !msg.buttons.is_empty()));
        self.edited().await;
        Ok(())
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        let button = msg.components.to_string().contains("custom_id");
        self.put(Asked::Edit(id, true, button));
        self.edited().await;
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

/// Answers once released.
struct Held(Arc<Notify>);
impl Model for Held {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        self.0.notified().await;
        Ok("the answer".into())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Rig {
    bot: Bot<StandIn, Held>,
    discord: Arc<StandIn>,
    model: Arc<Notify>,
}

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("note-edges-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn rig(path: &Path) -> Rig {
    let discord = Arc::new(StandIn::default());
    let model = Arc::new(Notify::new());
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(path).unwrap());
    let held = Held(model.clone());
    let bot = Bot::with_events(config, discord.clone(), held, Arc::new(Quiet), events);
    Rig {
        bot,
        discord,
        model,
    }
}

fn say(text: &str) -> Incoming {
    Incoming::Message {
        author: PERSON,
        guild: None,
        channel: DM,
        text: text.into(),
    }
}

fn stops(path: &Path) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM event WHERE kind = ?1",
            [kind::STOP],
            |r| r.get(0),
        )
        .unwrap()
}

/// Well within the time an edit may take.
const SOON: Duration = Duration::from_secs(5);
/// What a question that a stop left unanswered is told, behind the stop's reply (kureha#488).
const NOT_ANSWERED: &str = "停止したので、答えていません。もう一度送ってください。";

#[tokio::test(start_paused = true)]
async fn one_edit_that_hangs_holds_up_no_other_edit_and_no_record_of_the_stop() {
    let path = db("two");
    let r = rig(&path);
    let work = [r.bot.handle(say("a")), r.bot.handle(say("b"))];
    r.discord
        .until("two notes", |a| {
            a.iter().filter(|a| **a == Asked::LaidNote).count() == 2
        })
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    r.discord.hang_edits.store(true, Ordering::SeqCst);
    let stop = r.bot.handle(say("停止"));
    tokio::time::sleep(SOON).await;
    assert_eq!(
        r.discord
            .count(|a| matches!(a, Asked::Edit(_, true, false))),
        2,
        "{:?}",
        r.discord.asked()
    );
    // The stop's reply, and the word on each of the two questions.
    assert_eq!(r.discord.count(|a| matches!(a, Asked::Send(_))), 3);
    let word = Asked::Send(NOT_ANSWERED.into());
    assert_eq!(r.discord.count(|a| *a == word), 2);
    assert_eq!(stops(&path), 1);
    // An edit that never comes back is given up after a minute.
    let minute = Duration::from_secs(61);
    let over = tokio::time::timeout(minute, stop).await;
    over.expect("given up").unwrap();
    for work in work {
        assert!(work.await.is_err(), "stopped");
    }
}

/// The reply whose layout hangs goes again as plain text, and still before the reply to what the
/// person said meanwhile: the last one read says how the gate stands.
#[tokio::test(start_paused = true)]
async fn the_replies_to_stop_and_resume_keep_their_order_when_the_first_is_slow() {
    for (name, before, words) in [
        ("order-stop", None, ["停止", "再開"]),
        ("order-resume", Some("停止"), ["再開", "停止"]),
    ] {
        let r = rig(&db(name));
        if let Some(word) = before {
            r.bot.handle(say(word)).await.unwrap();
        }
        let earlier = r.discord.asked().len();
        r.discord.hang_reply.store(true, Ordering::SeqCst);
        let first = r.bot.handle(say(words[0]));
        r.discord
            .until("the first reply is asked for", |_| {
                !r.discord.hang_reply.load(Ordering::SeqCst)
            })
            .await;
        let second = r.bot.handle(say(words[1]));
        first.await.unwrap();
        second.await.unwrap();
        let asked = r.discord.asked()[earlier..].to_vec();
        assert_eq!(asked.len(), 2, "{asked:?}");
        for (asked, word) in asked.iter().zip(words) {
            let said = format!("{word}しました。");
            assert!(
                matches!(asked, Asked::Send(text) if text.contains(&said)),
                "{asked:?}"
            );
        }
        assert_eq!(r.bot.children().is_open(), words[1] == "再開");
    }
}

/// Met a closed gate, and says so only once the gate has opened again.
struct TooLate;
impl Model for TooLate {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Err(ModelError::GateClosed)
    }
}

#[tokio::test(start_paused = true)]
async fn the_gate_is_not_called_closed_once_it_is_open_again() {
    let discord = Arc::new(StandIn::default());
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::new(config, discord.clone(), TooLate, Arc::new(Quiet));
    bot.handle(say("a")).await.unwrap();
    tokio::time::sleep(SOON).await;
    assert_eq!(discord.asked(), []);
}

#[tokio::test(start_paused = true)]
async fn an_edit_that_hangs_holds_up_no_answer() {
    let r = rig(&db("answer"));
    r.discord.hold_laid.store(true, Ordering::SeqCst);
    r.discord.hang_edits.store(true, Ordering::SeqCst);
    let work = r.bot.handle(say("a"));
    r.discord
        .until("the note", |a| a.contains(&Asked::LaidNote))
        .await;
    // The work ends while Discord is still taking the note.
    r.model.notify_one();
    work.await.unwrap();
    r.discord.release.notify_one();
    tokio::time::sleep(SOON).await;
    let asked = r.discord.asked();
    assert!(asked.contains(&Asked::Edit(0, true, false)), "{asked:?}");
    assert!(
        asked.contains(&Asked::Send("the answer".into())),
        "{asked:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_note_refused_after_its_work_ended_or_was_stopped_is_not_replaced() {
    for word in [None, Some("停止")] {
        let r = rig(&db("refused"));
        r.discord.hold_laid.store(true, Ordering::SeqCst);
        r.discord.refuse.store(true, Ordering::SeqCst);
        let work = r.bot.handle(say("a"));
        r.discord
            .until("the note", |a| a.contains(&Asked::LaidNote))
            .await;
        match word {
            Some(word) => r.bot.handle(say(word)).await.unwrap(),
            None => {
                r.model.notify_one();
                work.await.unwrap();
            }
        }
        r.discord.release.notify_one();
        tokio::time::sleep(SOON).await;
        let asked = r.discord.asked();
        // The answer, or the reply to the stop and the word on the question, and no note.
        assert!(matches!(asked[1], Asked::Send(_)), "{asked:?}");
        match word {
            Some(_) => assert_eq!(asked[2..], [Asked::Send(NOT_ANSWERED.into())]),
            None => assert_eq!(asked.len(), 2, "{asked:?}"),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_plain_replacement_under_way_when_its_work_ends_loses_its_button_once() {
    for word in [None, Some("停止")] {
        let r = rig(&db("replaced"));
        r.discord.refuse.store(true, Ordering::SeqCst);
        r.discord.hold_plain.store(true, Ordering::SeqCst);
        let work = r.bot.handle(say("a"));
        r.discord
            .until("the plain note", |a| a.contains(&Asked::PlainNote(0)))
            .await;
        match word {
            Some(word) => r.bot.handle(say(word)).await.unwrap(),
            None => {
                r.model.notify_one();
                work.await.unwrap();
            }
        }
        r.discord.release.notify_one();
        tokio::time::sleep(SOON).await;
        assert_eq!(
            r.discord.count(|a| matches!(a, Asked::Edit(..))),
            1,
            "{:?}",
            r.discord.asked()
        );
        assert!(r.discord.asked().contains(&Asked::Edit(0, false, false)));
    }
}
