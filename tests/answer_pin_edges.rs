//! kureha#277: edges of the PIN that `tests/answer_pin.rs` leaves out. Discord is a stand-in; no
//! test binds a port.

use jiff::Timestamp;
use kureha::Error;
use kureha::bot::answer::{Call, Makiba, Running};
use kureha::bot::pin::{self, Typed, Unlock};
use kureha::bot::{Bot, Children, Config, Discord, Incoming, InteractionRef, Laid, LaidError};
use kureha::bot::{Form, Log, Model, ModelError, Outgoing, Source};
use kureha::screen;
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;

const PERSON: u64 = 1;
const DM: u64 = 1001;

/// A record with a PIN and five wrong tries, the fifth with no result yet.
fn five_tries(path: &Path) -> Connection {
    let conn = store::open(path).unwrap();
    let typed = Typed::new("482913");
    assert!(pin::set_with(&conn, &typed, 1000, Timestamp::now()).unwrap());
    conn.execute("UPDATE answer_pin SET wrong = 5", []).unwrap();
    conn
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// makiba's screen with the captured entry, as one of the stop `transfer` and with `change` made.
fn screen_with(change: impl Fn(&mut Value)) -> String {
    let capture = include_str!("fixtures/screen_model_answers.json");
    let mut screen: Value = serde_json::from_str(capture).unwrap();
    let e = &mut screen["model"]["answers"]["entries"][0];
    e["stop_line"] = json!("transfer");
    for key in ["question", "if_yes", "if_no"] {
        e[key] = e["plain"][key].clone();
    }
    change(e);
    screen.to_string()
}

/// Whether that entry may be answered with the PIN.
fn by_pin(change: impl Fn(&mut Value)) -> bool {
    let offers = screen::offers(&screen_with(change)).unwrap();
    let mut offers = offers.values();
    let offer = offers.next().expect("an offer of the entry");
    assert!(!offer.by_button && offers.next().is_none());
    offer.by_pin
}

#[test]
fn plain_must_state_the_question_and_what_yes_and_no_lead_to() {
    assert!(by_pin(|_| {}));
    for key in ["question", "if_yes", "if_no"] {
        assert!(!by_pin(|e| e["plain"][key] = Value::Null), "{key} null");
        let missing = |e: &mut Value| {
            e["plain"].as_object_mut().unwrap().remove(key);
        };
        assert!(!by_pin(missing), "{key} missing");
        // Blank in both places is the same text, and says nothing.
        let blank = |e: &mut Value| {
            e[key] = json!(" ");
            e["plain"][key] = json!(" ");
        };
        assert!(!by_pin(blank), "{key} blank");
    }
}

/// The fifth try may still be compared, and be right: nothing was locked, so nothing is unlocked.
/// All tries are given back, as the command says.
#[test]
fn an_unlock_beside_a_fifth_try_records_no_unlock() {
    let conn = five_tries(Path::new(":memory:"));
    let found = pin::unlock(&conn, Timestamp::now()).unwrap();
    assert_eq!(found, Unlock::WasNotLocked);
    let sql = "SELECT count(*) FROM event WHERE kind = 'answer_buttons_unlocked'";
    assert_eq!(count(&conn, sql), 0);
    assert_eq!(count(&conn, "SELECT wrong FROM answer_pin"), 0);
    assert!(!pin::locked(&conn).unwrap());
}

// ---- the DM on the lock

/// Discord, whose first laid-out message waits for `go` and then fails.
struct FirstFails {
    go: Semaphore,
    sends: AtomicU64,
    taken: AtomicU64,
}

impl Discord for FirstFails {
    async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn send_laid(&self, _: u64, _: Laid) -> Result<(), LaidError> {
        if self.sends.fetch_add(1, Ordering::SeqCst) == 0 {
            self.go.acquire().await.unwrap().forget();
            return Err(LaidError::Failed("the connection was lost".into()));
        }
        self.taken.fetch_add(1, Ordering::SeqCst);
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

/// Discord, which keeps the last laid-out message and the replies.
#[derive(Default)]
struct Keeps {
    /// The custom id of the last form.
    form: Mutex<String>,
    dm: Mutex<Value>,
    replies: Mutex<Vec<String>>,
}

impl Discord for Keeps {
    async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        *self.dm.lock().unwrap() = msg.components;
        Ok(Some(500))
    }
    async fn edit_laid(&self, _: u64, _: u64, _: Laid) -> Result<(), LaidError> {
        Ok(())
    }
    async fn ask_pin(&self, _: &InteractionRef, form: Form) -> Result<(), String> {
        *self.form.lock().unwrap() = form.custom_id;
        Ok(())
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
}

/// makiba with one screen; it counts the answers it is asked to record.
struct OneScreen {
    screen: String,
    calls: AtomicU64,
}

impl Source for OneScreen {
    fn read(&self) -> Result<String, Error> {
        Ok(self.screen.clone())
    }
}

impl Makiba for OneScreen {
    fn screen(&self) -> Result<String, Error> {
        self.read()
    }
    fn start(&self, _: &Call) -> std::io::Result<Box<dyn Running>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(std::io::Error::other("the stand-in starts nothing"))
    }
}

fn answering(path: &Path, discord: &Arc<Keeps>, makiba: &Arc<OneScreen>) -> Bot<Keeps, NoModel> {
    let bot = bot(path, discord.clone());
    bot.set_protected_person_key(Some("/keys/person.key".into()));
    bot.set_answer_buttons(Some(makiba.clone()));
    bot
}

/// The custom ids of the answer buttons in `parts`, of both kinds.
fn buttons(parts: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for p in parts.as_array().into_iter().flatten() {
        let id = p["custom_id"].as_str();
        let id = id.filter(|id| id.starts_with("kureha:answer"));
        out.extend(id.map(str::to_string));
        out.extend(buttons(&p["components"]));
    }
    out
}

/// The answer buttons of the DM on the entry of `makiba`.
async fn announced(path: &Path, discord: &Arc<Keeps>, makiba: &Arc<OneScreen>) -> Vec<String> {
    let bot = answering(path, discord, makiba);
    let mut conn = store::open(path).unwrap();
    assert!(bot.announce_pending(makiba, &mut conn).await.unwrap() > 0);
    let sent = "SELECT count(*) FROM notice_message";
    until("the DM is sent", || count(&conn, sent) == 1).await;
    let dm = discord.dm.lock().unwrap().clone();
    buttons(&dm)
}

fn one_screen(change: impl Fn(&mut Value)) -> Arc<OneScreen> {
    Arc::new(OneScreen {
        screen: screen_with(change),
        calls: AtomicU64::new(0),
    })
}

/// A new record that holds a PIN.
fn with_pin(name: &str) -> PathBuf {
    let path = fresh(name);
    let conn = store::open(&path).unwrap();
    let typed = Typed::new("482913");
    assert!(pin::set_with(&conn, &typed, 1000, Timestamp::now()).unwrap());
    path
}

/// A card that cuts any of its texts names the command.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_that_cuts_a_text_has_no_pin_buttons() {
    type Change = fn(&mut Value);
    // Of the recommendation and its reason a frame has room for 350 units, of a name for 60, the
    // marks before them included.
    let cases: [(&str, usize, Change); 6] = [
        ("as it is", 2, |_| {}),
        ("a project that fits", 2, |e| {
            e["project"] = json!("p".repeat(60))
        }),
        ("a long project", 0, |e| {
            e["project"] = json!("p".repeat(61))
        }),
        ("a long answer", 0, |e| {
            e["recommended_answer"] = json!("a".repeat(61))
        }),
        ("a long recommendation", 0, |e| {
            e["plain"]["recommend"] = json!("r".repeat(351))
        }),
        ("a recommendation and a reason, long together", 0, |e| {
            e["plain"]["recommend"] = json!("r".repeat(200));
            e["plain"]["why"] = json!("w".repeat(200));
        }),
    ];
    for (n, (what, want, change)) in cases.into_iter().enumerate() {
        let path = with_pin(&format!("cut-{n}"));
        let shown = announced(&path, &Arc::default(), &one_screen(change)).await;
        assert_eq!(shown.len(), want, "{what}");
    }
}

/// While the fifth try that a killed run left cannot be made the lock, no button is acted on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_press_is_taken_before_a_left_fifth_try_is_the_lock() {
    let path = with_pin("left");
    let discord = Arc::new(Keeps::default());
    let makiba = one_screen(|e| e["stop_line"] = Value::Null);
    let yes = announced(&path, &discord, &makiba).await[0].clone();
    assert!(yes.starts_with("kureha:answer:yes:"));
    let conn = store::open(&path).unwrap();
    conn.execute("UPDATE answer_pin SET wrong = 5", []).unwrap();
    conn.execute_batch(NO_LOCK).unwrap();
    let bot = answering(&path, &discord, &makiba);
    refused_until_the_lock(&bot, &conn, &yes).await;
    assert_eq!(makiba.calls.load(Ordering::SeqCst), 0);
}

/// The same in a run whose own fifth wrong try could not be made the lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_press_is_taken_after_a_fifth_wrong_try_failed_to_lock() {
    a_fifth_wrong_try_that_cannot_lock("unwritten", false).await;
}

/// And when the press comes while that try is still compared.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_press_is_taken_beside_a_fifth_wrong_try_that_fails_to_lock() {
    a_fifth_wrong_try_that_cannot_lock("unwritten-beside", true).await;
}

/// `beside`: a press is made while the try is compared, too.
async fn a_fifth_wrong_try_that_cannot_lock(name: &str, beside: bool) {
    let path = with_pin(name);
    let discord = Arc::new(Keeps::default());
    let mut screen: Value = serde_json::from_str(&screen_with(|_| {})).unwrap();
    let entries = screen["model"]["answers"]["entries"]
        .as_array_mut()
        .unwrap();
    let mut other = entries[0].clone();
    other["id"] = json!(other["id"].as_i64().unwrap() + 1);
    other["stop_line"] = Value::Null;
    entries.push(other);
    let makiba = Arc::new(OneScreen {
        screen: screen.to_string(),
        calls: AtomicU64::new(0),
    });
    let ids = announced(&path, &discord, &makiba).await;
    let of = |kind: &str| ids.iter().find(|id| id.starts_with(kind)).unwrap().clone();
    let conn = store::open(&path).unwrap();
    if beside {
        // So many rounds that the press comes well before the try ends.
        let typed = Typed::new("482913");
        assert!(pin::set_with(&conn, &typed, 300_000, Timestamp::now()).unwrap());
    }
    conn.execute("UPDATE answer_pin SET wrong = 4", []).unwrap();
    conn.execute_batch(NO_LOCK).unwrap();

    let bot = answering(&path, &discord, &makiba);
    let ask = press(800, &of("kureha:answer-pin:yes:"));
    bot.handle(ask).await.unwrap();
    let form = Incoming::Form {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: interaction(801),
        custom_id: discord.form.lock().unwrap().clone(),
        typed: Typed::new("111111"),
    };
    let trying = bot.handle(form);
    let wrong = "SELECT wrong FROM answer_pin";
    until("the try is counted", || count(&conn, wrong) == 5).await;
    if beside {
        let early = press(802, &of("kureha:answer:yes:"));
        bot.handle(early).await.unwrap();
        assert_eq!(count(&conn, "SELECT count(*) FROM person_action"), 0);
    }
    trying.await.unwrap();
    refused_until_the_lock(&bot, &conn, &of("kureha:answer:yes:")).await;
    assert_eq!(makiba.calls.load(Ordering::SeqCst), 0);
    let last = discord.replies.lock().unwrap().last().unwrap().clone();
    assert!(last.contains("kureha pin unlock"), "{last}");
}

/// Has the record refuse the lock.
const NO_LOCK: &str = "CREATE TRIGGER fails BEFORE UPDATE OF locked_at ON answer_pin
     BEGIN SELECT RAISE(ABORT, 'the record cannot be written'); END;";

/// Presses `yes` while the record refuses the lock, and once it no longer does: neither is taken,
/// and the second makes the lock.
async fn refused_until_the_lock(bot: &Bot<Keeps, NoModel>, conn: &Connection, yes: &str) {
    let presses = "SELECT count(*) FROM person_action";
    bot.handle(press(900, yes)).await.unwrap();
    assert_eq!(count(conn, presses), 0);
    assert!(!pin::locked(conn).unwrap());
    conn.execute_batch("DROP TRIGGER fails").unwrap();
    bot.handle(press(901, yes)).await.unwrap();
    assert_eq!(count(conn, presses), 0);
    assert!(pin::locked(conn).unwrap());
}

fn interaction(id: u64) -> InteractionRef {
    InteractionRef {
        id,
        token: "interaction-token".into(),
    }
}

fn press(id: u64, button: &str) -> Incoming {
    Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: interaction(id),
        custom_id: button.into(),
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

fn bot<D: Discord>(path: &Path, discord: Arc<D>) -> Bot<D, NoModel> {
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(60),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(path).unwrap());
    Bot::with_events(config, discord, NoModel, Arc::new(Quiet), events)
}

/// The path of a record that is not there yet.
fn fresh(name: &str) -> PathBuf {
    let file = format!("answer-pin-edges-{name}.db");
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(file);
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    path
}

async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..9000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("watchdog: never: {what}");
}

fn says(text: &str) -> Incoming {
    Incoming::Message {
        author: PERSON,
        guild: None,
        channel: DM,
        text: text.into(),
    }
}

/// The stop leaves the row of a send on its way to that send, which may still succeed. When it
/// fails the DM goes after the resume, and not only after a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_dm_on_the_lock_goes_after_a_stop_met_its_failing_send() {
    let path = fresh("lock-dm");
    let conn = five_tries(&path);
    let discord = Arc::new(FirstFails {
        go: Semaphore::new(0),
        sends: AtomicU64::new(0),
        taken: AtomicU64::new(0),
    });
    // The start makes the lock of the fifth try, and queues its DM.
    let bot = bot(&path, discord.clone());
    let looped = bot.clone();
    let following = tokio::spawn(async move { looped.pin_loop().await });
    until("the DM is on its way", || {
        discord.sends.load(Ordering::SeqCst) == 1
    })
    .await;
    bot.handle(says("stop")).await.unwrap();
    discord.go.add_permits(1);
    let failed = "SELECT count(*) FROM event WHERE kind = 'send_failed'";
    until("the send failed", || count(&conn, failed) == 1).await;
    bot.handle(says("resume")).await.unwrap();

    let queued = "SELECT count(*) FROM notice WHERE state = 'queued'";
    until("the DM is sent", || {
        discord.taken.load(Ordering::SeqCst) > 0 && count(&conn, queued) == 0
    })
    .await;
    following.abort();
    let sent = "SELECT count(*) FROM notice WHERE state = 'sent'";
    assert_eq!(count(&conn, sent), 1);
}
