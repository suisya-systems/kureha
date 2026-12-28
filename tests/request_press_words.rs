//! kureha#378, the two points the review of #353 left: what a press answers when the record cannot tell
//! what became of the request, and a press on the older of two cards whose newer one was pressed.
//! Stand-ins only; an edit of a card never works here, so a card keeps its first words and buttons.

use kureha::bot::request::{NotStarted, Outcome, Receiver, Waiting, Words};
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DM: u64 = 1001;
const ALREADY: &str = "この頼みごとは、もう押されています。";
const UNREAD: &str = "頼みごと 1 が渡されたかどうか、いまは分かりません。kureha の記録で確かめられないためです。カードに「まだ渡していません」とあっても、もう届いているかもしれません。もう一度頼む前に、机 の画面で確かめてください。";
const UNREAD_OFF: &str = "頼みごと 1 が渡されたかどうか、いまは分かりません。kureha の記録で確かめられないためです。カードに「まだ渡していません」とあっても、もう届いているかもしれません。もう一度頼む前に、カードにある渡し先で、届いているか確かめてください。";

#[derive(Default)]
struct StandIn {
    /// The layout of every card sent.
    cards: Mutex<Vec<String>>,
    replies: Mutex<Vec<String>>,
    /// So many sends are taken while their answer is lost.
    lose_sends: AtomicUsize,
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
        let less = |n: usize| n.checked_sub(1);
        let lost = self
            .lose_sends
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, less);
        match lost {
            Ok(_) => Err(LaidError::Failed("no answer".to_string())),
            Err(_) => Ok(Some(cards.len() as u64)),
        }
    }
    async fn edit_laid(&self, _: u64, _: u64, _: Laid) -> Result<(), LaidError> {
        Err(LaidError::Failed("no answer".to_string()))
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
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
}

impl StandIn {
    /// The id of the button that hands the request over, on card `n`.
    fn button(&self, n: usize) -> String {
        let cards = self.cards.lock().unwrap();
        let from = cards[n].find("kureha:request:take:").unwrap();
        let id = &cards[n][from..];
        id[..id.find('"').unwrap()].to_string()
    }

    /// What was replied since the last look.
    fn replied(&self) -> Vec<String> {
        std::mem::take(&mut *self.replies.lock().unwrap())
    }
}

struct NoModel;
impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Err(ModelError::Failed("not used".into()))
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// Takes every text; how often it was handed one.
#[derive(Default)]
struct Desk(AtomicUsize);

struct Holds;
impl Waiting for Holds {
    fn finish(self: Box<Self>) -> Outcome {
        Outcome::Held
    }
}

impl Receiver for Desk {
    fn words(&self) -> Words {
        Words {
            word: "desk".to_string(),
            name: "机".to_string(),
            then: "机 の係が読みます。".to_string(),
            care: "名前が入っていないか見てください。".to_string(),
        }
    }
    fn start(
        &self,
        _: &str,
        _: &str,
        may: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted> {
        if !may() {
            return Err(NotStarted::Stopped);
        }
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Holds))
    }
}

type Kureha = Bot<StandIn, NoModel>;

fn fresh(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("press-words-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

/// A run of kureha on the record at `path`; with no `desk`, requests are off.
fn start(path: &Path, discord: &Arc<StandIn>, desk: Option<&Arc<Desk>>) -> Kureha {
    let config = Config {
        person: 1,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), NoModel, Arc::new(Quiet), events);
    bot.set_receiver(desk.map(|desk| desk.clone() as Arc<dyn Receiver>));
    let looper = bot.clone();
    tokio::spawn(async move { looper.request_loop().await });
    bot
}

fn ask() -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: 1,
        text: "desk：短くして".to_string(),
    }
}

fn press(custom_id: &str) -> Incoming {
    Incoming::Button {
        author: 1,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id: 1,
            token: "t".to_string(),
        },
        custom_id: custom_id.to_string(),
    }
}

/// Lets `secs` of the paused clock pass; the blocking pool gets a real moment at each.
async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2))).await;
    }
}

/// Presses with the gate open, then with it closed.
async fn press_open_and_closed(bot: &Kureha, custom_id: &str) {
    bot.handle(press(custom_id)).await.unwrap();
    bot.children().set_open(false);
    bot.handle(press(custom_id)).await.unwrap();
    settle(2).await;
}

/// Handed over, the card's edit failed, kureha was restarted, and the record cannot tell: the table
/// cannot be read, or the row is gone (an older copy of the record was put back).
#[tokio::test(start_paused = true)]
async fn a_press_whose_outcome_the_record_cannot_tell_says_so_and_where_to_look() {
    for (name, damage) in [
        ("unread", "ALTER TABLE request RENAME TO away;"),
        ("gone", "DELETE FROM request;"),
    ] {
        let path = fresh(name);
        let (discord, desk) = (Arc::new(StandIn::default()), Arc::new(Desk::default()));
        let bot = start(&path, &discord, Some(&desk));
        bot.handle(ask()).await.unwrap();
        settle(2).await;
        let take = discord.button(0);
        bot.handle(press(&take)).await.unwrap();
        settle(2).await;
        assert_eq!(desk.0.load(Ordering::SeqCst), 1);
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(damage).unwrap();
        press_open_and_closed(&start(&path, &discord, Some(&desk)), &take).await;
        assert_eq!(discord.replied(), [UNREAD, UNREAD], "{name}");
        // With requests off by then there is no receiver to name.
        press_open_and_closed(&start(&path, &discord, None), &take).await;
        assert_eq!(discord.replied(), [UNREAD_OFF, UNREAD_OFF], "{name}");
        // This run does know of the press.
        bot.handle(press(&take)).await.unwrap();
        settle(2).await;
        assert_eq!(discord.replied(), [ALREADY], "{name}");
        assert_eq!(desk.0.load(Ordering::SeqCst), 1);
    }
}

/// Two cards of one request, as the answer to the first send was lost. The newer one is pressed and
/// its edit fails, so it goes on saying that nothing was handed over.
#[tokio::test(start_paused = true)]
async fn a_press_on_the_older_card_of_a_pressed_request_says_that_it_was_pressed() {
    let path = fresh("older");
    let (discord, desk) = (Arc::new(StandIn::default()), Arc::new(Desk::default()));
    discord.lose_sends.store(1, Ordering::SeqCst);
    let bot = start(&path, &discord, Some(&desk));
    bot.handle(ask()).await.unwrap();
    settle(40).await;
    let (older, newer) = (discord.button(0), discord.button(1));
    assert_ne!(older, newer);
    bot.handle(press(&newer)).await.unwrap();
    settle(2).await;
    // In this run, and in one after a restart.
    bot.handle(press(&older)).await.unwrap();
    let next = start(&path, &discord, Some(&desk));
    next.handle(press(&older)).await.unwrap();
    settle(2).await;
    assert_eq!(discord.replied(), [ALREADY, ALREADY]);
    assert_eq!(desk.0.load(Ordering::SeqCst), 1);
}

/// An older copy of the record was put back, and a new request got the number of a lost one.
#[tokio::test(start_paused = true)]
async fn a_card_of_a_lost_request_is_not_answered_with_another_ones_state() {
    let (discord, desk) = (Arc::new(StandIn::default()), Arc::new(Desk::default()));
    let bot = start(&fresh("lost"), &discord, Some(&desk));
    bot.handle(ask()).await.unwrap();
    settle(2).await;
    let lost = discord.button(0);
    bot.handle(press(&lost)).await.unwrap();
    settle(2).await;
    assert_eq!(desk.0.load(Ordering::SeqCst), 1);

    let path = fresh("put-back");
    let bot = start(&path, &discord, Some(&desk));
    bot.handle(ask()).await.unwrap();
    settle(2).await;
    let new = discord.button(1);
    let number = |id: &str| id.split(':').nth(3).unwrap().to_string();
    assert_eq!((number(&lost), number(&new)), ("1".into(), "1".into()));
    // While the new one waits, and once it was pressed: in this run and after a restart.
    bot.handle(press(&lost)).await.unwrap();
    settle(2).await;
    assert_eq!(discord.replied(), [UNREAD]);
    assert_eq!(desk.0.load(Ordering::SeqCst), 1);
    bot.handle(press(&new)).await.unwrap();
    settle(2).await;
    assert_eq!(desk.0.load(Ordering::SeqCst), 2);
    assert_eq!(discord.replied(), Vec::<String>::new());
    press_open_and_closed(&bot, &lost).await;
    press_open_and_closed(&start(&path, &discord, Some(&desk)), &lost).await;
    assert_eq!(discord.replied(), [UNREAD; 4]);
    assert_eq!(desk.0.load(Ordering::SeqCst), 2);
    // Discord takes 100 characters, and the number can grow to 19 digits.
    assert!(new.len() - 1 + 19 <= 100, "{new}");
}
