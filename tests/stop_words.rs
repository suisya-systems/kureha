//! kureha#23: the Japanese stop words stop everything like the ASCII `stop`: the whole message
//! after trimming, nothing else. The model is a real child process (`sleep 600`) that a stop
//! must kill.

use kureha::bot::text::Text;
use kureha::bot::{Bot, ChildModel, Config, Discord, Incoming, InteractionRef, Log, Outgoing};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

const PERSON: u64 = 1;
const CHANNEL: u64 = 10;

/// The three words of the Issue, by code point: U+505C U+6B62, U+6B62 U+3081 U+3066 and
/// U+30B9 U+30C8 U+30C3 U+30D7.
const WORDS: [&str; 3] = [
    "\u{505C}\u{6B62}",
    "\u{6B62}\u{3081}\u{3066}",
    "\u{30B9}\u{30C8}\u{30C3}\u{30D7}",
];

#[derive(Default)]
struct Recorder(Mutex<Vec<String>>);

impl Discord for Recorder {
    async fn send(&self, _channel: u64, msg: Outgoing) -> Result<(), String> {
        self.0.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn respond(&self, _i: &InteractionRef, _msg: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _i: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _i: &InteractionRef, _msg: Outgoing) -> Result<(), String> {
        Ok(())
    }
}

struct NoLog;
impl Log for NoLog {
    fn line(&self, _line: &str) {}
}

fn dm(text: &str) -> Incoming {
    Incoming::Message {
        author: PERSON,
        guild: None,
        channel: CHANNEL,
        text: text.to_string(),
    }
}

async fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(v) = probe() {
            return v;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "watchdog: {what} not within 10 s"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A bot with a running model call (`sleep 600`) and the recorder of what it sent.
async fn running() -> (Bot<Recorder, ChildModel>, Arc<Recorder>) {
    let rec = Arc::new(Recorder::default());
    let bot = Bot::new(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(60),
            stop_limit: Duration::from_secs(5),
        },
        rec.clone(),
        ChildModel::new(vec!["sleep".into(), "600".into()]),
        Arc::new(NoLog),
    );
    drop(bot.handle(dm("think")));
    wait_for("the model child", || bot.children().pids().first().copied()).await;
    (bot, rec)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_japanese_stop_word_stops_a_running_answer() {
    for word in WORDS {
        let (bot, rec) = running().await;
        // Trimmed: surrounding spaces, a newline and an ideographic space do not matter.
        drop(bot.handle(dm(&format!("  {word}\n\u{3000}"))));
        wait_for("the child's end", || {
            bot.children().pids().is_empty().then_some(())
        })
        .await;
        assert!(!bot.children().is_open(), "{word} closes the gate");
        assert_eq!(bot.children().spawned(), 1, "{word} made no model call");
        let sent = wait_for("the stop reply", || rec.0.lock().unwrap().first().cloned()).await;
        assert!(sent.contains("停止しました"), "{word}: {sent}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_only_containing_a_stop_word_stops_nothing() {
    let (bot, _rec) = running().await;
    for word in WORDS {
        // Work, not stop: such a task runs as long as its model call does, so it is not awaited.
        drop(bot.handle(dm(&format!("{word}して下さい"))));
        drop(bot.handle(dm(&format!("please {word}"))));
    }
    wait_for("a model call for each message", || {
        (bot.children().spawned() == 1 + 6).then_some(())
    })
    .await;
    assert!(bot.children().is_open(), "the gate stays open");
    assert_eq!(bot.children().pids().len(), 7, "every answer still runs");
    bot.shutdown().await;
}

#[test]
fn the_busy_note_names_the_stop_words() {
    let note = Text::Working.render();
    for word in WORDS.iter().copied().chain(["stop"]) {
        assert!(note.contains(word), "{word} not in {note}");
    }
}
