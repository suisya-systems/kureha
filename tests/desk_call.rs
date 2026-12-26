//! kureha#318, the part with no table: the outside program that looks into questions ("the desk") is
//! started in one place, with exact arguments and bytes, a deadline and a bound on what it prints;
//! its answers read whole or not at all; and a wrong limit turns look-ups off and nothing else.
//!
//! The desk here is a shell script that writes down what it was given and prints one of
//! `tests/fixtures/desk/`, which hold what the real one prints. The limits, texts and paths are made
//! up. No case needs a port.

mod common;

use jiff::Timestamp;
use kureha::bot::desk::{
    self, Asked, Caller, Order, Reached, Reason, Refusal, Settings, State, Unread, Verb, Wrong,
};
use kureha::bot::isolate::Isolation;
use kureha::bot::stdin_run::NotStarted;
use kureha::bot::{ChildModel, Config, Discord, ForBot, Incoming, InteractionRef, Log, Outgoing};
use kureha::store::{self, EventLog};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Read;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const WHO: &str = include_str!("fixtures/desk/who.json");
const NONE: &str = include_str!("fixtures/desk/show-none.json");
const WORKING: &str = include_str!("fixtures/desk/show-working.json");
const DONE: &str = include_str!("fixtures/desk/show-done.json");
const WAITING: &str = include_str!("fixtures/desk/ask-waiting.json");
const CANCELLED_UNKNOWN: &str = include_str!("fixtures/desk/cancel-none.json");
const CANCELLED: &str = include_str!("fixtures/desk/cancel-working.json");
const SHOW_REFUSED: &str = include_str!("fixtures/desk/show-refused-desk.json");
const REFUSED_DESK: &str = include_str!("fixtures/desk/ask-refused-desk.json");
const REFUSALS: [(&str, Refusal); 4] = [
    (REFUSED_DESK, Refusal::Desk),
    (
        include_str!("fixtures/desk/ask-refused-limit.json"),
        Refusal::Limit,
    ),
    (
        include_str!("fixtures/desk/ask-refused-busy.json"),
        Refusal::Busy,
    ),
    (
        include_str!("fixtures/desk/ask-refused-key.json"),
        Refusal::Key,
    ),
];

/// The desk and the folder of the captures.
const D: &str = "0123456789abcdef0123456789abcdef";
const F: &str = "/home/example/.local/share/shirabe";
const OTHER_D: &str = "fedcba9876543210fedcba9876543210";
const KEY: &str = "00112233445566778899aabbccddeeff";

/// Long enough for a busy machine; no case that ends well waits for it.
const LONG: Duration = Duration::from_secs(60);
/// The deadline of the cases that reach it.
const SHORT: Duration = Duration::from_secs(3);

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);
impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

fn caller(deadline: Duration) -> Caller {
    Caller::within(Arc::new(Lines::default()), deadline)
}

struct Case(PathBuf);

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write(path: &Path, content: &str, mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

impl Case {
    fn new(name: &str) -> Case {
        let root = std::env::temp_dir().join(format!("kureha-318-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Case(root.canonicalize().unwrap())
    }

    fn at(&self, path: &str) -> PathBuf {
        self.0.join(path)
    }

    /// A command `name` that notes its run and then does `body`, in a folder of its own.
    fn script(&self, name: &str, body: &str) -> Vec<String> {
        let dir = self.at(name);
        let path = dir.join("desk");
        let text = format!(
            "#!/bin/sh\ncd '{}' || exit 9\necho run >> runs\n{body}\n",
            dir.display()
        );
        write(&path, &text, 0o755);
        vec![path.to_str().unwrap().to_string()]
    }

    /// A desk that writes down its arguments and stdin, prints `answer` and exits with `code`.
    fn exits(&self, name: &str, answer: &str, code: i32) -> Vec<String> {
        write(&self.at(name).join("answer"), answer, 0o600);
        let body = "printf '%s\\0' \"$@\" > args\ncat > stdin\ncat answer";
        self.script(name, &format!("{body}\nexit {code}"))
    }

    fn desk(&self, name: &str, answer: &str) -> Vec<String> {
        self.exits(name, answer, 0)
    }

    /// How often the command `name` ran since this was last asked.
    fn runs(&self, name: &str) -> usize {
        let runs = self.at(name).join("runs");
        let ran = std::fs::read_to_string(&runs).unwrap_or_default();
        let _ = std::fs::remove_file(&runs);
        ran.lines().count()
    }

    /// The arguments of the last run of `name`.
    fn args(&self, name: &str) -> Vec<String> {
        let all = std::fs::read_to_string(self.at(name).join("args")).unwrap();
        let all = all.strip_suffix('\0').unwrap();
        all.split('\0').map(String::from).collect()
    }
}

fn order() -> Order {
    Order {
        desk: D.to_string(),
        folder: F.to_string(),
        key: KEY.to_string(),
        minutes: 7,
        cost_micros: 1_250_000,
        currency: "USD".to_string(),
        wait_hours: 5,
    }
}

fn ask_by(caller: &Caller, command: &[String], order: &Order, text: &[u8]) -> Asked {
    let started = caller.ask(command, order, text.to_vec(), &mut || true);
    started.unwrap_or_else(|e| panic!("{e:?}")).finish()
}

fn ask(command: &[String], text: &[u8]) -> Asked {
    ask_by(&caller(LONG), command, &order(), text)
}

fn show(command: &[String]) -> Result<Reached, Unread> {
    caller(LONG).reach(None, command, D, KEY, Verb::Show)
}

/// `answer` with the value at `path` (a JSON pointer) changed, or taken out.
fn with(answer: &str, path: &str, value: Option<Value>) -> String {
    let mut all: Value = serde_json::from_str(answer).unwrap();
    let (parent, name) = path.rsplit_once('/').unwrap();
    let parent = all.pointer_mut(parent).unwrap().as_object_mut().unwrap();
    match value {
        Some(value) => parent.insert(name.to_string(), value),
        None => parent.remove(name),
    };
    all.to_string()
}

fn none_wrong(wrong: Vec<String>) {
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// ---- the arguments, the bytes and the environment ----

#[test]
fn an_ask_carries_the_orders_values_as_arguments_and_the_text_on_stdin_alone() {
    let case = Case::new("args");
    let folder = "/home/example/調べ もの/shirabe";
    let desk = case.desk("desk", &with(WAITING, "/folder", Some(json!(folder))));
    let mut command = desk.clone();
    command.push("two words".to_string());
    // A mebibyte with a NUL, bytes that are no text, and no newline at its end.
    let mut text = vec![b'x'; 1024 * 1024];
    text[10] = 0;
    text[11] = 0xff;
    for (minutes, cost_micros, currency, wait_hours, said) in [
        (7, 1_250_000, "USD", 5, ["7", "1.25", "USD", "5"]),
        (61, 1, "JPY", 73, ["61", "0.000001", "JPY", "73"]),
    ] {
        let order = Order {
            folder: folder.to_string(),
            minutes,
            cost_micros,
            currency: currency.to_string(),
            wait_hours,
            ..order()
        };
        let asked = ask_by(&caller(LONG), &command, &order, &text);
        assert!(matches!(asked, Asked::Taken(_)), "{asked:?}");
        let want = [
            "two words",
            "ask",
            "--desk",
            D,
            "--folder",
            folder,
            "--key",
            KEY,
            "--minutes",
            said[0],
            "--cost",
            said[1],
            "--currency",
            said[2],
            "--wait-hours",
            said[3],
        ];
        assert_eq!(case.args("desk"), want);
        let got = std::fs::read(case.at("desk/stdin")).unwrap();
        assert!(got == text, "{} bytes arrived", got.len());
        assert_eq!(case.runs("desk"), 1);
    }
}

#[test]
fn the_other_commands_carry_the_desk_and_the_key_alone_and_no_text() {
    let case = Case::new("verbs");
    let desk = case.desk("desk", WORKING);
    for (verb, word) in [
        (Verb::Show, "show"),
        (Verb::Cancel, "cancel"),
        (Verb::Forget, "forget"),
    ] {
        let reached = caller(LONG).reach(None, &desk, D, KEY, verb).unwrap();
        assert_eq!(reached.job.state, State::Working);
        assert_eq!(case.args("desk"), [word, "--desk", D, "--key", KEY]);
        assert_eq!(std::fs::read(case.at("desk/stdin")).unwrap(), b"");
    }
    let desk = case.desk("desk", WHO);
    let who = caller(LONG).who(&desk).unwrap();
    assert_eq!(case.args("desk"), ["who"]);
    assert_eq!((who.desk.as_str(), who.folder.as_str()), (D, F));
    assert_eq!((who.most.minutes, who.most.cost_micros), (60, 5_000_000));
    assert_eq!(
        (who.most.currency.as_str(), who.most.wait_hours),
        ("USD", 72)
    );
}

/// Tells the second process what to do.
const TRY: &str = "KUREHA_TEST_DESK_CALL";
/// A made-up secret in the environment of the second process.
const SECRET: &str = "made-up-secret";

/// Not a test of its own: the command of the next one, started by kureha's code. A shell would add
/// variables of its own, so this binary is started directly.
#[test]
fn writes_down_the_environment_it_was_born_with() {
    if !std::env::args().any(|a| a == "who") {
        return;
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let all: Vec<String> = std::env::vars()
        // The system's own library sets this one in a process that loads it.
        .filter(|(k, _)| !(cfg!(target_os = "macos") && k == "__CF_USER_TEXT_ENCODING"))
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    std::fs::write(home.join("born-with"), all.join("\n")).unwrap();
}

#[test]
fn the_command_gets_three_variables_and_no_setting() {
    let case = Case::new("env");
    // The second process calls the desk and ends by itself.
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "in_a_process_of_its_own", "--nocapture"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &case.0)
        .env("LANG", "C.UTF-8")
        .env(TRY, "who")
        .env("KUREHA_PERSON_ID", SECRET)
        .env("KUREHA_DESK_JOB_COST", SECRET)
        .env("MADE_UP_KEY", SECRET)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let born = std::fs::read_to_string(case.at("born-with")).unwrap();
    let mut born: Vec<&str> = born.lines().collect();
    born.sort_unstable();
    let home = format!("HOME={}", case.0.display());
    assert_eq!(born, [&home, "LANG=C.UTF-8", "PATH=/usr/bin:/bin"]);
}

// ---- whether an ask went out ----

#[test]
fn a_command_that_does_not_start_is_told_from_one_that_ran() {
    let case = Case::new("start");
    let nowhere = vec![case.at("none").to_str().unwrap().to_string()];
    let not = caller(LONG).ask(&nowhere, &order(), b"text".to_vec(), &mut || true);
    assert!(matches!(not, Err(NotStarted::Failed(_))));
    let desk = case.desk("desk", WAITING);
    let not = caller(LONG).ask(&desk, &order(), b"text".to_vec(), &mut || false);
    assert!(matches!(not, Err(NotStarted::Held)));
    assert_eq!(case.runs("desk"), 0);
}

/// macOS starts a file that is open for writing, so the wait is Linux's alone.
#[cfg(target_os = "linux")]
#[test]
fn a_busy_program_file_is_tried_again_and_each_attempt_asks_first() {
    let case = Case::new("busy");
    let desk = case.desk("desk", WAITING);
    let open = || std::fs::OpenOptions::new().append(true).open(&desk[0]);
    for second in [false, true] {
        let mut writer = Some(open().unwrap());
        let mut asked = 0;
        let started = caller(LONG).ask(&desk, &order(), b"text".to_vec(), &mut || {
            asked += 1;
            if asked == 1 {
                return true;
            }
            // The file can run from here on: only the answer still holds it.
            drop(writer.take());
            second
        });
        if second {
            assert!(matches!(started.unwrap().finish(), Asked::Taken(_)));
        } else {
            assert!(matches!(started, Err(NotStarted::Held)));
        }
        assert_eq!(case.runs("desk"), usize::from(second));
    }
}

#[test]
fn an_ask_is_refused_taken_or_unknown() {
    let case = Case::new("ask");
    let mut wrong = Vec::new();
    let mut is = |what: &str, got: Asked, right: &dyn Fn(&Asked) -> bool| {
        if !right(&got) {
            wrong.push(format!("{what}: {got:?}"));
        }
    };
    let unknown = |a: &Asked| *a == Asked::Unknown;
    let other = |answer| with(answer, "/desk", Some(json!(OTHER_D)));
    for (answer, why) in REFUSALS {
        let refused = |a: &Asked| *a == Asked::Refused(why);
        is(answer, ask(&case.desk("desk", answer), b"text"), &refused);
        // `desk` alone comes from another desk for certain.
        let from_other = ask(&case.desk("desk", &other(answer)), b"text");
        if why == Refusal::Desk {
            is("desk, from another", from_other, &refused);
        } else {
            is("a refusal from another", from_other, &unknown);
        }
        let failed = case.exits("desk", answer, 1);
        is("a refusal and exit 1", ask(&failed, b"text"), &unknown);
    }
    let taken = |a: &Asked| matches!(a, Asked::Taken(job) if job.state == State::Waiting);
    is("taken", ask(&case.desk("desk", WAITING), b"text"), &taken);
    let folder = with(WAITING, "/folder", Some(json!("/home/example/elsewhere")));
    for (what, answer) in [
        ("another desk's job", other(WAITING)),
        ("another folder's job", folder),
        ("a job not taken", CANCELLED_UNKNOWN.to_string()),
        ("a key it does not know", NONE.to_string()),
        ("the form of who", WHO.to_string()),
        ("nothing", String::new()),
        ("no JSON", "taken".to_string()),
        ("two answers", format!("{WAITING}{WAITING}")),
    ] {
        is(what, ask(&case.desk("desk", &answer), b"text"), &unknown);
    }
    for code in [1, 2] {
        let desk = case.exits("desk", WAITING, code);
        is("a job and an error", ask(&desk, b"text"), &unknown);
    }
    let killed = case.script("desk", "cat > stdin\ncat answer\nkill -9 $$");
    is("a signal", ask(&killed, b"text"), &unknown);

    // The stdin is closed before a text longer than a pipe holds was read.
    let text = vec![b'x'; 1024 * 1024];
    let closes = "exec 0<&-\ncat answer";
    write(&case.at("desk/answer"), REFUSED_DESK, 0o600);
    let desk = case.script("desk", closes);
    let refused = |a: &Asked| *a == Asked::Refused(Refusal::Desk);
    is("refused with the text unread", ask(&desk, &text), &refused);
    write(&case.at("desk/answer"), WAITING, 0o600);
    is("a job with the text unread", ask(&desk, &text), &unknown);
    none_wrong(wrong);
}

// ---- the bounds ----

/// A pipe with a name that every process of the desk holds open for writing, so its end tells that
/// all of them are gone.
struct Held(std::fs::File);

/// The line of a desk that opens the pipe and leaves a process of its own behind.
const HOLDS: &str = "exec 3> held\nsleep 300 &\necho held > opened";

impl Held {
    fn by(case: &Case) -> Held {
        let path = case.at("desk/held");
        let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: the name is a C string that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let mut open = std::fs::OpenOptions::new();
        let open = open.read(true).custom_flags(libc::O_NONBLOCK);
        Held(open.open(path).unwrap())
    }

    /// Whether every process that held the pipe is gone; the count is a hang watchdog.
    fn gone(&mut self, case: &Case) -> bool {
        // Without this the pipe was never held, and its end would tell nothing.
        std::fs::remove_file(case.at("desk/opened")).unwrap();
        (0..200).any(|_| {
            // No byte is ever written: an end when nobody holds it, else "would block".
            let ended = matches!(self.0.read(&mut [0]), Ok(0));
            if !ended {
                std::thread::sleep(Duration::from_millis(50));
            }
            ended
        })
    }
}

#[test]
fn an_endless_output_ends_before_the_deadline_with_its_whole_group() {
    let case = Case::new("endless");
    let mut held = None;
    for to in ["", " >&2"] {
        let desk = case.script("desk", &format!("{HOLDS}\nyes{to}"));
        let held = held.get_or_insert_with(|| Held::by(&case));
        let began = Instant::now();
        assert_eq!(caller(LONG).who(&desk), Err(Unread));
        assert!(began.elapsed() < LONG / 2, "{:?}", began.elapsed());
        assert!(held.gone(&case), "a process of the desk still runs");
        assert_eq!(ask(&desk, b"text"), Asked::Unknown);
        assert!(held.gone(&case), "a process of the desk still runs");
    }
}

#[test]
fn an_answer_is_read_up_to_the_bound_and_no_further() {
    const MOST: usize = 256 * 1024;
    let case = Case::new("bound");
    let filled = |bytes: usize| format!("{WORKING}{}", " ".repeat(bytes - WORKING.len()));
    assert!(show(&case.desk("desk", &filled(MOST))).is_ok());
    assert_eq!(show(&case.desk("desk", &filled(MOST + 1))), Err(Unread));
}

#[test]
fn a_command_that_reads_no_stdin_ends_at_the_deadline_with_its_whole_group() {
    let case = Case::new("hangs");
    let desk = case.script("desk", &format!("{HOLDS}\nwait"));
    let mut held = Held::by(&case);
    let began = Instant::now();
    let text = vec![b'x'; 1024 * 1024];
    let asked = ask_by(&caller(SHORT), &desk, &order(), &text);
    assert_eq!(asked, Asked::Unknown);
    assert!(began.elapsed() >= SHORT, "{:?}", began.elapsed());
    assert!(began.elapsed() < LONG, "{:?}", began.elapsed());
    assert!(held.gone(&case), "a process of the desk still runs");
}

#[test]
fn the_log_says_which_command_failed_and_nothing_it_printed() {
    let case = Case::new("log");
    let body = "cat > /dev/null\necho made-up-words\necho made-up-words >&2\nexit 3";
    let desk = case.script("desk", body);
    let log = Arc::new(Lines::default());
    let caller = Caller::within(log.clone(), LONG);
    assert_eq!(
        ask_by(&caller, &desk, &order(), b"a text of the person's"),
        Asked::Unknown
    );
    let lines = log.0.lock().unwrap().join("\n");
    assert!(lines.contains("ask") && lines.contains('3'), "{lines}");
    for hidden in ["made-up-words", "person's", D, F, KEY] {
        assert!(!lines.contains(hidden), "{lines}");
    }
}

// ---- the answers ----

#[test]
fn a_job_reads_with_all_that_belongs_to_its_state() {
    let case = Case::new("reads");
    let read = |answer: &str| show(&case.desk("desk", answer)).unwrap().job;
    let done = read(DONE);
    assert_eq!((done.state, done.taken), (State::Done, true));
    assert_eq!((done.cost_micros, done.cost_final), (250_000, true));
    assert_eq!(done.worked_seconds, 7);
    assert_eq!(done.runner_seen_at, Some(1_800_000_000));
    assert!(done.page.unwrap().starts_with("A tower with a light.\n\n"));
    assert_eq!(read(NONE).state, State::None);
    let cancelled = read(CANCELLED_UNKNOWN);
    assert_eq!(
        (cancelled.state, cancelled.taken),
        (State::Cancelled, false)
    );
    let cancelled = read(CANCELLED);
    assert!(cancelled.taken && !cancelled.cost_final);
    let never_ran = read(&with(WORKING, "/job/runner_seen_at", Some(Value::Null)));
    assert_eq!(never_ran.runner_seen_at, None);
    // A field kureha does not know is passed over.
    let newer = with(WORKING, "/job/new", Some(json!(1)));
    assert_eq!(read(&newer), read(WORKING));

    // Not captured yet: these two are changed by hand, by the words of section 4.
    let failed = with(DONE, "/job/state", Some(json!("failed")));
    for (word, reason) in [
        ("time", Reason::Time),
        ("cost", Reason::Cost),
        ("provider_limit", Reason::ProviderLimit),
        ("interrupted", Reason::Interrupted),
        ("no_answer", Reason::NoAnswer),
        ("error", Reason::Error),
    ] {
        let job = read(&with(&failed, "/job/reason", Some(json!(word))));
        assert_eq!((job.state, job.reason), (State::Failed, Some(reason)));
    }
    let asks = with(WORKING, "/job/state", Some(json!("question")));
    let question = json!({"id": "q1", "text": "Which lighthouse?"});
    let question = read(&with(&asks, "/job/question", Some(question))).question;
    assert_eq!(question.unwrap().text, "Which lighthouse?");
    assert_eq!(show(&case.desk("desk", &asks)), Err(Unread));
}

#[test]
fn an_answer_out_of_its_form_or_against_itself_does_not_read() {
    let case = Case::new("forms");
    let mut bad: Vec<(String, String)> = Vec::new();
    let mut add = |answer: &str, path: &str, value: Option<Value>| {
        let what = format!("{path} {value:?}");
        bad.push((what, with(answer, path, value)));
    };
    for path in ["/interface", "/desk", "/folder", "/job"] {
        add(WORKING, path, None);
    }
    for field in [
        "state",
        "taken",
        "answered",
        "worked_seconds",
        "cost",
        "cost_final",
        "runner_seen_at",
    ] {
        add(WORKING, &format!("/job/{field}"), None);
    }
    for cost in [
        json!("-0.25"),
        json!("0.2"),
        json!("0.2500000"),
        json!("1"),
        json!("1."),
        json!("0,25"),
        json!("+0.25"),
        json!(" 0.25"),
        json!("99999999999999.00"),
        json!(0.25),
    ] {
        add(WORKING, "/job/cost", Some(cost));
    }
    for (path, value) in [
        ("/interface", json!(2)),
        ("/interface", json!("1")),
        ("/desk", json!(D.to_uppercase())),
        ("/desk", json!(&D[1..])),
        ("/folder", json!("home/example")),
        ("/folder", json!("/home/\u{0}")),
        ("/most", json!({})),
        ("/refused", json!("busy")),
        ("/job/state", json!("sleeping")),
        ("/job/reason", json!("made-up")),
        ("/job/worked_seconds", json!(-1)),
        ("/job/worked_seconds", json!("7")),
        ("/job/runner_seen_at", json!("today")),
        ("/job/taken", json!("true")),
        // Against itself: a job under way is taken, and its cost can still grow.
        ("/job/taken", json!(false)),
        ("/job/cost_final", json!(true)),
    ] {
        add(WORKING, path, Some(value));
    }
    add(SHOW_REFUSED, "/refused", Some(json!("made-up")));
    add(DONE, "/job/page", None);
    add(DONE, "/job/taken", Some(json!(false)));
    add(DONE, "/job/state", Some(json!("failed")));
    add(WAITING, "/job/cost_final", Some(json!(true)));
    // `none` says that nothing is known of the key.
    add(NONE, "/job/taken", Some(json!(true)));
    add(NONE, "/job/answered", Some(json!("q1")));
    add(NONE, "/job/worked_seconds", Some(json!(1)));
    add(NONE, "/job/cost", Some(json!("0.01")));
    add(NONE, "/job/cost_final", Some(json!(true)));
    // A key that was closed before it came can cost nothing.
    add(CANCELLED_UNKNOWN, "/job/cost", Some(json!("0.01")));
    add(CANCELLED_UNKNOWN, "/job/cost_final", Some(json!(false)));
    let forgotten = with(CANCELLED_UNKNOWN, "/job/state", Some(json!("forgotten")));
    assert!(show(&case.desk("desk", &forgotten)).is_ok());
    add(&forgotten, "/job/cost_final", Some(json!(false)));

    let mut wrong = Vec::new();
    for (what, answer) in bad {
        // Also to an `ask`, whose text may have arrived all the same.
        let desk = case.desk("desk", &answer);
        if show(&desk) != Err(Unread) || ask(&desk, b"text") != Asked::Unknown {
            wrong.push(what);
        }
    }
    none_wrong(wrong);
}

#[test]
fn each_command_reads_its_own_form_alone() {
    let case = Case::new("own-form");
    for answer in [WORKING, SHOW_REFUSED] {
        let who = caller(LONG).who(&case.desk("desk", answer));
        assert_eq!(who, Err(Unread), "{answer}");
    }
    for bad in [
        ("/most/minutes", json!(0)),
        ("/most/wait_hours", json!("72")),
        ("/most/cost", json!("5")),
        ("/most/currency", json!("usd")),
    ] {
        let desk = case.desk("desk", &with(WHO, bad.0, Some(bad.1)));
        assert_eq!(caller(LONG).who(&desk), Err(Unread), "{}", bad.0);
    }
    let set = case.desk("set", WHO);
    let row = case.desk("row", WORKING);
    for verb in [Verb::Show, Verb::Cancel, Verb::Forget] {
        assert_eq!(caller(LONG).reach(None, &set, D, KEY, verb), Err(Unread));
        let reached = caller(LONG).reach(Some(&set), &row, D, KEY, verb);
        assert_eq!(reached.unwrap().command, row);
    }
    assert_eq!(ask(&set, b"text"), Asked::Unknown);
}

// ---- which command is run ----

#[test]
fn the_jobs_own_command_is_run_when_the_set_one_brings_no_word_of_the_job() {
    let case = Case::new("reach");
    let row = case.desk("row", WORKING);
    let reach = |set: Option<&[String]>| caller(SHORT).reach(set, &row, D, KEY, Verb::Show);
    let mut wrong = Vec::new();

    // A good answer of the set one, also from a desk that was moved, is enough.
    let moved = with(WORKING, "/folder", Some(json!("/home/example/elsewhere")));
    for (answer, folder) in [
        (WORKING.to_string(), F),
        (moved, "/home/example/elsewhere"),
        (NONE.to_string(), F),
    ] {
        let set = case.desk("set", &answer);
        let reached = reach(Some(&set)).unwrap();
        assert_eq!((reached.command, reached.folder.as_str()), (set, folder));
        assert_eq!((case.runs("set"), case.runs("row")), (1, 0));
    }

    let failing = [
        (
            "does not start",
            vec![case.at("none").to_str().unwrap().to_string()],
        ),
        ("exit 1", case.exits("exits", WORKING, 1)),
        ("hangs", case.script("hangs", "sleep 300")),
        ("prints too much", case.script("much", "yes")),
        ("does not read", case.desk("words", "working")),
        (
            "another desk",
            case.desk("other", &with(WORKING, "/desk", Some(json!(OTHER_D)))),
        ),
        ("refuses", case.desk("refuses", SHOW_REFUSED)),
    ];
    for (what, set) in failing {
        let by = reach(Some(&set)).map(|r| r.command);
        if by.as_ref() != Ok(&row) || case.runs("row") != 1 {
            wrong.push(format!("{what}: {by:?}"));
        }
    }
    assert_eq!(reach(None).unwrap().command, row);
    assert_eq!(case.runs("row"), 1);

    // The same command is not run twice; the same program with other words is another command.
    let bad = case.exits("bad", WORKING, 1);
    let twice = caller(LONG).reach(Some(&bad), &bad, D, KEY, Verb::Show);
    assert_eq!((twice, case.runs("bad")), (Err(Unread), 1));
    let mut more = bad.clone();
    more.push("more".to_string());
    let twice = caller(LONG).reach(Some(&more), &bad, D, KEY, Verb::Show);
    assert_eq!((twice, case.runs("bad")), (Err(Unread), 2));
    none_wrong(wrong);
}

// ---- the settings ----

type Set = BTreeMap<&'static str, OsString>;

/// Settings that read, unlike the README's first values.
fn right() -> Set {
    [
        (desk::COMMAND, r#"["/made-up/desk", "two words"]"#),
        (desk::JOB_MINUTES, "7"),
        (desk::JOB_COST, "1.25"),
        (desk::WAIT_HOURS, "5"),
        (desk::MONTH_COST, "9"),
        (desk::CURRENCY, "JPY"),
        (desk::STOP_WORK_MINUTES, "8"),
        (desk::STOP_HOURS, "6"),
    ]
    .map(|(k, v)| (k, v.into()))
    .into()
}

fn changed(name: &'static str, value: &str) -> Set {
    let mut set = right();
    set.insert(name, value.into());
    set
}

fn read(set: &Set) -> Settings {
    let now: Timestamp = "2026-12-19T00:00:00Z".parse().unwrap();
    desk::read(&|name| set.get(name).cloned(), now)
}

const LIMITS: [&str; 7] = [
    desk::JOB_MINUTES,
    desk::JOB_COST,
    desk::WAIT_HOURS,
    desk::MONTH_COST,
    desk::CURRENCY,
    desk::STOP_WORK_MINUTES,
    desk::STOP_HOURS,
];

#[test]
fn settings_that_fit_are_read_as_they_are_written() {
    let Settings::On { command, limits } = read(&right()) else {
        panic!("{:?}", read(&right()));
    };
    assert_eq!(command, ["/made-up/desk", "two words"]);
    assert_eq!((limits.job_minutes, limits.job_cost_micros), (7, 1_250_000));
    assert_eq!(
        (limits.wait_hours, limits.month_cost_micros),
        (5, 9_000_000)
    );
    assert_eq!(limits.currency, "JPY");
    assert_eq!((limits.stop_work_minutes, limits.stop_hours), (8, 6));

    // With no command nothing is asked for, whatever else is set.
    let mut set = changed(desk::JOB_COST, "much");
    set.insert(desk::COMMAND, "".into());
    assert_eq!(read(&set), Settings::Unset);
    set.remove(desk::COMMAND);
    assert_eq!(read(&set), Settings::Unset);
}

#[test]
fn each_wrong_setting_turns_look_ups_off_and_is_named_with_its_cause() {
    let mut wrong = Vec::new();
    let mut is = |set: &Set, name: &'static str, value: &str, why: Wrong| {
        let got = read(set);
        let right = match &got {
            Settings::Off { command, causes } => {
                let told = desk::told(causes, true);
                command.is_some() == (name != desk::COMMAND)
                    && causes.len() == 1
                    && (causes[0].setting, &causes[0].why) == (name, &why)
                    && told.contains(name)
                    // A value that does not read is never repeated.
                    && (value.len() < 3 || !told.contains(value))
            }
            _ => false,
        };
        if !right {
            wrong.push(format!("{name}={value}: {got:?}"));
        }
    };
    let whole = [
        ("0", Wrong::Zero),
        ("000", Wrong::Zero),
        ("-5", Wrong::Negative),
        ("99999999999", Wrong::TooLarge),
        ("9223372036854775807", Wrong::TooLarge),
        ("99999999999999999999", Wrong::TooLarge),
        ("+5", Wrong::Unreadable),
        ("5.5", Wrong::Unreadable),
        ("５", Wrong::Unreadable),
        ("made-up", Wrong::Unreadable),
        ("", Wrong::Unset),
        (" ", Wrong::Unset),
    ];
    let amount = [
        ("0", Wrong::Zero),
        ("0.00", Wrong::Zero),
        ("-1.25", Wrong::Negative),
        ("99999999999999", Wrong::TooLarge),
        ("99999999999999999999", Wrong::TooLarge),
        ("+5", Wrong::Unreadable),
        ("5.", Wrong::Unreadable),
        (".5", Wrong::Unreadable),
        ("1,000", Wrong::Unreadable),
        ("1.0000001", Wrong::Unreadable),
        ("made-up", Wrong::Unreadable),
        ("", Wrong::Unset),
    ];
    for name in [
        desk::JOB_MINUTES,
        desk::WAIT_HOURS,
        desk::STOP_WORK_MINUTES,
        desk::STOP_HOURS,
    ] {
        for (value, why) in whole.clone() {
            is(&changed(name, value), name, value, why);
        }
    }
    for name in [desk::JOB_COST, desk::MONTH_COST] {
        for (value, why) in amount.clone() {
            is(&changed(name, value), name, value, why);
        }
    }
    for value in ["jpy", "JP", "JPYEN", "J1Y", "ＪＰＹ"] {
        let set = changed(desk::CURRENCY, value);
        is(&set, desk::CURRENCY, value, Wrong::Unreadable);
    }
    for value in [
        "/made-up/desk",
        r#""/made-up/desk""#,
        "[]",
        r#"[""]"#,
        r#"["/made-up/desk", 1]"#,
        r#"["/made-up/desk", "\u0000"]"#,
        r#"{"made-up": 1}"#,
    ] {
        let set = changed(desk::COMMAND, value);
        is(&set, desk::COMMAND, value, Wrong::Unreadable);
    }
    for name in LIMITS {
        let mut set = right();
        set.remove(name);
        is(&set, name, "", Wrong::Unset);
        set.insert(name, OsString::from_vec(vec![0xff, b'5']));
        is(&set, name, "", Wrong::Unreadable);
    }
    none_wrong(wrong);
}

#[test]
fn the_stops_must_lie_above_what_the_outside_program_is_given() {
    let names = |set: &Set| match read(set) {
        Settings::Off { causes, .. } => causes.iter().map(|c| c.setting).collect(),
        _ => Vec::new(),
    };
    // 7 minutes of work; 5 hours of waiting and 7 minutes of work.
    assert_eq!(
        names(&changed(desk::STOP_WORK_MINUTES, "7")),
        [desk::STOP_WORK_MINUTES]
    );
    assert_eq!(names(&changed(desk::STOP_HOURS, "5")), [desk::STOP_HOURS]);
    // 60 minutes of work and 5 hours are just 6 hours; one minute less is below them.
    let mut set = changed(desk::JOB_MINUTES, "60");
    set.insert(desk::STOP_WORK_MINUTES, "61".into());
    assert_eq!(names(&set), [desk::STOP_HOURS]);
    set.insert(desk::JOB_MINUTES, "59".into());
    assert!(matches!(read(&set), Settings::On { .. }));

    // The numbers of a pair are said only where they may be.
    let Settings::Off { causes, .. } = read(&changed(desk::STOP_HOURS, "4")) else {
        panic!("the pair fits");
    };
    assert!(matches!(causes[0].why, Wrong::NotAbove { .. }));
    let digits = |numbers| {
        let told = desk::told(&causes, numbers);
        told.chars()
            .filter(char::is_ascii_digit)
            .collect::<String>()
    };
    assert_eq!((digits(true).as_str(), digits(false).as_str()), ("457", ""));

    // Every cause is named at once, and a pair is not judged by a number that does not read.
    let mut set = right();
    for name in LIMITS {
        set.insert(name, "?".into());
    }
    assert_eq!(names(&set), LIMITS);
}

// ---- the start ----

const ANSWER: &str = "a made-up answer";
const OFF: &str = "調べものは、この起動では使えません";
const CAME: &str = "<<came>>";

#[derive(Default)]
struct StandIn(Mutex<Vec<String>>);

impl StandIn {
    /// Waits for a DM with `words`; the count is a hang watchdog.
    async fn told(&self, words: &str) {
        for _ in 0..400 {
            if self.0.lock().unwrap().iter().any(|t| t.contains(words)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no DM says {words}: {:?}", self.0.lock().unwrap());
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.0.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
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

/// Not a test of its own: the second process of the others.
#[tokio::test]
async fn in_a_process_of_its_own() {
    let Some(what) = std::env::var_os(TRY) else {
        return;
    };
    if what == "who" {
        let me = std::env::current_exe().unwrap();
        let command = [
            me.to_str().unwrap(),
            "--exact",
            "writes_down_the_environment_it_was_born_with",
        ];
        let _ = caller(LONG).who(&command.map(String::from));
        return;
    }
    // The calls `kureha bot` makes, with a stand-in for Discord.
    let log = Arc::new(Lines::default());
    let settings = desk::at_start(&*log);
    assert!(matches!(settings, Settings::Off { .. }), "{settings:?}");
    let said = log.0.lock().unwrap().join("\n");
    assert_eq!(said.matches(OFF).count(), 1, "{said}");
    let isolated = Isolation::for_bot_or_no_model().unwrap();
    let with_model = matches!(isolated, ForBot::Model(_));
    let db = store::db_path().unwrap();
    let discord = Arc::new(StandIn::default());
    let argv: Vec<String> = serde_json::from_str(&std::env::var("KUREHA_MODEL").unwrap()).unwrap();
    let bot = kureha::bot::start(
        isolated,
        |isolation| Ok(ChildModel::isolated(argv, isolation)),
        Config {
            person: 1,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        &db,
        log,
        Arc::new(EventLog::open(&db).unwrap()),
    )
    .unwrap();
    let dm = |text: &str| Incoming::Message {
        channel: 1001,
        guild: None,
        author: 1,
        text: text.into(),
    };
    bot.handle(dm("hi")).await.unwrap();
    if with_model {
        discord.told(ANSWER).await;
    } else {
        discord.told("いまはモデルを動かしていないため").await;
    }
    bot.handle(dm("stop")).await.unwrap();
    assert!(!bot.children().is_open(), "a stop did not close the gate");
    bot.handle(dm("resume")).await.unwrap();
    assert!(bot.children().is_open(), "a resume did not open the gate");
    println!("{CAME}{}", if with_model { "model" } else { "no model" });
}

/// Each kind of wrong setting: the one that is wrong, and its value.
const WRONG: [(&str, &str); 8] = [
    (desk::COMMAND, "made-up"),
    (desk::JOB_MINUTES, ""),
    (desk::JOB_COST, "made-up"),
    (desk::WAIT_HOURS, "0"),
    (desk::MONTH_COST, "-1"),
    (desk::CURRENCY, "jpy"),
    (desk::STOP_WORK_MINUTES, "7"),
    (desk::STOP_HOURS, "99999999999999999999"),
];

impl Case {
    /// The settings of a start that lacks nothing but what `env` makes wrong.
    // Each program started here ends by itself.
    #[allow(clippy::disallowed_methods)]
    fn run(&self, command: &mut Command, env: &Set, more: &[(&str, &str)]) -> Output {
        write(&self.at("token/discord"), "token\n", 0o600);
        let model = format!("#!/bin/sh\ncat > /dev/null\necho '{ANSWER}'\n");
        write(&self.at("tools/model"), &model, 0o755);
        write(&self.at("home/.config/makiba/person.key"), "key\n", 0o600);
        for dir in ["store", "temp"] {
            std::fs::create_dir_all(self.at(dir)).unwrap();
        }
        let model = self.at("tools/model").to_str().unwrap().to_string();
        command
            .current_dir(&self.0)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("TMPDIR", self.at("temp"))
            .env("KUREHA_DB", self.at("store/kureha.db"))
            .env("KUREHA_DISCORD_TOKEN_FILE", self.at("token/discord"))
            .env("KUREHA_PERSON_ID", "1")
            .env("KUREHA_MODEL", json!([model]).to_string())
            .env("KUREHA_MODEL_NO_TOOLS", &model)
            .env("KUREHA_MODEL_NAME", "m1")
            .env(
                "KUREHA_MODEL_PRICES",
                r#"{"m1": {"currency": "USD", "per_call": "0.02"}}"#,
            )
            .env("KUREHA_MONEY_CURRENCY", "USD")
            .env("KUREHA_MONEY_CAP_DAY", "1.00")
            .env("KUREHA_MONEY_CAP_MONTH", "20.00")
            .envs(env)
            .envs(more.iter().copied())
            .output()
            .unwrap()
    }

    /// `right` with the stand-in for the desk as its command, and `name` set to `value`.
    fn set(&self, name: &'static str, value: &str) -> Set {
        let mut set = right();
        let desk = self.desk("desk", WHO);
        set.insert(desk::COMMAND, json!(desk).to_string().into());
        set.insert(name, value.into());
        set
    }
}

#[test]
fn the_bot_starts_with_each_wrong_setting_and_does_its_other_work() {
    if !common::sandbox_gate("the_bot_starts_with_each_wrong_setting_and_does_its_other_work") {
        return;
    }
    let case = Case::new("bot");
    let folder = case.at("outer/desk");
    std::fs::create_dir_all(&folder).unwrap();
    let start = |set: &Set, want: &str| {
        let mut second = Command::new(std::env::current_exe().unwrap());
        second.args(["--exact", "in_a_process_of_its_own", "--nocapture"]);
        let out = case.run(&mut second, set, &[(TRY, "bot")]);
        let said = String::from_utf8_lossy(&out.stdout);
        let came = format!("{CAME}{want}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(said.contains(&came), "{set:?}\n{said}\n{err}");
        assert_eq!(case.runs("desk"), 0, "the outside program was started");
    };
    for (name, value) in WRONG {
        let mut set = case.set(name, value);
        set.insert("KUREHA_DESK_DIR", folder.clone().into());
        start(&set, "model");
    }
    // With no folder the bot has no model, as before (kureha#335).
    start(&case.set(desk::JOB_COST, "0"), "no model");
}

#[test]
fn the_built_program_names_a_wrong_setting_and_goes_on_to_the_next_step() {
    if !common::sandbox_gate("the_built_program_names_a_wrong_setting_and_goes_on_to_the_next_step")
    {
        return;
    }
    let case = Case::new("built");
    // The money caps are read after the isolation, and a wrong one ends the start before it
    // connects to anything.
    let bot = |set: &Set| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kureha"));
        let cap = [("KUREHA_MONEY_CAP_DAY", "much")];
        let out = case.run(command.arg("bot"), set, &cap);
        let said = String::from_utf8(out.stderr).unwrap();
        assert!(!out.status.success(), "the bot started: {said}");
        let last = said.trim_end().lines().last().unwrap();
        assert!(last.contains("KUREHA_MONEY_CAP_DAY"), "{said}");
        assert_eq!(case.runs("desk"), 0, "the outside program was started");
        said
    };
    for (name, value) in WRONG {
        let said = bot(&case.set(name, value));
        let line = said.lines().find(|l| l.contains(OFF));
        let line = line.unwrap_or_else(|| panic!("no line about {name}: {said}"));
        assert!(line.contains(name), "{line}");
        assert!(value.len() < 3 || !line.contains(value), "{line}");
    }
    let said = bot(&case.set(desk::JOB_COST, "1"));
    assert!(!said.contains(OFF), "{said}");
}

// ---- doctor ----

/// The lines of `kureha doctor` about `what`, with `shell` in its environment and `file` in the
/// settings file, if there is one.
fn doctor(case: &Case, shell: &Set, file: Option<&Set>) -> impl Fn(&str) -> Vec<String> + use<> {
    let path = case.at("home/.config/kureha/env");
    let _ = std::fs::remove_file(&path);
    if let Some(file) = file {
        // The value in single quotes, as the settings file reads a JSON text.
        let line = |(k, v): (&&str, &OsString)| format!("{k}='{}'\n", v.to_str().unwrap());
        write(&path, &file.iter().map(line).collect::<String>(), 0o600);
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_kureha"));
    let out = case.run(command.arg("doctor"), shell, &[]);
    let said = String::from_utf8(out.stdout).unwrap();
    move |what| {
        let of_it = |l: &&str| {
            let what = format!("{what}: ");
            l.get(5..).is_some_and(|l| l.starts_with(&what))
        };
        said.lines().filter(of_it).map(String::from).collect()
    }
}

fn starts(lines: &[String], with: &str) -> bool {
    lines.len() == 1 && lines[0].starts_with(with)
}

const LOOK_UPS: &str = "look-ups";

#[test]
fn doctor_names_what_is_wrong_in_the_shell() {
    let case = Case::new("doctor-shell");
    let bare = Set::from([("KUREHA_TEST_UNUSED", "1".into())]);
    // Nothing of look-ups without the command.
    let said = doctor(&case, &Set::new(), Some(&bare));
    assert_eq!(said(LOOK_UPS), Vec::<String>::new());
    let said = doctor(&case, &case.set(desk::JOB_COST, "1"), Some(&bare));
    assert!(starts(&said(LOOK_UPS), "ok   "), "{:?}", said(LOOK_UPS));

    let mut wrong = Vec::new();
    for (name, value) in WRONG {
        let lines = doctor(&case, &case.set(name, value), Some(&bare))(LOOK_UPS);
        // What only the shell lacks is left to the `service` line, which judged a file.
        let mark = if value.is_empty() { "WARN " } else { "FAIL " };
        let repeats = value.len() > 2 && lines.iter().any(|l| l.contains(value));
        if !starts(&lines, mark) || !lines[0].contains(name) || repeats {
            wrong.push(format!("{name}={value}: {lines:?}"));
        }
    }
    // A pair that does not fit is told with its numbers.
    let mut set = case.set(desk::JOB_MINUTES, "43");
    set.insert(desk::STOP_WORK_MINUTES, "42".into());
    let lines = doctor(&case, &set, Some(&bare))(LOOK_UPS);
    if !starts(&lines, "FAIL ") || !lines[0].contains("42") || !lines[0].contains("43") {
        wrong.push(format!("the pair: {lines:?}"));
    }
    assert_eq!(case.runs("desk"), 0, "doctor started the outside program");
    none_wrong(wrong);
}

/// On macOS a `service` line is always there.
#[cfg(target_os = "linux")]
#[test]
fn doctor_fails_for_a_missing_limit_where_no_service_line_decides() {
    let case = Case::new("doctor-alone");
    let said = doctor(&case, &case.set(desk::JOB_COST, ""), None);
    assert_eq!(said("service"), Vec::<String>::new());
    let lines = said(LOOK_UPS);
    assert!(starts(&lines, "FAIL "), "{lines:?}");
    assert!(lines[0].contains(desk::JOB_COST), "{lines:?}");
}

#[test]
fn doctor_judges_the_settings_file_without_its_values() {
    let case = Case::new("doctor-service");
    let mut wrong = Vec::new();
    for (name, value) in WRONG {
        let said = doctor(&case, &Set::new(), Some(&case.set(name, value)));
        let lines = said("service");
        let repeats = value.len() > 2 && lines.iter().any(|l| l.contains(value));
        if !starts(&lines, "FAIL ") || !lines[0].contains(name) || repeats {
            wrong.push(format!("{name}={value}: {lines:?}"));
        }
        // The shell has no command, so it has no line.
        assert_eq!(said(LOOK_UPS), Vec::<String>::new());
    }
    let mut set = case.set(desk::JOB_MINUTES, "4343");
    set.insert(desk::STOP_WORK_MINUTES, "4242".into());
    set.insert(desk::STOP_HOURS, "9999".into());
    let lines = doctor(&case, &Set::new(), Some(&set))("service");
    let numbers = lines
        .iter()
        .any(|l| l.contains("4343") || l.contains("4242"));
    if !starts(&lines, "FAIL ") || !lines[0].contains(desk::STOP_WORK_MINUTES) || numbers {
        wrong.push(format!("the pair: {lines:?}"));
    }
    // A file that is right in this, or has no command, is told nothing of it.
    let good = case.set(desk::JOB_COST, "1");
    for set in [&good, &Set::from([(desk::JOB_COST, "0".into())])] {
        let lines = doctor(&case, &Set::new(), Some(set))("service");
        if lines.iter().any(|l| LIMITS.iter().any(|n| l.contains(n))) {
            wrong.push(format!("{set:?}: {lines:?}"));
        }
    }
    none_wrong(wrong);
}

// ---- the source ----

fn rust_files(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            into.push(path);
        }
    }
}

#[test]
fn one_file_alone_builds_the_outside_programs_command() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    for word in ["\"--desk\"", "\"--folder\"", "\"--wait-hours\""] {
        let naming: Vec<_> = files
            .iter()
            .filter(|f| std::fs::read_to_string(f).unwrap().contains(word))
            .map(|f| f.strip_prefix(&src).unwrap().to_path_buf())
            .collect();
        assert_eq!(naming, [Path::new("gate/desk.rs")], "{word}");
    }
}
