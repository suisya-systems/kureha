//! kureha#493: once an older record was put back, a reminder deleted less than 24 hours ago can still be
//! taken back. The button on the old answer is refused (kureha#460); the list of the reminders names the
//! deletion, with a button that works, also before the person resumes, and the DM of that start says so.
//! The 24 hours still count from the deletion, and an ordinary restart sends nothing more.
//!
//! Driven through the program's own start (`kureha::bot::start`), with a stand-in for Discord and
//! nothing connected, on a record in a folder of its own. No case needs a port; every text is made
//! up. The wall clock starts on Saturday 2026-12-26 at 10:00 in the person's zone (UTC+9).

use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::bot::no_model::Why;
use kureha::bot::{
    Clock, Config, Discord, ForBot, Incoming, InteractionRef, Laid, LaidError, Log, Outgoing,
    StartedModel, gate,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinSet;

const PERSON: u64 = 1;
const DM: u64 = 1001;

const OLD: &str = "このボタンは、古い記録を戻す前か、kureha を更新する前のものなので、もう使えません。何もしていません。いまの状態を見るには「screen」か「画面」と送ってください。";
const EMPTY: &str = "覚えているお知らせはありません。";
const OVER: &str = "24時間を過ぎたため、元に戻せません。";

/// What marks the DM of a start on a record that was put back, a receipt and the DM of a time.
const HEAD: &str = "止めた状態で始めました";
const RECEIPT: &str = "覚えました ・ お知らせ";
const DUE: &str = "のお知らせです。";
const LATE: &str = "遅れてのお知らせです";

/// The line of that DM that names `n` deletions.
fn line(n: usize) -> String {
    format!(
        "消したばかりのお知らせが{n}件あります。「お知らせ」と送ると一覧に出て、消してから24時間までは元に戻せます（再開の前でも戻せます）。"
    )
}

// ---- the stand-ins

#[derive(Debug, Clone, Default)]
struct Shown {
    text: String,
    /// The label and the custom id of each button.
    buttons: Vec<(String, String)>,
}

fn plain(msg: Outgoing) -> Shown {
    Shown {
        text: msg.text,
        buttons: msg
            .buttons
            .into_iter()
            .map(|b| (b.label, b.custom_id))
            .collect(),
    }
}

fn laid(msg: Laid) -> Shown {
    fn walk(parts: &Value, out: &mut Shown) {
        for p in parts.as_array().into_iter().flatten() {
            if let Some(text) = p["content"].as_str() {
                out.text.push_str(text);
                out.text.push('\n');
            }
            if let Some(id) = p["custom_id"].as_str() {
                let label = p["label"].as_str().unwrap_or_default();
                out.buttons.push((label.to_string(), id.to_string()));
            }
            walk(&p["components"], out);
        }
    }
    let mut out = Shown::default();
    walk(&msg.components, &mut out);
    out
}

/// Discord, the same one for every run of a case.
#[derive(Default)]
struct StandIn {
    /// The new DMs.
    messages: Mutex<Vec<Shown>>,
    /// The answers to presses.
    replies: Mutex<Vec<Shown>>,
}

impl StandIn {
    fn take(&self, msg: Shown) -> u64 {
        let mut messages = self.messages.lock().unwrap();
        messages.push(msg);
        5000 + messages.len() as u64
    }
    fn reply(&self, msg: Shown) {
        self.replies.lock().unwrap().push(msg);
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.take(plain(msg));
        Ok(())
    }
    async fn send_note(&self, _: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        Ok(Some(self.take(plain(msg))))
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        self.take(laid(msg));
        Ok(())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        Ok(Some(self.take(laid(msg))))
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.reply(plain(msg));
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.reply(plain(msg));
        Ok(())
    }
    /// The list drawn anew in its place.
    async fn answer_deferred(&self, _: &InteractionRef, _: Laid) -> Result<(), LaidError> {
        Ok(())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// Runs with tokio's paused clock, and is moved by [`Wall::set`].
struct Wall(Mutex<(Timestamp, tokio::time::Instant)>);

impl Wall {
    fn set(&self, local: &str) {
        *self.0.lock().unwrap() = (at(local), tokio::time::Instant::now());
    }
}

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        let (base, start) = *self.0.lock().unwrap();
        base + SignedDuration::try_from(start.elapsed()).unwrap()
    }
}

// ---- the rig

fn zone() -> TimeZone {
    TimeZone::fixed(tz::offset(9))
}

fn at(local: &str) -> Timestamp {
    zone().to_timestamp(local.parse().unwrap()).unwrap()
}

/// Lets `secs` of the paused clock pass; the blocking pool gets a real moment at each.
async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2))).await;
    }
}

/// One record, and Discord over all runs on it.
struct World {
    dir: PathBuf,
    db: PathBuf,
    discord: Arc<StandIn>,
}

impl World {
    fn new(name: &str) -> World {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("deletion-back-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("kureha.db");
        drop(store::open(&db).unwrap());
        World {
            dir,
            db,
            discord: Arc::default(),
        }
    }

    /// A start of `kureha bot` on the record, at the local time `now`.
    fn start(&self, now: &str) -> Run {
        let isolated = ForBot::NoModel {
            why: Why::Unset,
            said: "made up".to_string(),
            person_key: None,
        };
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(60),
            stop_limit: Duration::from_secs(5),
        };
        let bot = kureha::bot::start(
            isolated,
            |_| panic!("a start with no model made one"),
            config,
            self.discord.clone(),
            &self.db,
            Arc::new(Quiet),
            Arc::new(EventLog::open(&self.db).unwrap()),
        )
        .unwrap();
        let wall = Arc::new(Wall(Mutex::new((at(now), tokio::time::Instant::now()))));
        bot.set_clock(wall.clone());
        bot.set_time_zone(zone());
        bot.set_makiba_connected(false);
        let mut loops = JoinSet::new();
        let b = bot.clone();
        loops.spawn(async move { b.promise_loop().await });
        // It tells what a start on a record that was put back held.
        loops.spawn(gate::run(bot.clone()));
        Run {
            bot,
            db: self.db.clone(),
            discord: self.discord.clone(),
            wall,
            _loops: loops,
        }
    }

    fn copy(&self) -> PathBuf {
        let to = self.dir.join("older.db");
        std::fs::copy(&self.db, &to).unwrap();
        to
    }

    /// The way back of `docs/release.md`, section 5.
    fn put_back(&self, older: &PathBuf) {
        std::fs::rename(&self.db, self.dir.join("kureha.db.newer")).unwrap();
        std::fs::copy(older, &self.db).unwrap();
    }
}

/// One run of the bot. Its loops end with it.
struct Run {
    bot: kureha::bot::Bot<StandIn, StartedModel>,
    db: PathBuf,
    discord: Arc<StandIn>,
    wall: Arc<Wall>,
    _loops: JoinSet<()>,
}

impl Run {
    async fn end(self) {
        drop(self);
        settle(2).await;
    }

    async fn say(&self, text: &str) {
        let said = Incoming::Message {
            channel: DM,
            guild: None,
            author: PERSON,
            text: text.to_string(),
        };
        self.bot.handle(said).await.unwrap();
        settle(4).await;
    }

    /// The person's word after a start on a record that was put back, which begins stopped
    /// (kureha#475).
    async fn resume(&self) {
        self.say("再開").await;
        assert!(self.bot.children().is_open());
        settle(130).await;
    }

    async fn ask(&self, request: &str) {
        let before = self.taken(RECEIPT);
        self.say(request).await;
        assert_eq!(self.taken(RECEIPT), before + 1, "{:#?}", self.messages());
    }

    /// Asks for the list, and gives it.
    async fn list(&self) -> Shown {
        let before = self.messages().len();
        self.say("お知らせ").await;
        let mut new = self.messages().split_off(before);
        assert_eq!(new.len(), 1, "{new:#?}");
        new.remove(0)
    }

    /// Presses the button `id` and gives what is answered.
    async fn press(&self, id: &str) -> Shown {
        static NEXT: AtomicU64 = AtomicU64::new(10_000);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let before = self.discord.replies.lock().unwrap().len();
        let press = Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id: n,
                token: format!("t{n}"),
            },
            custom_id: id.to_string(),
        };
        self.bot.handle(press).await.unwrap();
        settle(3).await;
        let mut out = Shown::default();
        for reply in &self.discord.replies.lock().unwrap()[before..] {
            out.text.push_str(reply.text.trim());
            out.buttons.extend(reply.buttons.clone());
        }
        out
    }

    /// Deletes number `n` of the list, and gives the button of the answer that takes it back.
    async fn delete(&self, n: usize) -> String {
        let list = self.list().await;
        let answer = self.press(&button(&list, &format!("{n} 消す"))).await;
        assert!(answer.text.contains("消しました"), "{answer:#?}");
        button(&answer, "元に戻す")
    }

    fn messages(&self) -> Vec<Shown> {
        self.discord.messages.lock().unwrap().clone()
    }

    fn taken(&self, words: &str) -> usize {
        let all = self.messages();
        all.iter().filter(|m| m.text.contains(words)).count()
    }

    fn newest(&self, words: &str) -> Shown {
        let all = self.messages().into_iter().rev();
        let found = all.into_iter().find(|m| m.text.contains(words));
        found.unwrap_or_else(|| panic!("no DM with {words}: {:#?}", self.messages()))
    }

    fn column(&self, sql: &str) -> Vec<String> {
        let conn = Connection::open(&self.db).unwrap();
        let mut stmt = conn.prepare(sql).unwrap();
        let found = stmt.query_map([], |r| r.get(0)).unwrap();
        found.map(Result::unwrap).collect()
    }

    fn states(&self) -> Vec<String> {
        self.column("SELECT state FROM reminder ORDER BY id")
    }
}

/// The id of the button called `label` on `shown`.
fn button(shown: &Shown, label: &str) -> String {
    let found = shown.buttons.iter().find(|(l, _)| l == label);
    let found = found.unwrap_or_else(|| panic!("no button {label}: {shown:#?}"));
    found.1.clone()
}

/// The start at `now` on the older record, stopped, once it told what it held.
async fn put_back(world: &World, older: &PathBuf, now: &str) -> Run {
    world.put_back(older);
    let run = world.start(now);
    settle(30).await;
    assert!(!run.bot.children().is_open());
    assert_eq!(run.taken(HEAD), 1, "{:#?}", run.messages());
    run
}

// ---- the cases

#[tokio::test(start_paused = true)]
async fn a_deletion_is_taken_back_from_the_list_after_an_older_record_was_put_back() {
    let world = World::new("waiting");
    let run = world.start("2026-12-26T10:00");
    run.ask("18:00に、振り込みのこと言って").await;
    let old = run.delete(1).await;
    run.end().await;
    let older = world.copy();

    // An ordinary restart sends nothing, and its list names no deletion.
    let run = world.start("2026-12-26T12:00");
    let sent = run.messages().len();
    settle(130).await;
    assert_eq!(run.messages().len(), sent, "{:#?}", run.messages());
    let list = run.list().await;
    assert!(list.text.contains(EMPTY), "{list:#?}");
    assert!(!list.text.contains("消してあります"), "{list:#?}");
    run.end().await;

    let run = put_back(&world, &older, "2026-12-26T13:00").await;
    assert!(
        run.newest(HEAD).text.contains(&line(1)),
        "{:#?}",
        run.messages()
    );
    assert_eq!(run.press(&old).await.text, OLD);
    let list = run.list().await;
    let entry =
        "12月26日（土）18:00 のお知らせ ・ 消してあります（12月27日（日）10:00 まで元に戻せます）";
    for words in ["消したお知らせ 1件", entry, "> 振り込み"] {
        assert!(list.text.contains(words), "{words}: {list:#?}");
    }
    let answer = run.press(&button(&list, "1 元に戻す")).await;
    assert!(
        answer
            .text
            .contains("元に戻しました：12月26日（土）18:00 のお知らせ"),
        "{answer:#?}"
    );
    assert_eq!(run.states(), ["waiting"]);
    let list = run.list().await;
    assert!(!list.text.contains("消し"), "{list:#?}");

    // The receipt comes once more, after the resume, with a button that works.
    assert_eq!(run.taken(RECEIPT), 1, "{:#?}", run.messages());
    run.resume().await;
    assert_eq!(run.taken(RECEIPT), 2, "{:#?}", run.messages());
    let sent = run.messages().len();
    run.end().await;
    let run = world.start("2026-12-26T14:00");
    settle(130).await;
    assert_eq!(run.messages().len(), sent, "{:#?}", run.messages());
    run.press(&button(&run.newest(RECEIPT), "取り消す")).await;
    assert_eq!(run.states(), ["cancelled"]);
}

#[tokio::test(start_paused = true)]
async fn a_told_one_that_is_taken_back_is_told_once_more_with_buttons_that_work() {
    let world = World::new("told");
    let run = world.start("2026-12-26T10:00");
    run.ask("12:00に、電話のこと言って").await;
    run.wall.set("2026-12-26T12:00");
    settle(130).await;
    assert_eq!(run.taken(DUE), 1, "{:#?}", run.messages());
    run.delete(1).await;
    run.end().await;
    let older = world.copy();

    let run = put_back(&world, &older, "2026-12-26T14:00").await;
    let list = run.list().await;
    run.press(&button(&list, "1 元に戻す")).await;
    assert_eq!(run.states(), ["told"]);
    settle(130).await;
    assert_eq!(run.taken(DUE), 1, "nothing before the resume");
    run.resume().await;
    assert_eq!(run.taken(DUE), 2, "{:#?}", run.messages());
    // It was told at its time, so it does not say that it was missed.
    assert_eq!(run.taken(LATE), 0, "{:#?}", run.messages());
    run.press(&button(&run.newest(DUE), "済んだ")).await;
    assert_eq!(run.states(), ["done"]);
}

#[tokio::test(start_paused = true)]
async fn a_deletion_whose_24_hours_are_over_stays_deleted() {
    let world = World::new("over");
    let run = world.start("2026-12-26T10:00");
    run.ask("18:00に、家賃のこと言って").await;
    run.delete(1).await;
    run.wall.set("2026-12-26T12:00");
    run.ask("明日の18:00に、本のこと言って").await;
    run.delete(1).await;
    run.end().await;
    let older = world.copy();

    let run = put_back(&world, &older, "2026-12-27T11:00").await;
    assert!(
        run.newest(HEAD).text.contains(&line(1)),
        "{:#?}",
        run.messages()
    );
    let list = run.list().await;
    assert!(list.text.contains("> 本"), "{list:#?}");
    assert!(!list.text.contains("家賃"), "{list:#?}");
    run.press(&button(&list, "1 元に戻す")).await;
    run.resume().await;
    assert_eq!(run.states(), ["cancelled", "waiting"]);
    assert_eq!(
        run.column("SELECT body FROM reminder ORDER BY id"),
        ["", "本"]
    );
    let kept = "SELECT CAST(count(*) AS TEXT) FROM reminder_deleted";
    assert_eq!(run.column(kept), ["1"]);
}

#[tokio::test(start_paused = true)]
async fn the_24_hours_still_count_from_the_deletion() {
    let world = World::new("deadline");
    let run = world.start("2026-12-26T10:00");
    run.ask("18:00に、振り込みのこと言って").await;
    run.wall.set("2026-12-26T11:00");
    run.delete(1).await;
    run.end().await;
    let older = world.copy();

    let run = put_back(&world, &older, "2026-12-27T10:59").await;
    let list = run.list().await;
    assert!(
        list.text
            .contains("（12月27日（日）11:00 まで元に戻せます）"),
        "{list:#?}"
    );
    run.wall.set("2026-12-27T11:01");
    let answer = run.press(&button(&list, "1 元に戻す")).await;
    assert!(answer.text.contains(OVER), "{answer:#?}");
    assert_eq!(run.states(), ["deleted"]);
    let list = run.list().await;
    assert!(list.text.contains(EMPTY), "{list:#?}");
}
