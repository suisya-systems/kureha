//! kureha#395: Discord refuses a message above a size in bytes that it does not document. A list of
//! pending entries is laid out within 10,000 bytes, a message refused as too large all the same
//! goes once as plain text, and a queued DM of new entries whose entries are all gone is not sent
//! as news: one line says so. All entries and all mail here are made up. The bot runs on tokio's
//! paused clock, except against the local Discord.

use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use kureha::bot::answer::{Call, ExplainCall, Makiba, Outcome, Running};
use kureha::bot::config::read_token;
use kureha::bot::discord::SerenityDiscord;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, InteractionRef, Laid, LaidError, Log, Model, ModelError,
    Outgoing, Source, awaited,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const PERSON: u64 = 1;
const DM: u64 = 1001;
const BYTES: usize = 10_000;
const CAPTURE: &str = include_str!("fixtures/screen_model_answers.json");
const CLOSED: &str =
    "お知らせできていなかった判断待ちが2件ありました。どれもすでに片づいています。";

// ---- the stand-ins

#[derive(Default)]
struct StandIn {
    laid: Mutex<Vec<Value>>,
    plain: Mutex<Vec<String>>,
    /// Refuses each laid-out message.
    refuses: AtomicBool,
    /// Answers no plain send.
    plain_down: AtomicBool,
    /// Answers no send at all.
    down: AtomicBool,
    /// How many laid-out sends were asked for.
    tried: Mutex<usize>,
}

impl StandIn {
    fn plain(&self) -> Vec<String> {
        self.plain.lock().unwrap().clone()
    }
    fn laid(&self) -> Vec<Value> {
        self.laid.lock().unwrap().clone()
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        if self.down.load(Ordering::SeqCst) || self.plain_down.load(Ordering::SeqCst) {
            return Err("no answer".into());
        }
        self.plain.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        self.send(channel, msg).await.map(|()| Some(9000))
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        *self.tried.lock().unwrap() += 1;
        if self.down.load(Ordering::SeqCst) {
            return Err(LaidError::Failed("no answer".into()));
        }
        if self.refuses.load(Ordering::SeqCst) {
            return Err(LaidError::Refused("too large".into()));
        }
        let mut laid = self.laid.lock().unwrap();
        laid.push(msg.components);
        Ok(Some(laid.len() as u64))
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(drop)
    }
    async fn edit_laid(&self, _: u64, _: u64, _: Laid) -> Result<(), LaidError> {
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

/// makiba's screen, with the answer entries a test gives it.
#[derive(Default)]
struct Screen(Mutex<Vec<Value>>);

impl Screen {
    fn text(&self) -> Result<String, kureha::Error> {
        let entries = self.0.lock().unwrap().clone();
        let model = json!({"answers": {"entries": entries}, "merges": [], "hand_merges": []});
        Ok(json!({"interface": 3, "model": model}).to_string())
    }
}

impl Source for Screen {
    fn read(&self) -> Result<String, kureha::Error> {
        self.text()
    }
}

struct Ends;
impl Running for Ends {
    fn finish(self: Box<Self>) -> Outcome {
        Outcome {
            exit: Some(0),
            said: String::new(),
        }
    }
}

impl Makiba for Screen {
    fn screen(&self) -> Result<String, kureha::Error> {
        self.text()
    }
    fn start(&self, _: &Call) -> std::io::Result<Box<dyn Running>> {
        Ok(Box::new(Ends))
    }
    fn start_explain(&self, _: &ExplainCall) -> std::io::Result<Box<dyn Running>> {
        Ok(Box::new(Ends))
    }
}

// ---- the entries

/// An entry with yes and no, each of its texts `n` Japanese characters of its own.
fn entry(id: i64, version: &str, n: usize) -> Value {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let mut e = capture["model"]["answers"]["entries"][0].clone();
    e["id"] = json!(id);
    e["version"] = json!(version);
    let text = |c: char, n: usize| json!(format!("{id}{}", c.to_string().repeat(n)));
    e["plain"]["question"] = text('問', n);
    e["plain"]["if_yes"] = text('賛', n);
    e["plain"]["if_no"] = text('否', n);
    e["plain"]["why"] = text('由', 300);
    e["plain"]["background"] = text('景', 1500);
    e
}

// ---- the bot

struct Rig<D: Discord> {
    path: PathBuf,
    discord: Arc<D>,
    screen: Arc<Screen>,
    bot: Bot<D, NoModel>,
}

fn run<D: Discord>(path: PathBuf, discord: Arc<D>, screen: Arc<Screen>, at: &str) -> Rig<D> {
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
    bot.set_protected_person_key(Some("/keys/person.key".into()));
    bot.set_answer_buttons(Some(screen.clone()));
    Rig {
        path,
        discord,
        screen,
        bot,
    }
}

fn fresh<D: Discord>(name: &str, discord: Arc<D>) -> Rig<D> {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dm-size-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    for folder in ["cur", "new"] {
        std::fs::create_dir_all(dir.join("mail").join(folder)).unwrap();
    }
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    run(path, discord, Arc::default(), "2026-12-24T08:00:00Z")
}

impl<D: Discord> Rig<D> {
    fn restart(self) -> Rig<D> {
        run(self.path, self.discord, self.screen, "2026-12-24T08:30:00Z")
    }

    fn show(&self, entries: Vec<Value>) {
        *self.screen.0.lock().unwrap() = entries;
    }

    fn conn(&self) -> Connection {
        let c = Connection::open(&self.path).unwrap();
        c.busy_timeout(Duration::from_secs(10)).unwrap();
        c
    }

    async fn announce(&self) {
        let mut conn = store::open(&self.path).unwrap();
        self.bot
            .announce_pending(&self.screen, &mut conn)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    async fn replay(&self) {
        let mut conn = store::open(&self.path).unwrap();
        self.bot.resend_queued(&mut conn).await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    fn state(&self, notice: i64) -> String {
        let sql = "SELECT state FROM notice WHERE id = ?1";
        self.conn()
            .query_row(sql, params![notice], |r| r.get(0))
            .unwrap()
    }

    fn events(&self, kind: &str) -> i64 {
        let sql = "SELECT count(*) FROM event WHERE kind = ?1";
        self.conn()
            .query_row(sql, params![kind], |r| r.get(0))
            .unwrap()
    }
}

// ---- reading what was sent

/// Every component of `parts`, nested ones too.
fn all(parts: &Value) -> Vec<&Value> {
    let mut out = Vec::new();
    for p in parts.as_array().into_iter().flatten() {
        out.push(p);
        out.extend(all(&p["components"]));
        for item in p["items"].as_array().into_iter().flatten() {
            out.extend(all(&item["components"]));
        }
    }
    out
}

fn words(parts: &Value) -> String {
    let texts: Vec<&str> = all(parts)
        .iter()
        .filter_map(|p| p["content"].as_str())
        .collect();
    texts.join("\n")
}

fn bytes(parts: &Value) -> usize {
    serde_json::to_vec(parts).unwrap().len()
}

fn answers(parts: &Value) -> usize {
    all(parts)
        .iter()
        .filter_map(|p| p["custom_id"].as_str())
        .filter(|id| id.starts_with("kureha:answer:"))
        .count()
}

// ---- the size bound

#[tokio::test(start_paused = true)]
async fn long_new_entries_are_laid_out_within_the_bytes_with_a_whole_frame() {
    let rig = fresh("new", Arc::new(StandIn::default()));
    rig.show(vec![
        entry(1, "v1", 300),
        entry(2, "v1", 300),
        entry(3, "v1", 300),
    ]);
    rig.announce().await;
    let sent = rig.discord.laid();
    assert_eq!(sent.len(), 1);
    assert!(bytes(&sent[0]) <= BYTES, "{} bytes", bytes(&sent[0]));
    assert!(answers(&sent[0]) >= 2, "{}", sent[0]);
    let read = words(&sent[0]);
    for c in ["問", "賛", "否"] {
        assert!(read.contains(&c.repeat(300)), "{c}: {read}");
    }
}

/// Guard: a DM none of whose entries can have a frame, their ids being shared, still lists them.
#[tokio::test(start_paused = true)]
async fn entries_that_share_an_id_are_still_listed() {
    let rig = fresh("shared", Arc::new(StandIn::default()));
    rig.show(vec![entry(1, "v1", 300), entry(1, "v2", 300)]);
    rig.announce().await;
    let sent = rig.discord.laid();
    assert_eq!(sent.len(), 1);
    assert_eq!(answers(&sent[0]), 0);
    assert!(words(&sent[0]).contains("1問"), "{}", sent[0]);
}

/// `n` mails in each mail section of the morning list, with long names.
fn mails(conn: &Connection, n: usize) {
    let text = "件名の長いメール".repeat(8);
    for i in 0..n {
        for (kind, from, date) in [
            ("r", "sender@example.com", "2026-12-22T10:00:00Z"),
            ("u", "sender@example.com", "2026-12-22T10:00:00Z"),
            ("j", "sender@example.com", "2026-12-22T10:00:00Z"),
            ("a", "me@example.com", "2026-12-18T10:00:00Z"),
        ] {
            let id = format!("<{kind}{i}>");
            let subject = format!("{kind}{i} {text}");
            // The person's own address as it is; every other sender with a long name.
            let from = match kind {
                "a" => from.to_string(),
                _ => format!("{} <{from}>", "差出人の長い名前".repeat(8)),
            };
            let detail = json!({"thread": id, "from": from, "subject": subject, "date": date});
            conn.execute(
                "INSERT INTO source_observation
                     (account, source, source_ref, version, body, detail, observed_at)
                 VALUES (1, 'mail', ?1, 'v1', 'hello', ?2, ?3)",
                params![id, detail.to_string(), date],
            )
            .unwrap();
            let row = conn.last_insert_rowid();
            if kind == "r" {
                conn.execute(
                    "INSERT INTO matter (account, kind, summary, source_observation_id, state,
                                         written_by, created_at)
                     VALUES (1, 'needs_reply', ?1, ?2, 'open', 'ai', ?3)",
                    params![subject, row, date],
                )
                .unwrap();
            }
            if kind == "u" {
                store::append(
                    conn,
                    date.parse().unwrap(),
                    "needs_reply_judged",
                    &format!("mail-row@{row}"),
                    "outcome=undecodable handed=",
                )
                .unwrap();
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_long_morning_list_is_laid_out_within_the_bytes() {
    let rig = fresh("morning", Arc::new(StandIn::default()));
    rig.bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    rig.bot.set_daily_cap(0);
    rig.bot.set_awaited(awaited::Settings {
        mail_dir: Some(rig.path.with_file_name("mail")),
        self_addrs: vec!["me@example.com".to_string()],
        days: 3,
    });
    mails(&rig.conn(), 20);
    rig.show((1..=12).map(|id| entry(id, "v1", 300)).collect());
    let (bot, screen) = (rig.bot.clone(), rig.screen.clone());
    let running = tokio::spawn(async move { bot.morning_loop(screen).await });
    tokio::time::sleep(Duration::from_secs(70 * 60)).await;
    running.abort();
    let sent = rig.discord.laid();
    let list = sent.iter().find(|c| words(c).contains("朝の一覧"));
    let list = list.unwrap_or_else(|| panic!("no list: {:?}", rig.discord.plain()));
    assert!(bytes(list) <= BYTES, "{} bytes", bytes(list));
    assert!(words(list).contains("件名の長いメール"), "{list}");
}

// ---- the queued DM whose entries are gone

#[tokio::test(start_paused = true)]
async fn a_queued_dm_whose_entries_are_all_gone_is_replaced_by_one_line() {
    let rig = fresh("gone", Arc::new(StandIn::default()));
    rig.discord.down.store(true, Ordering::SeqCst);
    rig.show(vec![entry(1, "v1", 20), entry(2, "v1", 20)]);
    rig.announce().await;
    assert_eq!(rig.state(1), "queued");
    rig.show(Vec::new());
    rig.announce().await;

    // The line is not delivered before the next restart either.
    let rig = rig.restart();
    rig.replay().await;
    assert_eq!(rig.state(1), "dropped");
    assert_eq!(rig.events("notice_dropped"), 1);
    rig.discord.down.store(false, Ordering::SeqCst);
    let rig = rig.restart();
    rig.replay().await;
    assert_eq!(rig.discord.plain(), [CLOSED]);
    assert_eq!(rig.discord.laid(), Vec::<Value>::new());
    assert_eq!(rig.state(2), "sent");
}

#[tokio::test(start_paused = true)]
async fn a_queued_dm_whose_entry_is_open_at_a_newer_version_is_sent() {
    let rig = fresh("changed", Arc::new(StandIn::default()));
    rig.discord.down.store(true, Ordering::SeqCst);
    rig.show(vec![entry(1, "v1", 20)]);
    rig.announce().await;
    rig.show(vec![entry(1, "v2", 20)]);
    rig.announce().await;
    rig.discord.down.store(false, Ordering::SeqCst);
    let rig = rig.restart();
    rig.replay().await;
    assert_eq!(rig.state(1), "sent");
    assert_eq!(rig.events("notice_dropped"), 0);
}

// ---- the refusal

#[tokio::test(start_paused = true)]
async fn a_refused_layout_is_not_sent_again_after_a_restart() {
    let rig = fresh("refused", Arc::new(StandIn::default()));
    rig.discord.refuses.store(true, Ordering::SeqCst);
    rig.discord.plain_down.store(true, Ordering::SeqCst);
    rig.show(vec![entry(1, "v1", 20)]);
    rig.announce().await;
    assert_eq!(*rig.discord.tried.lock().unwrap(), 1);
    rig.discord.refuses.store(false, Ordering::SeqCst);
    rig.discord.plain_down.store(false, Ordering::SeqCst);
    let rig = rig.restart();
    rig.replay().await;
    assert_eq!(*rig.discord.tried.lock().unwrap(), 1);
    assert_eq!(rig.discord.plain().len(), 1);
    assert_eq!(rig.state(1), "sent");
}

#[tokio::test(start_paused = true)]
async fn the_plain_text_waits_until_the_refusal_is_written() {
    let rig = fresh("unwritten", Arc::new(StandIn::default()));
    rig.conn()
        .execute_batch(
            "CREATE TRIGGER no_refusal BEFORE INSERT ON event WHEN NEW.kind = 'layout_refused'
             BEGIN SELECT RAISE(ABORT, 'no'); END",
        )
        .unwrap();
    rig.discord.refuses.store(true, Ordering::SeqCst);
    rig.show(vec![entry(1, "v1", 20)]);
    rig.announce().await;
    assert_eq!(rig.discord.plain(), Vec::<String>::new());
    assert_eq!(rig.state(1), "queued");
    rig.conn().execute_batch("DROP TRIGGER no_refusal").unwrap();
    tokio::time::sleep(Duration::from_secs(10 * 60)).await;
    assert_eq!(rig.discord.plain().len(), 1);
    assert_eq!(rig.events("layout_refused"), 1);
    assert_eq!(*rig.discord.tried.lock().unwrap(), 1);
}

// ---- the local Discord

/// Answers a laid-out send with `refusal`; takes a plain one. Keeps the body of each send.
struct Local {
    refusal: (u16, Value),
    sends: Mutex<Vec<Value>>,
}

/// One request per connection.
async fn serve(mut sock: TcpStream, local: Arc<Local>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16384];
    let (head_end, len) = loop {
        let n = sock.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..i]).to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            break (i + 4, len);
        }
    };
    while buf.len() < head_end + len {
        let n = sock.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let path = head.split_whitespace().nth(1).unwrap_or_default();
    let body: Value = serde_json::from_slice(&buf[head_end..]).unwrap_or(Value::Null);
    let user = json!({"id": PERSON.to_string(), "username": "person",
                      "discriminator": "0", "avatar": null});
    let (status, payload) = if path.ends_with("/users/@me/channels") {
        let dm = json!({"id": DM.to_string(), "type": 1, "recipients": [user]});
        (200, dm)
    } else {
        let laid = body["flags"].as_u64().is_some_and(|f| f & (1 << 15) != 0);
        local.sends.lock().unwrap().push(body);
        if laid {
            local.refusal.clone()
        } else {
            let message = json!({"id": "500", "channel_id": DM.to_string(), "content": "",
                "author": user, "timestamp": "2026-01-01T00:00:00.000000+00:00",
                "edited_timestamp": null, "tts": false, "mention_everyone": false,
                "mentions": [], "mention_roles": [], "attachments": [], "embeds": [],
                "pinned": false, "type": 0});
            (200, message)
        }
    };
    let payload = payload.to_string();
    let resp = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let _ = sock.write_all(resp.as_bytes()).await;
    let _ = sock.shutdown().await;
}

/// The new-entry DM against a Discord that answers its layout with `status`, `code` and `message`.
async fn refused_as(name: &str, status: u16, code: u64, message: &str) {
    let refusal = (
        status,
        json!({"code": code, "message": message, "errors": {}}),
    );
    let local = Arc::new(Local {
        refusal,
        sends: Mutex::default(),
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = local.clone();
    tokio::spawn(async move {
        loop {
            let (sock, _) = listener.accept().await.unwrap();
            tokio::spawn(serve(sock, served.clone()));
        }
    });
    let file = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dm-size-{name}.token"));
    let _ = std::fs::remove_file(&file);
    std::fs::write(&file, "test-token\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let token = read_token(&file).unwrap();
    let _ = std::fs::remove_file(&file);
    let rig = fresh(
        name,
        Arc::new(SerenityDiscord::with_base_url(&token, &base)),
    );
    rig.show(vec![entry(1, "v1", 20)]);
    rig.announce().await;
    for _ in 0..1000 {
        if rig.state(1) == "sent" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(rig.state(1), "sent", "{name}");
    let sends = local.sends.lock().unwrap().clone();
    assert_eq!(sends.len(), 2, "{name}: {sends:?}");
    assert!(sends[1]["content"].is_string(), "{name}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_413_sends_the_plain_text() {
    refused_as("413", 413, 0, "no").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_code_for_a_too_large_request_sends_the_plain_text() {
    refused_as("40005", 500, 40005, "no").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn words_that_the_size_is_exceeded_send_the_plain_text() {
    let words = "Message size exceeds maximum allowed. Oversized fields: unknown";
    refused_as("words", 500, 0, words).await;
}
