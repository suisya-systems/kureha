//! kureha#353, beside `request_card.rs`: a press while the card gets another name, a card that Discord
//! never lets kureha edit, and what an old button says of a card that was pressed. Stand-ins only.

use kureha::bot::request::{NotStarted, Outcome, Receiver, Waiting, Words};
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DM: u64 = 1001;
const ALREADY: &str = "この頼みごとは、もう押されています。";

type Act = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<String>>,
    replies: Mutex<Vec<String>>,
    no_edits: AtomicBool,
    /// Done as a press is acknowledged.
    at_ack: Mutex<Option<Act>>,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        let mut sent = self.sent.lock().unwrap();
        sent.push(msg.components.to_string());
        Ok(())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let mut sent = self.sent.lock().unwrap();
        sent.push(msg.components.to_string());
        Ok(Some(sent.len() as u64))
    }
    async fn edit_laid(&self, _: u64, _: u64, _: Laid) -> Result<(), LaidError> {
        match self.no_edits.load(Ordering::SeqCst) {
            true => Err(LaidError::Failed("404: Unknown Message".to_string())),
            false => Ok(()),
        }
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
        let act = self.at_ack.lock().unwrap().take();
        if let Some(act) = act {
            act();
        }
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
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

/// How often it was handed a text; an end is `Unknown` unless it `holds`.
#[derive(Default)]
struct Desk {
    handed: Mutex<usize>,
    holds: AtomicBool,
    before: Mutex<Option<Act>>,
}

struct Ends(Outcome);
impl Waiting for Ends {
    fn finish(self: Box<Self>) -> Outcome {
        self.0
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
        if let Some(act) = self.before.lock().unwrap().take() {
            act();
        }
        if !may() {
            return Err(NotStarted::Stopped);
        }
        *self.handed.lock().unwrap() += 1;
        Ok(Box::new(Ends(match self.holds.load(Ordering::SeqCst) {
            true => Outcome::Held,
            false => Outcome::Unknown,
        })))
    }
}

type Kureha = Bot<StandIn, NoModel>;

fn fresh(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("request-edges-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn start(path: &Path, discord: &Arc<StandIn>, desk: &Arc<Desk>) -> Kureha {
    let config = Config {
        person: 1,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), NoModel, Arc::new(Quiet), events);
    bot.set_receiver(Some(desk.clone()));
    let looper = bot.clone();
    tokio::spawn(async move { looper.request_loop().await });
    bot
}

fn dm(text: &str) -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: 1,
        text: text.into(),
    }
}

/// A press on the button that hands request 1 over, under `name`.
fn press(name: &str) -> Incoming {
    Incoming::Button {
        author: 1,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id: 1,
            token: "t".to_string(),
        },
        custom_id: format!("kureha:request:take:1:{name}"),
    }
}

async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2))).await;
    }
}

fn read(path: &Path, column: &str) -> String {
    let conn = Connection::open(path).unwrap();
    let sql = format!("SELECT {column} FROM request WHERE id = 1");
    conn.query_row(&sql, [], |r| r.get(0)).unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_press_that_loses_its_name_while_it_is_written_blocks_no_later_one() {
    let path = fresh("name");
    let (discord, desk) = (Arc::new(StandIn::default()), Arc::new(Desk::default()));
    let bot = start(&path, &discord, &desk);
    bot.handle(dm("desk：短くして")).await.unwrap();
    settle(2).await;
    let name = read(&path, "name");
    // The card gets another name while the press waits to write.
    let conn = Connection::open(&path).unwrap();
    *discord.at_ack.lock().unwrap() = Some(Box::new(move || {
        conn.execute_batch("BEGIN IMMEDIATE; UPDATE request SET name = 'newer' WHERE id = 1;")
            .unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            conn.execute_batch("COMMIT;").unwrap();
        });
    }));
    bot.handle(press(&name)).await.unwrap();
    settle(2).await;
    assert_eq!(*desk.handed.lock().unwrap(), 0);
    assert!(discord.replies.lock().unwrap()[0].starts_with("このボタンはもう使えません。"));
    bot.handle(press("newer")).await.unwrap();
    settle(2).await;
    assert_eq!(*desk.handed.lock().unwrap(), 1, "the good button works");
}

#[tokio::test(start_paused = true)]
async fn an_unknown_end_is_told_once_though_the_card_can_never_be_edited() {
    let path = fresh("edit");
    let (discord, desk) = (Arc::new(StandIn::default()), Arc::new(Desk::default()));
    let bot = start(&path, &discord, &desk);
    bot.handle(dm("desk：短くして")).await.unwrap();
    settle(2).await;
    discord.no_edits.store(true, Ordering::SeqCst);
    bot.handle(press(&read(&path, "name"))).await.unwrap();
    settle(300).await;
    let sent = discord.sent.lock().unwrap();
    let told = sent.iter().filter(|m| m.contains("途中で切れました"));
    assert_eq!(told.count(), 1, "{sent:?}");
}

#[tokio::test(start_paused = true)]
async fn a_second_press_while_stopped_never_says_that_nothing_was_handed_over() {
    for holds in [true, false] {
        let path = fresh(&format!("stopped-{holds}"));
        let (discord, desk) = (Arc::new(StandIn::default()), Arc::new(Desk::default()));
        desk.holds.store(holds, Ordering::SeqCst);
        // The buttons stay on the card.
        discord.no_edits.store(true, Ordering::SeqCst);
        let bot = start(&path, &discord, &desk);
        bot.handle(dm("desk：短くして")).await.unwrap();
        settle(2).await;
        let name = read(&path, "name");
        bot.handle(press(&name)).await.unwrap();
        settle(2).await;
        bot.handle(dm("停止")).await.unwrap();
        settle(2).await;
        // This run, one after a restart, and a card of the same request with an older name.
        bot.handle(press(&name)).await.unwrap();
        let next = start(&path, &discord, &desk);
        next.children().set_open(false);
        next.handle(press(&name)).await.unwrap();
        next.handle(press("older")).await.unwrap();
        settle(2).await;
        assert_eq!(*discord.replies.lock().unwrap(), [ALREADY; 3], "{holds}");
        assert_eq!(*desk.handed.lock().unwrap(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_press_that_cannot_look_at_the_record_claims_nothing_of_the_hand_over() {
    let path = fresh("unread");
    let (discord, desk) = (Arc::new(StandIn::default()), Arc::new(Desk::default()));
    desk.holds.store(true, Ordering::SeqCst);
    discord.no_edits.store(true, Ordering::SeqCst);
    let bot = start(&path, &discord, &desk);
    bot.handle(dm("desk：短くして")).await.unwrap();
    settle(2).await;
    let name = read(&path, "name");
    bot.handle(press(&name)).await.unwrap();
    settle(2).await;
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("ALTER TABLE request RENAME TO away;")
        .unwrap();
    // After a restart nothing but the record knows of the press: with the gate open, then closed.
    let next = start(&path, &discord, &desk);
    next.handle(press(&name)).await.unwrap();
    next.children().set_open(false);
    next.handle(press(&name)).await.unwrap();
    settle(2).await;
    let replies = discord.replies.lock().unwrap();
    assert_eq!(replies.len(), 2);
    let unread = "頼みごと 1 が渡されたかどうか、いまは分かりません。";
    assert!(replies.iter().all(|r| r.starts_with(unread)), "{replies:?}");
    assert_eq!(*desk.handed.lock().unwrap(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_damaged_request_keeps_no_stop_from_being_written_and_no_other_card_from_its_end() {
    let path = fresh("damaged");
    let (discord, desk) = (Arc::new(StandIn::default()), Arc::new(Desk::default()));
    let bot = start(&path, &discord, &desk);
    bot.handle(dm("desk：一つめ")).await.unwrap();
    bot.handle(dm("desk：二つめ")).await.unwrap();
    settle(2).await;
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("UPDATE request SET state_at = 'no time' WHERE id = 1;")
        .unwrap();
    bot.handle(dm("停止")).await.unwrap();
    settle(2).await;
    let one = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(one("SELECT open FROM gate"), 0);
    let ended = "SELECT count(*) FROM request WHERE state = 'dismissed' AND why = 'stop'";
    assert_eq!(one(ended), 2);
    // Damaged again, and waiting: the resume ends it too, and the gate opens.
    conn.execute_batch("UPDATE request SET state = 'offered', why = '', state_at = 'no time';")
        .unwrap();
    bot.handle(dm("再開")).await.unwrap();
    settle(2).await;
    assert_eq!(one("SELECT open FROM gate"), 1);
    assert_eq!(one(ended), 2);
}

#[tokio::test(start_paused = true)]
async fn a_pressed_card_that_a_stop_ended_says_pressed_also_after_a_restart() {
    let path = fresh("pressed");
    let (discord, desk) = (Arc::new(StandIn::default()), Arc::new(Desk::default()));
    let bot = start(&path, &discord, &desk);
    bot.handle(dm("desk：短くして")).await.unwrap();
    settle(2).await;
    let gate = bot.children().clone();
    *desk.before.lock().unwrap() = Some(Box::new(move || {
        gate.set_open(false);
        gate.set_open(true);
    }));
    let name = read(&path, "name");
    bot.handle(press(&name)).await.unwrap();
    settle(2).await;
    assert_eq!(read(&path, "state || why"), "dismissedstop");
    bot.handle(press(&name)).await.unwrap();
    settle(2).await;
    let next = start(&path, &discord, &desk);
    next.handle(press(&name)).await.unwrap();
    settle(2).await;
    assert_eq!(*discord.replies.lock().unwrap(), [ALREADY, ALREADY]);
    assert_eq!(*desk.handed.lock().unwrap(), 0);
}
