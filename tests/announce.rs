//! kureha#13: the bot DMs the person the ordered pending list when makiba has a new pending
//! entry. A stand-in Discord and a stand-in pending source; no network.

use kureha::bot::{Bot, Config, Discord, InteractionRef, Log, Outgoing, Source};
use kureha::bot::{Children, Model, ModelError};
use kureha::{Error, store};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

const PERSON: u64 = 1;
const OTHER: u64 = 2;
/// The DM channel of a user in the stand-in: 1000 + the user id.
fn dm_of(user: u64) -> u64 {
    1000 + user
}

struct StandIn(mpsc::UnboundedSender<(u64, Outgoing)>);

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        let _ = self.0.send((channel, msg));
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(dm_of(user))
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

/// A source whose output the test changes.
struct Pending(Mutex<String>);
impl Source for Pending {
    fn read(&self) -> Result<String, Error> {
        Ok(self.0.lock().unwrap().clone())
    }
}

fn screen(entries: &[(i64, &str)]) -> String {
    let list: Vec<String> = entries
        .iter()
        .map(|(id, task)| {
            let n: i64 = task.rsplit('-').next().unwrap().parse().unwrap();
            format!(
                r#"{{"id": {id}, "version": "v{id}", "task_id": "{task}", "project": "a", "age_s": 60, "recommended_answer": "yes", "issue": {{"repo": "o/a", "number": {n}}}}}"#
            )
        })
        .collect();
    format!(
        r#"{{"interface": 3, "model": {{"answers": {{"entries": [{}]}},
            "ready": {{"not_ready": [
              {{"ref": "a#30", "kind": "held", "blocked_by": [{{"repo": "o/a", "issue": 11, "open": true, "alone": true}}]}}
            ]}}}}}}"#,
        list.join(",")
    )
}

fn setup() -> (
    Bot<StandIn, NoModel>,
    mpsc::UnboundedReceiver<(u64, Outgoing)>,
    rusqlite::Connection,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::new(config, Arc::new(StandIn(tx)), NoModel, Arc::new(Quiet));
    (
        bot,
        rx,
        store::open(std::path::Path::new(":memory:")).unwrap(),
    )
}

async fn next(rx: &mut mpsc::UnboundedReceiver<(u64, Outgoing)>) -> (u64, Outgoing) {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("watchdog: no send within 10 s")
        .unwrap()
}

async fn quiet(rx: &mut mpsc::UnboundedReceiver<(u64, Outgoing)>) {
    tokio::time::sleep(Duration::from_millis(300)).await;
    if let Ok(sent) = rx.try_recv() {
        panic!("unexpected send: {sent:?}");
    }
}

#[tokio::test]
async fn a_new_entry_sends_one_dm_with_the_ordered_list_and_its_unblocks() {
    let (bot, mut rx, mut conn) = setup();
    let source = Arc::new(Pending(Mutex::new(screen(&[(1, "r1-11"), (2, "r1-12")]))));
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 2);
    let (channel, msg) = next(&mut rx).await;
    assert_eq!(channel, dm_of(PERSON));
    assert_ne!(channel, dm_of(OTHER));
    assert!(msg.buttons.is_empty(), "no approve, decline or stop button");
    assert!(msg.text.chars().count() <= 2000);
    assert!(msg.text.contains("`makiba answer`"), "{}", msg.text);
    // Ranked: r1-11 unblocks a#30 and sorts before r1-12.
    let first = msg.text.find("r1-11").expect("r1-11 listed");
    let second = msg.text.find("r1-12").expect("r1-12 listed");
    assert!(first < second, "{}", msg.text);
    assert!(msg.text.contains("影響: 1"), "{}", msg.text);
    assert!(
        msg.text.contains("単独で着手可能にする数: 1"),
        "{}",
        msg.text
    );
    quiet(&mut rx).await;
}

#[tokio::test]
async fn the_same_entry_seen_again_sends_nothing_and_a_new_one_sends_one_message() {
    let (bot, mut rx, mut conn) = setup();
    let source = Arc::new(Pending(Mutex::new(screen(&[(1, "r1-11")]))));
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 1);
    next(&mut rx).await;
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 0);
    quiet(&mut rx).await;

    *source.0.lock().unwrap() = screen(&[(1, "r1-11"), (3, "r1-13"), (4, "r1-14")]);
    assert_eq!(bot.announce_pending(&source, &mut conn).await.unwrap(), 2);
    let (channel, msg) = next(&mut rx).await;
    assert_eq!(channel, dm_of(PERSON));
    assert!(msg.text.contains("r1-13") && msg.text.contains("r1-14"));
    quiet(&mut rx).await;
}

#[tokio::test]
async fn nothing_is_sent_to_anyone_but_the_person() {
    let (bot, mut rx, mut conn) = setup();
    let source = Arc::new(Pending(Mutex::new(screen(&[(1, "r1-11")]))));
    bot.announce_pending(&source, &mut conn).await.unwrap();
    *source.0.lock().unwrap() = screen(&[(1, "r1-11"), (2, "r1-12")]);
    bot.announce_pending(&source, &mut conn).await.unwrap();
    for _ in 0..2 {
        assert_eq!(next(&mut rx).await.0, dm_of(PERSON));
    }
    quiet(&mut rx).await;
}

#[tokio::test]
async fn a_long_list_is_cut_to_one_message() {
    let (bot, mut rx, mut conn) = setup();
    let many: Vec<(i64, String)> = (1..=60).map(|i| (i, format!("r1-{i}"))).collect();
    let refs: Vec<(i64, &str)> = many.iter().map(|(i, t)| (*i, t.as_str())).collect();
    let source = Arc::new(Pending(Mutex::new(screen(&refs))));
    bot.announce_pending(&source, &mut conn).await.unwrap();
    let (_, msg) = next(&mut rx).await;
    assert!(msg.text.chars().count() <= 2000);
    assert!(msg.text.contains("ほか"), "{}", msg.text);
    assert!(msg.text.contains("`makiba answer`"));
    quiet(&mut rx).await;
}

// kureha#7: the DM carries the model's checked "why now" under each entry, and goes out without
// it whenever the model gives nothing usable.

/// A model that answers with a fixed result, counts its calls, and runs a hook while it is asked.
struct Scripted {
    answer: Result<String, ModelError>,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    hook: Box<dyn Fn() + Send + Sync>,
    hang: bool,
}

impl Model for Scripted {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        (self.hook)();
        if self.hang {
            std::future::pending::<()>().await;
        }
        self.answer.clone()
    }
}

fn proposals(list: &[(i64, &str)]) -> String {
    let items: Vec<String> = list
        .iter()
        .map(|(id, why)| {
            format!(r#"{{"decide": "d", "why_now": "{why}", "observation_ids": [{id}]}}"#)
        })
        .collect();
    format!("[{}]", items.join(","))
}

struct Rig {
    bot: Bot<StandIn, Scripted>,
    rx: mpsc::UnboundedReceiver<(u64, Outgoing)>,
    conn: rusqlite::Connection,
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

fn rig(
    source: &Arc<Pending>,
    answer: Result<String, ModelError>,
    hook: impl Fn(&Pending) + Send + Sync + 'static,
    hang: bool,
) -> Rig {
    let (tx, rx) = mpsc::unbounded_channel();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let src = source.clone();
    let model = Scripted {
        answer,
        calls: calls.clone(),
        hook: Box::new(move || hook(&src)),
        hang,
    };
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    Rig {
        bot: Bot::new(config, Arc::new(StandIn(tx)), model, Arc::new(Quiet)),
        rx,
        conn: store::open(std::path::Path::new(":memory:")).unwrap(),
        calls,
    }
}

/// The text of the one DM an announce sends, for a model that gives nothing.
async fn dm_without_why(entries: &[(i64, &str)]) -> String {
    let source = Arc::new(Pending(Mutex::new(screen(entries))));
    let mut r = rig(&source, Err(ModelError::Failed("no".into())), |_| {}, false);
    r.bot.announce_pending(&source, &mut r.conn).await.unwrap();
    next(&mut r.rx).await.1.text
}

#[tokio::test]
async fn why_now_of_a_stale_id_is_not_shown_and_the_dm_still_goes() {
    let entries = [(1, "r1-11"), (2, "r1-12")];
    let source = Arc::new(Pending(Mutex::new(screen(&entries))));
    // While the model works, entry 2 is answered and leaves the screen.
    let answer = proposals(&[(1, "WHY-ONE"), (2, "WHY-GONE"), (99, "WHY-NEVER-HANDED")]);
    let mut r = rig(
        &source,
        Ok(answer),
        |s| *s.0.lock().unwrap() = screen(&[(1, "r1-11")]),
        false,
    );
    assert_eq!(
        r.bot.announce_pending(&source, &mut r.conn).await.unwrap(),
        2
    );
    let (channel, msg) = next(&mut r.rx).await;
    assert_eq!(channel, dm_of(PERSON));
    // The valid one is under its entry; the stale and the never-handed ones are not shown.
    assert!(msg.text.contains("なぜ今: WHY-ONE"), "{}", msg.text);
    assert!(!msg.text.contains("WHY-GONE"), "{}", msg.text);
    assert!(!msg.text.contains("WHY-NEVER-HANDED"), "{}", msg.text);
    // The DM still lists both entries, with the counts the program computed.
    assert!(msg.text.contains("r1-11") && msg.text.contains("r1-12"));
    assert!(msg.text.contains("影響: 1"), "{}", msg.text);
    let line = msg.text.find("r1-11").unwrap();
    let why = msg.text.find("WHY-ONE").unwrap();
    let next_entry = msg.text.find("r1-12").unwrap();
    assert!(line < why && why < next_entry, "{}", msg.text);
    assert_eq!(r.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    quiet(&mut r.rx).await;
}

#[tokio::test]
async fn one_model_call_serves_the_whole_dm_and_each_why_is_cut_to_one_line() {
    let entries = [(1, "r1-11"), (2, "r1-12"), (3, "r1-13")];
    let source = Arc::new(Pending(Mutex::new(screen(&entries))));
    let long = format!("first\\nsecond {}", "あ".repeat(300));
    let answer = proposals(&[(1, "A-WHY"), (3, &long)]);
    let mut r = rig(&source, Ok(answer), |_| {}, false);
    r.bot.announce_pending(&source, &mut r.conn).await.unwrap();
    let (_, msg) = next(&mut r.rx).await;
    assert_eq!(r.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(msg.text.contains("なぜ今: A-WHY"), "{}", msg.text);
    let shown = msg
        .text
        .lines()
        .find(|l| l.contains("なぜ今: first second"))
        .unwrap_or_else(|| panic!("{}", msg.text));
    assert!(shown.chars().count() < 120, "{shown}");
    assert!(msg.text.chars().count() <= 2000);
    quiet(&mut r.rx).await;
}

#[tokio::test]
async fn a_model_that_fails_or_answers_badly_leaves_the_dm_as_it_was() {
    let entries = [(1, "r1-11"), (2, "r1-12")];
    let plain = dm_without_why(&entries).await;
    assert!(!plain.contains("なぜ今"), "{plain}");
    for answer in [
        Err(ModelError::GateClosed),
        Ok("not json".to_string()),
        Ok(r#"[{"decide":"d","why_now":"W","observation_ids":[1],"approve":true}]"#.to_string()),
        Ok(r#"[{"decide":"d","why_now":"W","observation_ids":[1,2]}]"#.to_string()),
        Ok(r#"[{"decide":"d","why_now":"W","observation_ids":[]}]"#.to_string()),
    ] {
        let source = Arc::new(Pending(Mutex::new(screen(&entries))));
        let mut r = rig(&source, answer.clone(), |_| {}, false);
        r.bot.announce_pending(&source, &mut r.conn).await.unwrap();
        assert_eq!(next(&mut r.rx).await.1.text, plain, "{answer:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_model_past_twenty_seconds_leaves_the_dm_as_it_was() {
    let entries = [(1, "r1-11")];
    let plain = dm_without_why(&entries).await;
    let source = Arc::new(Pending(Mutex::new(screen(&entries))));
    let mut r = rig(&source, Ok(proposals(&[(1, "LATE")])), |_| {}, true);
    r.bot.announce_pending(&source, &mut r.conn).await.unwrap();
    let (_, msg) = r.rx.recv().await.unwrap();
    assert_eq!(msg.text, plain);
    assert_eq!(r.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}
