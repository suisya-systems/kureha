//! kureha#378: a request from the DM reaches makiba, once the person has turned it on.
//!
//! makiba is a `/bin/sh` script made here, never a real one; the one thing taken from the real one is
//! its help text, in `tests/fixtures/makiba_request_help.txt`. No network; every text is made up. A
//! time cap only catches a hang.

use jiff::Timestamp;
use jiff::tz::{self, TimeZone};
use kureha::bot::request::{LONGEST, NotStarted, Outcome, Receiver, Waiting, Words};
use kureha::bot::to_makiba::{
    self, DEADLINE, Off, SETTING, Setting, ToMakiba, at_start, setting, waits_for_the_person,
    waits_within,
};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use kureha::{doctor, screen};
use rusqlite::Connection;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Barrier;
use tokio::task::JoinHandle;

const DM: u64 = 1001;
const KEY: &str = "00112233445566778899aabbccddeeff";
const TEXT: &str = "朝の一覧を短くして \"$(touch made)\"\n2行目 ";
const HELP: &str = include_str!("fixtures/makiba_request_help.txt");
const OFF_WORDS: &str = "DM からの頼みごとは、いま切れています。この文は、どこにも渡していません。理由は、kureha の起動時のログにあります。";

// ---- the stand-ins

fn fresh(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("request-makiba-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn file(path: &Path, text: &str, mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A `makiba` in `dir`, in whose script `$D` is that folder.
fn program(dir: &Path, script: &str) -> Vec<OsString> {
    let path = dir.join("makiba");
    let text = format!("#!/bin/sh\nD='{}'\n{script}\n", dir.display());
    file(&path, &text, 0o755);
    vec![path.into()]
}

/// The output of the captured help.
fn help() -> &'static str {
    HELP.split_once('\n').unwrap().1
}

/// A script that prints `text` for `request --help` and answers a request as makiba does.
fn answers(text: &str) -> String {
    format!(
        "if [ \"$*\" = 'request --help' ]; then cat <<'END'\n{text}\nEND\nexit 0; fi\n\
         if [ \"$1\" != request ]; then echo '{{\"interface\": 3, \"model\": {{}}}}'; exit 0; fi\n\
         cat > \"$D/stdin\"; echo \"{{\\\"at\\\":\\\"x\\\",\\\"key\\\":\\\"$3\\\",\\\"new\\\":true}}\""
    )
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);
impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

fn makiba(program: Vec<OsString>, deadline: Duration, log: &Arc<Lines>) -> ToMakiba {
    ToMakiba::with(program, "/k/person.key".into(), 10, deadline, log.clone())
}

/// What becomes of a request to a makiba that runs `script`, and what the log says.
fn end_of(name: &str, script: &str, text: &str, deadline: Duration) -> (Outcome, Vec<String>) {
    let log = Arc::new(Lines::default());
    let makiba = makiba(program(&fresh(name), script), deadline, &log);
    let Ok(waiting) = makiba.start(KEY, text, &mut || true) else {
        panic!("{name}: not started");
    };
    let end = waiting.finish();
    (end, log.0.lock().unwrap().clone())
}

const LONG: Duration = Duration::from_secs(30);

// ---- the setting

#[test]
fn only_a_whole_number_from_one_turns_requests_on() {
    assert_eq!(setting(None), Setting::Unset);
    assert_eq!(setting(Some(OsStr::new(""))), Setting::Unset);
    for (value, most) in [("1", 1), ("10", 10), ("007", 7), ("4294967295", u32::MAX)] {
        assert_eq!(setting(Some(OsStr::new(value))), Setting::On(most));
    }
    for value in ["0", "on", "-1", "+1", "1.5", " 1", "1 ", "１", "4294967296"] {
        assert_eq!(
            setting(Some(OsStr::new(value))),
            Setting::Wrong,
            "{value:?}"
        );
    }
    assert_eq!(setting(Some(OsStr::from_bytes(b"\xff"))), Setting::Wrong);
}

#[test]
fn the_start_says_whether_requests_are_on_and_why_not() {
    let dir = fresh("start");
    let good = program(&dir.join("good"), &answers(help()));
    let old = help().replace("Since makiba#2908", "Until makiba#2908 is in,");
    let old = program(&dir.join("old"), &answers(&old));
    let start = |value: Option<&str>, connected, key: bool, program: &[OsString]| {
        let key = key.then(|| PathBuf::from("/k/person.key"));
        let log = Arc::new(Lines::default());
        at_start(value.map(OsStr::new), connected, key, program, log)
            .map(|(on, line)| (on.map(|r| r.a_day()), line))
    };
    assert!(start(None, true, true, &good).is_none());
    assert!(start(Some(""), true, true, &good).is_none());
    let off = |why, words: &str| {
        let line = format!("KUREHA_MAKIBA_REQUESTS {words}: requests to makiba are off");
        Some((Err(why), line))
    };
    let on = "requests to makiba are on, at most 10 a day".to_string();
    assert_eq!(
        start(Some("10"), true, true, &good),
        Some((Ok(Some(10)), on))
    );
    // The value is not repeated.
    assert_eq!(
        start(Some("ten"), true, true, &good),
        off(Off::Wrong, "is no whole number from 1")
    );
    assert_eq!(
        start(Some("10"), false, true, &good),
        off(Off::NotConnected, "is set but makiba is not connected")
    );
    assert_eq!(
        start(Some("10"), true, false, &good),
        off(
            Off::NoKey,
            "is set but makiba's person key was not protected at this start"
        )
    );
    assert_eq!(
        start(Some("10"), true, true, &old),
        off(
            Off::Old,
            "is set but this makiba does not say that it holds makiba#2908"
        )
    );
}

#[test]
fn a_makiba_that_does_not_say_that_the_start_waits_for_the_person_is_not_used() {
    let dir = fresh("help");
    // What the table of the exit codes rests on stands in the real help.
    for words in [
        "Since makiba#2908 the secretary's own start of such an Issue waits for the person's yes",
        "Exit 0, with a line {\"at\", \"key\", \"new\"}: the request is held under this key",
        "After 2, 4 and 5 this call wrote no request. Any other end (6 when makibad does not answer \
         in 30 seconds) says nothing",
        "1 to 16384 bytes",
        "Usage: makiba request --key <KEY> --from <FROM> --words-by <WORDS_BY>",
    ] {
        assert!(help().contains(words), "{words}");
    }
    let good = answers(help());
    assert!(waits_for_the_person(
        &program(&dir.join("good"), &good),
        None
    ));
    let fails = good.replace("exit 0; fi\nif [ \"$1\"", "exit 2; fi\nif [ \"$1\"");
    assert_ne!(fails, good);
    for (name, script) in [("fails", fails.as_str()), ("silent", "exit 0")] {
        let program = program(&dir.join(name), script);
        assert!(!waits_for_the_person(&program, None), "{name}");
    }
    assert!(!waits_for_the_person(&[dir.join("none").into()], None));
    let hangs = program(&dir.join("hangs"), "sleep 600");
    assert!(!waits_within(&hangs, None, Duration::from_millis(300)));
}

// ---- the command

#[test]
fn makiba_gets_the_text_on_its_stdin_and_the_key_by_name() {
    let dir = fresh("arguments");
    let script = "for a in \"$@\"; do echo \"$a\"; done > \"$D/args\"\n\
                  echo \"$MAKIBA_PERSON_KEY ${MAKIBA_ACTOR-none}\" > \"$D/env\"\n\
                  cat > \"$D/stdin\"\necho \"{\\\"key\\\":\\\"$3\\\",\\\"new\\\":true}\"";
    let log = Arc::new(Lines::default());
    // `env` puts an actor there, as a shell of makiba's would.
    let mut with_actor: Vec<OsString> = vec!["/usr/bin/env".into(), "MAKIBA_ACTOR=worker".into()];
    let plain = program(&dir, script);
    let start = |program: Vec<OsString>| {
        let makiba = makiba(program, LONG, &log);
        let Ok(waiting) = makiba.start(KEY, TEXT, &mut || true) else {
            panic!("not started");
        };
        assert_eq!(waiting.finish(), Outcome::Held);
        let read = |name: &str| std::fs::read(dir.join(name)).unwrap();
        (read("args"), read("env"), read("stdin"))
    };
    let (args, env, stdin) = start(plain.clone());
    let wanted = format!("request\n--key\n{KEY}\n--from\nkureha\n--words-by\nperson\n");
    assert_eq!(String::from_utf8(args).unwrap(), wanted);
    assert_eq!(env, b"/k/person.key none\n");
    assert_eq!(stdin, TEXT.as_bytes());
    // The stand-in does see one that is there.
    with_actor.extend(plain);
    assert_eq!(start(with_actor).1, b"/k/person.key worker\n");
    assert!(log.0.lock().unwrap().is_empty(), "a held one was logged");
}

#[test]
fn only_the_promised_line_is_held_and_only_2_4_and_5_are_refused() {
    let line = |key: &str, new: &str| {
        format!("cat > /dev/null; echo '{{\"key\":\"{key}\",\"new\":{new}}}'")
    };
    let with = |code: i32| format!("cat > /dev/null; echo '{TEXT}' >&2; exit {code}");
    let cases = [
        ("new", line(KEY, "true"), Outcome::Held),
        ("again", line(KEY, "false"), Outcome::Held),
        ("other-key", line("ff", "true"), Outcome::Unknown),
        ("not-new", line(KEY, "\"yes\""), Outcome::Unknown),
        ("nothing", "cat > /dev/null".to_string(), Outcome::Unknown),
        (
            "words",
            "cat > /dev/null; echo ok".to_string(),
            Outcome::Unknown,
        ),
        (
            "two-lines",
            format!("{0}\n{0}", line(KEY, "true")),
            Outcome::Unknown,
        ),
        (
            "line-and-6",
            format!("{}; exit 6", line(KEY, "true")),
            Outcome::Unknown,
        ),
        ("c1", with(1), Outcome::Unknown),
        ("c2", with(2), Outcome::Refused),
        ("c3", with(3), Outcome::Unknown),
        ("c4", with(4), Outcome::Refused),
        ("c5", with(5), Outcome::Refused),
        ("c6", with(6), Outcome::Unknown),
        (
            "signal",
            "cat > /dev/null; kill -9 $$".to_string(),
            Outcome::Unknown,
        ),
        (
            "too-much",
            "cat > /dev/null; exec yes".to_string(),
            Outcome::Unknown,
        ),
    ];
    for (name, script, wanted) in cases {
        let (end, log) = end_of(&format!("end-{name}"), &script, TEXT, LONG);
        assert_eq!(end, wanted, "{name}");
        // What makiba printed could quote the text.
        assert_eq!(log.len(), usize::from(end != Outcome::Held), "{log:?}");
        assert!(!log.concat().contains("朝の"), "{log:?}");
    }
    // The line is there, but not the whole text was taken.
    let unread = format!(
        "exec <&-\n{}",
        line(KEY, "true").replace("cat > /dev/null; ", "")
    );
    let (end, _) = end_of("end-unread", &unread, &"a".repeat(1 << 20), LONG);
    assert_eq!(end, Outcome::Unknown);
}

/// Whether the process is gone from the system's table; one that nobody reaped is still there.
fn gone(pid: i32) -> bool {
    // SAFETY: signal 0 sends nothing.
    let there = unsafe { libc::kill(pid, 0) } == 0;
    !there && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[test]
fn a_makiba_that_never_ends_is_ended_and_reaped_with_what_it_started() {
    let began = Instant::now();
    let script = "sleep 600 &\necho \"$! $$\" > \"$D/half\"; mv \"$D/half\" \"$D/pids\"\nwait";
    let dir = fresh("hangs");
    let log = Arc::new(Lines::default());
    let makiba = makiba(program(&dir, script), Duration::from_secs(2), &log);
    let Ok(waiting) = makiba.start(KEY, TEXT, &mut || true) else {
        panic!("not started");
    };
    assert_eq!(waiting.finish(), Outcome::Unknown);
    let pids = std::fs::read_to_string(dir.join("pids")).unwrap();
    let pids: Vec<i32> = pids
        .split_whitespace()
        .map(|p| p.parse().unwrap())
        .collect();
    assert_eq!(pids.len(), 2);
    while !pids.iter().all(|pid| gone(*pid)) {
        assert!(began.elapsed() < LONGEST, "still there: {pids:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
    // makiba itself gives up after 30 seconds; the shipped deadline leaves it that, and leaves time
    // to end it.
    assert!(DEADLINE > Duration::from_secs(30));
    assert!(DEADLINE + Duration::from_secs(10) <= LONGEST);
}

#[test]
fn a_stop_and_a_makiba_that_is_not_there_start_nothing() {
    let dir = fresh("held-back");
    let log = Arc::new(Lines::default());
    let there = makiba(program(&dir, "touch \"$D/ran\""), LONG, &log);
    let stopped = there.start(KEY, TEXT, &mut || false);
    assert!(matches!(stopped, Err(NotStarted::Stopped)));
    let none = makiba(vec![dir.join("none").into()], LONG, &log);
    let failed = none.start(KEY, TEXT, &mut || true);
    assert!(matches!(failed, Err(NotStarted::Failed(_))));
    assert!(!dir.join("ran").exists());
}

// ---- the word while requests are off

#[derive(Default)]
struct StandIn(Mutex<Vec<String>>);

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.0.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        self.0.lock().unwrap().push(msg.plain.text);
        Ok(())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        self.0.lock().unwrap().push(msg.plain.text);
        Ok(None)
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

#[derive(Clone, Default)]
struct Asked(Arc<AtomicUsize>);
impl Model for Asked {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok("an answer".to_string())
    }
}

#[tokio::test]
async fn the_word_is_answered_and_kept_from_the_model_while_requests_cannot_work() {
    for off in [true, false] {
        let path = fresh(if off { "word-off" } else { "word-unset" }).join("kureha.db");
        store::open(&path).unwrap();
        let (discord, asked) = (Arc::new(StandIn::default()), Asked::default());
        let config = Config {
            person: 1,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        };
        let events = Arc::new(EventLog::open(&path).unwrap());
        let log = Arc::new(Lines::default());
        let bot = Bot::with_events(config, discord.clone(), asked.clone(), log, events);
        if off {
            bot.set_requests_off(to_makiba::WORD);
        }
        let message = Incoming::Message {
            channel: DM,
            guild: None,
            author: 1,
            text: "Makiba： 短くして".to_string(),
        };
        bot.handle(message).await.unwrap();
        let said = discord.0.lock().unwrap().clone();
        let kept: i64 = Connection::open(&path)
            .unwrap()
            .query_row("SELECT count(*) FROM utterance", [], |r| r.get(0))
            .unwrap();
        // Unset, it is ordinary talk: asked and recorded.
        assert_eq!(said == [OFF_WORDS], off, "{said:?}");
        assert_eq!(asked.0.load(Ordering::SeqCst), usize::from(!off));
        assert_eq!(kept == 0, off, "{kept}");
    }
}

/// Asked for its words the first time, it lets a stop and a resume pass.
struct StopsMeanwhile(Mutex<Option<Arc<Children>>>);

impl Receiver for StopsMeanwhile {
    fn words(&self) -> Words {
        if let Some(children) = self.0.lock().unwrap().take() {
            children.set_open(false);
            children.set_open(true);
        }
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
        _: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted> {
        Err(NotStarted::Stopped)
    }
}

#[tokio::test]
async fn a_stop_and_a_resume_while_the_receiver_is_asked_for_its_words_end_the_message() {
    let path = fresh("words-stop").join("kureha.db");
    store::open(&path).unwrap();
    let discord = Arc::new(StandIn::default());
    let config = Config {
        person: 1,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let log = Arc::new(Lines::default());
    let bot = Bot::with_events(config, discord.clone(), Asked::default(), log, events);
    let children = Mutex::new(Some(bot.children().clone()));
    bot.set_receiver(Some(Arc::new(StopsMeanwhile(children))));
    let message = Incoming::Message {
        channel: DM,
        guild: None,
        author: 1,
        text: "desk：短くして".to_string(),
    };
    bot.handle(message).await.unwrap();
    let cards: i64 = Connection::open(&path)
        .unwrap()
        .query_row("SELECT count(*) FROM request", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        cards, 0,
        "a card was made for a message from before the stop"
    );
    let stopped =
        "⚪ 停止したので、やめました ・ 何も渡していません。頼むときは、もう一度書いてください。";
    assert_eq!(*discord.0.lock().unwrap(), [stopped]);
}

// ---- the cards, with makiba as the one who takes them

const ASK_SECRETARY: &str = "makiba の秘書に、届いているか聞いてください。";
const ASK_AT_CARD: &str = "カードにある渡し先で、届いているか確かめてください。";
const FULL: &str = "makiba へ渡す操作は1日3回までで、きょうの分を使い切りました。この頼みごとは渡していません。あした以降に、もう一度このボタンを押してください。";

/// A makiba that does what the text says, and writes down that it ran.
const DOES: &str = "echo \"$3\" >> \"$D/runs\"; t=$(cat)\ncase \"$t\" in\n\
    refuse) exit 4;;\nlose) exit 6;;\n\
    *) echo \"{\\\"at\\\":\\\"x\\\",\\\"key\\\":\\\"$3\\\",\\\"new\\\":true}\";;\nesac";

/// How often it ran.
fn runs(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("runs")).map_or(0, |runs| runs.lines().count())
}

#[derive(Default)]
struct Dms {
    /// Each card as it is now, laid out and as plain text; its id is its place from 1.
    cards: Mutex<Vec<(String, String)>>,
    /// Every other DM, laid out or plain.
    told: Mutex<Vec<String>>,
    replies: Mutex<Vec<String>>,
    /// Done once, as a press is acknowledged; with `both`, once both presses are.
    at_ack: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    both: Mutex<Option<Arc<Barrier>>>,
}

impl Discord for Dms {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.told.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        self.told.lock().unwrap().push(msg.plain.text);
        Ok(())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let mut cards = self.cards.lock().unwrap();
        cards.push((msg.components.to_string(), msg.plain.text));
        Ok(Some(cards.len() as u64))
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.cards.lock().unwrap()[id as usize - 1] = (msg.components.to_string(), msg.plain.text);
        Ok(())
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
        let both = self.both.lock().unwrap().clone();
        if let Some(both) = &both {
            both.wait().await;
        }
        let act = self.at_ack.lock().unwrap().take();
        if let Some(act) = act {
            act();
        }
        if let Some(both) = &both {
            both.wait().await;
        }
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
}

impl Dms {
    /// What was replied since the last look.
    fn replied(&self) -> Vec<String> {
        std::mem::take(&mut *self.replies.lock().unwrap())
    }
}

struct Wall(Mutex<Timestamp>);
impl Clock for Wall {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}
impl Wall {
    fn set(&self, at: &str) {
        *self.0.lock().unwrap() = at.parse().unwrap();
    }
}

/// 23:00 in the person's zone, nine hours ahead; the next local day begins at 15:00Z.
const EVENING: &str = "2026-12-27T14:00:00Z";

struct Rig {
    path: PathBuf,
    discord: Arc<Dms>,
    log: Arc<Lines>,
    clock: Arc<Wall>,
    /// The loop of the run that is on.
    looper: Mutex<Option<JoinHandle<()>>>,
}

impl Rig {
    fn new(name: &str) -> Rig {
        let path = fresh(name).join("kureha.db");
        store::open(&path).unwrap();
        Rig {
            path,
            discord: Arc::default(),
            log: Arc::default(),
            clock: Arc::new(Wall(Mutex::new(EVENING.parse().unwrap()))),
            looper: Mutex::default(),
        }
    }

    /// A run of kureha with this makiba and at most `most` a day, or with requests off.
    fn bot(&self, makiba: Option<&[OsString]>, most: u32) -> Bot<Dms, Asked> {
        let config = Config {
            person: 1,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        };
        let events = Arc::new(EventLog::open(&self.path).unwrap());
        let (discord, log) = (self.discord.clone(), self.log.clone());
        let bot = Bot::with_events(config, discord, Asked::default(), log, events);
        bot.set_clock(self.clock.clone());
        bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
        let key = "/k/person.key".into();
        let receiver = makiba.map(|program| {
            let makiba = ToMakiba::with(program.to_vec(), key, most, LONG, self.log.clone());
            Arc::new(makiba) as Arc<dyn Receiver>
        });
        bot.set_receiver(receiver);
        bot
    }

    /// The same, with the loop that every start of `kureha bot` runs. The run before it is over.
    async fn start(&self, makiba: Option<&[OsString]>, most: u32) -> Bot<Dms, Asked> {
        self.end_loop().await;
        let bot = self.bot(makiba, most);
        let looper = bot.clone();
        let running = tokio::spawn(async move { looper.request_loop().await });
        *self.looper.lock().unwrap() = Some(running);
        bot
    }

    async fn end_loop(&self) {
        let running = self.looper.lock().unwrap().take();
        if let Some(running) = running {
            running.abort();
            let _ = running.await;
        }
    }

    /// Has another process hold the record's write lock from the next acknowledged press on, for half a
    /// second; `last` is done right before it lets go.
    fn hold_at_ack(&self, last: impl FnOnce() + Send + 'static) {
        let conn = Connection::open(&self.path).unwrap();
        *self.discord.at_ack.lock().unwrap() = Some(Box::new(move || {
            conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                last();
                conn.execute_batch("COMMIT;").unwrap();
            });
        }));
    }

    fn sql(&self, sql: &str) {
        let conn = Connection::open(&self.path).unwrap();
        conn.busy_timeout(LONG).unwrap();
        conn.execute_batch(sql).unwrap();
    }

    /// `what` of the row of request `id`.
    fn row(&self, what: &str, id: usize) -> String {
        let conn = Connection::open(&self.path).unwrap();
        let sql = format!("SELECT {what} FROM request WHERE id = ?1");
        conn.query_row(&sql, [id as i64], |r| r.get(0)).unwrap()
    }

    /// The state of request `id` and why.
    fn state(&self, id: usize) -> String {
        self.row("trim(state || ' ' || why)", id)
    }

    /// Waits until card `id` holds `words`; returns the card laid out and as plain text.
    async fn card(&self, id: usize, words: &str) -> (String, String) {
        let watchdog = Instant::now() + LONG;
        loop {
            let card = self.discord.cards.lock().unwrap().get(id - 1).cloned();
            if let Some(card) = card.filter(|c| c.0.contains(words)) {
                return card;
            }
            assert!(Instant::now() < watchdog, "watchdog: card {id}: {words}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Waits for the DM about an end that is not known.
    async fn told(&self) -> String {
        let watchdog = Instant::now() + LONG;
        loop {
            if let Some(dm) = self.discord.told.lock().unwrap().pop() {
                return dm;
            }
            assert!(Instant::now() < watchdog, "watchdog: nothing was told");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Asks for `text` as request `id`; returns its card's two buttons.
    async fn ask(&self, bot: &Bot<Dms, Asked>, id: usize, text: &str) -> (String, String) {
        bot.handle(Incoming::Message {
            channel: DM,
            guild: None,
            author: 1,
            text: format!("makiba：{text}"),
        })
        .await
        .unwrap();
        let (card, _) = self.card(id, "🟡 まだ渡していません").await;
        // Its message is written down, so that no later run sends it once more.
        let watchdog = Instant::now() + LONG;
        while self.row("drawn", id).is_empty() {
            assert!(Instant::now() < watchdog, "watchdog: card {id} not kept");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let button = |kind: &str| {
            let from = card.find(&format!("kureha:request:{kind}:")).unwrap();
            card[from..].split('"').next().unwrap().to_string()
        };
        (button("take"), button("no"))
    }
}

/// Presses, and waits until what the press comes to is written down.
async fn press(bot: &Bot<Dms, Asked>, custom_id: &str) {
    bot.handle(pressed(custom_id)).await.unwrap();
}

fn pressed(custom_id: &str) -> Incoming {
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

#[tokio::test]
async fn each_end_of_the_command_is_the_end_of_the_card() {
    let rig = Rig::new("ends");
    let dir = rig.path.parent().unwrap();
    let there = program(dir, DOES);
    let bot = rig.start(Some(&there), 10).await;
    let (take, _) = rig.ask(&bot, 1, "短くして").await;
    // The card says what makiba does with the text.
    let (card, _) = rig.card(1, "短くして").await;
    for words in [
        "渡すと取り消せません。makiba の秘書（AI）が読み、GitHub の Issue にすることがあります。公開のリポジトリの Issue は、だれでも読めます。",
        "名前、メールアドレス、パスワード、鍵など、公開されて困るものが入っていないか見てください。",
    ] {
        assert!(card.contains(words), "{card}");
    }
    assert_eq!(runs(dir), 0, "nothing runs before the press");
    press(&bot, &take).await;
    assert_eq!(rig.state(1), "held");
    rig.card(1, "🟢 makiba が預かりました（23:00）").await;

    let (take, _) = rig.ask(&bot, 2, "refuse").await;
    press(&bot, &take).await;
    assert_eq!(rig.state(2), "refused");
    let refused = "↩️ makiba が受け取りませんでした ・ 文は渡っていません。";
    rig.card(2, refused).await;

    let (take, _) = rig.ask(&bot, 3, "lose").await;
    press(&bot, &take).await;
    assert_eq!(rig.state(3), "unknown");
    // The short form of the card sends the person to the secretary; the DM has the button that hands it
    // over once more (kureha#381).
    let (_, short) = rig.card(3, "❓ 届いたか分かりません").await;
    assert_eq!(
        short,
        format!("頼みごと 3：届いたか分かりません。{ASK_SECRETARY}")
    );
    let means = "\nmakiba の返事が途中で切れました。届いているかもしれません。下のボタンで、同じ頼みごとをもう一度渡せます。前の分が届いていれば、makiba は1件として扱うので、二重にはなりません。1日の回数には数えます。";
    let told = rig.told().await;
    assert!(told.ends_with(means), "{told}");
    assert_eq!(runs(dir), 3, "each ran once");

    let none = rig.start(Some(&[dir.join("none").into()]), 10).await;
    let (take, _) = rig.ask(&none, 4, "短くして").await;
    press(&none, &take).await;
    assert_eq!(rig.state(4), "dismissed not_started");
    assert_eq!(runs(dir), 3);
    assert_eq!(rig.discord.replied(), Vec::<String>::new());
}

/// `kureha bot` starts with the setting taken away: a card that waits ends, and what an earlier run left
/// on its way is told as not known.
#[tokio::test]
async fn with_requests_off_a_waiting_card_ends_and_a_hand_over_left_on_its_way_is_told() {
    let rig = Rig::new("off");
    let there = program(rig.path.parent().unwrap(), DOES);
    let bot = rig.start(Some(&there), 10).await;
    rig.ask(&bot, 1, "短くして").await;
    let (left, _) = rig.ask(&bot, 2, "2つめ").await;
    rig.end_loop().await;
    // As the first run leaves it when it ends while makiba runs.
    rig.sql("UPDATE request SET state = 'calling', run = 'an earlier one' WHERE id = 2;");

    let off = rig.start(None, 0).await;
    let ended = "⚪ 受け渡しが切られたので、やめました ・ 何も渡していません。";
    rig.card(1, ended).await;
    assert_eq!(rig.state(1), "dismissed off");
    let (_, short) = rig.card(2, "❓ 届いたか分かりません").await;
    assert_eq!(
        short,
        format!("頼みごと 2：届いたか分かりません。{ASK_AT_CARD}")
    );
    assert_eq!(rig.state(2), "unknown");
    let told = rig.told().await;
    let means = "二重にしないため、kureha からは渡し直しません。";
    assert!(told.ends_with(&format!("{means}{ASK_AT_CARD}")), "{told}");

    // The press says the same once the record cannot be read, and names the secretary when it can.
    rig.sql("ALTER TABLE request RENAME TO away;");
    press(&off, &left).await;
    press(&rig.bot(Some(&there), 10), &left).await;
    let unread = "頼みごと 2 が渡されたかどうか、いまは分かりません。kureha の記録で確かめられないためです。カードに「まだ渡していません」とあっても、もう届いているかもしれません。もう一度頼む前に、";
    assert_eq!(
        rig.discord.replied(),
        [
            format!("{unread}{ASK_AT_CARD}"),
            format!("{unread}{ASK_SECRETARY}")
        ]
    );
    assert_eq!(runs(rig.path.parent().unwrap()), 0);
}

// ---- the day's limit

#[tokio::test]
async fn every_started_command_counts_on_its_day_and_no_other_press_does() {
    let rig = Rig::new("limit");
    let dir = rig.path.parent().unwrap();
    let there = program(dir, DOES);
    // One that did not start, and one that the person gave up: neither counts.
    let none = rig.start(Some(&[dir.join("none").into()]), 3).await;
    let (take, _) = rig.ask(&none, 1, "短くして").await;
    press(&none, &take).await;
    assert_eq!(rig.state(1), "dismissed not_started");
    let bot = rig.start(Some(&there), 3).await;
    let (_, no) = rig.ask(&bot, 2, "短くして").await;
    press(&bot, &no).await;
    assert_eq!(rig.state(2), "dismissed person");
    // Three that did: held, refused and not known.
    for (id, text, end) in [
        (3, "短くして", "held"),
        (4, "refuse", "refused"),
        (5, "lose", "unknown"),
    ] {
        let (take, _) = rig.ask(&bot, id, text).await;
        press(&bot, &take).await;
        assert_eq!(rig.state(id), end);
    }
    assert_eq!(rig.discord.replied(), Vec::<String>::new());

    let (take, _) = rig.ask(&bot, 6, "あしたでよい").await;
    let (_, no) = rig.ask(&bot, 7, "短くして").await;
    let before = rig.discord.cards.lock().unwrap()[5].clone();
    press(&bot, &take).await;
    // After a restart as well, at the day's last moment.
    rig.clock.set("2026-12-27T14:59:59.999Z");
    let bot = rig.start(Some(&there), 3).await;
    press(&bot, &take).await;
    assert_eq!(rig.discord.replied(), [FULL, FULL]);
    assert_eq!((rig.state(6), runs(dir)), ("offered".to_string(), 3));
    assert_eq!(rig.discord.cards.lock().unwrap()[5], before);
    // Giving up is no hand-over.
    press(&bot, &no).await;
    assert_eq!(rig.state(7), "dismissed person");

    // The same button works on the next day.
    rig.clock.set("2026-12-27T15:00:00.5Z");
    press(&bot, &take).await;
    assert_eq!((rig.state(6), runs(dir)), ("held".to_string(), 4));
    // That one counts on the new day, though its first moments sort before `15:00:00Z` as text.
    for id in [8, 9] {
        let (take, _) = rig.ask(&bot, id, "短くして").await;
        press(&bot, &take).await;
        assert_eq!(rig.state(id), "held");
    }
    let (take, _) = rig.ask(&bot, 10, "短くして").await;
    press(&bot, &take).await;
    assert_eq!(rig.discord.replied(), [FULL]);
    assert_eq!((rig.state(10), runs(dir)), ("offered".to_string(), 6));
}

/// A count that cannot be read hands nothing over.
#[tokio::test]
async fn a_day_that_cannot_be_counted_starts_nothing() {
    let rig = Rig::new("uncounted");
    let dir = rig.path.parent().unwrap();
    let there = program(dir, DOES);
    let bot = rig.start(Some(&there), 3).await;
    let (take, _) = rig.ask(&bot, 1, "短くして").await;
    rig.sql(
        "INSERT INTO event (at, kind, \"ref\", detail)
         VALUES ('no time', 'request', 'request@99', 'calling');",
    );
    press(&bot, &take).await;
    assert_eq!(
        rig.discord.replied(),
        ["いまは渡せません。何も渡していません。"]
    );
    assert_eq!((rig.state(1), runs(dir)), ("offered".to_string(), 0));
}

/// The press waits for the write of another process while the day ends.
#[tokio::test]
async fn a_press_that_waits_over_midnight_counts_on_the_new_day() {
    let rig = Rig::new("midnight");
    let dir = rig.path.parent().unwrap();
    let there = program(dir, DOES);
    let bot = rig.start(Some(&there), 1).await;
    let (first, _) = rig.ask(&bot, 1, "短くして").await;
    press(&bot, &first).await;
    let (second, _) = rig.ask(&bot, 2, "短くして").await;
    let (third, _) = rig.ask(&bot, 3, "短くして").await;
    rig.clock.set("2026-12-27T14:59:59Z");

    let clock = rig.clock.clone();
    rig.hold_at_ack(move || clock.set("2026-12-27T15:00:01Z"));
    press(&bot, &second).await;
    assert_eq!(rig.discord.replied(), Vec::<String>::new());
    assert_eq!((rig.state(2), runs(dir)), ("held".to_string(), 2));
    // It took the new day's one place.
    press(&bot, &third).await;
    assert_eq!(rig.discord.replied(), [FULL.replace("1日3回", "1日1回")]);
    assert_eq!((rig.state(3), runs(dir)), ("offered".to_string(), 2));
}

/// Two runs of kureha on one record, so that no lock but the record's own is between the presses.
#[tokio::test]
async fn of_two_presses_for_the_last_place_one_starts() {
    let rig = Rig::new("last-place");
    let dir = rig.path.parent().unwrap();
    let there = program(dir, DOES);
    let bot = rig.start(Some(&there), 1).await;
    let (one, _) = rig.ask(&bot, 1, "短くして").await;
    let (two, _) = rig.ask(&bot, 2, "短くして").await;
    // Else it would end the other run's hand-over as one that was left.
    rig.end_loop().await;
    let other = rig.bot(Some(&there), 1);

    // Both wait for the record at once.
    rig.hold_at_ack(|| ());
    *rig.discord.both.lock().unwrap() = Some(Arc::new(Barrier::new(2)));
    let (first, second) = (bot.handle(pressed(&one)), other.handle(pressed(&two)));
    first.await.unwrap();
    second.await.unwrap();
    assert_eq!(rig.discord.replied(), [FULL.replace("1日3回", "1日1回")]);
    assert_eq!(runs(dir), 1);
    let mut states = [rig.state(1), rig.state(2)];
    states.sort();
    assert_eq!(states, ["held", "offered"]);
}

// ---- what a request can lead to

/// A guard, not a proof of this change: makiba's question whether work may start for a request gets no
/// yes and no no in the DM, with or without the PIN.
#[test]
fn the_start_of_work_for_a_request_has_no_button() {
    const CAPTURE: &str = include_str!("fixtures/screen_model_answers.json");
    let offer = |stop: Option<&str>| {
        let mut screen: serde_json::Value = serde_json::from_str(CAPTURE).unwrap();
        let entry = &mut screen["model"]["answers"]["entries"][0];
        let id = entry["id"].as_i64().unwrap();
        if let Some(stop) = stop {
            entry["stop_line"] = stop.into();
        }
        let offers = screen::offers(&screen.to_string()).unwrap();
        (offers[&id].by_button, offers[&id].by_pin)
    };
    assert_eq!(offer(None), (true, false));
    assert_eq!(offer(Some("request_start")), (false, false));
}

// ---- kureha doctor

/// The `requests` line of `kureha doctor` with these variables and nothing else.
fn requests_line(home: &Path, vars: &[(&str, &str)]) -> Option<String> {
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .arg("doctor")
        .env_clear()
        .env("HOME", home)
        .env("KUREHA_DB", home.join("kureha.db"))
        .envs(vars.iter().copied())
        .output()
        .unwrap();
    let out = String::from_utf8(out.stdout).unwrap();
    let line = out.lines().find(|l| l[5..].starts_with("requests:"));
    line.map(str::to_string)
}

const ON: &str = "DM の頼みごとを makiba に渡します（1日10回まで）";
const WRONG: &str =
    "1 以上の整数ではないため、DM の頼みごとは切れています（ほかの機能はそのまま動きます）";
const APART: &str =
    "makiba につないでいないため、DM の頼みごとは切れています（ほかの機能はそのまま動きます）";
const OLD: &str = "この makiba が、頼みごとから始まる作業を承認なしに始めないと確かめられないため、DM の頼みごとは切れています（ほかの機能はそのまま動きます）";

/// A home with a makiba that is new enough in `good`, and one that is not in `old`; the `PATH`s.
fn home(name: &str) -> (PathBuf, String, String) {
    let home = fresh(name);
    program(&home.join("good"), &answers(help()));
    program(&home.join("old"), &answers("an older help"));
    let path = |dir: &str| format!("{}:/usr/bin:/bin", home.join(dir).display());
    let (good, old) = (path("good"), path("old"));
    (home, good, old)
}

#[test]
fn doctor_says_whether_requests_are_on() {
    let (home, good, old) = home("doctor");
    let none = "/usr/bin:/bin";
    let line = |path: &str, value: Option<&str>| {
        let mut vars = vec![("PATH", path)];
        vars.extend(value.map(|v| (SETTING, v)));
        requests_line(&home, &vars)
    };
    assert_eq!(line(&good, None), None);
    assert_eq!(line(&good, Some("")), None);
    let on = format!("ok   requests: {ON}");
    assert_eq!(line(&good, Some("10")), Some(on));
    let give_up = "使わないなら KUREHA_MAKIBA_REQUESTS を消してください";
    let fail = |found: &str, todo: &str| Some(format!("FAIL requests: {found} -- {todo}{give_up}"));
    assert_eq!(
        line(&good, Some("ten")),
        fail(
            WRONG,
            "1日に渡せる回数を整数で書き（最初は 10）、kureha を再起動してください。"
        )
    );
    assert_eq!(
        line(none, Some("10")),
        fail(APART, "makiba をつないで kureha を再起動してください。")
    );
    assert_eq!(
        line(&old, Some("10")),
        fail(OLD, "makiba を新しくして kureha を再起動してください。")
    );
}

#[test]
fn the_service_line_names_what_requests_lack() {
    let (home, good, old) = home("service");
    let lacks = |path: &str, value: &str| {
        let env = home.join("env");
        let db = home.join("kureha.db");
        let text = format!(
            "PATH={path}\nKUREHA_DB={}\nKUREHA_MAKIBA_REQUESTS={value}\n",
            db.display()
        );
        file(&env, &text, 0o600);
        doctor::service(Some(home.clone().into()), &env).line()
    };
    let all = [
        "KUREHA_MAKIBA_REQUESTS（1 以上の整数）",
        "KUREHA_MAKIBA_REQUESTS に要る makiba とのつなぎ",
        "頼みごとから始まる作業を承認なしに始めないと確かめられる makiba（KUREHA_MAKIBA_REQUESTS に要ります）",
    ];
    for (path, value, named) in [
        (good.as_str(), "10", None),
        (&good, "", None),
        (&good, "ten", Some(all[0])),
        ("/usr/bin:/bin", "10", Some(all[1])),
        (&old, "10", Some(all[2])),
    ] {
        let line = lacks(path, value);
        for words in all {
            assert_eq!(line.contains(words), named == Some(words), "{line}");
        }
    }
}

// ---- one part alone knows makiba's way

fn sources() -> BTreeMap<String, String> {
    fn read(dir: &Path, root: &Path, into: &mut BTreeMap<String, String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                read(&path, root, into);
            } else {
                let name = path.strip_prefix(root).unwrap().to_str().unwrap();
                into.insert(name.to_string(), std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = BTreeMap::new();
    read(&root.join("src"), root, &mut files);
    files
}

#[test]
fn only_one_part_knows_makibas_way() {
    const PART: &str = "src/gate/to_makiba.rs";
    let files = sources();
    assert!(files.contains_key(PART));
    for (name, text) in &files {
        for words in [SETTING, "--words-by"] {
            assert_eq!(text.contains(words), name == PART, "{name}: {words}");
        }
        let blind = name.starts_with("src/gate/") || name == "src/bot/layout/request.rs";
        if blind && name != PART {
            assert!(!text.to_lowercase().contains("makiba"), "{name}");
        }
    }
    // The bot's start is what turns them on, and the loop that ends the cards runs either way.
    let main = &files["src/main.rs"];
    assert!(main.contains("bot::to_makiba::set_on(&bot, makiba, "));
    assert!(main.contains("tokio::spawn(async move { asker.request_loop().await });"));
}
