//! kureha#360: every system kureha is connected to is optional, makiba too. With none, makiba alone,
//! mail alone and both, the person sees what is connected and nothing of the rest; "not connected"
//! is no fault, and a connected system that cannot be read is told as ever.
//!
//! The loops run on tokio's paused time with a wall clock that moves with it, in a zone of UTC+9.
//! No makiba, no model and no network: the screens are made up, and a time cap only catches a hang.
//! One case opens a page on a loopback port.

use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::Error;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing, Source, awaited, page,
};
use kureha::store::{self, EventLog, kind};
use kureha::{doctor, makiba, week};
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const EIGHT: &str = "2026-12-26T08:00";
/// The one entry of makiba's, and the one mail that waits for an answer.
const ENTRY: &str = "task-of-makiba-7";
const SUBJECT: &str = "About the party";
const ANSWER: &str = "an answer to the talk";
const NOT_CONNECTED: &str = "つないでいません";

// ---- the stand-ins

/// How the DM channel opens.
#[derive(Clone, Copy, PartialEq)]
enum Channel {
    Opens,
    Fails,
    /// The call never ends.
    Hangs,
}

/// Keeps the words of every DM: the plain ones, and the layout's where it has one.
struct StandIn {
    sent: Mutex<Vec<String>>,
    channel: Channel,
    opened: AtomicUsize,
}

impl StandIn {
    fn new(channel: Channel) -> Arc<Self> {
        Arc::new(StandIn {
            sent: Mutex::new(Vec::new()),
            channel,
            opened: AtomicUsize::new(0),
        })
    }
    fn sent(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }
    fn holding(&self, words: &str) -> Vec<String> {
        let sent = self.sent();
        sent.into_iter().filter(|t| t.contains(words)).collect()
    }
    fn keep(&self, msg: Laid) -> u64 {
        let mut sent = self.sent.lock().unwrap();
        sent.push(format!("{}\n{}", msg.plain.text, msg.components));
        sent.len() as u64
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        self.keep(msg);
        Ok(())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        Ok(Some(self.keep(msg)))
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        match self.channel {
            Channel::Opens => Ok(1000 + user),
            Channel::Fails => Err("cannot be opened".to_string()),
            Channel::Hangs => std::future::pending().await,
        }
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

/// Keeps every prompt; its answer reads as nothing but talk.
#[derive(Clone, Default)]
struct Asked(Arc<Mutex<Vec<String>>>);

impl Model for Asked {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.0.lock().unwrap().push(prompt);
        Ok(ANSWER.to_string())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Wall(Timestamp, tokio::time::Instant);
impl Clock for Wall {
    fn now(&self) -> Timestamp {
        let elapsed = SignedDuration::try_from(self.1.elapsed()).unwrap();
        self.0.checked_add(elapsed).unwrap()
    }
}

/// makiba's screen, whose reads are counted; `None` cannot be read.
struct Screen(Option<String>, AtomicUsize);

impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0
            .clone()
            .ok_or_else(|| Error::Command("no such program".to_string()))
    }
}

fn screen(text: Option<String>) -> Arc<Screen> {
    Arc::new(Screen(text, AtomicUsize::new(0)))
}

fn empty() -> String {
    r#"{"interface": 3, "model": {}}"#.to_string()
}

fn with_entry() -> String {
    format!(
        r#"{{"interface": 3, "model": {{"answers": {{"entries": [{{"id": 7, "version": "v7",
            "task_id": "{ENTRY}", "project": "a", "age_s": 60, "recommended_answer": "yes"}}]}}}}}}"#
    )
}

// ---- the rig

fn zone() -> TimeZone {
    TimeZone::fixed(tz::offset(9))
}

fn at(local: &str) -> Timestamp {
    zone().to_timestamp(local.parse().unwrap()).unwrap()
}

/// A fresh folder of the test.
fn fresh(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("optional-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn file(path: &Path, content: &str, mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A mail folder with one sent mail that nobody answered for days.
fn mail_folder(root: &Path) -> PathBuf {
    let dir = root.join("mail");
    std::fs::create_dir_all(dir.join("new")).unwrap();
    let text = format!(
        "From: me@example.com\r\nTo: bob@example.com\r\nSubject: {SUBJECT}\r\n\
         Date: Sun, 20 Dec 2026 09:00:00 +0000\r\nMessage-ID: <p1@example.com>\r\n\r\nComing?\r\n"
    );
    file(&dir.join("cur/p1:2,S"), &text, 0o600);
    dir
}

/// A bot on the record at `path`, at `now`, with what is connected.
fn bot(
    path: &Path,
    now: &str,
    discord: &Arc<StandIn>,
    makiba: bool,
    mail: Option<PathBuf>,
) -> (Bot<StandIn, Asked>, Asked) {
    let asked = Asked::default();
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(path).unwrap());
    let log = Arc::new(Quiet);
    let bot = Bot::with_events(config, discord.clone(), asked.clone(), log, events);
    bot.set_makiba_connected(makiba);
    bot.set_clock(Arc::new(Wall(at(now), tokio::time::Instant::now())));
    bot.set_time_zone(zone());
    bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    bot.set_awaited(awaited::Settings {
        mail_dir: mail,
        self_addrs: vec!["me@example.com".to_string()],
        days: 3,
    });
    (bot, asked)
}

#[derive(Clone, Copy, Debug)]
enum Loop {
    Announce,
    Morning,
    Notice,
    Promise,
    Mail,
}

const ALL: [Loop; 5] = [
    Loop::Announce,
    Loop::Morning,
    Loop::Notice,
    Loop::Promise,
    Loop::Mail,
];

/// Starts `which`, as `kureha bot` does.
fn spawn(
    bot: &Bot<StandIn, Asked>,
    which: Loop,
    source: &Arc<Screen>,
    path: &Path,
) -> tokio::task::JoinHandle<()> {
    let (bot, source, path) = (bot.clone(), source.clone(), path.to_path_buf());
    tokio::spawn(async move {
        match which {
            Loop::Announce => {
                let conn = store::open(&path).unwrap();
                bot.announce_loop(source, conn, Duration::from_secs(60))
                    .await
            }
            Loop::Morning => bot.morning_loop(source).await,
            Loop::Notice => bot.notice_loop(source, path).await,
            Loop::Promise => bot.promise_loop().await,
            Loop::Mail => bot.mail_loop().await,
        }
    })
}

fn block_on<F: Future>(f: F) -> F::Output {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let out = rt.block_on(f);
    rt.shutdown_background();
    out
}

/// Lets `minutes` of the paused clock pass in steps; after each the blocking pool gets a moment.
async fn pass(minutes: u64) {
    for _ in 0..minutes * 6 {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(1))).await;
    }
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..10_000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(1))).await;
    }
    panic!("watchdog: never {what}");
}

fn count(path: &Path, sql: &str) -> i64 {
    let conn = store::open(path).unwrap();
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn events_of(path: &Path, kind: &str) -> usize {
    let conn = store::open(path).unwrap();
    let events = store::events(&conn, None).unwrap();
    events.iter().filter(|e| e.kind == kind).count()
}

/// What the start of a bot on the record at `path` decides, and its log lines. `on_path`: the
/// program is there.
fn start(path: &Path, setting: Option<&str>, on_path: bool, mail: bool) -> (bool, Vec<String>) {
    let bin = path.parent().unwrap().join("start-bin");
    file(&bin.join("makiba"), "#!/bin/sh\n", 0o755);
    let dir = if on_path {
        bin
    } else {
        bin.join("nothing-here")
    };
    let events = EventLog::open(path).unwrap();
    makiba::at_start(&events, setting.map(OsStr::new), dir.as_os_str(), mail).unwrap()
}

fn connected(path: &Path, setting: Option<&str>, on_path: bool) -> bool {
    start(path, setting, on_path, false).0
}

// ---- what the person sees

/// A morning from 08:00 to 10:10 with every loop: the person talks and asks for a reminder at 10:00.
fn morning(name: &str, makiba: bool, mail: bool) -> (Arc<StandIn>, Asked, usize, PathBuf) {
    let root = fresh(name);
    let path = root.join("kureha.db");
    let folder = mail.then(|| mail_folder(&root));
    let (discord, source) = (StandIn::new(Channel::Opens), screen(Some(with_entry())));
    let asked = block_on(async {
        let (bot, asked) = bot(&path, EIGHT, &discord, makiba, folder);
        for which in ALL {
            spawn(&bot, which, &source, &path);
        }
        for text in ["こんにちは", "10:00に、振り込みのこと言って"] {
            let said = Incoming::Message {
                channel: DM,
                guild: None,
                author: PERSON,
                text: text.into(),
            };
            bot.handle(said).await.unwrap();
        }
        pass(130).await;
        asked
    });
    // Whatever is connected, the talk and the reminder work.
    let sent = discord.sent();
    for words in [ANSWER, "覚えました", "のお知らせです。"] {
        assert_eq!(discord.holding(words).len(), 1, "{words}: {sent:?}");
    }
    let reads = source.1.load(Ordering::SeqCst);
    (discord, asked, reads, path)
}

#[test]
fn with_nothing_connected_there_is_the_talk_and_the_reminder_alone() {
    let (discord, asked, reads, path) = morning("none", false, false);
    assert_eq!(discord.sent().len(), 3, "{:?}", discord.sent());
    assert_eq!(reads, 0);
    let prompts = asked.0.lock().unwrap().clone();
    assert_eq!(prompts.len(), 1, "the talk alone: {prompts:?}");
    // The list time is dealt with, not left open as after a failed read.
    let slot = "SELECT count(*) FROM list_slot WHERE slot = '2026-12-26 09:00'";
    assert_eq!(count(&path, slot), 1);
}

#[test]
fn makiba_alone_gives_its_entry_at_once_and_in_the_list_and_nothing_of_mail() {
    let (discord, _, reads, _) = morning("makiba", true, false);
    let entry = discord.holding(ENTRY);
    assert_eq!(entry.len(), 2, "{:?}", discord.sent());
    assert_eq!(discord.sent().len(), 5, "{:?}", discord.sent());
    assert!(discord.holding("メール").is_empty(), "{entry:?}");
    assert!(reads > 0);
}

#[test]
fn mail_alone_gives_the_list_of_mail_and_nothing_of_makiba() {
    let (discord, asked, reads, _) = morning("mail", false, true);
    assert_eq!(
        discord.holding(SUBJECT).len(),
        1,
        "the list: {:?}",
        discord.sent()
    );
    assert_eq!(discord.sent().len(), 4, "{:?}", discord.sent());
    for words in [ENTRY, "makiba", "判断待ち"] {
        assert!(discord.holding(words).is_empty(), "{words}");
    }
    assert_eq!(reads, 0);
    let prompts = asked.0.lock().unwrap().clone();
    assert!(!prompts.iter().any(|p| p.contains(ENTRY)), "{prompts:?}");
}

#[test]
fn both_stand_in_one_list() {
    let (discord, _, _, _) = morning("both", true, true);
    let list = discord.holding(SUBJECT);
    assert_eq!(list.len(), 1, "{:?}", discord.sent());
    assert!(list[0].contains(ENTRY), "{list:?}");
    assert_eq!(discord.holding(ENTRY).len(), 2, "{:?}", discord.sent());
}

/// Forty minutes, with the limit for "cannot be read" at ten; the DMs and the reads of makiba.
fn outage(name: &str, makiba: bool, mail: Option<&str>) -> (Vec<String>, usize) {
    let root = fresh(name);
    let path = root.join("kureha.db");
    let (discord, source) = (StandIn::new(Channel::Opens), screen(None));
    block_on(async {
        let (bot, _) = bot(&path, EIGHT, &discord, makiba, mail.map(|m| root.join(m)));
        for which in ALL {
            spawn(&bot, which, &source, &path);
        }
        pass(40).await;
    });
    let unreadable = events_of(&path, kind::SOURCE_UNREADABLE);
    assert_eq!(unreadable, usize::from(makiba));
    (discord.sent(), source.1.load(Ordering::SeqCst))
}

#[test]
fn not_connected_is_no_fault_and_connected_and_unreadable_is_told_once() {
    let (sent, reads) = outage("off-quiet", false, None);
    assert!(sent.is_empty() && reads == 0, "{reads}: {sent:?}");

    let (sent, _) = outage("makiba-down", true, None);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0].contains("makiba") && sent[0].contains("読めて"),
        "{sent:?}"
    );

    let (sent, reads) = outage("mail-down", false, Some("no-such-folder"));
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("メールフォルダ"), "{sent:?}");
    // Not the bare word: the folder the DM names can stand under a path that holds it.
    assert!(!sent[0].contains("makiba を") && reads == 0, "{sent:?}");
}

// ---- how the start decides

#[test]
fn the_start_decides_from_the_setting_the_record_and_the_path() {
    let path = fresh("decides").join("kureha.db");
    // A record with no sign of a read.
    for setting in [None, Some("")] {
        assert!(!connected(&path, setting, false));
        assert!(connected(&path, setting, true));
    }
    // Only `off` turns makiba off, also with the program there (tests/makiba_off_and_on.rs).
    for setting in ["on", "no"] {
        assert!(connected(&path, Some(setting), false), "{setting}");
    }
    assert!(!connected(&path, Some("off"), true));
    let line = "KUREHA_MAKIBA に書けるのは on か off だけです。\
                いまの値は使えないため、つなぐものとして扱います";
    for (setting, warned) in [("on", false), ("off", false), ("no", true)] {
        let said = start(&path, Some(setting), false, false).1;
        assert_eq!(said.iter().any(|l| l == line), warned, "{said:?}");
    }
    for (setting, mail, names) in [
        (Some("on"), true, "makiba、メール"),
        (Some("on"), false, "makiba"),
        (None, true, "メール"),
        (None, false, "なし"),
    ] {
        let said = start(&path, setting, false, mail).1;
        assert_eq!(said, [format!("つないでいるもの：{names}")]);
    }
}

#[test]
fn each_sign_of_an_earlier_read_alone_keeps_makiba_connected() {
    let event = |kind: &'static str, reference: &'static str| {
        move |conn: &mut rusqlite::Connection| {
            store::append(conn, Timestamp::now(), kind, reference, "").unwrap()
        }
    };
    type Sign = Box<dyn Fn(&mut rusqlite::Connection)>;
    let signs: [(&str, Sign, bool); 6] = [
        (
            "mark",
            Box::new(|conn| makiba::mark_read(conn).unwrap()),
            true,
        ),
        (
            "observation",
            Box::new(|conn| {
                // The row alone, without the event `store::import` writes beside it.
                let row = "INSERT INTO observation (source_id, version, part, observed_at)
                           VALUES (7, 'v7', 'answers', '2026-12-25T00:00:00Z')";
                conn.execute(row, []).unwrap();
            }),
            true,
        ),
        (
            "recorded",
            Box::new(event(kind::OBSERVATION_RECORDED, "a#1")),
            true,
        ),
        (
            "readable",
            Box::new(event(kind::SOURCE_READABLE, "makiba")),
            true,
        ),
        // A partner's notice names an entry and leaves no observation of its own.
        (
            "partner",
            Box::new(event(
                kind::NOTICE_QUEUED,
                "partner-notice@notice 2026-12-25 09:00#3",
            )),
            true,
        ),
        // Any other notice, such as one of mail, says nothing of makiba.
        (
            "other",
            Box::new(event(kind::NOTICE_QUEUED, "draft-refused@1")),
            false,
        ),
    ];
    for (name, sign, keeps) in signs {
        let path = fresh(&format!("sign-{name}")).join("kureha.db");
        sign(&mut store::open(&path).unwrap());
        assert_eq!(connected(&path, None, false), keeps, "{name}");
    }
}

#[test]
fn a_first_good_read_is_kept_when_no_dm_can_be_opened() {
    for which in [Loop::Announce, Loop::Morning, Loop::Notice] {
        for (name, text) in [("empty", empty()), ("entry", with_entry())] {
            let path = fresh(&format!("first-{which:?}-{name}")).join("kureha.db");
            let (discord, source) = (StandIn::new(Channel::Fails), screen(Some(text)));
            block_on(async {
                let (bot, _) = bot(&path, "2026-12-26T09:01", &discord, true, None);
                spawn(&bot, which, &source, &path);
                pass(3).await;
            });
            assert!(source.1.load(Ordering::SeqCst) > 0, "{which:?} {name}");
            assert_eq!(count(&path, "SELECT count(*) FROM observation"), 0);
            // One row, with no time: it never counts as a source gone stale.
            let mark = "SELECT count(*) FROM connector_read WHERE last_read_at IS NULL";
            assert_eq!(count(&path, mark), 1, "{which:?} {name}");
            assert!(connected(&path, None, false), "{which:?} {name}");
        }
    }
}

#[test]
fn a_first_good_read_is_kept_when_the_run_ends_while_the_dm_is_opened() {
    let path = fresh("cut-off").join("kureha.db");
    let (discord, source) = (StandIn::new(Channel::Hangs), screen(Some(with_entry())));
    block_on(async {
        let (bot, _) = bot(&path, EIGHT, &discord, true, None);
        let announcer = spawn(&bot, Loop::Announce, &source, &path);
        until("the DM is being opened", || {
            discord.opened.load(Ordering::SeqCst) > 0
        })
        .await;
        announcer.abort();
        assert!(announcer.await.unwrap_err().is_cancelled());
    });
    assert_eq!(count(&path, "SELECT count(*) FROM observation"), 0);
    assert!(connected(&path, None, false));
}

/// How long the source was unreadable in the week that ends a day from now.
fn unreadable_s(path: &Path) -> i64 {
    let conn = store::open(path).unwrap();
    let until = Timestamp::now()
        .checked_add(SignedDuration::from_hours(24))
        .unwrap();
    week::compute(&store::events(&conn, None).unwrap(), until).unreadable_s
}

/// A record whose makiba only ever gave empty lists shows no read. One that was then lost is not
/// connected any more, unless the setting says so (README, "makiba (optional)").
#[test]
fn a_start_without_makiba_ends_an_open_outage_once_and_the_setting_keeps_it() {
    let hour_ago = Timestamp::now()
        .checked_sub(SignedDuration::from_hours(1))
        .unwrap();
    let record = |name: &str| {
        let path = fresh(name).join("kureha.db");
        let conn = store::open(&path).unwrap();
        store::append(&conn, hour_ago, kind::SOURCE_UNREADABLE, "makiba", "").unwrap();
        path
    };
    let kept = record("outage-kept");
    assert!(connected(&kept, Some("on"), false));
    assert_eq!(events_of(&kept, kind::SOURCE_OFF), 0);
    assert!(unreadable_s(&kept) > 24 * 3600);

    let ended = record("outage-ended");
    for _ in 0..2 {
        assert!(!connected(&ended, None, false));
        assert_eq!(events_of(&ended, kind::SOURCE_OFF), 1);
    }
    let s = unreadable_s(&ended);
    assert!((3600..3700).contains(&s), "{s}");

    // Connected later and failing, it is a new spell; one that never failed leaves no mark.
    EventLog::open(&ended).unwrap().source_read(false);
    assert_eq!(events_of(&ended, kind::SOURCE_UNREADABLE), 2);
    let fresh = fresh("outage-none").join("kureha.db");
    assert!(!connected(&fresh, None, false));
    assert_eq!(events_of(&fresh, kind::SOURCE_OFF), 0);
}

/// The built `kureha` with these variables and nothing else.
fn kureha(args: &[&str], home: &Path, vars: &[(&str, &str)]) -> String {
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env("KUREHA_DB", home.join("kureha.db"))
        .envs(vars.iter().copied())
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A folder of its own with a `makiba` that prints `text`, as a `PATH`.
fn makiba_on_path(home: &Path, name: &str, text: &str) -> String {
    let dir = home.join(name);
    let script = format!("#!/bin/sh\ncat <<'END'\n{text}\nEND\n");
    file(&dir.join("makiba"), &script, 0o755);
    format!("{}:/usr/bin:/bin", dir.display())
}

#[test]
fn a_read_by_hand_counts_and_what_it_recorded_is_not_told_while_not_connected() {
    let home = fresh("by-hand");
    let path = home.join("kureha.db");
    for (name, args, text) in [
        ("empty", [].as_slice(), empty()),
        ("order", ["order"].as_slice(), empty()),
        ("entry", [].as_slice(), with_entry()),
    ] {
        let _ = std::fs::remove_file(&path);
        assert!(!connected(&path, None, false));
        let bin = makiba_on_path(&home, name, &text);
        kureha(args, &home, &[("PATH", &bin)]);
        assert!(connected(&path, None, false), "{name}");
    }
    assert_eq!(count(&path, "SELECT count(*) FROM observation"), 1);

    let (discord, source) = (StandIn::new(Channel::Opens), screen(Some(with_entry())));
    block_on(async {
        let (bot, _) = bot(&path, EIGHT, &discord, false, None);
        for which in ALL {
            spawn(&bot, which, &source, &path);
        }
        pass(70).await;
    });
    assert!(discord.sent().is_empty(), "{:?}", discord.sent());
}

// ---- kureha doctor

/// The line of the check `what`.
fn line(out: &str, what: &str) -> String {
    out.lines()
        .find(|l| l.split_whitespace().nth(1) == Some(&format!("{what}:")))
        .unwrap_or_else(|| panic!("no {what} line: {out}"))
        .to_string()
}

const NOTHING: &str = "/usr/bin:/bin";

#[test]
fn doctor_says_which_systems_are_connected_and_fails_for_none_that_is_not() {
    let home = fresh("doctor");
    let folder = mail_folder(&home).display().to_string();
    let good = makiba_on_path(&home, "good", &empty());
    let mail = [
        ("KUREHA_MAIL_DIR", folder.as_str()),
        ("KUREHA_MAIL_SELF", "me@example.com"),
    ];
    for (makiba, with_mail) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut vars = vec![("PATH", if makiba { good.as_str() } else { NOTHING })];
        vars.extend(mail.iter().filter(|_| with_mail));
        let out = kureha(&["doctor"], &home, &vars);
        let (m, l) = (line(&out, "makiba"), line(&out, "mail"));
        assert!(m.starts_with("ok   ") && l.starts_with("ok   "), "{out}");
        assert_eq!(m.contains(NOT_CONNECTED), !makiba, "{m}");
        assert_eq!(l.contains(NOT_CONNECTED), !with_mail, "{l}");
        let why = "つないでいます（PATH に makiba があります）";
        assert_eq!(m.contains(why), makiba, "{m}");
        assert_eq!(l.contains("つないでいます。"), with_mail, "{l}");
    }
}

#[test]
fn doctor_fails_for_a_connected_makiba_that_cannot_be_read() {
    let home = fresh("doctor-makiba");
    let doctor = |path: &str, setting: &str| {
        let vars = [("PATH", path), ("KUREHA_MAKIBA", setting)];
        line(&kureha(&["doctor"], &home, &vars), "makiba")
    };
    let gone = doctor(NOTHING, "on");
    assert!(gone.starts_with("FAIL "), "{gone}");
    for words in [
        "つないでいますが、読めません（KUREHA_MAKIBA=on）",
        "makiba を入れて PATH に置いてください",
    ] {
        assert!(gone.contains(words), "{gone}");
    }
    let other = r#"{"interface": 2, "model": {}}"#;
    let old = doctor(&makiba_on_path(&home, "old", other), "");
    assert!(old.starts_with("FAIL "), "{old}");
    assert!(
        old.contains("interface 3 の画面を出す makiba を使ってください"),
        "{old}"
    );
    let good = makiba_on_path(&home, "good", &empty());
    let wrong = doctor(&good, "no");
    assert!(wrong.starts_with("WARN "), "{wrong}");
    assert!(
        wrong.contains("KUREHA_MAKIBA に書けるのは on か off だけです"),
        "{wrong}"
    );
    let off = doctor(&good, "off");
    assert!(
        off.starts_with("ok   ") && off.contains(NOT_CONNECTED),
        "{off}"
    );
    // Read once, and then gone from the PATH.
    kureha(&[], &home, &[("PATH", &good)]);
    let lost = doctor(NOTHING, "");
    assert!(lost.starts_with("FAIL "), "{lost}");
    assert!(lost.contains("（前に読めた記録があります）"), "{lost}");
}

/// The lines of a shell that has none of it, beside a service that has both.
#[test]
fn doctor_says_where_only_the_shell_is_not_connected() {
    let home = fresh("doctor-shell");
    let folder = mail_folder(&home).display().to_string();
    let env = home.join(".config/kureha/env");
    let own = format!("KUREHA_MAIL_DIR={folder}\nKUREHA_MAIL_SELF=me@example.com\n");
    file(&env, &format!("KUREHA_MAKIBA=on\n{own}"), 0o600);
    let out = kureha(&["doctor"], &home, &[("PATH", NOTHING)]);
    for what in ["makiba", "mail"] {
        let l = line(&out, what);
        assert!(l.starts_with("WARN "), "{out}");
        assert!(l.contains("このシェルでの話で") && l.contains(NOT_CONNECTED));
    }
    // The service has mail alone: makiba is `ok`, for it is connected nowhere.
    file(&env, &own, 0o600);
    let out = kureha(&["doctor"], &home, &[("PATH", NOTHING)]);
    assert!(line(&out, "makiba").starts_with("ok   "), "{out}");
    assert!(line(&out, "mail").starts_with("WARN "), "{out}");
    // Of a settings file that does not read, nothing is said to be connected.
    file(&env, "KUREHA_MAKIBA='on\n", 0o600);
    let service = line(&kureha(&["doctor"], &home, &[("PATH", NOTHING)]), "service");
    assert!(!service.contains("つないで"), "{service}");
}

#[test]
fn the_service_line_ends_with_what_the_service_is_connected_to() {
    let home = fresh("doctor-service");
    let folder = mail_folder(&home).display().to_string();
    file(&home.join(".config/kureha/discord-token"), "t\n", 0o600);
    file(&home.join("model/wrapper"), "#!/bin/sh\n", 0o755);
    makiba_on_path(&home, "good", &empty());
    let service = |makiba_there: bool, more: &str| {
        let mut path = home.join("model").display().to_string();
        if makiba_there {
            path = format!("{path}:{}", home.join("good").display());
        }
        let text = format!(
            "KUREHA_PERSON_ID=1\nPATH={path}\nKUREHA_MODEL=[\"wrapper\"]\n\
             KUREHA_MODEL_NO_TOOLS=wrapper\nKUREHA_MONEY_CURRENCY=USD\n\
             KUREHA_MONEY_CAP_DAY=1.00\nKUREHA_MONEY_CAP_MONTH=20.00\nKUREHA_MODEL_NAME=m1\n\
             KUREHA_MODEL_PRICES='{{\"m1\":{{\"currency\":\"USD\",\"per_call\":\"0.02\"}}}}'\n{more}"
        );
        let env = home.join("env");
        std::fs::write(&env, text).unwrap();
        doctor::service(Some(home.clone().into()), &env).line()
    };
    let mail = format!("KUREHA_MAIL_DIR={folder}\nKUREHA_MAIL_SELF=me@example.com\n");
    for (there, more, ending) in [
        (true, mail.as_str(), "。つないでいるもの：makiba、メール"),
        (
            true,
            "",
            "。つないでいるもの：makiba。つないでいないもの：メール（KUREHA_MAIL_DIR）",
        ),
        (
            false,
            mail.as_str(),
            "。つないでいるもの：メール。つないでいないもの：makiba（KUREHA_MAKIBA）",
        ),
        (
            false,
            "",
            "。つないでいるもの：なし。つないでいないもの：makiba（KUREHA_MAKIBA）、メール（KUREHA_MAIL_DIR）",
        ),
    ] {
        let got = service(there, more);
        assert!(got.starts_with("ok   service:"), "{got}");
        assert!(got.ends_with(ending), "{got}");
    }
    // The one thing it lacks is the program of a connected makiba.
    let lacks = service(false, "KUREHA_MAKIBA=on\n");
    assert!(lacks.starts_with("FAIL service:"), "{lacks}");
    let only = "サービスに足りないもの：サービスの PATH にある makiba。つないでいるもの：makiba。";
    assert!(lacks.contains(only), "{lacks}");
    let wrong = service(true, "KUREHA_MAKIBA=no\n");
    assert!(wrong.starts_with("WARN service:"), "{wrong}");
    assert!(
        wrong.contains("KUREHA_MAKIBA に書けるのは on か off だけです"),
        "{wrong}"
    );
    let off = service(true, "KUREHA_MAKIBA=off\n");
    assert!(off.starts_with("ok   service:"), "{off}");
    assert!(
        off.contains("つないでいないもの：makiba（KUREHA_MAKIBA）"),
        "{off}"
    );
}

// ---- the page

/// The page and the DM with its link; it listens on a loopback port.
#[tokio::test(flavor = "multi_thread")]
async fn the_page_and_its_link_show_what_was_told_alone_without_makiba() {
    for makiba in [false, true] {
        let path = fresh(&format!("page-{makiba}")).join("kureha.db");
        let discord = StandIn::new(Channel::Opens);
        let (bot, _) = bot(&path, EIGHT, &discord, makiba, None);
        // The bind that the page needs, so that a refusal shows the system's own error.
        drop(page::bind().await.unwrap());
        let task = tokio::spawn(page::run(bot.clone(), path.clone()));
        until("the link is sent", || {
            !discord.holding("http://").is_empty()
        })
        .await;
        let dm = discord.holding("http://").remove(0);
        assert_eq!(
            dm.contains("**見られるもの：**今日お伝えしたこと"),
            !makiba,
            "{dm}"
        );
        assert_eq!(dm.contains("判断待ち"), makiba, "{dm}");

        let link = &dm[dm.find("http://").unwrap() + "http://".len()..];
        let (host, rest) = link.split_once('/').unwrap();
        let token: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || "?=".contains(*c))
            .collect();
        let (host, target) = (host.to_string(), format!("/{token}"));
        let body = tokio::task::spawn_blocking(move || {
            let mut stream = std::net::TcpStream::connect(&host).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(20)))
                .unwrap();
            write!(stream, "GET {target} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
            let mut body = String::new();
            stream.read_to_string(&mut body).unwrap();
            body
        })
        .await
        .unwrap();
        assert!(body.starts_with("HTTP/1.1 200"), "{body}");
        assert!(body.contains("<h2>今日お伝えしたこと</h2>"), "{body}");
        for heading in ["<h2>判断待ち</h2>", "<h2>後回し</h2>"] {
            assert_eq!(body.contains(heading), makiba, "{heading}: {body}");
        }
        task.abort();
    }
}
