//! kureha#390: each text handed to the outside program ("the desk") has one row that follows it to its
//! end and its real cost. It goes out once at most, a job keeps the limits of its card, one question
//! at a time writes its answer, and the month counts from the rows.
//!
//! The desk is a shell script that prints one of `tests/fixtures/desk/`, which hold what the real one
//! prints; an answer no capture shows is made from one here (`with`). The clock is the test's own, so
//! no case waits for a minute, an hour or a month. No case needs a port.

use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use kureha::bot::desk::{Caller, Limits, Settings, Who};
use kureha::bot::job::{COST, Forgot, HandOver, Held, Jobs, STATE, Stage};
use kureha::bot::no_model::Why;
use kureha::bot::{Children, Log};
use kureha::store;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

const WHO: &str = include_str!("fixtures/desk/who.json");
const WAITING: &str = include_str!("fixtures/desk/ask-waiting.json");
const REFUSED_DESK: &str = include_str!("fixtures/desk/ask-refused-desk.json");
const REFUSED_LIMIT: &str = include_str!("fixtures/desk/ask-refused-limit.json");
const REFUSED_BUSY: &str = include_str!("fixtures/desk/ask-refused-busy.json");
const REFUSED_KEY: &str = include_str!("fixtures/desk/ask-refused-key.json");
const NONE: &str = include_str!("fixtures/desk/show-none.json");
const WORKING: &str = include_str!("fixtures/desk/show-working.json");
const DONE: &str = include_str!("fixtures/desk/show-done.json");
const FAILED: &str = include_str!("fixtures/desk/show-failed-cost.json");
const FORGOTTEN: &str = include_str!("fixtures/desk/show-forgotten.json");
/// The answers to `cancel` for a key the desk never knew, a job that waited, worked or was done.
const CANCEL_NONE: &str = include_str!("fixtures/desk/cancel-none.json");
const CANCEL_WAITING: &str = include_str!("fixtures/desk/cancel-waiting.json");
const CANCEL_WORKING: &str = include_str!("fixtures/desk/cancel-working.json");
const CANCEL_DONE: &str = include_str!("fixtures/desk/cancel-done.json");
const FORGET_WORKING: &str = include_str!("fixtures/desk/forget-working.json");

/// The desk and the folder of the captures.
const D: &str = "0123456789abcdef0123456789abcdef";
const F: &str = "/home/example/.local/share/shirabe";
const OTHER_D: &str = "fedcba9876543210fedcba9876543210";
const OTHER_F: &str = "/home/example/elsewhere";
const TEXT: &str = "A made-up request 調べて";

/// The limit of a job, the month's amount, and the cost the captures name.
const LIMIT: i64 = 1_250_000;
const MONTH: i64 = 3_000_000;
const REAL: i64 = 250_000;

/// The deadline of a call: only a hang reaches it.
const LONG: Duration = Duration::from_secs(120);

/// `answer` with the value at `path` (a JSON pointer) changed.
fn with(answer: &str, path: &str, value: Value) -> String {
    let mut all: Value = serde_json::from_str(answer).unwrap();
    let (parent, name) = path.rsplit_once('/').unwrap();
    let parent = all.pointer_mut(parent).unwrap().as_object_mut().unwrap();
    parent.insert(name.to_string(), value);
    all.to_string()
}

fn not_final(answer: &str) -> String {
    with(answer, "/job/cost_final", json!(false))
}

fn costs(answer: &str, cost: &str) -> String {
    with(answer, "/job/cost", json!(cost))
}

/// A job that waits for the person; no capture shows one.
fn question(answered: Value) -> String {
    let asks = with(WORKING, "/job/state", json!("question"));
    let asks = with(
        &asks,
        "/job/question",
        json!({"id": "q1", "text": "Which tower?"}),
    );
    with(&asks, "/job/answered", answered)
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);
impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

fn limits() -> Limits {
    Limits {
        job_minutes: 7,
        job_cost_micros: LIMIT,
        wait_hours: 5,
        month_cost_micros: MONTH,
        currency: "USD".to_string(),
        stop_work_minutes: 11,
        stop_hours: 13,
    }
}

fn never() -> impl FnMut() -> bool {
    || false
}

/// Waits for what another thread or process does; the count is a hang watchdog.
fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..2400 {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("never: {what}");
}

struct Case {
    root: PathBuf,
    now: Arc<Mutex<Timestamp>>,
    lines: Arc<Lines>,
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Case {
    /// A record that knows the folder F, and the command `desk`.
    fn new(name: &str) -> Case {
        let root = std::env::temp_dir().join(format!("kureha-390-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let case = Case {
            root: root.canonicalize().unwrap(),
            now: Arc::new(Mutex::new("2026-03-15T12:00:00Z".parse().unwrap())),
            lines: Arc::default(),
        };
        store::open(&case.path()).unwrap();
        case.keep(F);
        case.desk("desk");
        case
    }

    fn path(&self) -> PathBuf {
        self.root.join("kureha.db")
    }

    fn db(&self) -> Connection {
        Connection::open(self.path()).unwrap()
    }

    fn sql(&self, text: &str) {
        self.db().execute_batch(text).unwrap();
    }

    /// Writes `folder` down as one the model is refused.
    fn keep(&self, folder: &str) {
        self.db()
            .execute(
                "INSERT INTO desk_folder (account, path, at) VALUES (1, ?1, '2026-01-01T00:00:00Z')",
                [folder],
            )
            .unwrap();
    }

    // ---- the desk ----

    /// The command `name`: it notes each verb it is called with, its arguments and its stdin, and
    /// prints the answer it has for the verb. A verb without an answer fails. One that is held takes
    /// its answer first and prints it once it is let go.
    fn desk(&self, name: &str) -> Vec<String> {
        let dir = self.root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        for (verb, answer) in [
            ("who", WHO),
            ("ask", WAITING),
            ("show", WORKING),
            ("cancel", CANCEL_WAITING),
            ("forget", FORGOTTEN),
        ] {
            std::fs::write(dir.join(verb), answer).unwrap();
        }
        let command = dir.join("desk");
        let text = format!(
            "#!/bin/sh\ncd '{}' || exit 9\necho \"$1\" >> runs\n\
             printf '%s\\0' \"$@\" > \"args-$1\"\ncat > \"stdin-$1\"\n\
             cp \"$1\" now.$$ 2>/dev/null || exit 1\n\
             if mv \"hold-$1\" held.$$ 2>/dev/null; then\n\
             while [ -f held.$$ ]; do sleep 0.02; done\nfi\ncat now.$$\n",
            dir.display()
        );
        std::fs::write(&command, text).unwrap();
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755)).unwrap();
        vec![command.to_str().unwrap().to_string()]
    }

    fn command(&self, name: &str) -> Vec<String> {
        vec![self.root.join(name).join("desk").display().to_string()]
    }

    fn say_by(&self, name: &str, verb: &str, answer: &str) {
        std::fs::write(self.root.join(name).join(verb), answer).unwrap();
    }

    fn say(&self, verb: &str, answer: &str) {
        self.say_by("desk", verb, answer);
    }

    /// From here on the command fails at `verb`.
    fn fail(&self, verb: &str) {
        let _ = std::fs::remove_file(self.root.join("desk").join(verb));
    }

    /// The next `verb` is held.
    fn hold(&self, verb: &str) {
        std::fs::write(self.root.join("desk").join(format!("hold-{verb}")), "").unwrap();
    }

    fn held(&self) -> Vec<PathBuf> {
        let all = std::fs::read_dir(self.root.join("desk")).unwrap();
        all.map(|e| e.unwrap().path())
            .filter(|p| p.file_stem().is_some_and(|s| s == "held"))
            .collect()
    }

    fn wait_held(&self) {
        until("a command is held", || !self.held().is_empty());
    }

    fn release(&self) {
        for held in self.held() {
            std::fs::remove_file(held).unwrap();
        }
    }

    /// How often the command `name` was called with `verb`.
    fn runs_by(&self, name: &str, verb: &str) -> usize {
        let runs = std::fs::read_to_string(self.root.join(name).join("runs")).unwrap_or_default();
        runs.lines().filter(|l| *l == verb).count()
    }

    fn runs(&self, verb: &str) -> usize {
        self.runs_by("desk", verb)
    }

    /// The runs about a job: all but `who`.
    fn asked(&self) -> [usize; 4] {
        ["ask", "show", "cancel", "forget"].map(|verb| self.runs(verb))
    }

    fn args(&self, verb: &str) -> Vec<String> {
        let path = self.root.join("desk").join(format!("args-{verb}"));
        let all = std::fs::read_to_string(path).unwrap();
        let all = all.strip_suffix('\0').unwrap();
        all.split('\0').map(String::from).collect()
    }

    // ---- the jobs ----

    fn on(&self) -> Settings {
        self.on_with(limits())
    }

    fn on_with(&self, limits: Limits) -> Settings {
        let command = self.command("desk");
        Settings::On { command, limits }
    }

    /// The jobs of the record, as a start has them.
    fn jobs(&self) -> Arc<Jobs> {
        self.jobs_with(self.on())
    }

    fn jobs_with(&self, settings: Settings) -> Arc<Jobs> {
        self.jobs_in(settings, TimeZone::UTC)
    }

    fn jobs_in(&self, settings: Settings, zone: TimeZone) -> Arc<Jobs> {
        let caller = Caller::within(self.lines.clone(), LONG);
        let jobs = Jobs::new(&self.path(), settings, zone, caller, self.lines.clone()).unwrap();
        let now = self.now.clone();
        Arc::new(jobs.with_clock(move || *now.lock().unwrap()))
    }

    fn at(&self, time: &str) {
        *self.now.lock().unwrap() = time.parse().unwrap();
    }

    fn later(&self, seconds: i64) {
        *self.now.lock().unwrap() += SignedDuration::from_secs(seconds);
    }

    /// 30 s later, one pass.
    fn next(&self, jobs: &Arc<Jobs>) {
        self.later(30);
        pass(jobs);
    }

    // ---- the rows ----

    fn get(&self, id: i64, column: &str) -> Option<String> {
        let text = format!("SELECT CAST({column} AS TEXT) FROM job WHERE id = ?1");
        self.db().query_row(&text, [id], |r| r.get(0)).unwrap()
    }

    fn is(&self, id: i64, column: &str, value: &str) {
        assert_eq!(self.get(id, column).as_deref(), Some(value), "{column}");
    }

    fn state(&self, id: i64) -> String {
        self.get(id, "state").unwrap()
    }

    /// The cost and whether it is final.
    fn cost(&self, id: i64) -> (i64, bool) {
        let cost = self.get(id, "cost_micros").unwrap().parse().unwrap();
        (cost, self.get(id, "cost_final").unwrap() == "1")
    }

    fn mark(&self, id: i64, column: &str) {
        let now = *self.now.lock().unwrap();
        let text = format!("UPDATE job SET {column} = ?1 WHERE id = ?2");
        self.db()
            .execute(&text, params![now.to_string(), id])
            .unwrap();
    }

    fn handovers(&self) -> i64 {
        let text = "SELECT count(*) FROM handover WHERE account = 1 AND provider = 'desk'
                    AND model IS NULL AND source_table = 'job'";
        self.db().query_row(text, [], |r| r.get(0)).unwrap()
    }

    /// The states the row went to, from its events.
    fn went(&self, id: i64) -> Vec<String> {
        let all = store::events(&self.db(), None).unwrap();
        all.iter()
            .filter(|e| e.kind == STATE && e.reference == format!("job@{id}"))
            .map(|e| {
                let to = e.detail.split(' ').find_map(|w| w.strip_prefix("to="));
                to.unwrap().to_string()
            })
            .collect()
    }

    /// Refuses every write that ends a question, as a full disk would.
    fn refuse_answers(&self) {
        self.sql(
            "CREATE TRIGGER refused BEFORE UPDATE ON job
             WHEN OLD.asked_at IS NOT NULL AND NEW.asked_at IS NULL
             BEGIN SELECT RAISE(ABORT, 'made up'); END;",
        );
    }

    fn take_answers(&self) {
        self.sql("DROP TRIGGER refused;");
    }

    /// A row as an earlier run left it, without a call.
    fn old(&self, state: &str, cost: i64, cost_final: bool, currency: &str, called: &str) -> i64 {
        let db = self.db();
        db.execute(
            "INSERT INTO job (account, key, request, state, made_at, minutes, cost_limit_micros,
                 currency, wait_hours, stop_work_minutes, stop_hours, desk, folder, command,
                 called_at, wait_from, taken, worked_seconds, cost_micros, cost_final, ended_at,
                 asked_no)
             VALUES (1, lower(hex(randomblob(16))), 'old', ?1, ?2, 7, ?3, ?4, 5, 11, 13, ?5, ?6, ?7,
                 ?2, ?2, 1, 0, ?8, ?9, ?2, 0)",
            params![
                state,
                called,
                LIMIT,
                currency,
                D,
                F,
                json!(self.command("desk")).to_string(),
                cost,
                cost_final
            ],
        )
        .unwrap();
        db.last_insert_rowid()
    }
}

fn card(jobs: &Jobs) -> i64 {
    let who = jobs.who().unwrap();
    jobs.make(TEXT, &who).unwrap()
}

fn begin(jobs: &Jobs, id: i64) -> Result<HandOver, Held> {
    let who = jobs.who()?;
    jobs.begin(&Children::new(), id, &who, &mut never())
}

fn hand(jobs: &Jobs, id: i64) -> Stage {
    jobs.finish(begin(jobs, id).unwrap()).unwrap()
}

/// A job the desk took.
fn open(jobs: &Jobs) -> i64 {
    let id = card(jobs);
    assert_eq!(hand(jobs, id), Stage::Open);
    id
}

/// A job whose `ask` failed after its start.
fn unknown(case: &Case, jobs: &Jobs) -> i64 {
    let id = card(jobs);
    case.fail("ask");
    assert_eq!(hand(jobs, id), Stage::Unknown);
    case.say("ask", WAITING);
    id
}

/// One pass, and the end of all its questions.
fn pass(jobs: &Arc<Jobs>) {
    for thread in jobs.pass().unwrap() {
        thread.join().unwrap();
    }
}

fn held(got: Result<HandOver, Held>) -> Held {
    got.err().expect("it was handed over")
}

// ---- what the row holds ----

#[test]
fn a_row_keeps_the_values_of_its_card_and_the_text_goes_out_as_it_is() {
    let case = Case::new("keeps");
    let second = Limits {
        job_minutes: 8,
        job_cost_micros: 1,
        wait_hours: 6,
        currency: "JPY".to_string(),
        stop_work_minutes: 12,
        stop_hours: 14,
        month_cost_micros: 5,
    };
    for limits in [limits(), second] {
        let jobs = case.jobs_with(case.on_with(limits.clone()));
        let id = card(&jobs);
        for (column, value) in [
            ("minutes", limits.job_minutes),
            ("cost_limit_micros", limits.job_cost_micros),
            ("wait_hours", limits.wait_hours),
            ("stop_work_minutes", limits.stop_work_minutes),
            ("stop_hours", limits.stop_hours),
        ] {
            case.is(id, column, &value.to_string());
        }
        case.is(id, "currency", &limits.currency);
        case.is(id, "request", TEXT);
        case.is(id, "state", "offered");
        case.is(id, "desk", D);
        case.is(id, "folder", F);
        case.is(id, "command", &json!(case.command("desk")).to_string());
        assert_eq!(case.get(id, "called_at"), None);
        let key = case.get(id, "key").unwrap();
        assert!(key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()));
    }
    assert_ne!(case.get(1, "key"), case.get(2, "key"));

    // The settings change between the card and the press: the job goes with the card's.
    let other = Limits {
        job_minutes: 9,
        job_cost_micros: 2,
        wait_hours: 9,
        ..limits()
    };
    let jobs = case.jobs_with(case.on_with(other));
    assert_eq!(hand(&jobs, 1), Stage::Open);
    let key = case.get(1, "key").unwrap();
    let want = format!(
        "ask --desk {D} --folder {F} --key {key} \
         --minutes 7 --cost 1.25 --currency USD --wait-hours 5"
    );
    assert_eq!(case.args("ask").join(" "), want);
    let stdin = std::fs::read(case.root.join("desk/stdin-ask")).unwrap();
    assert_eq!(stdin, TEXT.as_bytes());
    assert_eq!(case.handovers(), 1);
    assert_eq!(case.went(1), ["calling", "open"]);
}

#[test]
fn a_refusal_ends_the_row_and_counts_nothing() {
    let moved = |answer| with(answer, "/folder", json!(OTHER_F));
    for (at, (answer, why)) in [
        (REFUSED_DESK.to_string(), "desk"),
        (moved(REFUSED_DESK), "desk"),
        (REFUSED_BUSY.to_string(), "busy"),
        // The card's own desk with another folder: still a refusal (docs/outside-job.md, section 4).
        (moved(REFUSED_BUSY), "busy"),
        (moved(REFUSED_KEY), "key"),
        (moved(REFUSED_LIMIT), "limit"),
    ]
    .into_iter()
    .enumerate()
    {
        let case = Case::new(&format!("refused-{at}"));
        let jobs = case.jobs();
        case.say("ask", &answer);
        let id = card(&jobs);
        assert_eq!(hand(&jobs, id), Stage::Refused, "{answer}");
        case.is(id, "reason", why);
        assert!(case.get(id, "ended_at").is_some());
        assert_eq!(jobs.month(), Ok(0));
        case.later(3600);
        case.next(&jobs);
        assert_eq!(case.asked(), [1, 0, 0, 0]);
        // The place is free again.
        case.say("ask", WAITING);
        open(&jobs);
    }
}

// ---- the crossings: offered ----

#[test]
fn stop_offered() {
    let case = Case::new("stop-offered");
    let jobs = case.jobs();
    let id = card(&jobs);
    let who = jobs.who().unwrap();
    let children = Children::new();
    children.set_open(false);
    let got = jobs.begin(&children, id, &who, &mut never());
    assert_eq!(held(got), Held::Closed);
    children.set_no_model(Why::Unset);
    children.set_open(true);
    let got = jobs.begin(&children, id, &who, &mut never());
    assert_eq!(held(got), Held::NoModel);
    assert_eq!((case.asked(), case.handovers()), ([0; 4], 0));
    assert_eq!(case.state(id), "offered");
}

#[test]
fn resume_offered() {
    let case = Case::new("resume-offered");
    let jobs = case.jobs();
    let id = card(&jobs);
    let who = jobs.who().unwrap();
    // The gate is open again, but a stop came since the press.
    let got = jobs.begin(&Children::new(), id, &who, &mut || true);
    assert_eq!(held(got), Held::Stopped);
    assert_eq!((case.asked(), case.handovers()), ([0; 4], 0));
    assert_eq!(case.state(id), "offered");
}

#[test]
fn forget_before() {
    let case = Case::new("forget-before");
    let jobs = case.jobs();
    for (column, why) in [
        ("forgotten_at", Held::Forgotten),
        ("cancel_asked_at", Held::Cancelled),
    ] {
        let id = card(&jobs);
        case.mark(id, column);
        assert_eq!(held(begin(&jobs, id)), why);
        assert_eq!(case.state(id), "offered");
    }
    assert_eq!((case.asked(), case.handovers()), ([0; 4], 0));
}

#[test]
fn write_offered() {
    let case = Case::new("write-offered");
    let jobs = case.jobs();
    let id = card(&jobs);
    case.sql(
        "CREATE TRIGGER refused BEFORE UPDATE ON job WHEN NEW.state = 'calling'
         BEGIN SELECT RAISE(ABORT, 'made up'); END;",
    );
    assert!(matches!(held(begin(&jobs, id)), Held::Record(_)));
    assert_eq!((case.asked(), case.handovers()), ([0; 4], 0));
    assert_eq!(case.state(id), "offered");
    assert_eq!(case.went(id), [""; 0]);
    case.take_answers();
    assert_eq!(hand(&jobs, id), Stage::Open);
}

#[test]
fn restart_offered() {
    let case = Case::new("restart-offered");
    let id = card(&case.jobs());
    let jobs = case.jobs();
    pass(&jobs);
    case.next(&jobs);
    assert_eq!(case.asked(), [0; 4]);
    assert_eq!(case.state(id), "offered");
    assert_eq!(hand(&jobs, id), Stage::Open);
}

#[test]
fn lost_who() {
    let case = Case::new("lost-who");
    let jobs = case.jobs();
    let id = card(&jobs);
    case.fail("who");
    assert_eq!(held(begin(&jobs, id)), Held::NoAnswer);
    assert_eq!(case.asked(), [0; 4]);
    assert_eq!(case.state(id), "offered");
}

// ---- calling ----

#[test]
fn stop_calling() {
    let case = Case::new("stop-calling");
    let jobs = case.jobs();
    let id = card(&jobs);
    let who = jobs.who().unwrap();
    // No stop at the first look, one immediately before the attempt.
    let mut looks = 0;
    let mut second = || {
        looks += 1;
        looks > 1
    };
    let got = jobs.begin(&Children::new(), id, &who, &mut second);
    assert_eq!(held(got), Held::Stopped);
    assert_eq!(looks, 2);
    assert_eq!(case.runs("ask"), 0);
    assert_eq!(case.state(id), "offered");
    assert_eq!(case.get(id, "called_at"), None);
    assert_eq!(jobs.month(), Ok(0));

    // The gate closes, or the run loses its model, between the commit and the attempt.
    for no_model in [false, true] {
        let children = Children::new();
        let mut looks = 0;
        let mut closes = || {
            looks += 1;
            if looks > 1 && no_model {
                children.set_no_model(Why::Unset);
            } else if looks > 1 {
                children.set_open(false);
            }
            false
        };
        let got = jobs.begin(&children, id, &who, &mut closes);
        assert_eq!(held(got), Held::Stopped);
    }
    assert_eq!(case.runs("ask"), 0);
    // The commit is the point: each try may already have been told to a forget.
    assert_eq!(case.handovers(), 3);

    // After the start it is not called back.
    let children = Children::new();
    let over = jobs.begin(&children, id, &who, &mut never()).unwrap();
    children.set_open(false);
    assert_eq!(jobs.finish(over).unwrap(), Stage::Open);
    assert_eq!(case.runs("ask"), 1);
}

/// macOS starts a file that is open for writing, so the second attempt is Linux's alone.
#[cfg(target_os = "linux")]
#[test]
fn stop_calling_while_the_commands_file_is_busy() {
    let case = Case::new("stop-busy");
    let jobs = case.jobs();
    let id = card(&jobs);
    let who = jobs.who().unwrap();
    let children = Children::new();
    let command = &case.command("desk")[0];
    let mut writer = std::fs::OpenOptions::new().append(true).open(command).ok();
    assert!(writer.is_some());
    let mut looks = 0;
    let mut stops = || {
        looks += 1;
        if looks == 3 {
            // The file can run from here on: only the stop still holds it.
            drop(writer.take());
            children.set_open(false);
        }
        false
    };
    let got = jobs.begin(&children, id, &who, &mut stops);
    assert_eq!(held(got), Held::Stopped);
    assert_eq!((looks, case.runs("ask")), (3, 0));
    assert_eq!(case.state(id), "offered");
}

#[test]
fn a_command_that_does_not_start_leaves_the_card_or_ends_a_marked_row() {
    let case = Case::new("no-start");
    let jobs = case.jobs();
    let who = jobs.who().unwrap();
    let command = case.root.join("desk/desk");
    let gone = case.root.join("desk/gone");
    std::fs::rename(&command, &gone).unwrap();
    let id = card_by(&jobs, &who);
    let got = jobs.begin(&Children::new(), id, &who, &mut never());
    assert_eq!(held(got), Held::NotStarted);
    assert_eq!(case.state(id), "offered");
    for column in ["cancel_asked_at", "forgotten_at"] {
        let id = card_by(&jobs, &who);
        let mut looks = 0;
        let mut marks = || {
            looks += 1;
            if looks == 2 {
                case.mark(id, column);
            }
            false
        };
        let got = jobs.begin(&Children::new(), id, &who, &mut marks);
        assert_eq!(held(got), Held::NotStarted);
        assert_eq!(case.state(id), "not_taken", "{column}");
        assert!(case.get(id, "ended_at").is_some());
    }
    assert_eq!(jobs.month(), Ok(0));
    std::fs::rename(&gone, &command).unwrap();
    assert_eq!(hand(&jobs, id), Stage::Open);
}

fn card_by(jobs: &Jobs, who: &Who) -> i64 {
    jobs.make(TEXT, who).unwrap()
}

#[test]
fn resume_calling() {
    let case = Case::new("resume-calling");
    let jobs = case.jobs();
    let id = card(&jobs);
    let children = Children::new();
    let who = jobs.who().unwrap();
    let over = jobs.begin(&children, id, &who, &mut never()).unwrap();
    children.set_open(false);
    children.set_open(true);
    pass(&jobs);
    assert_eq!(held(begin(&jobs, id)), Held::NotOffered);
    assert_eq!(jobs.finish(over).unwrap(), Stage::Open);
    assert_eq!(case.asked(), [1, 0, 0, 0]);
}

#[test]
fn forget_calling() {
    let case = Case::new("forget-calling");
    for (at, answer) in [WAITING, DONE].into_iter().enumerate() {
        let jobs = case.jobs();
        case.say("ask", answer);
        case.say("cancel", CANCEL_WORKING);
        let id = card(&jobs);
        let over = begin(&jobs, id).unwrap();
        case.mark(id, "cancel_asked_at");
        case.mark(id, "forgotten_at");
        let stage = jobs.finish(over).unwrap();
        assert_eq!(case.get(id, "page"), None);
        if answer == DONE {
            assert_eq!(stage, Stage::Cancelled);
            assert_eq!(case.went(id), ["calling", "cancelled"]);
            assert_eq!(case.cost(id), (REAL, true));
        } else {
            // The cancel follows at once.
            assert_eq!(stage, Stage::Unknown);
            pass(&jobs);
            assert_eq!(case.went(id), ["calling", "unknown", "cancelled"]);
        }
        assert_eq!((case.runs("ask"), case.runs("cancel")), (at + 1, 1));
        case.sql("UPDATE job SET cost_final = 1;");
    }
}

#[test]
fn write_calling() {
    let case = Case::new("write-calling");
    let jobs = case.jobs();
    let id = card(&jobs);
    let over = begin(&jobs, id).unwrap();
    case.refuse_answers();
    assert!(jobs.finish(over).is_err());
    case.take_answers();
    case.later(59);
    pass(&jobs);
    assert_eq!((case.state(id).as_str(), case.runs("show")), ("calling", 0));
    case.later(1);
    pass(&jobs);
    assert_eq!(case.went(id), ["calling", "unknown", "open"]);
    assert_eq!(case.asked(), [1, 1, 0, 0]);
}

#[test]
fn restart_calling() {
    let case = Case::new("restart-calling");
    let id = card(&case.jobs());
    drop(begin(&case.jobs(), id).unwrap());
    let jobs = case.jobs();
    case.later(59);
    pass(&jobs);
    assert_eq!((case.state(id).as_str(), case.runs("show")), ("calling", 0));
    assert_eq!(jobs.month(), Ok(LIMIT));
    case.later(1);
    pass(&jobs);
    assert_eq!(case.state(id), "open");
    assert_eq!(case.went(id), ["calling", "unknown", "open"]);
    assert!(case.runs("ask") <= 1);
}

#[test]
fn lost_ask() {
    let case = Case::new("lost-ask");
    for answer in [None, Some(""), Some(WHO), Some(NONE)] {
        let jobs = case.jobs();
        let id = card(&jobs);
        match answer {
            Some(answer) => case.say("ask", answer),
            None => case.fail("ask"),
        }
        assert_eq!(hand(&jobs, id), Stage::Unknown, "{answer:?}");
        assert_eq!(jobs.month(), Ok(LIMIT));
        case.sql("DELETE FROM job;");
    }
    assert_eq!(case.runs("ask"), 4);
}

// ---- unknown and open ----

/// A stop, a resume and settings that are off hold back no `show` and no `cancel`.
#[test]
fn stop_follows() {
    let case = Case::new("stop-follows");
    let jobs = case.jobs();
    let children = Children::new();
    let who = jobs.who().unwrap();
    let id = card(&jobs);
    let over = jobs.begin(&children, id, &who, &mut never()).unwrap();
    jobs.finish(over).unwrap();
    children.set_open(false);
    case.say("show", &not_final(DONE));
    case.next(&jobs);
    assert_eq!(case.state(id), "done");
    case.say("show", DONE);
    case.next(&jobs);
    assert_eq!(case.cost(id), (REAL, true));
}

#[test]
fn resume_follows() {
    let case = Case::new("resume-follows");
    let jobs = case.jobs();
    let children = Children::new();
    let who = jobs.who().unwrap();
    let id = card(&jobs);
    let over = jobs.begin(&children, id, &who, &mut never()).unwrap();
    jobs.finish(over).unwrap();
    case.next(&jobs);
    children.set_open(false);
    children.set_open(true);
    pass(&jobs);
    assert_eq!(case.asked(), [1, 1, 0, 0]);
    assert_eq!(case.state(id), "open");
}

#[test]
fn a_missing_job_is_closed_from_60_seconds_on() {
    for (answer, ends) in [(CANCEL_NONE, "not_taken"), (CANCEL_WAITING, "cancelled")] {
        let case = Case::new(&format!("missing-{ends}"));
        let jobs = case.jobs();
        case.say("show", NONE);
        case.say("cancel", answer);
        let id = unknown(&case, &jobs);
        case.later(59);
        pass(&jobs);
        assert_eq!(case.state(id), "unknown");
        assert_eq!(case.get(id, "cancel_asked_at"), None);
        // A question that begins at 60 s, by a run that remembers none before.
        case.later(1);
        let jobs = case.jobs();
        pass(&jobs);
        case.is(id, "cancel_why", "missing");
        assert_eq!(case.state(id), "unknown");
        assert_eq!(case.runs("cancel"), 0);
        assert_eq!(jobs.month(), Ok(LIMIT));
        pass(&jobs);
        assert_eq!(case.state(id), ends);
        assert_eq!(case.asked(), [1, 2, 1, 0]);
        assert_eq!(jobs.month(), Ok(0));
        // Final: nothing is asked any more.
        case.next(&jobs);
        assert_eq!(case.asked(), [1, 2, 1, 0]);
    }
}

#[test]
fn the_60_seconds_are_counted_to_the_questions_begin() {
    let case = Case::new("began");
    let jobs = case.jobs();
    case.say("show", NONE);
    let id = unknown(&case, &jobs);
    case.later(59);
    case.hold("show");
    let asking = jobs.pass().unwrap();
    case.wait_held();
    case.later(20);
    case.release();
    for thread in asking {
        thread.join().unwrap();
    }
    assert_eq!(case.get(id, "cancel_asked_at"), None);
    case.next(&jobs);
    case.is(id, "cancel_why", "missing");
}

/// The desk keeps its keys: an `ask` that arrives after the closing `cancel` is refused.
#[test]
fn a_late_ask_after_the_closing_cancel_makes_no_job() {
    let case = Case::new("late-ask");
    let jobs = case.jobs();
    let id = card(&jobs);
    case.say("show", NONE);
    case.say("cancel", CANCEL_NONE);
    case.say("ask", REFUSED_KEY);
    case.hold("ask");
    let over = begin(&jobs, id).unwrap();
    case.wait_held();
    case.later(60);
    pass(&jobs);
    pass(&jobs);
    assert_eq!(case.state(id), "not_taken");
    case.release();
    assert_eq!(jobs.finish(over).unwrap(), Stage::NotTaken);
    assert_eq!(case.went(id), ["calling", "unknown", "not_taken"]);
    assert_eq!(case.asked(), [1, 1, 1, 0]);
}

#[test]
fn forget_unknown() {
    for (answer, ends) in [
        (CANCEL_NONE, "not_taken"),
        (CANCEL_WAITING, "cancelled"),
        (CANCEL_DONE, "cancelled"),
    ] {
        for column in ["cancel_asked_at", "forgotten_at"] {
            let case = Case::new(&format!("forget-unknown-{column}-{}", answer.len()));
            let jobs = case.jobs();
            let id = unknown(&case, &jobs);
            case.mark(id, column);
            // Neither answer ends it: asked again. After a `working` the job is known as taken.
            let second = if ends == "not_taken" { "" } else { WORKING };
            for open in [NONE, second] {
                case.say("cancel", open);
                case.next(&jobs);
                assert_eq!(case.state(id), "unknown");
            }
            case.say("cancel", answer);
            case.next(&jobs);
            assert_eq!(case.state(id), ends);
            assert_eq!(case.get(id, "page"), None);
            assert_eq!(case.asked(), [1, 0, 3, 0]);
        }
    }
}

#[test]
fn write_unknown() {
    let case = Case::new("write-unknown");
    let jobs = case.jobs();
    let id = unknown(&case, &jobs);
    case.refuse_answers();
    case.next(&jobs);
    assert_eq!(case.state(id), "unknown");
    case.take_answers();
    case.next(&jobs);
    assert_eq!(case.state(id), "open");
}

#[test]
fn restart_unknown() {
    let case = Case::new("restart-unknown");
    let id = unknown(&case, &case.jobs());
    case.mark(id, "cancel_asked_at");
    let jobs = case.jobs();
    pass(&jobs);
    assert_eq!(case.state(id), "cancelled");
    assert_eq!(case.asked(), [1, 0, 1, 0]);
}

#[test]
fn lost_unknown() {
    let case = Case::new("lost-unknown");
    let jobs = case.jobs();
    let id = unknown(&case, &jobs);
    let not_ours = |answer| with(answer, "/desk", json!(OTHER_D));
    // Another desk's `none`, and one that contradicts itself, say nothing about the job.
    for answer in [
        String::new(),
        not_ours(NONE),
        not_ours(DONE),
        with(NONE, "/job/answered", json!("q1")),
        with(NONE, "/job/worked_seconds", json!(1)),
    ] {
        case.say("show", &answer);
        case.later(60);
        pass(&jobs);
        assert_eq!(case.state(id), "unknown", "{answer}");
        assert_eq!(case.get(id, "cancel_asked_at"), None, "{answer}");
    }
    case.mark(id, "cancel_asked_at");
    for answer in [String::new(), not_ours(CANCEL_WAITING)] {
        case.say("cancel", &answer);
        case.next(&jobs);
        assert_eq!(case.state(id), "unknown", "{answer}");
    }
    assert_eq!(case.runs("cancel"), 2);
}

#[test]
fn an_open_job_is_followed_to_its_end() {
    let gone = |id: &str| id.to_string();
    for (at, (answer, went, reason)) in [
        (gone(DONE), "done", None),
        (gone(FAILED), "failed", Some("cost")),
        (gone(CANCEL_WAITING), "cancelled", None),
        (gone(FORGOTTEN), "cancelled", None),
        (gone(NONE), "failed", Some("gone")),
    ]
    .into_iter()
    .enumerate()
    {
        for was_open in [true, false] {
            if !was_open && answer == NONE {
                continue;
            }
            let case = Case::new(&format!("followed-{at}-{was_open}"));
            let jobs = case.jobs();
            let id = if was_open {
                open(&jobs)
            } else {
                unknown(&case, &jobs)
            };
            case.say("show", &answer);
            case.next(&jobs);
            assert_eq!(case.state(id), went);
            assert_eq!(case.get(id, "reason").as_deref(), reason);
            let page = (went == "done").then_some("A tower with a light.");
            let kept = case.get(id, "page");
            assert_eq!(kept.as_deref().and_then(|p| p.lines().next()), page);
            // A job that ended before it was seen under way goes through `open`.
            let states = case.went(id);
            let through = matches!(went, "done" | "failed");
            assert_eq!(states.contains(&"open".to_string()), was_open || through);
            assert_eq!(states.last().unwrap(), went);
            if answer == NONE {
                assert_eq!(case.cost(id), (0, false));
                assert_eq!(jobs.month(), Ok(LIMIT));
            }
        }
    }
}

#[test]
fn an_odd_answer_is_read_for_what_is_not_in_doubt() {
    // A failed job that carries a page: failed, and the page is dropped.
    let case = Case::new("odd");
    let jobs = case.jobs();
    let id = open(&jobs);
    case.say("show", &with(FAILED, "/job/page", json!("A page")));
    case.next(&jobs);
    assert_eq!(case.state(id), "failed");
    case.is(id, "reason", "cost");
    assert_eq!(case.get(id, "page"), None);
    assert_eq!(case.cost(id), (1_010_000, true));
    // A question that names an answer that was taken: under way, with its numbers.
    let id = unknown(&case, &jobs);
    case.say("show", &question(json!("q0")));
    case.next(&jobs);
    assert_eq!(case.state(id), "open");
    assert_eq!(case.cost(id), (REAL, false));
    case.say("show", &costs(&question(json!("q1")), "0.50"));
    case.next(&jobs);
    assert_eq!(case.state(id), "open");
    assert_eq!(case.cost(id), (500_000, false));
    case.is(id, "worked_seconds", "7");
}

#[test]
fn forget_open() {
    let case = Case::new("forget-open");
    let jobs = case.jobs();
    let id = open(&jobs);
    case.mark(id, "cancel_asked_at");
    case.mark(id, "forgotten_at");
    case.say("cancel", CANCEL_DONE);
    case.next(&jobs);
    assert_eq!(case.state(id), "cancelled");
    assert_eq!(case.get(id, "page"), None);
    assert_eq!(case.cost(id), (REAL, true));
    assert_eq!(case.asked(), [1, 0, 1, 0]);
}

#[test]
fn write_open() {
    let case = Case::new("write-open");
    let jobs = case.jobs();
    let id = open(&jobs);
    case.say("show", DONE);
    case.refuse_answers();
    case.next(&jobs);
    assert_eq!(case.state(id), "open");
    assert_eq!((case.cost(id), case.get(id, "page")), ((0, false), None));
    case.take_answers();
    // Its own question has ended, so the next one does not wait for the 90 s.
    case.next(&jobs);
    assert_eq!(case.went(id), ["calling", "open", "done"]);
    assert_eq!(case.runs("show"), 2);
}

#[test]
fn restart_open() {
    let case = Case::new("restart-open");
    let id = open(&case.jobs());
    case.say("show", DONE);
    pass(&case.jobs());
    assert_eq!(case.state(id), "done");
}

#[test]
fn lost_open() {
    let case = Case::new("lost-open");
    let jobs = case.jobs();
    let id = open(&jobs);
    for answer in [
        String::new(),
        with(NONE, "/job/answered", json!("q1")),
        with(NONE, "/job/worked_seconds", json!(1)),
        with(FAILED, "/job/reason", json!("a reason the desk made up")),
    ] {
        case.say("show", &answer);
        case.next(&jobs);
        assert_eq!(case.state(id), "open", "{answer}");
    }
    assert_eq!(jobs.month(), Ok(LIMIT));
    let second = card(&jobs);
    assert_eq!(held(begin(&jobs, second)), Held::Busy);
}

#[test]
fn a_cancel_that_did_not_end_the_job_brings_its_numbers() {
    let case = Case::new("cancel-numbers");
    let jobs = case.jobs();
    let id = open(&jobs);
    case.mark(id, "cancel_asked_at");
    case.say("cancel", &costs(WORKING, "1.75"));
    case.next(&jobs);
    assert_eq!(case.state(id), "open");
    assert!(case.get(id, "cancel_asked_at").is_some());
    assert_eq!(jobs.month(), Ok(1_750_000));
    case.say("cancel", CANCEL_WORKING);
    case.next(&jobs);
    assert_eq!(case.state(id), "cancelled");
}

// ---- a mark set while a question runs ----

#[test]
fn a_mark_set_while_a_question_runs_wins() {
    for column in ["cancel_asked_at", "forgotten_at"] {
        for was_open in [true, false] {
            for (at, (answer, ends)) in [
                (DONE, Some("cancelled")),
                (FAILED, Some("cancelled")),
                (WORKING, None),
                (NONE, None),
            ]
            .into_iter()
            .enumerate()
            {
                let what = format!("{column}-{was_open}-{at}");
                let case = Case::new(&format!("mark-{what}"));
                let jobs = case.jobs();
                let id = if was_open {
                    open(&jobs)
                } else {
                    unknown(&case, &jobs)
                };
                let before = case.state(id);
                case.say("show", answer);
                case.hold("show");
                // Late enough for a `none` to close the row, were it not marked.
                case.later(60);
                let asking = jobs.pass().unwrap();
                case.wait_held();
                case.mark(id, column);
                case.release();
                for thread in asking {
                    thread.join().unwrap();
                }
                assert_eq!(case.get(id, "page"), None, "{what}");
                assert_eq!(case.get(id, "cancel_why"), None, "{what}");
                assert_eq!(case.state(id), ends.unwrap_or(&before), "{what}");
                assert_eq!(case.runs("cancel"), 0, "{what}");
                // The cancel is the next question, at once.
                pass(&jobs);
                assert_eq!(case.runs("cancel"), usize::from(ends.is_none()), "{what}");
                assert_eq!(case.state(id), "cancelled", "{what}");
                assert_eq!(case.runs("show"), 1, "{what}");
            }
        }
    }
}

// ---- ended ----

#[test]
fn forget_ended() {
    let case = Case::new("forget-ended");
    let jobs = case.jobs();
    let id = open(&jobs);
    case.say("show", &not_final(DONE));
    case.next(&jobs);
    case.mark(id, "forgotten_at");
    case.sql("UPDATE job SET page = NULL;");
    case.say("show", &costs(DONE, "0.75"));
    case.next(&jobs);
    assert_eq!(case.state(id), "done");
    assert_eq!(case.get(id, "page"), None);
    assert_eq!(case.cost(id), (750_000, true));
}

#[test]
fn write_ended() {
    let case = Case::new("write-ended");
    let jobs = case.jobs();
    let id = case.old("done", REAL, false, "USD", "2026-03-15T11:59:00Z");
    case.say("show", DONE);
    case.refuse_answers();
    pass(&jobs);
    assert_eq!(jobs.month(), Ok(LIMIT));
    case.take_answers();
    case.next(&jobs);
    assert_eq!(case.cost(id), (REAL, true));
    assert_eq!(jobs.month(), Ok(REAL));
}

#[test]
fn restart_ended() {
    let case = Case::new("restart-ended");
    let id = case.old("failed", 0, false, "USD", "2026-03-15T00:00:00Z");
    case.say("show", FAILED);
    pass(&case.jobs());
    assert_eq!(case.cost(id), (1_010_000, true));
}

#[test]
fn lost_ended() {
    let case = Case::new("lost-ended");
    let jobs = case.jobs();
    let id = case.old("cancelled", 1_500_000, false, "USD", "2026-03-15T11:59:00Z");
    // Neither a failure nor a desk that no longer knows the job lowers what it counts with.
    for answer in ["", NONE, CANCEL_NONE] {
        case.say("show", answer);
        case.next(&jobs);
        assert_eq!(case.cost(id), (1_500_000, false), "{answer}");
        assert_eq!(jobs.month(), Ok(1_500_000));
    }
    assert_eq!(case.state(id), "cancelled");
}

#[test]
fn an_ended_job_is_asked_about_every_30_seconds_for_an_hour_and_then_hourly() {
    let case = Case::new("hourly");
    let jobs = case.jobs();
    case.old("done", REAL, false, "USD", "2026-03-15T12:00:00Z");
    pass(&jobs);
    for (later, runs) in [
        (29, 1),
        (1, 2),
        (3540, 3),
        // An hour after its end: from here on once an hour.
        (30, 3),
        (3569, 3),
        (1, 4),
        (3599, 4),
        (1, 5),
    ] {
        case.later(later);
        pass(&jobs);
        assert_eq!(case.runs("show"), runs, "after {later} s more");
    }
}

#[test]
fn at_rest() {
    let case = Case::new("at-rest");
    let march = "2026-03-15T11:00:00Z";
    let ids = [
        case.old("done", REAL, true, "USD", march),
        case.old("failed", REAL, true, "USD", march),
        case.old("cancelled", REAL, true, "USD", march),
        case.old("dismissed", 0, false, "USD", march),
        case.old("refused", 0, false, "USD", march),
        case.old("not_taken", 0, false, "USD", march),
    ];
    let states = || ids.map(|id| (case.state(id), case.cost(id)));
    let before = states();
    let marks: [fn(&Case, i64); 2] = [
        |case, id| case.mark(id, "cancel_asked_at"),
        |case, id| case.mark(id, "forgotten_at"),
    ];
    for mark in marks {
        // Each time a new start, so that nothing is remembered.
        let jobs = case.jobs();
        pass(&jobs);
        case.later(3600);
        pass(&jobs);
        ids.iter().for_each(|id| mark(&case, *id));
    }
    pass(&case.jobs());
    assert_eq!(case.asked(), [0; 4]);
    assert_eq!(states(), before);
}

#[test]
fn hanging_questions_about_ended_jobs_hold_up_no_other() {
    let case = Case::new("hanging");
    let hangs = case.desk("hangs");
    let hang = format!(
        "#!/bin/sh\ncd '{}' || exit 9\necho \"$1\" >> runs\nwhile [ ! -f go ]; do sleep 0.05; done\n",
        case.root.join("hangs").display()
    );
    std::fs::write(&hangs[0], hang).unwrap();
    // Look-ups are not set, so each row goes by its own command.
    let jobs = case.jobs_with(Settings::Unset);
    for _ in 0..7 {
        let id = case.old("done", 0, false, "USD", "2026-03-15T11:59:00Z");
        let command = json!(hangs).to_string();
        let set = "UPDATE job SET command = ?1 WHERE id = ?2";
        case.db().execute(set, params![command, id]).unwrap();
    }
    let answers = case.old("done", 0, false, "USD", "2026-03-15T11:59:00Z");
    let more = case.old("done", 0, false, "USD", "2026-03-15T11:59:00Z");
    let under_way = case.old("open", 0, false, "USD", "2026-03-15T11:59:00Z");
    case.mark(under_way, "cancel_asked_at");
    case.say("show", &not_final(DONE));

    let mut threads = jobs.pass().unwrap();
    // The job under way and eight ended rows, one more waits for its turn.
    assert_eq!(threads.len(), 9);
    until("the cancel arrives", || {
        case.state(under_way) == "cancelled"
    });
    until("the ended one answers", || case.cost(answers).0 == REAL);
    assert_eq!(case.cost(more).0, 0);
    until("a place is free", || {
        threads.iter().filter(|t| t.is_finished()).count() == 2
    });
    threads.extend(jobs.pass().unwrap());
    until("its turn comes", || case.cost(more).0 == REAL);
    let runs = case.runs("show");
    until("a place is free", || {
        threads.iter().filter(|t| t.is_finished()).count() == 3
    });
    case.later(30);
    threads.extend(jobs.pass().unwrap());
    until("it is asked again 30 s later", || case.runs("show") > runs);
    // The seven did run all the while, each once.
    until("the others hang", || case.runs_by("hangs", "show") == 7);
    std::fs::write(case.root.join("hangs/go"), "").unwrap();
    for thread in threads {
        thread.join().unwrap();
    }
}

// ---- one question at a time ----

#[test]
fn two_hand_overs_of_one_row_make_one_ask() {
    let case = Case::new("two-hands");
    let both = [case.jobs(), case.jobs()];
    let id = card(&both[0]);
    let who = both[0].who().unwrap();
    let start = Barrier::new(2);
    let got: Vec<Result<Stage, Held>> = std::thread::scope(|s| {
        let threads = both.each_ref().map(|jobs| {
            s.spawn(|| {
                start.wait();
                let over = jobs.begin(&Children::new(), id, &who, &mut never())?;
                Ok(jobs.finish(over).unwrap())
            })
        });
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(got.contains(&Ok(Stage::Open)), "{got:?}");
    assert!(got.contains(&Err(Held::NotOffered)), "{got:?}");
    assert_eq!((case.runs("ask"), case.handovers()), (1, 1));
}

#[test]
fn a_second_kureha_leaves_a_call_alone_and_both_follow_the_job() {
    let case = Case::new("two-follow");
    let (a, b) = (case.jobs(), case.jobs());
    let id = card(&a);
    case.hold("ask");
    let over = begin(&a, id).unwrap();
    case.wait_held();
    case.later(59);
    pass(&b);
    assert_eq!(case.state(id), "calling");
    assert_eq!(case.asked(), [1, 0, 0, 0]);
    case.release();
    assert_eq!(a.finish(over).unwrap(), Stage::Open);
    pass(&a);
    pass(&b);
    case.say("show", DONE);
    case.later(30);
    pass(&a);
    pass(&b);
    assert_eq!(case.went(id), ["calling", "open", "done"]);
    assert_eq!(case.runs("ask"), 1);
    let events = store::events(&case.db(), None).unwrap();
    // The cost was seen to change twice: 0.25, and then as final.
    assert_eq!(events.iter().filter(|e| e.kind == COST).count(), 2);
}

#[test]
fn an_answer_that_comes_too_late_is_dropped_whole() {
    for (at, late) in [
        costs(WORKING, "0.10"),
        costs(DONE, "0.10"),
        NONE.to_string(),
    ]
    .into_iter()
    .enumerate()
    {
        let case = Case::new(&format!("too-late-{at}"));
        let newer = case.desk("newer");
        case.say_by("newer", "show", &costs(WORKING, "0.75"));
        let a = case.jobs();
        let id = open(&a);
        case.say("show", &late);
        case.hold("show");
        case.later(30);
        let asking = a.pass().unwrap();
        case.wait_held();

        // Another kureha, by another command, waits while the question may still run.
        let limits = limits();
        let b = case.jobs_with(Settings::On {
            command: newer.clone(),
            limits,
        });
        case.later(89);
        pass(&b);
        assert_eq!(case.runs_by("newer", "show"), 0);
        case.later(1);
        pass(&b);
        assert_eq!(case.runs_by("newer", "show"), 1);
        assert_eq!(case.cost(id), (750_000, false));

        case.release();
        for thread in asking {
            thread.join().unwrap();
        }
        assert_eq!(case.state(id), "open");
        assert_eq!(case.cost(id), (750_000, false));
        assert_eq!(case.get(id, "page"), None);
        case.is(id, "command", &json!(newer).to_string());

        // With no command set, a cancel and a forget reach the desk by the newer one.
        case.mark(id, "cancel_asked_at");
        case.mark(id, "forgotten_at");
        let unset = case.jobs_with(Settings::Unset);
        pass(&unset);
        assert_eq!(case.state(id), "cancelled");
        assert_eq!(unset.forget(id).unwrap(), Forgot::Done);
        let runs = ["cancel", "forget"].map(|verb| case.runs_by("newer", verb));
        assert_eq!((runs, case.asked()), ([1, 1], [1, 1, 0, 0]));
    }
}

#[test]
fn a_question_a_crash_cut_off_keeps_its_row_90_seconds_or_until_the_clock_goes_back() {
    let case = Case::new("cut-off");
    let id = open(&case.jobs());
    case.mark(id, "asked_at");
    let jobs = case.jobs();
    case.later(89);
    pass(&jobs);
    assert_eq!(case.runs("show"), 0);
    case.later(1);
    pass(&jobs);
    assert_eq!(case.runs("show"), 1);
    case.mark(id, "asked_at");
    case.later(-3600);
    pass(&jobs);
    assert_eq!(case.runs("show"), 2);
}

#[test]
fn an_ask_that_answers_after_its_row_went_on_changes_nothing() {
    for late in [DONE, WAITING, REFUSED_KEY] {
        for ended in [false, true] {
            let case = Case::new(&format!("late-{}-{ended}", late.len()));
            let (a, b) = (case.jobs(), case.jobs());
            let id = card(&a);
            case.say("ask", late);
            let over = begin(&a, id).unwrap();
            case.later(60);
            case.say("show", if ended { DONE } else { WORKING });
            pass(&b);
            let stage = if ended { Stage::Done } else { Stage::Open };
            let before = (case.went(id), case.cost(id), case.get(id, "page"));
            assert_eq!(a.finish(over).unwrap(), stage);
            assert_eq!((case.went(id), case.cost(id), case.get(id, "page")), before);
            case.say("show", DONE);
            case.next(&b);
            assert_eq!(case.state(id), "done");
            assert_eq!(case.cost(id), (REAL, true));
            // The one place is free again.
            case.say("ask", WAITING);
            open(&a);
        }
    }
}

// ---- a clock that is set back ----

#[test]
fn a_clock_set_back_over_the_start_of_a_month_keeps_no_row_and_moves_none() {
    for calling in [true, false] {
        let case = Case::new(&format!("clock-{calling}"));
        case.say("show", NONE);
        case.say("cancel", CANCEL_NONE);
        case.at("2026-03-01T00:30:00Z");
        let jobs = case.jobs();
        let id = if calling {
            let id = card(&jobs);
            drop(begin(&jobs, id).unwrap());
            id
        } else {
            unknown(&case, &jobs)
        };
        let called = case.get(id, "called_at");
        case.at("2026-02-28T23:50:00Z");
        pass(&jobs);
        assert_eq!(jobs.month(), Ok(LIMIT), "in the month before");
        let jobs = case.jobs();
        case.later(59);
        pass(&jobs);
        assert_eq!(case.get(id, "cancel_asked_at"), None);
        assert_eq!(case.state(id), if calling { "calling" } else { "unknown" });
        // The clock is put right for a look at the month, and goes on where it was.
        case.at("2026-03-01T01:00:00Z");
        assert_eq!(jobs.month(), Ok(LIMIT), "in its own month");
        case.at("2026-02-28T23:51:00Z");
        let jobs = case.jobs();
        pass(&jobs);
        case.is(id, "cancel_why", "missing");
        pass(&jobs);
        assert_eq!(case.state(id), "not_taken");
        assert_eq!(case.get(id, "called_at"), called);
        assert_eq!(jobs.month(), Ok(0));
    }
}

// ---- the month ----

#[test]
fn each_state_counts_as_the_table_says() {
    let case = Case::new("counts");
    let jobs = case.jobs();
    let (low, high) = (REAL, 2_000_000);
    let march = "2026-03-02T00:00:00Z";
    for (state, cost, cost_final, counts) in [
        ("offered", high, false, 0),
        ("dismissed", high, false, 0),
        ("refused", high, false, 0),
        ("not_taken", high, false, 0),
        ("calling", 0, false, LIMIT),
        ("unknown", low, false, LIMIT),
        ("open", low, false, LIMIT),
        ("open", high, false, high),
        ("done", low, true, low),
        ("failed", high, true, high),
        ("cancelled", 0, true, 0),
        ("done", low, false, LIMIT),
        ("failed", high, false, high),
        ("cancelled", low, false, LIMIT),
    ] {
        case.old(state, cost, cost_final, "USD", march);
        assert_eq!(jobs.month(), Ok(counts), "{state} {cost} {cost_final}");
        case.sql("DELETE FROM job;");
    }
}

#[test]
fn a_job_belongs_to_the_local_month_of_its_hand_over() {
    let case = Case::new("local-month");
    case.at("2026-03-01T00:00:00Z");
    // March began nine hours ago there, and has not begun in the other.
    let east = TimeZone::fixed(jiff::tz::offset(9));
    let west = TimeZone::fixed(jiff::tz::offset(-9));
    case.old("done", 1, true, "USD", "2026-02-28T14:59:59Z");
    case.old("done", 10, true, "USD", "2026-02-28T15:00:00Z");
    case.old("done", 100, true, "USD", "2026-02-01T08:59:59Z");
    assert_eq!(case.jobs_in(case.on(), east).month(), Ok(10));
    assert_eq!(case.jobs_in(case.on(), west).month(), Ok(11));
}

#[test]
fn a_job_goes_out_only_when_its_whole_limit_fits_in_the_month() {
    let case = Case::new("fits");
    let month = |month_cost_micros| {
        case.jobs_with(case.on_with(Limits {
            month_cost_micros,
            ..limits()
        }))
    };
    let at = "2026-03-02T00:00:00Z";
    let first = case.old("done", REAL, false, "USD", at);
    let id = card(&month(MONTH));
    // The first one counts with its limit until its cost is final.
    assert_eq!(held(begin(&month(2 * LIMIT - 1), id)), Held::Month);
    let set = "UPDATE job SET cost_final = 1 WHERE id = ?1";
    case.db().execute(set, [first]).unwrap();
    assert_eq!(held(begin(&month(LIMIT + REAL - 1), id)), Held::Month);
    assert_eq!((case.runs("ask"), case.handovers()), (0, 0));
    assert_eq!(hand(&month(LIMIT + REAL), id), Stage::Open);

    // While it is under way another does not go, and once it ended for less it does.
    let jobs = month(2 * LIMIT);
    let second = card(&jobs);
    assert_eq!(held(begin(&jobs, second)), Held::Busy);
    case.say("show", DONE);
    pass(&jobs);
    assert_eq!(hand(&jobs, second), Stage::Open);
}

#[test]
fn a_sum_too_large_to_reckon_with_does_not_fit() {
    let case = Case::new("overflow");
    let jobs = case.jobs_with(case.on_with(Limits {
        month_cost_micros: i64::MAX,
        ..limits()
    }));
    let at = "2026-03-02T00:00:00Z";
    case.old("done", i64::MAX - LIMIT + 1, true, "USD", at);
    let id = card(&jobs);
    assert_eq!(held(begin(&jobs, id)), Held::Month);
    case.old("done", LIMIT, true, "USD", at);
    assert_eq!(held(begin(&jobs, id)), Held::Month);
    assert_eq!(jobs.month(), Err(Held::Month));
    assert_eq!(case.runs("ask"), 0);
}

#[test]
fn only_the_currency_set_now_counts_and_a_broken_setting_starts_no_month_anew() {
    let case = Case::new("currency");
    let usd = case.jobs();
    let id = open(&usd);
    let yen = case.jobs_with(case.on_with(Limits {
        currency: "JPY".to_string(),
        ..limits()
    }));
    assert_eq!(yen.month(), Ok(0));
    // Ends while the settings are wrong: its cost goes into its row all the same.
    let off = Settings::Off {
        command: Some(case.command("desk")),
        causes: Vec::new(),
    };
    let off = case.jobs_with(off);
    assert_eq!(off.month(), Err(Held::Off));
    case.say("show", DONE);
    case.next(&off);
    assert_eq!(case.cost(id), (REAL, true));
    let card_in_usd = card(&usd);
    case.say("who", &with(WHO, "/most/currency", json!("USD")));
    assert_eq!(held(begin(&yen, card_in_usd)), Held::OtherCurrency);
    assert_eq!(case.jobs().month(), Ok(REAL));
}

// ---- what is compared before the hand-over ----

#[test]
fn a_desk_that_is_not_the_cards_or_offers_less_gets_no_text() {
    let case = Case::new("compared");
    let jobs = case.jobs();
    case.keep("/home/example/another-kept-one");
    let id = card(&jobs);
    for (path, value, why) in [
        ("/desk", json!(OTHER_D), Held::OtherDesk),
        ("/folder", json!(OTHER_F), Held::OtherFolder),
        ("/most/minutes", json!(6), Held::CeilingMinutes),
        ("/most/cost", json!("1.249999"), Held::CeilingCost),
        ("/most/wait_hours", json!(4), Held::CeilingWaitHours),
        ("/most/currency", json!("JPY"), Held::CeilingCurrency),
    ] {
        case.say("who", &with(WHO, path, value));
        assert_eq!(held(begin(&jobs, id)), why);
    }
    // A folder the model is not refused.
    let elsewhere = with(WHO, "/folder", json!(OTHER_F));
    case.say("who", &elsewhere);
    let there = card(&jobs);
    assert_eq!(held(begin(&jobs, there)), Held::FolderNotKept);
    assert_eq!((case.runs("ask"), case.handovers()), (0, 0));
    assert_eq!([id, there].map(|id| case.state(id)), ["offered"; 2]);
    // Exactly at each ceiling it goes.
    let at = with(WHO, "/most/minutes", json!(7));
    let at = with(&at, "/most/cost", json!("1.25"));
    case.say("who", &with(&at, "/most/wait_hours", json!(5)));
    assert_eq!(hand(&jobs, id), Stage::Open);
}

#[test]
fn with_look_ups_off_no_text_goes_out_and_a_job_is_still_followed() {
    let case = Case::new("off");
    let other = case.desk("other");
    let off = |command| Settings::Off {
        command,
        causes: Vec::new(),
    };
    let offered = card(&case.jobs());
    let who = case.jobs().who().unwrap();
    for (settings, by) in [
        (Settings::Unset, "desk"),
        (off(None), "desk"),
        (off(Some(other.clone())), "other"),
    ] {
        case.say("show", WORKING);
        let id = open(&case.jobs());
        let jobs = case.jobs_with(settings);
        assert_eq!(jobs.who(), Err(Held::Off));
        assert_eq!(jobs.make(TEXT, &who), Err(Held::Off));
        let got = jobs.begin(&Children::new(), offered, &who, &mut never());
        assert_eq!(held(got), Held::Off);
        let runs = |verb| case.runs_by(by, verb);
        let before = ["show", "cancel", "forget"].map(runs);
        case.next(&jobs);
        case.mark(id, "cancel_asked_at");
        case.mark(id, "forgotten_at");
        case.next(&jobs);
        assert_eq!(case.state(id), "cancelled");
        assert_eq!(jobs.forget(id).unwrap(), Forgot::Done);
        let after = ["show", "cancel", "forget"].map(runs);
        assert_eq!(after, before.map(|n| n + 1));
    }
    // The set command does not reach the job's desk: the row's own does.
    let id = open(&case.jobs());
    case.say_by("other", "show", "");
    case.say("show", DONE);
    case.next(&case.jobs_with(off(Some(other))));
    assert_eq!(case.state(id), "done");
    case.is(id, "command", &json!(case.command("desk")).to_string());
    assert_eq!(case.runs("ask"), 4);
}

// ---- forget ----

#[test]
fn a_forget_is_done_when_the_desk_says_forgotten_and_not_before() {
    let case = Case::new("forget");
    let jobs = case.jobs();
    let offered = card(&jobs);
    case.mark(offered, "forgotten_at");
    assert!(jobs.forget(offered).is_err(), "it was never handed over");
    let id = card(&jobs);
    let over = begin(&jobs, id).unwrap();
    assert!(jobs.forget(id).is_err(), "it is not forgotten here");
    case.mark(id, "forgotten_at");
    assert_eq!(jobs.forget(id).unwrap(), Forgot::NotYet, "its ask runs");
    assert_eq!(case.runs("forget"), 0);
    jobs.finish(over).unwrap();
    for answer in ["", NONE, WORKING] {
        case.say("forget", answer);
        assert_eq!(jobs.forget(id).unwrap(), Forgot::NotYet, "{answer}");
        assert_eq!(case.state(id), "unknown");
    }

    // Another question runs.
    case.hold("cancel");
    case.later(30);
    let asking = jobs.pass().unwrap();
    case.wait_held();
    case.say("forget", FORGET_WORKING);
    assert_eq!(jobs.forget(id).unwrap(), Forgot::NotYet);
    assert_eq!(case.runs("forget"), 3);
    case.say("cancel", "");
    case.sql("UPDATE job SET asked_no = asked_no + 1, asked_at = NULL;");
    case.release();
    for thread in asking {
        thread.join().unwrap();
    }
    assert_eq!(case.state(id), "unknown");

    // An answer that could not be written is asked for again.
    case.refuse_answers();
    assert_eq!(jobs.forget(id).unwrap(), Forgot::NotYet);
    case.take_answers();
    assert_eq!(jobs.forget(id).unwrap(), Forgot::Done);
    assert_eq!(case.state(id), "cancelled");
    assert_eq!(case.cost(id), (REAL, false));
    for answer in [DONE, CANCEL_WORKING] {
        case.say("forget", answer);
        assert_eq!(jobs.forget(id).unwrap(), Forgot::NotYet, "{answer}");
    }

    // After the final cost only the command is written.
    assert_eq!(case.cost(id), (REAL, true));
    let newer = case.desk("newer");
    case.say_by("newer", "forget", &costs(FORGOTTEN, "0.50"));
    let limits = limits();
    let by_newer = case.jobs_with(Settings::On {
        command: newer.clone(),
        limits,
    });
    assert_eq!(by_newer.forget(id).unwrap(), Forgot::Done);
    assert_eq!(case.cost(id), (REAL, true));
    case.is(id, "command", &json!(newer).to_string());
}

// ---- the thread, the events and the source ----

#[test]
fn the_thread_follows_a_job_by_itself() {
    let case = Case::new("thread");
    let id = case.old("open", 0, false, "USD", "2026-03-15T11:00:00Z");
    case.say("show", DONE);
    let caller = Caller::within(case.lines.clone(), LONG);
    let zone = TimeZone::UTC;
    let lines = case.lines.clone();
    let jobs = Jobs::new(&case.path(), Settings::Unset, zone, caller, lines).unwrap();
    jobs.spawn();
    until("the job ends", || case.state(id) == "done");
    let main = include_str!("../src/main.rs");
    assert!(main.contains("bot::job::Jobs::new(&db, look_ups,"));
}

#[test]
fn no_event_and_no_log_line_holds_a_text_a_key_a_desk_or_a_folder() {
    let case = Case::new("events");
    let jobs = case.jobs();
    for show in [DONE, FAILED, NONE] {
        let id = open(&jobs);
        case.say("show", &with(FAILED, "/job/reason", json!("made-up")));
        case.next(&jobs);
        assert_eq!(case.state(id), "open");
        case.say("show", show);
        case.next(&jobs);
    }
    case.refuse_answers();
    case.next(&jobs);
    case.take_answers();
    let events = store::events(&case.db(), None).unwrap();
    let mut said: Vec<String> = case.lines.0.lock().unwrap().clone();
    assert!(!said.is_empty());
    for e in &events {
        said.push(format!("{} {}", e.reference, e.detail));
    }
    let page = "tower";
    let keys: Vec<String> = (1..=3).map(|id| case.get(id, "key").unwrap()).collect();
    for word in [TEXT, D, F, "made-up request", "made-up", page]
        .into_iter()
        .chain(keys.iter().map(String::as_str))
    {
        assert!(!said.iter().any(|s| s.contains(word)), "{word}: {said:#?}");
    }
    let details: Vec<&str> = events.iter().map(|e| e.detail.as_str()).collect();
    assert!(details.contains(&"from=open to=failed reason=cost"));
    assert!(details.contains(&"micros=250000 currency=USD final=true"));
}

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
fn one_file_alone_writes_the_table_and_asks_about_a_job() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    for word in [
        "INSERT INTO job ",
        "UPDATE job ",
        ".caller.ask(",
        ".caller .reach(",
        ".caller.who(",
    ] {
        let naming: Vec<_> = files
            .iter()
            .filter(|f| {
                let text = std::fs::read_to_string(f).unwrap();
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                text.contains(word)
            })
            .map(|f| f.strip_prefix(&src).unwrap().to_path_buf())
            .collect();
        assert_eq!(naming, [Path::new("gate/job.rs")], "{word}");
    }
    // The one maker of callers beside it is the start, which hands its own to the jobs.
    let making = files.iter().filter(|f| {
        let text = std::fs::read_to_string(f).unwrap();
        text.contains("Caller::new(") || text.contains("DELETE FROM job")
    });
    let making: Vec<_> = making.map(|f| f.strip_prefix(&src).unwrap()).collect();
    assert_eq!(making, [Path::new("main.rs")]);
}
