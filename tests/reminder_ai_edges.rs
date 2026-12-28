//! kureha#373, what the review of its change found: a stop between a message's arrival and the look
//! whether it is a request, characters that show nothing and are on no list, and a failed call whose
//! reason holds the call's word. The card itself is held by `tests/reminder_ai.rs`.
//!
//! No makiba, no network; every text is made up. It is Saturday 2026-12-26, 10:00 (UTC+9).

use jiff::Timestamp;
use jiff::tz::{self, TimeZone};
use kureha::bot::request::{NotStarted, Receiver, Waiting, Words};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

#[path = "common/note.rs"]
mod note;

const PERSON: u64 = 1;
const DM: u64 = 1001;
/// The program sees a request in it and cannot read it.
const SEEN: &str = "会議の10分前にリマインドして";
const NOT_YET: &str =
    "⚪ お知らせは、まだ覚えていません。いつ、何をお知らせするか、そのまま話しかけてください。";
const STOPPED: &str =
    "🔴 覚えていません。kureha は停止していました。「再開」と送ったあとで、もう一度お願いします。";

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<String>>,
    /// The send of the model's answer waits for `release`.
    holds: AtomicBool,
    release: Notify,
    /// The layout of the line that nothing is remembered yet is refused: once `refuse` lets it.
    refuses: AtomicBool,
    refuse: Notify,
    refused: AtomicBool,
}

impl Discord for StandIn {
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        if msg.plain.text == NOT_YET && self.refuses.load(Ordering::SeqCst) {
            self.refuse.notified().await;
            self.refused.store(true, Ordering::SeqCst);
            return Err(LaidError::Refused("400".to_string()));
        }
        let sent = self.send(channel, msg.plain).await;
        sent.map_err(LaidError::Failed)
    }
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        if msg.text == "an answer" && self.holds.load(Ordering::SeqCst) {
            self.release.notified().await;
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

/// Gives its text back, `{W}` in it as the word of the call.
struct Says {
    text: Result<String, String>,
    words: Arc<Mutex<Vec<String>>>,
}

impl Model for Says {
    async fn ask(&self, children: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        let word = note::word(&prompt).expect("the prompt names a word");
        self.words.lock().unwrap().push(word.clone());
        match &self.text {
            Ok(text) => Ok(text.replace("{W}", &word)),
            Err(why) => {
                // As a call whose process tried a host that its network bound refused.
                children.note_refused(Some(format!("{word}.example.com")));
                Err(ModelError::Failed(why.replace("{W}", &word)))
            }
        }
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

struct Ten;

impl Clock for Ten {
    fn now(&self) -> Timestamp {
        "2026-12-26T01:00:00Z".parse().unwrap()
    }
}

type Act = Box<dyn FnOnce() + Send>;

/// Its words are asked for between a message's arrival and the look whether it is a request to be
/// reminded; `then` is done there, once.
struct Between(Mutex<Option<Act>>);

impl Receiver for Between {
    fn words(&self) -> Words {
        if let Some(act) = self.0.lock().unwrap().take() {
            act();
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

struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    log: Arc<Lines>,
    words: Arc<Mutex<Vec<String>>>,
    bot: Bot<StandIn, Says>,
}

fn rig(name: &str, text: Result<&str, &str>) -> Rig {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("reminder-ai-edges-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    let (discord, log) = (Arc::new(StandIn::default()), Arc::new(Lines::default()));
    let words = Arc::new(Mutex::default());
    let says = Says {
        text: text.map(str::to_string).map_err(str::to_string),
        words: Arc::clone(&words),
    };
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(300),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), says, log.clone(), events);
    bot.set_clock(Arc::new(Ten));
    bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
    Rig {
        path,
        discord,
        log,
        words,
        bot,
    }
}

impl Rig {
    fn arrives(&self, text: &str) -> JoinHandle<()> {
        self.bot.handle(Incoming::Message {
            channel: DM,
            guild: None,
            author: PERSON,
            text: text.into(),
        })
    }

    async fn say(&self, text: &str) {
        self.arrives(text).await.unwrap();
        self.settle().await;
    }

    async fn settle(&self) {
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let wait = || std::thread::sleep(Duration::from_millis(2));
            let _ = tokio::task::spawn_blocking(wait).await;
        }
    }

    fn texts(&self) -> Vec<String> {
        self.discord.sent.lock().unwrap().clone()
    }

    fn reminders(&self) -> i64 {
        let conn = Connection::open(&self.path).unwrap();
        conn.query_row("SELECT count(*) FROM reminder", [], |r| r.get(0))
            .unwrap()
    }
}

const MARKED: &str = r#"an answer
{W} remind {"at":["2026-12-27T17:00"],"what":"振り込み"}"#;

#[tokio::test(start_paused = true)]
async fn a_stop_right_after_the_arrival_holds_the_request_also_with_a_resume() {
    for (n, text) in [SEEN, "金曜の夕方に、振り込みのこと言って"]
        .into_iter()
        .enumerate()
    {
        let r = rig(&format!("stop-{n}"), Ok(MARKED));
        let children = r.bot.children().clone();
        r.bot
            .set_receiver(Some(Arc::new(Between(Mutex::new(Some(Box::new(
                move || {
                    children.set_open(false);
                    children.set_open(true);
                },
            )))))));
        r.say(text).await;
        assert_eq!(r.texts(), [STOPPED], "{text}");
        assert_eq!(r.reminders(), 0, "{text}");
        // The next one is taken.
        r.say(text).await;
        assert_eq!(r.reminders(), 1, "{text}");
    }
}

/// The same for new work, which the receiver's word begins.
#[tokio::test(start_paused = true)]
async fn a_stop_right_after_the_arrival_holds_new_work_too() {
    let r = rig("new-work", Ok("an answer"));
    let children = r.bot.children().clone();
    let act = move || {
        children.set_open(false);
        children.set_open(true);
    };
    let between = Between(Mutex::new(Some(Box::new(act))));
    r.bot.set_receiver(Some(Arc::new(between)));
    let offered = || {
        let conn = Connection::open(&r.path).unwrap();
        conn.query_row("SELECT count(*) FROM request", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    r.say("desk: look into it").await;
    assert_eq!(offered(), 0, "{:#?}", r.texts());
    // The next one is offered.
    r.say("desk: look into it").await;
    assert_eq!(offered(), 1, "{:#?}", r.texts());
}

/// The line that nothing is remembered yet waits behind the answer when the stop drops it.
#[tokio::test(start_paused = true)]
async fn a_stop_that_drops_the_line_behind_the_answer_is_said_instead() {
    let r = rig("dropped-line", Ok("an answer"));
    r.discord.holds.store(true, Ordering::SeqCst);
    let request = r.arrives(SEEN);
    r.settle().await;
    r.say("stop").await;
    r.discord.release.notify_one();
    request.await.unwrap();
    r.say("resume").await;
    let texts = r.texts();
    let count = |words: &str| texts.iter().filter(|t| *t == words).count();
    assert_eq!(count("an answer"), 1, "{texts:#?}");
    assert_eq!(count(STOPPED), 1, "{texts:#?}");
    assert_eq!(count(NOT_YET), 0, "{texts:#?}");
}

/// Discord refuses the line's layout: its plain text goes, or, with a stop in between, what a stop says.
#[tokio::test(start_paused = true)]
async fn a_refused_layout_of_the_line_is_said_once() {
    for stopped in [false, true] {
        let r = rig(&format!("refused-line-{stopped}"), Ok("an answer"));
        r.discord.refuses.store(true, Ordering::SeqCst);
        let request = r.arrives(SEEN);
        r.settle().await;
        assert_eq!(r.texts(), ["an answer"]);
        if stopped {
            r.say("stop").await;
        }
        r.discord.refuse.notify_one();
        request.await.unwrap();
        r.settle().await;
        assert!(r.discord.refused.load(Ordering::SeqCst));
        let texts = r.texts();
        let count = |words: &str| texts.iter().filter(|t| *t == words).count();
        assert_eq!(count(STOPPED), usize::from(stopped), "{texts:#?}");
        assert_eq!(count(NOT_YET), usize::from(!stopped), "{texts:#?}");
    }
}

/// They show nothing, and stand beside words that do.
#[tokio::test(start_paused = true)]
async fn words_with_a_control_that_shows_nothing_do_not_read() {
    let hidden = [
        "振り\u{13430}込み",
        "振り\\ud80d\\udc30込み",
        "振り\u{1343f}込み",
        "振り\u{13441}込み",
        "振り\\ud80d\\udc42込み",
        "振り\u{16fe4}込み",
        "振り\u{1d159}込み",
    ];
    for (n, what) in hidden.into_iter().enumerate() {
        let r = rig(
            &format!("hidden-{n}"),
            Ok(&MARKED.replace("振り込み", what)),
        );
        r.say(SEEN).await;
        assert_eq!(r.texts(), ["an answer", NOT_YET], "{what:?}");
        assert_eq!(r.reminders(), 0, "{what:?}");
    }
}

/// 2:30 is not on the clock of 2027-03-14 there: the hour is skipped.
#[tokio::test(start_paused = true)]
async fn a_time_that_the_clock_skips_is_not_offered() {
    let zone = || TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
    let with = |at: &str| MARKED.replace(r#""2026-12-27T17:00""#, at);
    let r = rig("skipped", Ok(&with(r#""2027-03-14T02:30""#)));
    r.bot.set_time_zone(zone());
    r.say(SEEN).await;
    assert_eq!(r.texts(), ["an answer", NOT_YET]);
    assert_eq!(r.reminders(), 0);

    let r = rig(
        "skipped-one",
        Ok(&with(r#""2027-03-14T02:30","2027-03-14T03:30""#)),
    );
    r.bot.set_time_zone(zone());
    r.say(SEEN).await;
    let conn = Connection::open(&r.path).unwrap();
    let choices: String = conn
        .query_row("SELECT choices FROM reminder", [], |r| r.get(0))
        .unwrap();
    assert!(!choices.contains("T02:30"), "{choices}");
    assert!(choices.contains("T03:30"), "{choices}");
}

#[tokio::test(start_paused = true)]
async fn the_word_is_in_no_log_line_and_no_dm_of_a_failed_call() {
    let r = rig("failed", Err("exit 1; refused: {W}.example.com"));
    let bot = r.bot.clone();
    let telling = tokio::spawn(async move { bot.egress_loop(vec!["api.example".into()]).await });
    r.say("hi").await;
    telling.abort();
    assert!(
        r.texts().iter().any(|t| t.contains(".example.com")),
        "{:?}",
        r.texts()
    );
    let word = r.words.lock().unwrap()[0].clone();
    let lines = r.log.0.lock().unwrap().clone();
    assert!(
        lines.iter().any(|l| l.contains("model failed: exit 1")),
        "{lines:?}"
    );
    assert!(lines.iter().all(|l| !l.contains(&word)), "{lines:?}");
    assert!(r.texts().iter().all(|t| !t.contains(&word)));
}
