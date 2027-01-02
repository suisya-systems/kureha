//! At each new session kureha looks back at the DM. A stop word there, with no later resume word, stops
//! it when the gate is open. Discord and the model are stand-ins and the clock is paused; no test binds a
//! port.

use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError, Outgoing,
    Past,
};
use kureha::store::EventLog;
use std::cmp::Reverse;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::sleep;

const PERSON: u64 = 1;
const KUREHA: u64 = 2;
const DM: u64 = 1001;
const LATE: &str =
    "に送られた停止の言葉を、つながっていなかったため、遅れて受け取りました。\n停止しました。";
const STOPPED: &str = "停止しました。";
const NOT_ANSWERED: &str = "停止したので、答えていません。";
const ALREADY_STOPPED: &str = "すでに停止しています。";
const RESUMED: &str = "再開しました。";
const ALREADY_OPEN: &str = "ゲートはすでに開いています。";
const CLOSED: &str = "ゲートが閉じています";
/// What stands in an ordinary message, and in no log and no record.
const ORDINARY: &str = "内緒の話";

/// The DM as Discord keeps it, and what the calls do.
#[derive(Default)]
struct StandIn {
    past: Mutex<Vec<Past>>,
    /// Comes into the DM once a page was read.
    arriving: Mutex<Vec<Past>>,
    /// The `before` of each page asked for.
    pages: Mutex<Vec<Option<u64>>>,
    /// How many pages are given before the next ones fail, and how many fail then.
    good: AtomicUsize,
    failing: AtomicUsize,
    /// How many sends Discord refuses.
    refusing: AtomicUsize,
    /// A page, once it is read, or a send waits until it is let go.
    held_page: Mutex<Option<Arc<Notify>>>,
    held_send: Mutex<Option<Arc<Notify>>>,
    sent: Mutex<Vec<String>>,
}

fn one_less(n: &AtomicUsize) -> bool {
    let less = |n: usize| n.checked_sub(1);
    n.fetch_update(Ordering::SeqCst, Ordering::SeqCst, less)
        .is_ok()
}

async fn held(by: &Mutex<Option<Arc<Notify>>>) {
    let by = by.lock().unwrap().take();
    if let Some(by) = by {
        by.notified().await;
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        if one_less(&self.refusing) {
            return Err("refused".into());
        }
        held(&self.held_send).await;
        self.sent.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn newest_messages(
        &self,
        channel: u64,
        before: Option<u64>,
    ) -> Result<Vec<Past>, String> {
        assert_eq!(channel, DM);
        self.pages.lock().unwrap().push(before);
        if !one_less(&self.good) && one_less(&self.failing) {
            return Err("no answer".into());
        }
        let page = {
            let mut past = self.past.lock().unwrap();
            past.sort_by_key(|m| Reverse(m.id));
            let older = |m: &&Past| before.is_none_or(|before| m.id < before);
            let page = past.iter().filter(older).take(100).cloned().collect();
            past.append(&mut self.arriving.lock().unwrap());
            page
        };
        held(&self.held_page).await;
        Ok(page)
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

/// Never answers; counts the questions.
#[derive(Default)]
struct Thinking(Arc<AtomicUsize>);
impl Model for Thinking {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        std::future::pending().await
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);
impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

/// An id that Discord gives `ms` milliseconds after 12 January 2015, 13:46:40 in UTC.
fn id(ms: u64) -> u64 {
    (1_000_000_000 + ms) << 22
}

fn past(ms: u64, author: u64, text: &str) -> Past {
    Past {
        id: id(ms),
        author,
        text: text.into(),
        edited: false,
    }
}

fn mine(ms: u64, text: &str) -> Past {
    past(ms, PERSON, text)
}

/// `n` messages of kureha's own, a second apart from `ms` on.
fn others(ms: u64, n: u64) -> Vec<Past> {
    (0..n).map(|i| past(ms + i * 1_000, KUREHA, "x")).collect()
}

struct Rig {
    bot: Bot<StandIn, Thinking>,
    discord: Arc<StandIn>,
    asked: Arc<AtomicUsize>,
    log: Arc<Lines>,
}

fn config() -> Config {
    Config {
        person: PERSON,
        defer_after: Duration::from_secs(1_000_000),
        stop_limit: Duration::from_secs(5),
    }
}

/// A bot with an open gate and `dm` in the DM.
fn rig(dm: Vec<Past>) -> Rig {
    rig_on(dm, None)
}

fn rig_on(dm: Vec<Past>, events: Option<Arc<EventLog>>) -> Rig {
    let discord = Arc::new(StandIn::default());
    *discord.past.lock().unwrap() = dm;
    let (model, log) = (Thinking::default(), Arc::new(Lines::default()));
    let asked = model.0.clone();
    let bot = match events {
        Some(events) => Bot::with_events(config(), discord.clone(), model, log.clone(), events),
        None => Bot::new(config(), discord.clone(), model, log.clone()),
    };
    Rig {
        bot,
        discord,
        asked,
        log,
    }
}

fn fresh_db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let path = dir.join(format!("stop-word-look-back-{name}.db"));
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    path
}

impl Rig {
    /// Gives a message with its id, and waits until it is dealt with.
    async fn say(&self, ms: u64, text: &str) {
        self.give(ms, text).await.unwrap();
    }

    fn give(&self, ms: u64, text: &str) -> tokio::task::JoinHandle<()> {
        let message = Incoming::Message {
            author: PERSON,
            guild: None,
            channel: DM,
            text: text.into(),
        };
        self.bot.handle_message(id(ms), message)
    }

    /// A new session, and all that comes of it at once.
    async fn session(&self) {
        self.bot.new_session();
        sleep(Duration::from_secs(1)).await;
    }

    fn open(&self) -> bool {
        self.bot.children().is_open()
    }

    fn sent(&self) -> Vec<String> {
        self.discord.sent.lock().unwrap().clone()
    }

    fn pages(&self) -> usize {
        self.discord.pages.lock().unwrap().len()
    }

    /// Stopped, with the one reply that says it came late.
    fn stopped_late(&self, case: &str) {
        assert!(!self.open(), "{case}");
        let sent = self.sent();
        assert_eq!(sent.len(), 1, "{case}: {sent:?}");
        assert!(sent[0].contains(LATE), "{case}: {sent:?}");
    }

    fn untouched(&self, case: &str) {
        assert!(self.open(), "{case}");
        assert_eq!(self.sent(), [""; 0], "{case}");
    }
}

fn starts(sent: &[String], with: &[&str]) {
    assert_eq!(sent.len(), with.len(), "{sent:?}");
    for (sent, with) in sent.iter().zip(with) {
        assert!(sent.starts_with(with), "{with}: {sent:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_stop_word_in_the_dm_stops_as_one_that_arrives() {
    let path = fresh_db("stops");
    let events = Arc::new(EventLog::open(&path).unwrap());
    let r = rig_on(vec![mine(10_000, "停止")], Some(events.clone()));
    r.bot.set_time_zone(jiff::tz::TimeZone::UTC);
    // A DM on its way, and one that waits behind it.
    let let_go = Arc::new(Notify::new());
    *r.discord.held_send.lock().unwrap() = Some(let_go.clone());
    let dm = |text: &str| Outgoing::model_answer(text);
    assert!(r.bot.outbox().enqueue(DM, dm("first")));
    sleep(Duration::from_secs(1)).await;
    assert!(r.bot.outbox().enqueue(DM, dm("second")));

    r.session().await;
    assert!(!r.open());
    assert!(!events.gate_is_open().unwrap());
    let_go.notify_one();
    sleep(Duration::from_secs(1)).await;
    let sent = r.sent();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(!sent.contains(&"second".to_string()), "{sent:?}");
    let reply = sent.iter().find(|t| *t != "first").unwrap();
    let late = format!("1月12日 13:46{LATE}");
    assert!(reply.starts_with(&late), "{reply}");
    assert!(reply.contains("送信を1件取り消し"), "{reply}");
    assert_eq!(r.asked.load(Ordering::SeqCst), 0);

    // The next session finds it stopped.
    r.session().await;
    assert_eq!(r.sent().len(), 2);
    r.say(20_000, "再開").await;
    assert!(r.open());
}

#[tokio::test(start_paused = true)]
async fn the_later_of_the_two_words_counts() {
    let edited = |ms, text| Past {
        edited: true,
        ..mine(ms, text)
    };
    let stop = || mine(10_000, "停止");
    for (after, stops) in [(-5_000, true), (0, true), (1_000, true), (1_001, false)] {
        let resume = mine(10_000u64.checked_add_signed(after).unwrap(), "再開");
        let r = rig(vec![stop(), resume]);
        r.session().await;
        match stops {
            true => r.stopped_late(&after.to_string()),
            false => r.untouched(&after.to_string()),
        }
    }
    // What was edited into a resume word was none as it arrived; an edited stop word counts.
    let r = rig(vec![stop(), edited(20_000, "再開")]);
    r.session().await;
    r.stopped_late("an edited resume word");
    let r = rig(vec![edited(10_000, "停止")]);
    r.session().await;
    r.stopped_late("an edited stop word");
}

#[tokio::test(start_paused = true)]
async fn a_closed_gate_stays_closed_and_takes_only_a_later_resume() {
    for dm in [
        vec![mine(30_000, "停止")],
        vec![mine(30_000, "停止"), mine(40_000, "再開")],
    ] {
        let r = rig(dm);
        r.say(10_000, "停止").await;
        r.session().await;
        assert!(!r.open());
        starts(&r.sent(), &[STOPPED]);
        // Later than the stop that arrived, and not than the one in the DM.
        r.say(20_000, "再開").await;
        assert!(!r.open());
        starts(&r.sent(), &[STOPPED, CLOSED]);
        r.say(50_000, "再開").await;
        assert!(r.open());
        assert!(r.sent().last().unwrap().starts_with(RESUMED));
    }
}

#[tokio::test(start_paused = true)]
async fn nothing_else_in_the_dm_does_anything() {
    let path = fresh_db("ordinary");
    let events = Arc::new(EventLog::open(&path).unwrap());
    let rows = || -> i64 {
        let sql = "SELECT (SELECT count(*) FROM event) + (SELECT count(*) FROM notice)";
        events.with_conn(|c| c.query_row(sql, [], |r| r.get(0)).unwrap())
    };
    let dm = vec![
        past(10_000, KUREHA, "停止"),
        mine(20_000, ORDINARY),
        mine(30_000, "もう停止しないで"),
        mine(40_000, "再開"),
        mine(50_000, "画面"),
    ];
    let r = rig_on(dm, Some(events.clone()));
    let before = rows();
    r.session().await;
    assert_eq!(r.pages(), 1);
    r.untouched("no stop word of the person's");
    assert_eq!(rows(), before);
    assert_eq!(r.asked.load(Ordering::SeqCst), 0);
    assert_eq!(*r.log.0.lock().unwrap(), [""; 0]);
}

#[tokio::test(start_paused = true)]
async fn a_dm_that_cannot_be_read_is_tried_again() {
    let r = rig(vec![mine(10_000, "停止")]);
    r.discord.failing.store(1, Ordering::SeqCst);
    r.session().await;
    r.untouched("no page yet");
    sleep(Duration::from_secs(10)).await;
    r.stopped_late("the second try");
    assert_eq!(r.pages(), 2);
}

/// The person resumes after the page was read, which so does not show it.
#[tokio::test(start_paused = true)]
async fn a_resume_that_arrives_meanwhile_counts() {
    for (at, stops) in [(5_000, true), (10_500, true), (20_000, false)] {
        let r = rig(vec![mine(10_000, "停止")]);
        let _under_way = r.give(1_000, ORDINARY);
        let let_go = Arc::new(Notify::new());
        *r.discord.held_page.lock().unwrap() = Some(let_go.clone());
        r.session().await;
        assert_eq!(r.asked.load(Ordering::SeqCst), 1);
        r.say(at, "再開").await;
        starts(&r.sent(), &[ALREADY_OPEN]);
        let_go.notify_one();
        sleep(Duration::from_secs(1)).await;
        assert_eq!(r.open(), !stops, "{at}");
        let sent = r.sent();
        if !stops {
            // The answer under way goes on: a stop would have said that it does not.
            starts(&sent, &[ALREADY_OPEN]);
            continue;
        }
        assert_eq!(sent.len(), 3, "{at}: {sent:?}");
        assert!(sent[1].contains(LATE), "{at}: {sent:?}");
        assert!(sent[2].starts_with(NOT_ANSWERED), "{at}: {sent:?}");
    }
}

const UNREAD: &str = "分読み返せていません。";

fn minutes(n: u64) -> Duration {
    Duration::from_secs(n * 60)
}

/// Every page fails from now on.
fn no_page(r: &Rig) {
    r.discord.failing.store(usize::MAX, Ordering::SeqCst);
}

#[tokio::test(start_paused = true)]
async fn the_person_is_told_once_that_the_dm_cannot_be_read() {
    let r = rig(Vec::new());
    no_page(&r);
    r.session().await;
    sleep(minutes(9)).await;
    r.untouched("within the limit");
    sleep(minutes(3)).await;
    let sent = r.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let unread = format!("Discord の DM を10{UNREAD}");
    assert!(sent[0].starts_with(&unread), "{sent:?}");
    assert!(sent[0].contains("「停止」"), "{sent:?}");
    sleep(minutes(120)).await;
    assert_eq!(r.sent().len(), 1);

    // It reads again, and says nothing. A later session starts anew.
    r.discord.failing.store(0, Ordering::SeqCst);
    sleep(minutes(5)).await;
    let read = r.pages();
    sleep(minutes(60)).await;
    assert_eq!((r.pages(), r.sent().len()), (read, 1));
    no_page(&r);
    r.session().await;
    sleep(minutes(5)).await;
    assert_eq!(r.sent().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn what_discord_refused_is_told_after_the_next_try_while_it_is_true() {
    for reads_again in [false, true] {
        let r = rig(Vec::new());
        no_page(&r);
        // As laid out, and as plain text.
        r.discord.refusing.store(2, Ordering::SeqCst);
        r.session().await;
        for _ in 0..minutes(20).as_secs() {
            if r.discord.refusing.load(Ordering::SeqCst) == 0 {
                break;
            }
            sleep(Duration::from_secs(1)).await;
        }
        assert_eq!(r.discord.refusing.load(Ordering::SeqCst), 0, "never told");
        assert_eq!(r.sent(), [""; 0]);
        if reads_again {
            r.discord.failing.store(0, Ordering::SeqCst);
        }
        sleep(minutes(10)).await;
        let told = r.sent().iter().filter(|t| t.contains(UNREAD)).count();
        assert_eq!(told, usize::from(!reads_again));
    }
}

#[tokio::test(start_paused = true)]
async fn at_a_closed_gate_nobody_is_told_that_the_dm_cannot_be_read() {
    let r = rig(Vec::new());
    r.say(10_000, "停止").await;
    no_page(&r);
    r.session().await;
    sleep(minutes(30)).await;
    assert!(r.pages() > 20, "{}", r.pages());
    starts(&r.sent(), &[STOPPED]);
}

#[tokio::test(start_paused = true)]
async fn a_new_session_leaves_no_stop_half_way() {
    let path = fresh_db("half-way");
    let events = Arc::new(EventLog::open(&path).unwrap());
    let r = rig_on(vec![mine(10_000, "停止")], Some(events.clone()));
    let let_go = Arc::new(Notify::new());
    *r.discord.held_send.lock().unwrap() = Some(let_go.clone());
    r.session().await;
    assert!(!r.open());
    r.session().await;
    assert_eq!(r.sent(), [""; 0]);
    let_go.notify_one();
    sleep(Duration::from_secs(1)).await;
    r.stopped_late("the reply it was at");
    let sql = "SELECT count(*) FROM event WHERE kind = 'stop'";
    let stops: i64 = events.with_conn(|c| c.query_row(sql, [], |r| r.get(0)).unwrap());
    assert_eq!(stops, 1);
    r.say(20_000, "再開").await;
    assert!(r.open());
}

/// A session that begins during a look starts a look of its own, and ends that one.
#[tokio::test(start_paused = true)]
async fn the_latest_session_looks_alone() {
    let r = rig(Vec::new());
    no_page(&r);
    for _ in 0..5 {
        r.session().await;
    }
    let tries = r.pages();
    assert_eq!(tries, 5);
    // The tries of one look: at 5, 15, 35 and 75 seconds.
    sleep(Duration::from_secs(80)).await;
    assert_eq!(r.pages(), tries + 4);
}

#[tokio::test(start_paused = true)]
async fn it_reads_back_page_by_page() {
    // On the second page, while new messages come after the first one.
    let mut dm = others(20_000, 120);
    dm.push(mine(10_000, "停止"));
    let r = rig(dm);
    *r.discord.arriving.lock().unwrap() = others(500_000, 50);
    r.session().await;
    r.stopped_late("the second page");
    // The 100th newest of the 120 is the 21st.
    let pages = r.discord.pages.lock().unwrap().clone();
    assert_eq!(pages, [None, Some(id(40_000))]);

    // At most 1,000 messages.
    for (newer, stops) in [(999, true), (1_000, false)] {
        let mut dm = others(20_000, newer);
        dm.push(mine(10_000, "停止"));
        let r = rig(dm);
        r.session().await;
        assert_eq!(r.pages(), 10, "{newer}");
        match stops {
            true => r.stopped_late("message 1,000"),
            false => r.untouched("message 1,001"),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_page_that_fails_fails_the_try() {
    let mut dm = others(20_000, 120);
    dm.push(mine(10_000, "停止"));
    let r = rig(dm);
    r.discord.good.store(1, Ordering::SeqCst);
    r.discord.failing.store(1, Ordering::SeqCst);
    r.session().await;
    r.untouched("the second page failed");
    sleep(Duration::from_secs(10)).await;
    r.stopped_late("the next try");
}

#[tokio::test(start_paused = true)]
async fn a_resume_word_ends_the_reading_only_at_an_open_gate() {
    // Open: nothing from before it matters.
    let mut dm = others(20_000, 150);
    dm.push(mine(160_000, "再開"));
    dm.push(mine(10_000, "停止"));
    let r = rig(dm.clone());
    r.session().await;
    r.untouched("a later resume word");
    assert_eq!(r.pages(), 1);

    // A stop word within a second before it is the first of the next page.
    let mut close = others(20_000, 99);
    close.push(mine(10_500, "再開"));
    close.push(mine(10_000, "停止"));
    let r = rig(close);
    r.session().await;
    r.stopped_late("close together over two pages");

    // Closed: the stop word behind it still holds back an earlier resume.
    let r = rig(dm);
    r.say(1_000, "停止").await;
    r.session().await;
    assert_eq!(r.pages(), 2);
    r.say(5_000, "再開").await;
    assert!(!r.open());
    r.say(200_000, "再開").await;
    assert!(r.open());
}

/// The one that arrives closes the gate at once, whatever the look is at.
#[tokio::test(start_paused = true)]
async fn a_stop_that_arrives_waits_for_no_look() {
    let r = rig(vec![mine(10_000, "停止")]);
    let let_go = Arc::new(Notify::new());
    *r.discord.held_page.lock().unwrap() = Some(let_go.clone());
    r.session().await;
    assert_eq!(r.pages(), 1);
    r.say(20_000, "停止").await;
    assert!(!r.open());
    starts(&r.sent(), &[STOPPED]);
    let_go.notify_one();
    sleep(Duration::from_secs(1)).await;
    starts(&r.sent(), &[STOPPED]);
    r.say(30_000, "停止").await;
    starts(&r.sent(), &[STOPPED, ALREADY_STOPPED]);
}
