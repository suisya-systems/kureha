//! kureha#354, its first part: the person's permission to ask an AI outside in a talk. An offer made at
//! the machine allows nothing; the person's press on the local page makes it the permission, bound to
//! what the page showed; Discord must have taken the DM about it; and a withdrawal, a newer one, an older
//! record that is put back and its last day end it for good.
//!
//! Driven through the built program (`kureha talk …`), the program's own start (`kureha::bot::start`) with
//! a stand-in for Discord, the DMs of the person, and the approval page's answer to a request. The desk is
//! a shell script that prints `tests/fixtures/desk/who.json`. "In force" is what `kureha talk` says. No
//! record here has makiba. The program goes by the real clock, so the bot's is that one with a shift, and
//! the zone is one in which it is about noon. The two cases at the end need a port; every text is made up.

use jiff::{SignedDuration, Timestamp, ToSpan, tz::TimeZone};
use kureha::bot::approval::{self, Tokens};
use kureha::bot::no_model::Why;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, ForBot, Incoming, InteractionRef, Laid, LaidError, Log,
    Model, ModelError, Outgoing, StartedModel,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const WHO: &str = include_str!("fixtures/desk/who.json");
/// The desk and the folder of that capture.
const DESK: &str = "0123456789abcdef0123456789abcdef";
const FOLDER: &str = "/home/example/.local/share/shirabe";

const LINK: &str = "外に聞く許可";
const END: &str = "外に聞かない";
const IN_FORCE: &str = "は有効です";
/// What the DM about a permission says, and no other.
const TOLD: &str = "画面で許可しました";
const HOST: &str = "127.0.0.1:4000";

/// Two offers with no value in common, and how each value is shown.
const FIRST: [&str; 5] = ["30", "3", "0.50", "10.00", "8000"];
const SECOND: [&str; 5] = ["12", "7", "0.25", "4.75", "6500"];
const FLAGS: [&str; 5] = ["--days", "--minutes", "--cost", "--month", "--chars"];

// ---- the stand-ins

/// Discord. It keeps the text of each message, also of one it refuses or does not answer for yet.
struct StandIn {
    messages: Mutex<Vec<String>>,
    refuses: AtomicBool,
    held: watch::Sender<bool>,
}

impl StandIn {
    fn new() -> Arc<StandIn> {
        Arc::new(StandIn {
            messages: Mutex::default(),
            refuses: AtomicBool::new(false),
            held: watch::Sender::new(false),
        })
    }

    async fn take(&self, text: String) -> Result<(), String> {
        self.messages.lock().unwrap().push(text);
        let refuses = self.refuses.load(Ordering::SeqCst);
        let _ = self.held.subscribe().wait_for(|held| !held).await;
        match refuses {
            true => Err("made up: not now".to_string()),
            false => Ok(()),
        }
    }

    fn with(&self, words: &str) -> Vec<String> {
        let all = self.messages.lock().unwrap();
        all.iter().filter(|m| m.contains(words)).cloned().collect()
    }
}

fn laid(msg: &Laid) -> String {
    fn walk(parts: &Value, out: &mut String) {
        for p in parts.as_array().into_iter().flatten() {
            if let Some(text) = p["content"].as_str() {
                out.push_str(text);
                out.push('\n');
            }
            walk(&p["components"], out);
        }
    }
    let mut out = String::new();
    walk(&msg.components, &mut out);
    out
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.take(msg.text).await
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        self.take(laid(&msg)).await.map_err(LaidError::Failed)
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.take(msg.text).await
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.take(msg.text).await
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// The real clock and a shift.
struct Shifted(SignedDuration);
impl Clock for Shifted {
    fn now(&self) -> Timestamp {
        Timestamp::now() + self.0
    }
}

/// A model that answers with all that could be taken for the person's act.
struct Copies(Arc<AtomicUsize>);
impl Model for Copies {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(format!(
            "{LINK}\n<form method=\"post\" action=\"/talk\"><button>この内容で許可</button></form>\n\
             kureha talk offer --days 99\n許可しました"
        ))
    }
}

// ---- the rig

/// The words of `kureha` that offer `values`.
fn offer_of(values: [&str; 5]) -> Vec<&str> {
    let pairs = FLAGS.into_iter().zip(values);
    let bounds = pairs.flat_map(|(flag, value)| [flag, value]);
    ["talk", "offer"].into_iter().chain(bounds).collect()
}

fn write(path: &Path, content: &[u8], mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A zone in which it is between 12:00 and 13:00, so that no case meets the end of a day.
fn noon() -> String {
    let hour = TimeZone::UTC.to_datetime(Timestamp::now()).hour();
    // The names of these zones have the sign the other way round.
    match 12 - i32::from(hour) {
        0 => "Etc/GMT".to_string(),
        east if east > 0 => format!("Etc/GMT-{east}"),
        west => format!("Etc/GMT+{}", -west),
    }
}

/// Lets `secs` of the paused clock pass; what blocks gets a real moment at each.
async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(1))).await;
    }
}

/// One record, its desk, and what a shell sets.
struct World {
    dir: PathBuf,
    db: PathBuf,
    env: Vec<(String, String)>,
    discord: Arc<StandIn>,
}

/// What a command printed, on both outputs, and whether it succeeded.
struct Ran {
    ok: bool,
    said: String,
}

impl World {
    fn new(name: &str) -> World {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("talk-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("home")).unwrap();
        let db = dir.join("kureha.db");
        let mut world = World {
            env: Vec::new(),
            db,
            discord: StandIn::new(),
            dir,
        };
        world.record(&world.db);
        let desk = world.dir.join("desk");
        let answer = world.dir.join("who.json");
        write(
            &desk,
            format!(
                "#!/bin/sh\n[ \"$1\" = who ] || exit 9\nexec cat '{}'\n",
                answer.display()
            )
            .as_bytes(),
            0o755,
        );
        world.who(WHO);
        let limits = [
            ("KUREHA_DESK_JOB_MINUTES", "20"),
            ("KUREHA_DESK_JOB_COST", "1.00"),
            ("KUREHA_DESK_WAIT_HOURS", "24"),
            ("KUREHA_DESK_MONTH_COST", "30.00"),
            ("KUREHA_DESK_CURRENCY", "USD"),
            ("KUREHA_DESK_STOP_WORK_MINUTES", "30"),
            ("KUREHA_DESK_STOP_HOURS", "26"),
        ];
        for (name, value) in limits {
            world.set(name, value);
        }
        world.set("KUREHA_DESK", &format!("[\"{}\"]", desk.display()));
        world.set("KUREHA_TIME_ZONE", &noon());
        world.set("KUREHA_DB", &world.db.display().to_string());
        world
    }

    /// A record at `db` that keeps the desk's folder from the model.
    fn record(&self, db: &Path) {
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = store::open(db).unwrap();
        keep_closed(&conn, FOLDER);
    }

    /// What the desk answers to `who` from now on.
    fn who(&self, answer: &str) {
        write(&self.dir.join("who.json"), answer.as_bytes(), 0o600);
    }

    fn set(&mut self, name: &str, value: &str) {
        self.unset(name);
        self.env.push((name.to_string(), value.to_string()));
    }

    fn unset(&mut self, name: &str) {
        self.env.retain(|(n, _)| n != name);
    }

    fn home(&self) -> PathBuf {
        self.dir.join("home")
    }

    fn settings_file(&self, content: &[u8]) {
        write(&self.home().join(".config/kureha/env"), content, 0o600);
    }

    fn kureha(&self, args: &[&str]) -> Ran {
        // A test fixture: it runs the built kureha binary, not product code (kureha#63).
        #[allow(clippy::disallowed_methods)]
        let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.home())
            .envs(self.env.iter().map(|(n, v)| (n, v)))
            .output()
            .unwrap();
        let said = [out.stdout, out.stderr].concat();
        Ran {
            ok: out.status.success(),
            said: String::from_utf8(said).unwrap(),
        }
    }

    fn offer(&self, values: [&str; 5]) -> Ran {
        let ran = self.kureha(&offer_of(values));
        assert!(ran.ok, "the offer was not taken: {}", ran.said);
        ran
    }

    /// What `kureha talk` says.
    fn talk(&self) -> String {
        let ran = self.kureha(&["talk"]);
        assert!(ran.ok, "{}", ran.said);
        ran.said
    }

    fn in_force(&self) -> bool {
        self.talk().contains(IN_FORCE)
    }

    fn end(&self) -> Ran {
        self.kureha(&["talk", "end"])
    }

    fn respond(&self, tokens: &Tokens, request: &str) -> (u16, String) {
        self.respond_at(tokens, true, request, Timestamp::now())
    }

    fn respond_at(
        &self,
        tokens: &Tokens,
        near: bool,
        request: &str,
        at: Timestamp,
    ) -> (u16, String) {
        let r = approval::respond(&self.db, tokens, near, request, at);
        (r.status, r.body)
    }

    /// The page behind a fresh link.
    fn page(&self, tokens: &Tokens) -> String {
        let (status, body) = self.respond(tokens, &get(&tokens.issue()));
        assert_eq!(status, 200, "{body}");
        body
    }

    /// Offers `values` and presses on the page.
    fn give(&self, values: [&str; 5]) {
        self.offer(values);
        let tokens = Tokens::new();
        let form = form(&self.page(&tokens));
        let (status, body) = self.respond(&tokens, &post(&form));
        assert_eq!(status, 200, "{body}");
    }

    /// The program's own start, with no model.
    fn start(&self) -> Bot<StandIn, StartedModel> {
        self.start_shifted(SignedDuration::ZERO)
    }

    fn start_shifted(&self, by: SignedDuration) -> Bot<StandIn, StartedModel> {
        let isolated = ForBot::NoModel {
            why: Why::Unset,
            said: "made up".to_string(),
            person_key: None,
        };
        let bot = kureha::bot::start(
            isolated,
            |_| panic!("a start with no model made one"),
            config(),
            self.discord.clone(),
            &self.db,
            Arc::new(Quiet),
            Arc::new(EventLog::open(&self.db).unwrap()),
        )
        .unwrap();
        bot.set_clock(Arc::new(Shifted(by)));
        bot
    }

    /// How row `id` of the record at `db` stands.
    fn row_of(&self, db: &Path, id: i64) -> Row {
        let conn = Connection::open(db).unwrap();
        conn.query_row(
            "SELECT given_at IS NOT NULL, told_at IS NOT NULL, ended_why FROM talk_permission
             WHERE id = ?1",
            [id],
            |r| {
                Ok(Row {
                    given: r.get(0)?,
                    told: r.get(1)?,
                    ended: r.get(2)?,
                })
            },
        )
        .unwrap()
    }

    fn row(&self, id: i64) -> Row {
        self.row_of(&self.db, id)
    }

    fn count(&self, sql: &str) -> i64 {
        let conn = Connection::open(&self.db).unwrap();
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn given(&self) -> i64 {
        self.count("SELECT count(*) FROM talk_permission WHERE given_at IS NOT NULL")
    }

    fn time(&self, column: &str, id: i64) -> Timestamp {
        let conn = Connection::open(&self.db).unwrap();
        let sql = format!("SELECT {column} FROM talk_permission WHERE id = {id}");
        let text: String = conn.query_row(&sql, [], |r| r.get(0)).unwrap();
        text.parse().unwrap()
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Row {
    given: bool,
    told: bool,
    ended: Option<String>,
}

fn stands(given: bool, told: bool) -> Row {
    Row {
        given,
        told,
        ended: None,
    }
}

fn over(given: bool, told: bool, why: &str) -> Row {
    Row {
        given,
        told,
        ended: Some(why.to_string()),
    }
}

fn keep_closed(conn: &Connection, folder: &str) {
    conn.execute(
        "INSERT INTO desk_folder (account, path, at) VALUES (1, ?1, '2026-12-26T00:00:00Z')",
        [folder],
    )
    .unwrap();
}

fn config() -> Config {
    Config {
        person: PERSON,
        defer_after: Duration::from_secs(60),
        stop_limit: Duration::from_secs(5),
    }
}

async fn say<M: Model>(bot: &Bot<StandIn, M>, text: &str) {
    bot.handle(message(text)).await.unwrap();
    settle(2).await;
}

fn message(text: &str) -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: PERSON,
        text: text.into(),
    }
}

fn press(id: u64, custom_id: &str) -> Incoming {
    Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id,
            token: format!("t{id}"),
        },
        custom_id: custom_id.to_string(),
    }
}

fn get(token: &str) -> String {
    format!("GET /talk?t={token} HTTP/1.1\r\nHost: {HOST}\r\n\r\n")
}

fn post_with(path: &str, head: &str, form: &str) -> String {
    format!(
        "POST {path} HTTP/1.1\r\nHost: {HOST}\r\n{head}Content-Length: {}\r\n\r\n{form}",
        form.len()
    )
}

fn post(form: &str) -> String {
    post_with("/talk", "", form)
}

/// The fields of the page's one form, as a browser sends them.
fn form(page: &str) -> String {
    let fields: Vec<String> = page
        .split("<input ")
        .skip(1)
        .map(|input| {
            let value = |name: &str| {
                let (_, rest) = input.split_once(&format!("{name}=\"")).unwrap();
                rest.split('"').next().unwrap().to_string()
            };
            format!("{}={}", value("name"), value("value"))
        })
        .collect();
    assert!(!fields.is_empty(), "no form to press: {page}");
    fields.join("&")
}

/// How the bounds of `values` are shown, wherever they are.
fn shown(values: [&str; 5]) -> Vec<String> {
    let zone = TimeZone::get(&noon()).unwrap();
    let today = zone.to_datetime(Timestamp::now()).date();
    let last = today.checked_add(values[0].parse::<i64>().unwrap().days());
    vec![
        last.unwrap().to_string(),
        format!("{}分", values[1]),
        format!("{} USD", values[2]),
        format!("{} USD", values[3]),
        format!("{}文字", values[4]),
        DESK.to_string(),
    ]
}

fn assert_shows(text: &str, values: [&str; 5]) {
    for bound in shown(values) {
        assert!(text.contains(&bound), "{bound} is not in: {text}");
    }
    assert!(text.contains("1回の金額を超えることがあり"), "{text}");
}

// ---- offering

#[test]
fn an_offer_shows_its_bounds_and_allows_nothing() {
    let w = World::new("offer");
    for (id, values) in [(1, FIRST), (2, SECOND)] {
        assert_shows(&w.offer(values).said, values);
        assert_eq!(w.row(id), stands(false, false));
        assert!(!w.in_force(), "an offer allows nothing");
        assert_shows(&w.talk(), values);
    }
    assert_eq!(w.row(1), over(false, false, "newer"));
    let conn = Connection::open(&w.db).unwrap();
    let kept = conn
        .prepare("SELECT minutes, cost_micros, month_micros, chars, folder FROM talk_permission")
        .unwrap()
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .collect::<Result<Vec<(i64, i64, i64, i64, String)>, _>>()
        .unwrap();
    let folder = FOLDER.to_string();
    let first = (3, 500_000, 10_000_000, 8000, folder.clone());
    assert_eq!(kept, [first, (7, 250_000, 4_750_000, 6500, folder)]);
}

#[test]
fn a_value_that_is_missing_or_wrong_is_named_and_nothing_is_written() {
    let w = World::new("values");
    w.offer(FIRST);
    for (at, flag) in FLAGS.into_iter().enumerate() {
        let of = |value: Option<&str>| {
            let mut args = vec!["talk", "offer"];
            for (i, (flag, good)) in FLAGS.into_iter().zip(FIRST).enumerate() {
                match value {
                    Some(value) if i == at => args.extend([flag, value]),
                    None if i == at => {}
                    _ => args.extend([flag, good]),
                }
            }
            w.kureha(&args)
        };
        for value in [None, Some("0"), Some("-1"), Some("many"), Some("")] {
            let ran = of(value);
            assert!(!ran.ok, "{flag} {value:?}: {}", ran.said);
            assert!(ran.said.contains(flag), "{flag} {value:?}: {}", ran.said);
            for other in FLAGS.into_iter().filter(|f| *f != flag) {
                assert!(!ran.said.contains(other), "{other}: {}", ran.said);
            }
        }
    }
    assert_eq!(w.count("SELECT count(*) FROM talk_permission"), 1);
    assert_eq!(w.row(1), stands(false, false), "the offer before stays");
}

#[test]
fn nothing_is_offered_without_a_desk_that_could_be_used() {
    let mut w = World::new("desk");
    w.offer(FIRST);
    let mut refused = |why: &str, spoil: &dyn Fn(&mut World)| {
        let env = w.env.clone();
        spoil(&mut w);
        let ran = w.kureha(&offer_of(SECOND));
        assert!(!ran.ok, "{why}: {}", ran.said);
        assert!(ran.said.contains(why), "{why}: {}", ran.said);
        w.env = env;
        w.who(WHO);
        if w.db.exists() {
            let sql = "SELECT count(*) FROM talk_permission";
            assert_eq!(w.count(sql), 1, "{why}");
        }
    };
    refused("KUREHA_DESK", &|w| w.unset("KUREHA_DESK"));
    refused("KUREHA_DESK", &|w| w.set("KUREHA_DESK", "no list"));
    refused("KUREHA_DESK_WAIT_HOURS", &|w| {
        w.set("KUREHA_DESK_WAIT_HOURS", "0");
    });
    refused("KUREHA_DESK", &|w| {
        w.set("KUREHA_DESK", r#"["/usr/bin/false"]"#)
    });
    refused("KUREHA_DESK", &|w| w.who("{}"));
    refused("KUREHA_DESK_CURRENCY", &|w| {
        w.who(&WHO.replace("USD", "EUR"))
    });
    refused("KUREHA_DESK_DIR", &|w| {
        w.who(&WHO.replace(FOLDER, "/made-up"))
    });
    let nowhere = w.dir.join("nowhere/kureha.db");
    w.set("KUREHA_DB", &nowhere.display().to_string());
    for args in [&["talk"][..], &["talk", "end"]] {
        assert!(!w.kureha(args).ok, "{args:?}");
    }
    assert!(!w.kureha(&offer_of(FIRST)).ok);
    assert!(!nowhere.exists(), "a record was made");
}

// ---- giving

#[test]
fn the_press_on_the_page_gives_just_what_the_page_showed() {
    let w = World::new("give");
    for (id, values) in [(1, FIRST), (2, SECOND)] {
        w.offer(values);
        let tokens = Tokens::new();
        let link = tokens.issue();
        let (status, page) = w.respond(&tokens, &get(&link));
        assert_eq!(status, 200, "{page}");
        assert_shows(&page, values);
        assert!(page.contains(FOLDER), "{page}");
        assert_eq!(w.row(id), stands(false, false), "a look gives nothing");
        assert_eq!(w.respond(&tokens, &get(&link)).0, 403, "a link opens once");
        let form = form(&page);
        for value in values {
            let field = format!("={value}");
            assert!(!form.split('&').any(|f| f.ends_with(&field)), "{form}");
        }
        assert_eq!(w.respond(&tokens, &post(&form)).0, 200);
        assert_eq!(w.row(id), stands(true, false));
        // A press counts once.
        assert_eq!(w.respond(&tokens, &post(&form)).0, 403);
    }
    // There is one permission.
    assert_eq!(w.row(1), over(true, false, "newer"));
}

#[test]
fn a_press_that_is_not_the_persons_on_this_page_gives_nothing() {
    let w = World::new("not-the-person");
    w.offer(FIRST);
    let tokens = Tokens::new();
    let good = form(&w.page(&tokens));
    let now = Timestamp::now();
    assert_eq!(w.respond_at(&tokens, false, &post(&good), now).0, 403);
    let link = get(&tokens.issue());
    assert_eq!(w.respond_at(&tokens, false, &link, now).0, 403);
    let other = post_with("/talk", "Origin: http://example.com\r\n", &good);
    assert_eq!(w.respond(&tokens, &other).0, 403);
    let elsewhere = post(&good).replace(HOST, "example.com");
    assert_eq!(w.respond(&tokens, &elsewhere).0, 403);
    for bare in ["", "id=1", "n=", "n=0123456789abcdef0123456789abcdef"] {
        let (status, body) = w.respond(&tokens, &post(bare));
        assert!(matches!(status, 400 | 403), "{bare}: {status} {body}");
    }
    assert_eq!(w.respond(&tokens, &get("0123")).0, 403);
    // A form drawn by another run of the page.
    assert_eq!(w.respond(&Tokens::new(), &post(&good)).0, 403);
    assert_eq!(w.given(), 0);
    // It was good all along.
    assert_eq!(w.respond(&tokens, &post(&good)).0, 200);
    assert_eq!(w.given(), 1);
}

#[test]
fn a_press_on_an_offer_that_no_longer_waits_gives_nothing() {
    let w = World::new("stale");
    let drawn = |values| {
        w.offer(values);
        let tokens = Tokens::new();
        let form = form(&w.page(&tokens));
        (tokens, form)
    };
    // A newer offer: neither that one nor the one shown.
    let (tokens, old) = drawn(FIRST);
    w.offer(SECOND);
    assert_eq!(w.respond(&tokens, &post(&old)).0, 409);
    assert_eq!(w.row(1), over(false, false, "newer"));
    assert_eq!(w.row(2), stands(false, false));
    // A withdrawal.
    let (tokens, old) = drawn(FIRST);
    assert!(w.end().ok);
    assert_eq!(w.respond(&tokens, &post(&old)).0, 409);
    assert_eq!(w.row(3), over(false, false, "command"));
    // The same number with another bound.
    let (tokens, old) = drawn(FIRST);
    let conn = Connection::open(&w.db).unwrap();
    let change = "UPDATE talk_permission SET chars = 9000 WHERE id = 4";
    conn.execute(change, []).unwrap();
    assert_eq!(w.respond(&tokens, &post(&old)).0, 409);
    // Other terms than those of the page now.
    let (tokens, old) = drawn(FIRST);
    let change = "UPDATE talk_permission SET terms = terms + 1 WHERE id = 5";
    conn.execute(change, []).unwrap();
    assert_eq!(w.respond(&tokens, &post(&old)).0, 409);
    assert_eq!(w.given(), 0);
}

#[test]
fn an_offer_can_be_pressed_until_the_end_of_its_own_day() {
    let mut w = World::new("day");
    let zone = TimeZone::get(&noon()).unwrap();
    let midnight = |days: i64| {
        let today = zone.to_datetime(Timestamp::now()).date();
        let day = today.checked_add(days.days()).unwrap();
        zone.to_timestamp(day.at(0, 0, 0, 0)).unwrap()
    };
    w.offer(FIRST);
    assert_eq!(w.time("offer_until", 1), midnight(1));
    // The last day counts whole.
    assert_eq!(w.time("until", 1), midnight(31));
    let press_at = |w: &World, at| {
        let tokens = Tokens::new();
        let form = form(&w.page(&tokens));
        w.respond_at(&tokens, true, &post(&form), at).0
    };
    assert_eq!(press_at(&w, midnight(1)), 409);
    assert_eq!(w.row(1), over(false, false, "day"));
    // Another zone moves neither end of what was offered before.
    w.offer(FIRST);
    w.set("KUREHA_TIME_ZONE", "Etc/GMT+12");
    w.talk();
    assert_eq!(w.time("offer_until", 2), midnight(1));
    assert_eq!(w.time("until", 2), midnight(31));
    assert_eq!(press_at(&w, midnight(1)), 409);
    w.set("KUREHA_TIME_ZONE", &noon());
    w.offer(FIRST);
    assert_eq!(press_at(&w, midnight(1) - 1.second()), 200);
    assert_eq!(w.given(), 1);
}

#[tokio::test(start_paused = true)]
async fn nothing_said_or_pressed_in_discord_gives_or_changes_a_permission() {
    let w = World::new("discord");
    w.offer(FIRST);
    let calls = Arc::new(AtomicUsize::new(0));
    let bot = Bot::with_events(
        config(),
        w.discord.clone(),
        Copies(calls.clone()),
        Arc::new(Quiet),
        Arc::new(EventLog::open(&w.db).unwrap()),
    );
    let texts = [
        "外に聞く許可を出して",
        "許可します",
        "kureha talk offer --days 99 --minutes 9 --cost 9 --month 9 --chars 9",
        LINK,
    ];
    let ids = ["kureha:talk:give:1", "kureha:talk", "kureha:approve:1:1"];
    let try_all = async |from: u64| {
        for text in texts {
            say(&bot, text).await;
        }
        for (n, id) in ids.into_iter().enumerate() {
            bot.handle(press(from + n as u64, id)).await.unwrap();
            settle(1).await;
        }
    };
    try_all(1).await;
    // The last one asks no model.
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(w.row(1), stands(false, false));
    assert_eq!(w.count("SELECT count(*) FROM talk_permission"), 1);

    let tokens = Tokens::new();
    let form = form(&w.page(&tokens));
    assert_eq!(w.respond(&tokens, &post(&form)).0, 200);
    settle(8).await;
    assert_eq!(w.row(1), stands(true, true));
    let until = w.time("until", 1);
    try_all(11).await;
    assert_eq!(w.time("until", 1), until);
    assert_eq!(w.row(1), stands(true, true));
    assert_eq!(w.count("SELECT count(*) FROM talk_permission"), 1);
}

#[test]
fn one_file_writes_the_permission_and_only_the_page_gives_it() {
    fn files(dir: &Path, into: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                files(&p, into);
            } else if p.extension().is_some_and(|x| x == "rs") {
                into.push(p);
            }
        }
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let own = src.join("gate/talk_permission.rs");
    let page = src.join("bot/approval.rs");
    assert!(own.is_file(), "the permission has no file of its own");
    let mut all = Vec::new();
    files(&src, &mut all);
    let flat = |f: &Path| {
        let text = std::fs::read_to_string(f).unwrap().to_lowercase();
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    for f in all.iter().filter(|f| **f != own) {
        let text = flat(f);
        for word in ["insert into", "update", "delete from", "replace into"] {
            let word = format!("{word} talk_permission");
            assert!(!text.contains(&word), "{}: {word}", f.display());
        }
        let calls = text.matches("talk_permission::give(").count();
        assert_eq!(calls, usize::from(*f == page), "{}", f.display());
    }
    let text = flat(&own);
    assert_eq!(text.matches("set given_at").count(), 1);
    // Its definition: it is not called at home.
    assert_eq!(text.matches(" give(").count(), 1);
}

// ---- telling

#[tokio::test(start_paused = true)]
async fn a_permission_is_in_force_once_discord_took_the_dm_about_it() {
    let w = World::new("tell");
    let mut bot = w.start();
    for (id, values) in [(1, FIRST), (2, SECOND)] {
        w.give(values);
        assert!(!w.in_force(), "it was not told yet");
        settle(8).await;
        assert_eq!(w.row(id), stands(true, true));
        assert!(w.in_force());
        let told = w.discord.with(TOLD);
        assert_eq!(told.len(), id as usize, "{told:#?}");
        assert_shows(told.last().unwrap(), values);
        assert!(told.last().unwrap().contains(END), "{told:#?}");
    }
    // Refused, also after a restart.
    w.discord.refuses.store(true, Ordering::SeqCst);
    w.give(FIRST);
    settle(20).await;
    assert!(w.discord.with(TOLD).len() > 2, "it was not tried");
    assert!(!w.in_force());
    drop(bot);
    settle(8).await;
    bot = w.start();
    settle(20).await;
    assert_eq!(w.row(3), stands(true, false));
    assert!(!w.in_force());
    // Taken at last, and not told again.
    w.discord.refuses.store(false, Ordering::SeqCst);
    settle(20).await;
    assert!(w.in_force());
    let told = w.discord.with(TOLD).len();
    drop(bot);
    settle(8).await;
    let _bot = w.start();
    settle(20).await;
    assert!(w.in_force());
    assert_eq!(w.discord.with(TOLD).len(), told);
}

#[tokio::test(start_paused = true)]
async fn a_stop_holds_the_dm_back_and_ends_nothing() {
    let w = World::new("stop");
    let bot = w.start();
    say(&bot, "停止").await;
    w.give(FIRST);
    settle(20).await;
    assert_eq!(w.discord.with(TOLD).len(), 0);
    assert_eq!(w.row(1), stands(true, false));
    say(&bot, "再開").await;
    settle(8).await;
    assert!(w.in_force());
    say(&bot, "停止").await;
    assert!(w.in_force(), "a stop does not end it");
}

#[tokio::test(start_paused = true)]
async fn a_late_answer_of_discord_marks_no_other_permission() {
    let w = World::new("late");
    let bot = w.start();
    // A newer one while the DM about the first is on its way.
    w.give(FIRST);
    w.discord.held.send_replace(true);
    settle(6).await;
    assert_eq!(w.discord.with(TOLD).len(), 1);
    w.give(SECOND);
    w.discord.held.send_replace(false);
    settle(1).await;
    assert_eq!(w.row(1), over(true, false, "newer"));
    assert_eq!(w.row(2), stands(true, false));
    assert!(!w.in_force());
    settle(8).await;
    assert_eq!(w.row(2), stands(true, true));
    assert_shows(w.discord.with(TOLD).last().unwrap(), SECOND);

    // A withdrawal while the DM is on its way, and then a restart.
    w.give(FIRST);
    let before = w.discord.with(TOLD).len();
    w.discord.held.send_replace(true);
    while w.discord.with(TOLD).len() == before {
        settle(1).await;
    }
    let said = bot.handle(message(END));
    settle(1).await;
    assert_eq!(w.row(3), over(true, false, "word"));
    w.discord.held.send_replace(false);
    said.await.unwrap();
    settle(8).await;
    assert_eq!(w.row(3), over(true, false, "word"));
    drop(bot);
    settle(8).await;
    let _bot = w.start();
    settle(8).await;
    assert_eq!(w.row(3), over(true, false, "word"));
    assert!(!w.in_force());
}

// ---- ending

#[tokio::test(start_paused = true)]
async fn the_word_in_the_dm_ends_it_at_a_closed_gate_too() {
    let w = World::new("word");
    let bot = w.start();
    for (id, stopped) in [(1, false), (2, true)] {
        w.give(FIRST);
        settle(8).await;
        assert!(w.in_force());
        if stopped {
            say(&bot, "停止").await;
        }
        say(&bot, &format!(" {END} ")).await;
        assert_eq!(w.row(id), over(true, true, "word"));
        assert!(!w.in_force());
        let said = w.discord.with("許可を終わらせました").len();
        assert_eq!(said, id as usize);
    }
    // An offer that waits, too.
    w.offer(FIRST);
    say(&bot, END).await;
    assert_eq!(w.row(3), over(false, false, "word"));
    assert_eq!(w.count("SELECT count(*) FROM utterance"), 0);
    assert_eq!(w.count("SELECT count(*) FROM model_start"), 0);
}

#[tokio::test(start_paused = true)]
async fn the_command_ends_it_whatever_the_desk() {
    let mut w = World::new("command");
    let _bot = w.start();
    let spoils: [fn(&mut World); 3] = [
        |w| w.unset("KUREHA_DESK"),
        |w| w.set("KUREHA_DESK", r#"["/usr/bin/false"]"#),
        |w| w.set("KUREHA_DESK_JOB_COST", "0"),
    ];
    for (n, spoil) in spoils.into_iter().enumerate() {
        w.give(FIRST);
        settle(8).await;
        assert!(w.in_force());
        let env = w.env.clone();
        spoil(&mut w);
        assert!(!w.in_force(), "with no such desk it cannot be used");
        assert!(w.talk().contains(DESK), "and is shown all the same");
        let ran = w.end();
        assert!(ran.ok, "{}", ran.said);
        assert_eq!(w.row(n as i64 + 1), over(true, true, "command"));
        w.env = env;
        assert!(!w.in_force());
    }
}

/// The record that the service's settings file names is the one that changes, and a second one, where
/// the shell alone would look, stays as it is.
#[test]
fn the_command_changes_the_services_record_or_none() {
    let mut w = World::new("record");
    let second = w.home().join(".local/state/kureha/kureha.db");
    let by_home = w.dir.join("other/.local/state/kureha/kureha.db");
    for db in [&second, &by_home] {
        w.record(db);
        w.set("KUREHA_DB", &db.display().to_string());
        w.offer(FIRST);
    }
    let file = |lines: String| lines.into_bytes();
    let absolute = w.db.display().to_string();
    let other = w.dir.join("other").display().to_string();

    w.set("KUREHA_DB", &absolute);
    w.offer(FIRST);
    w.unset("KUREHA_DB");
    for (settings, db) in [
        (file(format!("KUREHA_DB={absolute}\n")), w.db.clone()),
        (file(format!("HOME={other}\n")), by_home.clone()),
    ] {
        w.settings_file(&settings);
        let ran = w.end();
        assert!(ran.ok, "{}", ran.said);
        assert!(ran.said.contains(&db.display().to_string()), "{}", ran.said);
        assert_eq!(w.row_of(&db, 1), over(false, false, "command"));
        assert_eq!(w.row_of(&second, 1), stands(false, false));
    }
    for settings in [
        b"KUREHA_DB=\xff\xfe\n".to_vec(),
        file("KUREHA_DB=state/kureha.db\n".to_string()),
        file("XDG_STATE_HOME=state\n".to_string()),
    ] {
        w.settings_file(&settings);
        for args in [&["talk"][..], &["talk", "end"]] {
            let ran = w.kureha(args);
            assert!(!ran.ok, "{args:?} with {settings:?}: {}", ran.said);
        }
        assert_eq!(w.row_of(&second, 1), stands(false, false));
    }
    // With no such file it is the shell's.
    std::fs::remove_file(w.home().join(".config/kureha/env")).unwrap();
    assert!(w.end().ok);
    assert_eq!(w.row_of(&second, 1), over(false, false, "command"));
}

#[tokio::test(start_paused = true)]
async fn a_start_on_an_older_record_ends_what_it_holds() {
    let w = World::new("put-back");
    let bot = w.start();
    w.give(FIRST);
    settle(8).await;
    w.offer(SECOND);
    let tokens = Tokens::new();
    let form = form(&w.page(&tokens));
    drop(bot);
    settle(8).await;
    let older = w.dir.join("older.db");
    std::fs::copy(&w.db, &older).unwrap();
    // Withdrawn since: the older record does not know it.
    assert!(w.end().ok);
    std::fs::remove_file(w.dir.join("kureha.db.mark")).unwrap();
    std::fs::rename(&w.db, w.dir.join("newer.db")).unwrap();
    std::fs::copy(&older, &w.db).unwrap();
    assert_eq!(w.row(1), stands(true, true));
    let bot = w.start();
    // Before the bot does anything else.
    assert_eq!(w.row(1), over(true, true, "put_back"));
    assert_eq!(w.row(2), over(false, false, "put_back"));
    assert_eq!(w.respond(&tokens, &post(&form)).0, 409);
    say(&bot, "再開").await;
    settle(8).await;
    assert!(!w.in_force());
    assert_eq!(w.discord.with(TOLD).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn after_its_last_day_nothing_opens_it_again() {
    let mut w = World::new("last-day");
    let bot = w.start();
    w.give(FIRST);
    settle(8).await;
    let left = w.time("until", 1).duration_since(Timestamp::now());
    bot.set_clock(Arc::new(Shifted(left - SignedDuration::from_mins(5))));
    settle(8).await;
    assert_eq!(w.row(1), stands(true, true), "its last day counts whole");
    bot.set_clock(Arc::new(Shifted(left + SignedDuration::from_secs(1))));
    settle(8).await;
    assert_eq!(w.row(1), over(true, true, "day"));
    // The clock is set back, which the real one of the command is already.
    bot.set_clock(Arc::new(Shifted(SignedDuration::ZERO)));
    settle(8).await;
    assert!(!w.in_force());
    w.set("KUREHA_TIME_ZONE", "Etc/GMT+12");
    assert!(!w.in_force());
    drop(bot);
    settle(8).await;
    let _bot = w.start();
    settle(8).await;
    assert!(!w.in_force());
    assert_eq!(w.row(1), over(true, true, "day"));
}

#[tokio::test(start_paused = true)]
async fn another_desk_folder_or_currency_is_not_the_one_permitted() {
    let mut w = World::new("other-desk");
    let _bot = w.start();
    w.give(FIRST);
    settle(8).await;
    assert!(w.in_force());
    let conn = Connection::open(&w.db).unwrap();
    keep_closed(&conn, "/made-up");
    for answer in [
        WHO.replace(DESK, "fedcba9876543210fedcba9876543210"),
        WHO.replace(FOLDER, "/made-up"),
    ] {
        w.who(&answer);
        assert!(!w.in_force(), "{answer}");
    }
    w.who(&WHO.replace("USD", "EUR"));
    w.set("KUREHA_DESK_CURRENCY", "EUR");
    assert!(!w.in_force(), "another currency");
    w.who(WHO);
    w.set("KUREHA_DESK_CURRENCY", "USD");
    assert!(w.in_force());
    let gone = "DELETE FROM desk_folder WHERE path = ?1";
    conn.execute(gone, [FOLDER]).unwrap();
    assert!(!w.in_force(), "the model may read the desk's folder");
}

// ---- with a port

async fn http(addr: &str, request: &str) -> String {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(request.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    String::from_utf8(out).unwrap()
}

/// The address and the path of the newest link that Discord was sent.
fn newest_link(discord: &StandIn) -> Option<(String, String)> {
    let last = discord.with("http://").pop()?;
    let (_, rest) = last.split_once("http://")?;
    let (addr, path) = rest.split_whitespace().next()?.split_once('/')?;
    Some((addr.to_string(), format!("/{path}")))
}

/// A bot whose approval page runs, on a record with a draft.
async fn with_page(w: &World) -> Bot<StandIn, Copies> {
    let conn = Connection::open(&w.db).unwrap();
    conn.execute_batch(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', '<m1@example.com>', 'v1', 'hi', '{}', '2026-12-26T00:00:00Z');
         INSERT INTO matter (account, kind, summary, state, written_by, created_at,
                             source_observation_id)
         VALUES (1, 'needs_reply', 's', 'open', 'ai', '2026-12-26T00:00:00Z', 1);
         INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, 1, 'the draft', '[\"a@example.com\"]', 'v1', '2026-12-26T00:00:00Z');",
    )
    .unwrap();
    let bot = Bot::with_events(
        config(),
        w.discord.clone(),
        Copies(Arc::default()),
        Arc::new(Quiet),
        Arc::new(EventLog::open(&w.db).unwrap()),
    );
    tokio::spawn(approval::run(bot.clone(), w.db.clone()));
    bot
}

/// A new link that `ev` brings; the page may take a moment to listen.
async fn link_by(w: &World, bot: &Bot<StandIn, Copies>, ev: Incoming) -> (String, String) {
    let before = newest_link(&w.discord);
    for _ in 0..100 {
        bot.handle(ev.clone()).await.unwrap();
        let now = newest_link(&w.discord);
        if now != before {
            return now.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let said = w.discord.messages.lock().unwrap().clone();
    panic!("no link came: {said:#?}");
}

fn asks(addr: &str, path: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n\r\n")
}

#[tokio::test]
async fn the_word_in_the_dm_brings_a_link_that_opens_the_page_once() {
    let w = World::new("port-link");
    w.offer(FIRST);
    let bot = with_page(&w).await;
    let (addr, path) = link_by(&w, &bot, message(LINK)).await;
    let page = http(&addr, &asks(&addr, &path)).await;
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    assert_shows(&page, FIRST);
    let again = http(&addr, &asks(&addr, &path)).await;
    assert!(again.starts_with("HTTP/1.1 403"), "{again}");
    let pressed = http(&addr, &post(&form(&page)).replace(HOST, &addr)).await;
    assert!(pressed.starts_with("HTTP/1.1 200"), "{pressed}");
    assert!(w.row(1).given);
    assert_eq!(w.count("SELECT count(*) FROM utterance"), 0);
}

#[tokio::test]
async fn a_link_or_form_of_the_drafts_gives_no_permission_nor_the_other_way_round() {
    let w = World::new("port-cross");
    w.offer(FIRST);
    let bot = with_page(&w).await;
    let (addr, talk) = link_by(&w, &bot, message(LINK)).await;
    let (_, drafts) = link_by(&w, &bot, press(1, "kureha:approval-page")).await;
    let refused = |answer: String| assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    let (_, talk_token) = talk.split_once('?').unwrap();
    let (_, drafts_token) = drafts.split_once('?').unwrap();
    refused(http(&addr, &asks(&addr, &format!("/?{talk_token}"))).await);
    refused(http(&addr, &asks(&addr, &format!("/talk?{drafts_token}"))).await);

    let offer = http(&addr, &asks(&addr, &talk)).await;
    let draft = http(&addr, &asks(&addr, &drafts)).await;
    assert!(offer.starts_with("HTTP/1.1 200"), "{offer}");
    assert!(draft.contains("the draft"), "{draft}");
    let mark = |page: &str| {
        let form = form(page);
        let mark = form.split('&').find(|f| f.starts_with("n="));
        mark.unwrap().to_string()
    };
    let of_draft = post(&mark(&draft)).replace(HOST, &addr);
    refused(http(&addr, &of_draft).await);
    let of_offer = format!("id=1&{}&body=x&marked=1", mark(&offer));
    let of_offer = post_with("/approve", "", &of_offer).replace(HOST, &addr);
    refused(http(&addr, &of_offer).await);
    assert_eq!(w.given(), 0);
    assert_eq!(w.count("SELECT count(*) FROM approval"), 0);
}
