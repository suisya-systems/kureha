//! kureha#9: an entry that comes back after being put off has the yes and no buttons a new one has,
//! by the same rules, and its two DMs never answer it twice. And what the review of the buttons
//! found: a press while stopped, a heading without a question, a refused edit, a result that could
//! not be written. Discord and makiba are stand-ins; no test binds a port. The bot runs on tokio's
//! paused clock.

use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use kureha::Error;
use kureha::bot::answer::{Call, Makiba, Outcome, Running};
use kureha::bot::text;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing, Source,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PERSON: u64 = 7;
const DM: u64 = 1007;
const CAPTURE: &str = include_str!("fixtures/screen_model_answers.json");
const NONE: Vec<String> = Vec::new();

// ---- the stand-ins

/// Discord: the components of each laid-out message as it is now; its id is its place from 1.
#[derive(Default)]
struct StandIn {
    laid: Mutex<Vec<Value>>,
    replies: Mutex<Vec<String>>,
    /// Does not answer any send.
    down: AtomicBool,
    /// How many of the next sends it does not answer.
    down_for: AtomicUsize,
    /// Takes every send, but its answer is lost.
    loses_answers: AtomicBool,
    /// Takes every send at once and answers it only when this is off.
    slow_sends: AtomicBool,
    /// Keeps acknowledgements waiting.
    slow_acks: AtomicBool,
    /// Keeps the acknowledgement of a press on the stop button waiting.
    slow_defers: AtomicBool,
    /// Refuses, as Discord does with a 400, an edit that has a frame.
    refuse_frames: AtomicBool,
    /// Never answers an edit that is asked for while this is on.
    hangs_edits: AtomicBool,
    /// Never answers an edit of one of this many first messages.
    hangs_first: AtomicUsize,
    /// Takes the next edit only once `holds_edit` is off; the ones after it at once.
    holds_next: AtomicBool,
    holds_edit: AtomicBool,
    /// How many edits it was asked for.
    edits: AtomicUsize,
}

impl StandIn {
    fn now(&self, id: usize) -> Value {
        self.laid.lock().unwrap()[id - 1].clone()
    }
    fn sent(&self) -> usize {
        self.laid.lock().unwrap().len()
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        // The replies to "stop" and "resume" are plain; a DM about an entry never is, here.
        assert!(msg.buttons.is_empty(), "a plain DM: {msg:?}");
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(|_| ())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let left = self.down_for.load(Ordering::SeqCst);
        self.down_for
            .store(left.saturating_sub(1), Ordering::SeqCst);
        if left > 0 || self.down.load(Ordering::SeqCst) {
            return Err(LaidError::Failed("no answer".into()));
        }
        let id = {
            let mut laid = self.laid.lock().unwrap();
            laid.push(msg.components);
            laid.len() as u64
        };
        while self.slow_sends.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if self.loses_answers.load(Ordering::SeqCst) {
            return Err(LaidError::Failed("the answer was lost".into()));
        }
        Ok(Some(id))
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.edits.fetch_add(1, Ordering::SeqCst);
        let first = id as usize <= self.hangs_first.load(Ordering::SeqCst);
        if first || self.hangs_edits.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        if self.holds_next.swap(false, Ordering::SeqCst) {
            while self.holds_edit.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        let framed = |p: &Value| p["type"] == 17;
        let parts = msg.components.as_array().unwrap();
        if self.refuse_frames.load(Ordering::SeqCst) && parts.iter().any(framed) {
            return Err(LaidError::Refused("Invalid Form Body".into()));
        }
        self.laid.lock().unwrap()[id as usize - 1] = msg.components;
        Ok(())
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        while self.slow_defers.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
        while self.slow_acks.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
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

struct Ticking {
    base: Timestamp,
    start: tokio::time::Instant,
}

impl Clock for Ticking {
    fn now(&self) -> Timestamp {
        self.base + SignedDuration::try_from(self.start.elapsed()).unwrap()
    }
}

/// makiba: the lists a test gives it, and each answer it was asked to record.
#[derive(Default)]
struct StandInMakiba {
    model: Mutex<Value>,
    calls: Mutex<Vec<Call>>,
    /// The exit of the next answers.
    exit: Mutex<i32>,
    /// The next answers end only once every message here says that one is being sent.
    until_shown: Mutex<Option<Arc<StandIn>>>,
    /// The next read of the screen begins a write on this database that does not end by itself.
    begins_write: Mutex<Option<PathBuf>>,
    write: Mutex<Option<Connection>>,
}

struct Ends(i32, Option<Arc<StandIn>>);
impl Running for Ends {
    fn finish(self: Box<Self>) -> Outcome {
        let began = Instant::now();
        while let Some(discord) = &self.1 {
            let laid = discord.laid.lock().unwrap().clone();
            if laid.iter().all(|dm| says(dm, "answer_sending")) {
                break;
            }
            let late = began.elapsed() > Duration::from_secs(60);
            assert!(!late, "watchdog: a DM never said it was being sent");
            std::thread::sleep(Duration::from_millis(5));
        }
        Outcome {
            exit: Some(self.0),
            said: String::new(),
        }
    }
}

impl Source for StandInMakiba {
    fn read(&self) -> Result<String, Error> {
        let model = self.model.lock().unwrap().clone();
        Ok(json!({"interface": 3, "model": model}).to_string())
    }
}

impl Makiba for StandInMakiba {
    fn screen(&self) -> Result<String, Error> {
        if let Some(path) = self.begins_write.lock().unwrap().take() {
            let conn = store::open(&path).unwrap();
            conn.execute_batch("BEGIN IMMEDIATE").unwrap();
            *self.write.lock().unwrap() = Some(conn);
        }
        self.read()
    }
    fn start(&self, call: &Call) -> std::io::Result<Box<dyn Running>> {
        self.calls.lock().unwrap().push(call.clone());
        let until = self.until_shown.lock().unwrap().clone();
        Ok(Box::new(Ends(*self.exit.lock().unwrap(), until)))
    }
}

// ---- the entries

/// The captured entry as entry 7 in `version`, asking `question`.
fn entry(version: &str, question: &str) -> Value {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let mut e = capture["model"]["answers"]["entries"][0].clone();
    e["id"] = json!(7);
    e["version"] = json!(version);
    e["plain"]["question"] = json!(question);
    e["plain"]["if_yes"] = json!("作業者が作り始めます。");
    e["plain"]["if_no"] = json!("作業は止まります。");
    e
}

fn asked(version: &str) -> Value {
    entry(version, "この設計で進めますか？")
}

fn answers(entries: &[Value]) -> Value {
    json!({"answers": {"entries": entries}, "merges": [], "hand_merges": []})
}

// ---- the bot

struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    makiba: Arc<StandInMakiba>,
    bot: Bot<StandIn, NoModel>,
}

fn key() -> PathBuf {
    "/keys/person.key".into()
}

fn start(
    path: PathBuf,
    discord: Arc<StandIn>,
    makiba: Arc<StandInMakiba>,
    at: &str,
    on: bool,
) -> Rig {
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(60),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), NoModel, Arc::new(Quiet), events);
    bot.set_clock(Arc::new(Ticking {
        base: at.parse().unwrap(),
        start: tokio::time::Instant::now(),
    }));
    bot.set_time_zone(TimeZone::UTC);
    bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    if on {
        bot.set_protected_person_key(Some(key()));
        bot.set_answer_buttons(Some(makiba.clone()));
    }
    Rig {
        path,
        discord,
        makiba,
        bot,
    }
}

impl Rig {
    /// The DM of `entry`, by a bot whose clock starts at 08:00 on 2026-12-24.
    async fn of(name: &str, entry: Value) -> Rig {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("answer-back-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kureha.db");
        store::open(&path).unwrap();
        let at = "2026-12-24T08:00:00Z";
        let rig = start(path, Arc::default(), Arc::default(), at, true);
        rig.show(&[entry]);
        rig.read().await;
        assert_eq!(rig.discord.sent(), 1);
        rig
    }

    /// The DM of entry 7 in version `v1`, put off for an hour.
    async fn put_off(name: &str) -> Rig {
        let rig = Rig::of(name, asked("v1")).await;
        rig.press(50, "kureha:later:1h:1").await;
        rig
    }

    /// Another run on the same record, Discord and makiba.
    fn restart(self, at: &str, on: bool) -> Rig {
        start(self.path, self.discord, self.makiba, at, on)
    }

    fn show(&self, entries: &[Value]) {
        *self.makiba.model.lock().unwrap() = answers(entries);
    }

    async fn read(&self) {
        let mut conn = store::open(&self.path).unwrap();
        self.bot
            .announce_pending(&self.makiba, &mut conn)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    }

    async fn press(&self, interaction: u64, id: &str) {
        self.pressing(interaction, id).await.unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    }

    fn pressing(&self, interaction: u64, id: &str) -> tokio::task::JoinHandle<()> {
        self.bot.handle(Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id: interaction,
                token: "interaction-token".into(),
            },
            custom_id: id.into(),
        })
    }

    async fn say(&self, text: &str) {
        let said = Incoming::Message {
            author: PERSON,
            guild: None,
            channel: DM,
            text: text.into(),
        };
        self.bot.handle(said).await.unwrap();
    }

    /// Runs the promise loop for longer than an hour; returns the DM of the entry that came back.
    async fn returned(&self) -> Value {
        let before = self.discord.sent();
        self.promises(65 * 60).await;
        assert_eq!(self.discord.sent(), before + 1, "one DM of the return");
        let dm = self.discord.now(before + 1);
        assert!(says(&dm, "laid_returned_head"), "{}", words(&dm));
        dm
    }

    async fn promises(&self, seconds: u64) {
        let bot = self.bot.clone();
        let running = tokio::spawn(async move { bot.promise_loop().await });
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        running.abort();
    }

    fn conn(&self) -> Connection {
        let c = Connection::open(&self.path).unwrap();
        c.busy_timeout(Duration::from_secs(10)).unwrap();
        c
    }

    /// The state of each press, oldest first.
    fn states(&self) -> Vec<String> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare("SELECT state FROM person_action ORDER BY id")
            .unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn calls(&self) -> Vec<Call> {
        self.makiba.calls.lock().unwrap().clone()
    }
}

/// The custom id of every answer button in `parts`: yes, then no.
fn buttons(parts: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for p in parts.as_array().into_iter().flatten() {
        if let Some(id) = p["custom_id"].as_str()
            && id.starts_with("kureha:answer:")
        {
            out.push(id.to_string());
        }
        out.extend(buttons(&p["components"]));
    }
    out
}

/// Every text in `parts`.
fn words(parts: &Value) -> String {
    let mut out = String::new();
    for p in parts.as_array().into_iter().flatten() {
        if let Some(text) = p["content"].as_str() {
            out.push_str(text);
            out.push('\n');
        }
        out.push_str(&words(&p["components"]));
    }
    out
}

/// The longest run of the table's text `name` that has no hole in it.
fn text_of(name: &str) -> &'static str {
    let entry = text::table().iter().find(|e| e.name == name);
    let ja = entry.unwrap_or_else(|| panic!("no text {name}")).ja;
    let parts = ja.split('{').map(|p| p.split('}').next_back().unwrap());
    let longest = parts.max_by_key(|p| p.chars().count()).unwrap();
    assert!(longest.chars().count() > 4, "{name} is too short to tell");
    longest
}

fn says(parts: &Value, name: &str) -> bool {
    words(parts).contains(text_of(name))
}

/// No button answers the entry in `dm`, and the DM names the command instead.
fn names_the_command(dm: &Value, case: &str) {
    assert_eq!(buttons(dm), NONE, "{case}");
    assert!(says(dm, "pending_footer"), "{case}: {}", words(dm));
    assert!(!says(dm, "answer_footer"), "{case}: {}", words(dm));
}

// ---- the tests

#[tokio::test(start_paused = true)]
async fn a_returned_entry_is_answered_once_with_the_version_shown() {
    let rig = Rig::put_off("once").await;
    let back = rig.returned().await;
    let ids = buttons(&back);
    assert_eq!(ids.len(), 2, "{back}");
    assert_ne!(ids, buttons(&rig.discord.now(1)), "a card of its own");
    assert!(says(&back, "answer_footer"), "{}", words(&back));
    assert!(!says(&back, "pending_footer"), "{}", words(&back));

    rig.press(900, &ids[0]).await;

    let want = Call {
        entry_id: 7,
        yes: true,
        version: "v1".into(),
        action: 1,
        person_key: key(),
    };
    assert_eq!(rig.calls(), [want]);
    assert_eq!(rig.states(), ["taken"]);
    assert!(says(&rig.discord.now(2), "answer_taken_title"));
}

#[tokio::test(start_paused = true)]
async fn two_live_cards_of_an_entry_answer_once_and_both_show_the_result() {
    // Whichever of the two is pressed first.
    for (first, second) in [(1, 2), (2, 1)] {
        let rig = Rig::put_off(&format!("two-{first}")).await;
        rig.returned().await;
        let (pressed, other) = (
            buttons(&rig.discord.now(first)),
            buttons(&rig.discord.now(second)),
        );
        assert_eq!((pressed.len(), other.len()), (2, 2), "both are live");
        *rig.makiba.until_shown.lock().unwrap() = Some(rig.discord.clone());

        rig.press(900, &pressed[0]).await;
        for dm in [1, 2] {
            let card = rig.discord.now(dm);
            assert_eq!(buttons(&card), NONE, "DM {dm}");
            assert!(says(&card, "answer_taken_title"), "{}", words(&card));
        }

        // The other one's button, pressed before its edit was seen.
        rig.press(901, &other[1]).await;
        assert_eq!(rig.calls().len(), 1);
        assert_eq!(rig.states(), ["taken"]);
        let replies = rig.discord.replies.lock().unwrap().clone();
        assert_eq!(replies.last().unwrap(), text_of("answer_card_closed"));
    }
}

#[tokio::test(start_paused = true)]
async fn an_entry_that_changed_while_it_was_put_off_gets_no_call_on_the_old_version() {
    // Changed and read: it comes back as it is now, and the older DM's button calls nothing.
    let rig = Rig::put_off("changed-read").await;
    let old = buttons(&rig.discord.now(1));
    rig.show(&[entry("v2", "別の設計で進めますか？")]);
    rig.read().await;
    let back = rig.returned().await;
    assert!(words(&back).contains("別の設計"), "{}", words(&back));
    rig.press(900, &old[0]).await;
    assert_eq!(rig.calls(), []);
    assert_eq!(rig.states(), ["refused_changed"]);
    rig.press(901, &buttons(&back)[0]).await;
    let versions: Vec<String> = rig.calls().into_iter().map(|c| c.version).collect();
    assert_eq!(versions, ["v2"]);

    // Changed after the last read: only the press finds out.
    let rig = Rig::put_off("changed-unread").await;
    let back = rig.returned().await;
    rig.show(&[entry("v2", "別の設計で進めますか？")]);
    rig.press(900, &buttons(&back)[0]).await;
    assert_eq!(rig.calls(), []);
    assert_eq!(rig.states(), ["refused_changed"]);
    let card = rig.discord.now(2);
    assert_eq!(buttons(&card), NONE);
    assert!(says(&card, "answer_refused_changed"), "{}", words(&card));
}

#[tokio::test(start_paused = true)]
async fn a_returned_entry_without_makibas_words_names_the_command() {
    // Nothing was read since the start.
    let rig = Rig::put_off("not-read").await;
    let rig = rig.restart("2026-12-24T09:30:00Z", true);
    names_the_command(&rig.returned().await, "not read");

    // The morning list read makiba, which states it no more, or in another version than the one
    // that is recorded.
    for (name, now) in [("unstated", vec![]), ("other-version", vec![asked("v2")])] {
        let rig = Rig::put_off(name).await;
        rig.show(&now);
        let (bot, makiba) = (rig.bot.clone(), rig.makiba.clone());
        let running = tokio::spawn(async move { bot.morning_loop(makiba).await });
        tokio::time::sleep(Duration::from_secs(61 * 60)).await;
        running.abort();
        rig.promises(5 * 60).await;
        let back = rig.discord.now(rig.discord.sent());
        assert!(says(&back, "laid_returned_head"), "{name}");
        names_the_command(&back, name);
    }

    // Two of makiba's lists hold its id.
    let rig = Rig::put_off("shared").await;
    let mut model = answers(&[asked("v1")]);
    model["merges"] = json!([{"id": 7}]);
    *rig.makiba.model.lock().unwrap() = model;
    rig.read().await;
    names_the_command(&rig.returned().await, "shared");
}

#[tokio::test(start_paused = true)]
async fn a_returned_entry_that_is_cut_or_lets_something_through_names_the_command() {
    let long = "長".repeat(500);
    let mut cut_yes = asked("v1");
    cut_yes["plain"]["if_yes"] = json!(long);
    let mut cut_no = asked("v1");
    cut_no["plain"]["if_no"] = json!(long);
    let mut grants = asked("v1");
    grants["stop_line"] = json!("transfer");
    for (name, entry) in [
        ("cut-question", entry("v1", &long)),
        ("cut-yes", cut_yes),
        ("cut-no", cut_no),
        ("grants", grants),
    ] {
        let rig = Rig::of(name, entry).await;
        rig.press(50, "kureha:later:1h:1").await;
        names_the_command(&rig.returned().await, name);
    }
}

#[tokio::test(start_paused = true)]
async fn an_entry_whose_button_was_pressed_already_comes_back_without_buttons() {
    let rig = Rig::put_off("unknown").await;
    // makiba's reply is lost, and it still states the entry.
    *rig.makiba.exit.lock().unwrap() = 70;
    rig.press(900, &buttons(&rig.discord.now(1))[0]).await;
    assert_eq!(rig.states(), ["unknown"]);
    names_the_command(&rig.returned().await, "unknown");
    assert_eq!(rig.calls().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_return_left_queued_loses_its_buttons_when_they_were_turned_off() {
    for on in [true, false] {
        let rig = Rig::put_off(&format!("queued-{on}")).await;
        rig.returned().await;
        // As a kill before the send leaves it.
        rig.conn()
            .execute_batch(
                "UPDATE notice SET state = 'queued', sent_at = NULL WHERE id = 2;
                 DELETE FROM notice_message WHERE notice_id = 2;",
            )
            .unwrap();
        let rig = rig.restart("2026-12-24T09:30:00Z", on);
        rig.promises(60).await;
        assert_eq!(rig.discord.sent(), 3);
        let again = rig.discord.now(3);
        if on {
            // Discord took the first copy, and kureha does not know of it: its buttons do nothing.
            let (old, new) = (buttons(&rig.discord.now(2)), buttons(&again));
            assert_eq!((old.len(), new.len()), (2, 2));
            rig.press(900, &old[0]).await;
            assert_eq!(rig.calls(), []);
            let replies = rig.discord.replies.lock().unwrap().clone();
            assert_eq!(replies.last().unwrap(), text_of("answer_no_card"));
            rig.press(901, &new[0]).await;
            assert_eq!(rig.states(), ["taken"]);
            assert!(says(&rig.discord.now(3), "answer_taken_title"));
        } else {
            names_the_command(&again, "turned off");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_return_not_yet_sent_when_the_first_dm_is_answered_goes_without_buttons() {
    let rig = Rig::put_off("not-yet-sent").await;
    *rig.makiba.exit.lock().unwrap() = 70;
    rig.discord.down.store(true, Ordering::SeqCst);
    let bot = rig.bot.clone();
    let running = tokio::spawn(async move { bot.promise_loop().await });
    tokio::time::sleep(Duration::from_secs(61 * 60)).await;
    let queued = "SELECT count(*) FROM answer_card c JOIN notice n ON n.id = c.notice_id
                  WHERE n.state = 'queued'";
    let waits: i64 = rig.conn().query_row(queued, [], |r| r.get(0)).unwrap();
    assert_eq!(waits, 1, "the return waits, with its card");

    rig.press(900, &buttons(&rig.discord.now(1))[0]).await;
    assert_eq!(rig.states(), ["unknown"]);
    rig.discord.down.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(30 * 60)).await;
    running.abort();

    assert_eq!(rig.discord.sent(), 2);
    names_the_command(&rig.discord.now(2), "pressed before it was sent");
    // The next read shows there, too, what became of the press.
    rig.read().await;
    assert!(says(&rig.discord.now(2), "answer_unknown_title"));
}

#[tokio::test(start_paused = true)]
async fn a_press_while_stopped_is_refused_also_when_a_resume_comes_before_its_acknowledgement() {
    let rig = Rig::of("while-stopped", asked("v1")).await;
    let yes = buttons(&rig.discord.now(1))[0].clone();
    rig.say("stop").await;
    rig.discord.slow_acks.store(true, Ordering::SeqCst);
    let pressed = rig.pressing(900, &yes);
    tokio::time::sleep(Duration::from_secs(1)).await;
    rig.say("resume").await;
    assert!(rig.bot.children().is_open());
    rig.discord.slow_acks.store(false, Ordering::SeqCst);
    pressed.await.unwrap();

    assert_eq!(rig.calls(), []);
    assert_eq!(rig.states(), NONE);
    let replies = rig.discord.replies.lock().unwrap().clone();
    assert_eq!(replies.last().unwrap(), text_of("answer_gate_closed"));
    // The buttons still work.
    rig.press(901, &yes).await;
    assert_eq!(rig.calls().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_stop_button_ends_a_press_before_discord_takes_its_acknowledgement() {
    let rig = Rig::of("stop-button", asked("v1")).await;
    let yes = buttons(&rig.discord.now(1))[0].clone();
    rig.discord.slow_acks.store(true, Ordering::SeqCst);
    rig.discord.slow_defers.store(true, Ordering::SeqCst);
    let before = rig.pressing(900, &yes);
    let stop = rig.pressing(901, kureha::bot::STOP_ID);
    let after = rig.pressing(902, &yes);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!rig.bot.children().is_open(), "the stop does not wait");
    rig.discord.slow_acks.store(false, Ordering::SeqCst);
    before.await.unwrap();
    after.await.unwrap();

    assert_eq!(rig.calls(), []);
    assert_eq!(rig.states(), NONE);
    let replies = rig.discord.replies.lock().unwrap().clone();
    assert_eq!(
        replies,
        [text_of("answer_gate_closed"), text_of("answer_gate_closed")]
    );

    rig.discord.slow_defers.store(false, Ordering::SeqCst);
    stop.await.unwrap();
    assert!(!rig.bot.children().is_open());
    rig.say("resume").await;
    rig.press(903, &yes).await;
    assert_eq!(rig.states(), ["taken"]);
}

/// Real time, on a thread of its own: the paused clock stands still meanwhile.
async fn real(ms: u64) {
    let nap = move || std::thread::sleep(Duration::from_millis(ms));
    tokio::task::spawn_blocking(nap).await.unwrap();
}

/// Presses `id` and returns while the press waits for its last write before makiba is started.
async fn press_held_at_its_write(rig: &Rig, id: &str) -> tokio::task::JoinHandle<()> {
    *rig.makiba.begins_write.lock().unwrap() = Some(rig.path.clone());
    let pressed = rig.pressing(900, id);
    let began = Instant::now();
    while rig.makiba.write.lock().unwrap().is_none() {
        let late = began.elapsed() > Duration::from_secs(60);
        assert!(!late, "watchdog: the screen was never read");
        real(5).await;
    }
    // Nothing tells that it waits for the write; what comes before that ends it as well.
    real(500).await;
    pressed
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_while_the_press_waits_to_be_written_ends_it() {
    let rig = Rig::of("shutdown-in-write", asked("v1")).await;
    let yes = buttons(&rig.discord.now(1))[0].clone();
    let pressed = press_held_at_its_write(&rig, &yes).await;
    rig.bot.shutdown().await;
    rig.makiba.write.lock().unwrap().take();
    pressed.await.unwrap();

    assert_eq!(rig.calls(), []);
    assert_eq!(rig.states(), ["not_sent"]);
    let rig = rig.restart("2026-12-24T09:30:00Z", true);
    rig.press(901, &yes).await;
    assert_eq!(rig.states(), ["not_sent", "taken"]);
}

/// The shutdown waits for a model's process, and the person resumes meanwhile.
#[tokio::test(start_paused = true)]
async fn a_resume_during_the_shutdown_lets_no_press_through() {
    let rig = Rig::of("resume-in-shutdown", asked("v1")).await;
    let yes = buttons(&rig.discord.now(1))[0].clone();
    let pressed = press_held_at_its_write(&rig, &yes).await;
    rig.bot.shutdown().await;
    // As a resume does it, which cannot run here: the press holds its lock until the write ends.
    rig.bot.children().set_open(true);
    rig.makiba.write.lock().unwrap().take();
    pressed.await.unwrap();
    assert_eq!(rig.calls(), []);
    assert_eq!(rig.states(), ["not_sent"]);

    rig.press(901, &yes).await;
    assert_eq!(rig.calls(), []);
    assert_eq!(rig.states(), ["not_sent"]);
}

fn with_id(id: i64) -> Value {
    let mut e = asked("v1");
    e["id"] = json!(id);
    e
}

/// The switch is turned off while three DMs that wait are ones Discord never answers an edit of,
/// and then on again.
#[tokio::test(start_paused = true)]
async fn edits_that_discord_never_answers_hold_back_no_read_no_other_dm_and_no_press() {
    let rig = Rig::of("many-behind", with_id(1)).await;
    let all = [with_id(1), with_id(2), with_id(3), with_id(4)];
    for n in 2..=4 {
        rig.show(&all[..n]);
        rig.read().await;
        assert_eq!(rig.discord.sent(), n);
    }
    let ids = buttons(&rig.discord.now(4));
    assert_eq!(ids.len(), 2);
    rig.discord.hangs_first.store(3, Ordering::SeqCst);

    let rig = rig.restart("2026-12-24T09:30:00Z", false);
    let began = tokio::time::Instant::now();
    rig.read().await;
    // 5 s of it are `read`'s own.
    assert!(began.elapsed() < Duration::from_secs(15), "the read waited");
    tokio::time::sleep(Duration::from_secs(200)).await;
    assert_eq!(buttons(&rig.discord.now(4)), NONE);

    let rig = rig.restart("2026-12-24T10:30:00Z", true);
    rig.read().await;
    let pressed = rig.pressing(900, &ids[0]);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!((rig.calls().len(), rig.states()), (1, vec!["taken".into()]));
    // Behind the one edit on its way at most, and not behind all three.
    tokio::time::sleep(Duration::from_secs(125)).await;
    assert!(says(&rig.discord.now(4), "answer_taken_title"));
    pressed.await.unwrap();
}

/// The DM is being drawn for a change of the switch when a press on it gets its result.
#[tokio::test(start_paused = true)]
async fn an_older_drawing_under_way_never_replaces_the_result_of_a_press() {
    let rig = Rig::of("older-drawing", asked("v1")).await;
    let yes = buttons(&rig.discord.now(1))[0].clone();
    let rig = rig.restart("2026-12-24T09:30:00Z", false);
    rig.read().await;
    assert_eq!(buttons(&rig.discord.now(1)), NONE);

    let rig = rig.restart("2026-12-24T10:30:00Z", true);
    rig.discord.holds_edit.store(true, Ordering::SeqCst);
    rig.discord.holds_next.store(true, Ordering::SeqCst);
    let edits = || rig.discord.edits.load(Ordering::SeqCst);
    let before = edits();
    rig.read().await;
    let pressed = rig.pressing(900, &yes);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(rig.states(), ["taken"]);
    assert_eq!(edits(), before + 1, "the next edit waits for the held one");

    rig.discord.holds_edit.store(false, Ordering::SeqCst);
    pressed.await.unwrap();
    tokio::time::sleep(Duration::from_secs(5)).await;
    let dm = rig.discord.now(1);
    assert!(says(&dm, "answer_taken_title"), "{}", words(&dm));
    let drawn: String = rig
        .conn()
        .query_row("SELECT drawn FROM answer_card", [], |r| r.get(0))
        .unwrap();
    assert!(drawn.ends_with(":taken"), "{drawn}");
}

/// One DM with a press that was not sent and an entry nobody pressed; the first DM's entry is
/// gone. A change of the switch is one edit, and only of the DM that waits.
#[tokio::test(start_paused = true)]
async fn a_dm_shows_the_buttons_only_in_a_run_where_they_can_be_used() {
    for off in ["switch", "key"] {
        let rig = Rig::of(&format!("on-off-{off}"), asked("v0")).await;
        let both = [with_id(8), with_id(9)];
        rig.show(&both);
        rig.read().await;
        let ids = buttons(&rig.discord.now(2));
        assert_eq!(ids.len(), 4);
        *rig.makiba.model.lock().unwrap() = json!("not a model");
        rig.press(900, &ids[0]).await;
        assert_eq!(rig.states(), ["not_sent"]);
        assert_eq!(buttons(&rig.discord.now(2)), ids);
        rig.show(&both);
        rig.read().await;

        let edits = || rig.discord.edits.load(Ordering::SeqCst);
        let before = edits();
        let (path, discord, makiba) = (&rig.path, &rig.discord, &rig.makiba);
        let run = |at: &str, on: bool| {
            let switch = on || off == "key";
            let run = start(path.clone(), discord.clone(), makiba.clone(), at, switch);
            if !on {
                let held = (off == "switch").then(key);
                run.bot.set_protected_person_key(held);
            }
            run
        };
        for at in ["2026-12-24T09:30:00Z", "2026-12-24T09:40:00Z"] {
            run(at, false).read().await;
            assert_eq!(edits(), before + 1, "{off}: once, not at each start");
        }
        let dm = discord.now(2);
        assert_eq!(buttons(&dm), NONE, "{off}");
        assert!(words(&dm).contains("は送っていません。回答は"), "{off}");
        assert!(!words(&dm).contains("もう一度押せます"), "{off}");
        assert!(says(&dm, "pending_footer"), "{off}: {}", words(&dm));

        for at in ["2026-12-24T10:30:00Z", "2026-12-24T10:40:00Z"] {
            run(at, true).read().await;
            assert_eq!(edits(), before + 2, "{off}: once, not at each start");
        }
        assert_eq!(buttons(&rig.discord.now(2)), ids, "{off}");
        let rig = run("2026-12-24T10:50:00Z", true);
        rig.press(901, &ids[2]).await;
        assert_eq!(rig.states(), ["not_sent", "taken"]);
        assert_eq!(buttons(&rig.discord.now(2)), ids[..2], "{off}");
    }
}

/// What a press left is told in its DM also by a run that offers no buttons.
#[tokio::test(start_paused = true)]
async fn a_run_without_the_buttons_still_tells_what_became_of_a_press() {
    for (left, becomes, told) in [
        ("pressed", "not_sent", "は送っていません。回答は"),
        ("not_sent", "not_sent", "は送っていません。回答は"),
        ("calling", "unknown", text_of("answer_unknown_title")),
        ("unknown", "unknown", text_of("answer_unknown_title")),
        ("taken", "taken", "回答済み：はい"),
    ] {
        for off in ["switch", "key"] {
            let case = format!("off-{off}-{left}");
            let rig = Rig::of(&case, asked("v1")).await;
            rig.press(900, &buttons(&rig.discord.now(1))[0]).await;
            // As a kill leaves it, before the edit that shows it.
            rig.conn()
                .execute_batch(&format!(
                    "UPDATE person_action SET state = '{left}';
                     UPDATE answer_card SET drawn = 'open';"
                ))
                .unwrap();
            let rig = rig.restart("2026-12-24T09:30:00Z", off == "key");
            if off == "key" {
                rig.bot.set_protected_person_key(None);
            }
            assert_eq!(rig.states(), [becomes], "{case}");
            rig.read().await;
            let dm = rig.discord.now(1);
            assert!(words(&dm).contains(told), "{case}: {}", words(&dm));
            assert!(!words(&dm).contains("もう一度押せます"), "{case}");
            assert_eq!(buttons(&dm), NONE, "{case}");
            assert_eq!(rig.calls().len(), 1, "{case}: the test's own press");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_dm_whose_entry_is_gone_still_says_that_a_press_was_not_sent() {
    for refused in [false, true] {
        let rig = Rig::of(&format!("gone-unsent-{refused}"), asked("v1")).await;
        rig.press(900, &buttons(&rig.discord.now(1))[0]).await;
        rig.conn()
            .execute_batch("UPDATE person_action SET state = 'pressed'")
            .unwrap();
        let rig = rig.restart("2026-12-24T09:30:00Z", true);
        rig.discord.refuse_frames.store(refused, Ordering::SeqCst);
        rig.show(&[]);
        rig.read().await;
        let dm = rig.discord.now(1);
        let gone = match refused {
            true => "laid_gone_all",
            false => "laid_gone_title",
        };
        assert!(says(&dm, gone), "{}", words(&dm));
        let told = match refused {
            true => text_of("answer_least_not_sent"),
            false => "前に押した「はい」は送っていません。",
        };
        assert!(words(&dm).contains(told), "{}", words(&dm));
        assert_eq!(buttons(&dm), NONE);
    }
}

#[tokio::test(start_paused = true)]
async fn a_heading_that_says_more_than_the_question_does_not_stand_for_it() {
    let question = "本番に出しますか？";
    for (name, heading) in [
        ("turned-round", "まだやめておくのに本番に出しますか？"),
        ("kind", "質問 ・ 本番に出しますか？"),
        ("same", question),
    ] {
        let mut e = asked("v1");
        for field in ["question", "if_yes", "if_no"] {
            e[field] = e["plain"][field].clone();
        }
        e["question"] = json!(question);
        e["heading"] = json!(heading);
        e["plain"] = Value::Null;
        let rig = Rig::of(&format!("heading-{name}"), e).await;
        let itself = |dm: &Value| {
            let bare = |l: &&str| l.trim_start_matches(['>', '#', ' ']) == question;
            words(dm).lines().filter(bare).count()
        };
        let first = rig.discord.now(1);
        assert_eq!(buttons(&first).len(), 2, "{name}");
        assert_eq!(itself(&first), 1, "{name}: {}", words(&first));
        rig.press(50, "kureha:later:1h:1").await;
        let back = rig.returned().await;
        assert_eq!(buttons(&back).len(), 2, "{name}");
        assert_eq!(itself(&back), 1, "{name}: {}", words(&back));
    }
}

#[tokio::test(start_paused = true)]
async fn a_stop_that_arrives_while_the_press_waits_to_be_written_ends_it() {
    let rig = Rig::of("stop-in-write", asked("v1")).await;
    let yes = buttons(&rig.discord.now(1))[0].clone();
    let pressed = press_held_at_its_write(&rig, &yes).await;
    let stop = rig.pressing(901, kureha::bot::STOP_ID);
    rig.makiba.write.lock().unwrap().take();
    pressed.await.unwrap();
    stop.await.unwrap();

    assert_eq!(rig.calls(), []);
    assert_eq!(rig.states(), ["not_sent"]);
    let dm = rig.discord.now(1);
    assert!(words(&dm).contains("は送っていません。もう一度押せます。"));
    assert_eq!(buttons(&dm)[0], yes);
}

#[tokio::test(start_paused = true)]
async fn a_dm_pressed_before_it_is_written_down_as_sent_asks_to_press_again() {
    let rig = Rig::of("pressed-at-once", asked("v1")).await;
    rig.discord.slow_sends.store(true, Ordering::SeqCst);
    let mut second = asked("v1");
    second["id"] = json!(8);
    rig.show(&[second]);
    rig.read().await;
    assert_eq!(rig.discord.sent(), 2);
    let yes = buttons(&rig.discord.now(2))[0].clone();
    rig.press(900, &yes).await;
    assert_eq!((rig.calls(), rig.states()), (vec![], NONE));
    let replies = rig.discord.replies.lock().unwrap().clone();
    assert_eq!(replies, [text_of("answer_not_yet_sent")]);

    rig.discord.slow_sends.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(5)).await;
    rig.press(901, &yes).await;
    assert_eq!(rig.states(), ["taken"]);
    assert!(says(&rig.discord.now(2), "answer_taken_title"));
}

#[tokio::test(start_paused = true)]
async fn a_copy_whose_sending_was_reported_as_failed_answers_nothing() {
    for stopped in [false, true] {
        let rig = Rig::put_off(&format!("lost-{stopped}")).await;
        rig.discord.loses_answers.store(true, Ordering::SeqCst);
        let bot = rig.bot.clone();
        let running = tokio::spawn(async move { bot.promise_loop().await });
        tokio::time::sleep(Duration::from_secs(61 * 60)).await;
        let copy = rig.discord.sent();
        assert!(copy > 1, "Discord took the returned entry");
        let yes = buttons(&rig.discord.now(copy))[0].clone();
        rig.pressing(900, &yes).await.unwrap();
        assert_eq!((rig.calls(), rig.states()), (vec![], NONE));

        rig.discord.loses_answers.store(false, Ordering::SeqCst);
        if stopped {
            rig.say("stop").await;
            rig.say("resume").await;
        }
        rig.press(901, &yes).await;
        assert_eq!((rig.calls(), rig.states()), (vec![], NONE));
        let replies = rig.discord.replies.lock().unwrap().clone();
        let second = match stopped {
            true => "answer_no_card",
            false => "answer_not_yet_sent",
        };
        assert_eq!(
            replies[replies.len() - 2..],
            [text_of("answer_not_yet_sent"), text_of(second)]
        );

        // The DM that is known to be sent: the next copy, or the first DM after a stop.
        tokio::time::sleep(Duration::from_secs(30 * 60)).await;
        running.abort();
        let last = if stopped { 1 } else { rig.discord.sent() };
        rig.press(902, &buttons(&rig.discord.now(last))[0]).await;
        assert_eq!(rig.states(), ["taken"]);
        assert!(says(&rig.discord.now(last), "answer_taken_title"));
    }
}

#[tokio::test(start_paused = true)]
async fn a_dm_queued_twice_has_buttons_that_work_whichever_copy_goes() {
    let rig = Rig::of("queued-twice", asked("v1")).await;
    // As a kill before the mark leaves it.
    rig.conn()
        .execute_batch(
            "UPDATE notice SET state = 'queued', sent_at = NULL WHERE id = 1;
             DELETE FROM notice_message WHERE notice_id = 1;",
        )
        .unwrap();
    let rig = rig.restart("2026-12-24T09:30:00Z", true);
    // Each copy fails once, so the first one goes after a send of the second.
    rig.discord.down_for.store(2, Ordering::SeqCst);
    let mut conn = store::open(&rig.path).unwrap();
    for _ in 0..2 {
        let queued = rig.bot.resend_queued(&mut conn).await.unwrap();
        assert_eq!(queued, Some(1));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(rig.discord.down_for.load(Ordering::SeqCst), 0);
    tokio::time::sleep(Duration::from_secs(10 * 60)).await;

    assert_eq!(rig.discord.sent(), 2);
    rig.press(900, &buttons(&rig.discord.now(2))[0]).await;
    assert_eq!(rig.states(), ["taken"]);
}

#[tokio::test(start_paused = true)]
async fn an_edit_that_discord_never_answers_holds_back_neither_the_record_nor_the_next_edit() {
    let rig = Rig::of("edit-hangs", asked("v1")).await;
    rig.discord.hangs_edits.store(true, Ordering::SeqCst);
    let pressed = rig.pressing(900, &buttons(&rig.discord.now(1))[0]);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(rig.states(), ["taken"]);

    rig.discord.hangs_edits.store(false, Ordering::SeqCst);
    let ends = tokio::time::timeout(Duration::from_secs(600), async {
        pressed.await.unwrap();
        rig.read().await;
    });
    ends.await.expect("the edits after it are made");
    assert!(says(&rig.discord.now(1), "answer_taken_title"));
}

#[tokio::test(start_paused = true)]
async fn a_dm_that_a_forget_emptied_answers_nothing() {
    let rig = Rig::of("emptied", asked("v1")).await;
    let yes = buttons(&rig.discord.now(1))[0].clone();
    // As `kureha forget` leaves it: no edit could show the result there.
    rig.conn()
        .execute_batch("UPDATE notice SET body = '', layout = NULL WHERE id = 1")
        .unwrap();
    rig.press(900, &yes).await;
    assert_eq!((rig.calls(), rig.states()), (vec![], NONE));
    let replies = rig.discord.replies.lock().unwrap().clone();
    assert_eq!(replies, [text_of("answer_no_card")]);
}

#[tokio::test(start_paused = true)]
async fn a_failed_look_for_cards_takes_no_result_away() {
    let rig = Rig::of("look-fails", asked("v1")).await;
    *rig.makiba.exit.lock().unwrap() = 70;
    rig.press(900, &buttons(&rig.discord.now(1))[0]).await;
    rig.show(&[]);
    rig.conn()
        .execute_batch("ALTER TABLE answer_card RENAME TO away")
        .unwrap();
    rig.read().await;
    rig.conn()
        .execute_batch("ALTER TABLE away RENAME TO answer_card")
        .unwrap();
    assert!(says(&rig.discord.now(1), "answer_unknown_title"));
    rig.read().await;
    assert!(says(&rig.discord.now(1), "answer_unknown_title"));
}

#[tokio::test(start_paused = true)]
async fn a_heading_without_a_question_gets_no_buttons() {
    for (name, question) in [
        ("null", Value::Null),
        ("blank", json!(" \n ")),
        ("number", json!(1)),
    ] {
        let mut e = asked("v1");
        e["heading"] = json!("設計の確認");
        e["question"] = question.clone();
        e["plain"]["question"] = question;
        let rig = Rig::of(&format!("heading-{name}"), e).await;
        names_the_command(&rig.discord.now(1), name);
        rig.press(50, "kureha:later:1h:1").await;
        names_the_command(&rig.returned().await, name);
    }
}

#[test]
fn a_blank_version_has_no_offer() {
    for version in ["", " \n"] {
        let model = answers(&[asked(version)]);
        let text = json!({"interface": 3, "model": model}).to_string();
        let offers = kureha::screen::offers(&text).unwrap();
        assert!(!offers[&7].by_button, "{version:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_edit_whose_layout_is_refused_still_says_what_waits_and_how_to_answer() {
    // One of two is answered.
    let rig = Rig::of("refused-mixed", asked("v1")).await;
    let mut other = asked("v1");
    other["id"] = json!(8);
    let mut third = other.clone();
    third["id"] = json!(9);
    third["stop_line"] = json!("transfer");
    rig.show(&[asked("v1"), other, third]);
    rig.read().await;
    let ids = buttons(&rig.discord.now(2));
    assert_eq!(ids.len(), 2, "of entry 8 alone");
    rig.discord.refuse_frames.store(true, Ordering::SeqCst);
    rig.press(900, &ids[0]).await;
    let left = rig.discord.now(2);
    assert!(says(&left, "answer_taken_title"), "{}", words(&left));
    assert!(says(&left, "answer_least_waiting"), "{}", words(&left));
    assert!(words(&left).contains("うち、1件"), "{}", words(&left));
    names_the_command(&left, "mixed");

    // The press was not sent.
    let rig = Rig::of("refused-not-sent", asked("v1")).await;
    *rig.makiba.model.lock().unwrap() = json!("not a model");
    rig.discord.refuse_frames.store(true, Ordering::SeqCst);
    rig.press(900, &buttons(&rig.discord.now(1))[0]).await;
    assert_eq!(rig.states(), ["not_sent"]);
    let left = rig.discord.now(1);
    assert!(says(&left, "answer_least_not_sent"), "{}", words(&left));
    names_the_command(&left, "not sent");

    // Its stored layout does not read; and then its entry is gone, too.
    let rig = Rig::of("refused-unreadable", asked("v1")).await;
    *rig.makiba.exit.lock().unwrap() = 70;
    rig.conn()
        .execute("UPDATE notice SET layout = '{}'", [])
        .unwrap();
    rig.press(900, &buttons(&rig.discord.now(1))[0]).await;
    assert_eq!(rig.states(), ["unknown"]);
    for case in ["unreadable", "unreadable and gone"] {
        let left = rig.discord.now(1);
        assert!(says(&left, "answer_least_unreadable"), "{}", words(&left));
        names_the_command(&left, case);
        rig.show(&[]);
        rig.read().await;
    }
}

#[tokio::test(start_paused = true)]
async fn an_entry_that_does_not_say_what_yes_or_no_leads_to_gets_no_buttons() {
    for field in ["if_yes", "if_no"] {
        for (name, value) in [
            ("null", Value::Null),
            ("blank", json!(" ")),
            ("number", json!(1)),
        ] {
            let case = format!("{field}-{name}");
            let mut e = asked("v1");
            e[field] = value.clone();
            e["plain"][field] = value;
            let rig = Rig::of(&case, e).await;
            names_the_command(&rig.discord.now(1), &case);
            rig.press(50, "kureha:later:1h:1").await;
            names_the_command(&rig.returned().await, &case);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_dm_with_no_room_for_a_frame_makes_it_once_its_entry_is_answered_elsewhere() {
    let rig = Rig::of("no-room", asked("v0")).await;
    let long = |id: i64| {
        let mut e = asked("v1");
        e["id"] = json!(id);
        for field in ["if_yes", "if_no", "recommend"] {
            e["plain"][field] = json!("長".repeat(340));
        }
        e["plain"]["question"] = json!(format!("進めますか？\n{}", "文".repeat(300)));
        e
    };
    rig.show(&[long(11), long(12), long(13)]);
    rig.read().await;
    let first = rig.discord.now(2);
    assert!(buttons(&first).len() < 6, "one of the three has no frame");

    rig.press(50, "kureha:later:1h:2").await;
    rig.promises(65 * 60).await;
    assert_eq!(rig.discord.sent(), 5, "each comes back in a DM of its own");
    let mut answered = 0;
    // The last one first: while the others wait, their frames take the room.
    for dm in (3..=5).rev() {
        let back = rig.discord.now(dm);
        rig.press(900 + dm as u64, &buttons(&back)[0]).await;
        answered += 1;
        let first = words(&rig.discord.now(2));
        let told = first.matches(text_of("answer_taken_title")).count();
        assert_eq!(told, answered, "{first}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_press_an_earlier_run_left_is_ended_later_when_the_start_could_not() {
    let rig = Rig::of("left", asked("v1")).await;
    let yes = buttons(&rig.discord.now(1))[0].clone();
    rig.press(900, &yes).await;
    rig.conn()
        .execute_batch(
            "UPDATE person_action SET state = 'calling', result_at = NULL;
             CREATE TRIGGER no_end BEFORE UPDATE ON person_action WHEN NEW.state = 'unknown'
             BEGIN SELECT RAISE(ABORT, 'the test refuses it'); END;",
        )
        .unwrap();
    let rig = rig.restart("2026-12-24T09:30:00Z", true);
    assert_eq!(rig.states(), ["calling"]);
    rig.press(901, &yes).await;
    let replies = rig.discord.replies.lock().unwrap().clone();
    assert_eq!(replies.last().unwrap(), text_of("answer_failed"));

    rig.conn().execute_batch("DROP TRIGGER no_end").unwrap();
    rig.read().await;
    assert_eq!(rig.states(), ["unknown"]);
    assert!(says(&rig.discord.now(1), "answer_unknown_title"));
    assert_eq!(rig.calls().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_result_that_could_not_be_written_is_written_later_without_another_call() {
    let rig = Rig::of("not-written", asked("v1")).await;
    rig.conn()
        .execute_batch(
            "CREATE TRIGGER no_result BEFORE UPDATE ON person_action WHEN NEW.state = 'taken'
             BEGIN SELECT RAISE(ABORT, 'the test refuses it'); END;",
        )
        .unwrap();
    let pressed = rig.pressing(900, &buttons(&rig.discord.now(1))[0]);
    tokio::time::sleep(Duration::from_secs(300)).await;
    assert_eq!(rig.states(), ["calling"]);
    assert!(says(&rig.discord.now(1), "answer_sending"));

    rig.conn().execute_batch("DROP TRIGGER no_result").unwrap();
    pressed.await.unwrap();
    assert_eq!(rig.states(), ["taken"]);
    assert_eq!(rig.calls().len(), 1);
    assert!(says(&rig.discord.now(1), "answer_taken_title"));
}

#[tokio::test(start_paused = true)]
async fn the_morning_list_has_no_answer_buttons() {
    let rig = Rig::of("list", asked("v1")).await;
    let (bot, makiba) = (rig.bot.clone(), rig.makiba.clone());
    let running = tokio::spawn(async move { bot.morning_loop(makiba).await });
    tokio::time::sleep(Duration::from_secs(70 * 60)).await;
    running.abort();
    assert_eq!(rig.discord.sent(), 2);
    let list = rig.discord.now(2);
    assert!(words(&list).contains("この設計で進めますか？"));
    names_the_command(&list, "list");
}
