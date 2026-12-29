//! kureha#453, what the last reviews of its change found: the program's own lines on the decisions stand
//! beneath the answer they speak of, or do not come at all.
//!
//! No makiba, no network, a scripted model; every text is made up.

#[path = "common/decisions.rs"]
mod decisions;

use decisions::*;
use kureha::bot::{Bot, Config, Discord, InteractionRef, Laid, LaidError, Outgoing};
use kureha::store::EventLog;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const ASK: &str = "ごみっていつ出すんだっけ";
const FRAME: &str = "決めごとの記録から";

/// Discord, which fails the plain message that comes after so many others; 0 fails none.
#[derive(Default)]
struct Failing {
    inner: StandIn,
    at: AtomicUsize,
}

impl Discord for Failing {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        let was = self.at.load(Ordering::SeqCst);
        self.at.store(was.saturating_sub(1), Ordering::SeqCst);
        match was {
            1 => Err("no connection".to_string()),
            _ => self.inner.send(channel, msg).await,
        }
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.inner.send_laid(channel, msg).await
    }
    async fn send_laid_note(&self, channel: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        self.inner.send_laid_note(channel, msg).await
    }
    async fn edit(&self, channel: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        self.inner.edit(channel, id, msg).await
    }
    async fn edit_laid(&self, channel: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.inner.edit_laid(channel, id, msg).await
    }
    async fn open_dm(&self, person: u64) -> Result<u64, String> {
        self.inner.open_dm(person).await
    }
    async fn respond(&self, to: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.inner.respond(to, msg).await
    }
    async fn defer(&self, to: &InteractionRef) -> Result<(), String> {
        self.inner.defer(to).await
    }
    async fn acknowledge(&self, to: &InteractionRef) -> Result<(), String> {
        self.inner.acknowledge(to).await
    }
    async fn followup(&self, to: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.inner.followup(to, msg).await
    }
}

/// The first letter of each message since the last look, or `frame`.
fn sent(discord: &Failing) -> Vec<String> {
    let messages = std::mem::take(&mut *discord.inner.messages.lock().unwrap());
    let one = |m: &Shown| match m.text.contains(FRAME) {
        true => "frame".to_string(),
        false => m.text.chars().take(1).collect(),
    };
    messages.iter().map(one).collect()
}

#[tokio::test(start_paused = true)]
async fn the_lines_are_not_sent_when_a_part_of_their_answer_failed() {
    let r = rig("failed-part");
    r.confirmed().await;
    let discord = Arc::new(Failing::default());
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(300),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&r.path).unwrap());
    let bot = Bot::with_events(
        config,
        discord.clone(),
        r.model.clone(),
        r.log.clone(),
        events,
    );
    bot.set_clock(r.wall.clone());
    bot.set_history(0, 0);
    let ask = async |answer: String, failing: usize| {
        discord.at.store(failing, Ordering::SeqCst);
        r.model.answers.lock().unwrap().push_back(answer);
        bot.handle(dm(ASK)).await.unwrap();
        settle(3).await;
        sent(&discord)
    };
    let used = "{W} decision {\"used\":[1]}";
    let short = format!("は\n{used}");
    // Two parts: Discord takes 2,000 characters at a time.
    let long = format!("{}\n{}\n{used}", "あ".repeat(1500), "い".repeat(1500));
    let recorded = || r.rows("SELECT count(*) FROM decision_handed");

    assert_eq!(ask(short.clone(), 0).await, ["は", "frame"]);
    assert_eq!(ask(long.clone(), 0).await, ["あ", "い", "frame"]);
    assert_eq!(recorded(), ["2"]);
    // The answer, or one part of it, does not arrive: the rest of it does, as before, and no lines.
    assert_eq!(ask(short.clone(), 1).await, Vec::<String>::new());
    assert_eq!(ask(long.clone(), 1).await, ["い"]);
    assert_eq!(ask(long, 2).await, ["あ"]);
    assert_eq!(recorded(), ["2"]);
    // The next answer has its own.
    assert_eq!(ask(short, 0).await, ["は", "frame"]);
    assert_eq!(recorded(), ["3"]);
}
