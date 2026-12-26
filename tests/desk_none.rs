//! kureha#397: a `none` of the outside program ("the desk") says that it knows nothing of the key.
//! One that also carries a question, a page or a reason says otherwise: it does not read, so it
//! neither closes a row whose `ask` is unknown nor ends an open one.
//!
//! The desk is a shell script that prints what `tests/fixtures/desk/` holds. The clock is the test's
//! own. No case needs a port.

use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use kureha::bot::desk::{Caller, Limits, Settings, Verb};
use kureha::bot::job::{Jobs, Stage};
use kureha::bot::{Children, Log};
use kureha::store;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const WHO: &str = include_str!("fixtures/desk/who.json");
const WAITING: &str = include_str!("fixtures/desk/ask-waiting.json");
const NONE: &str = include_str!("fixtures/desk/show-none.json");
const WORKING: &str = include_str!("fixtures/desk/show-working.json");
const CANCEL_WAITING: &str = include_str!("fixtures/desk/cancel-waiting.json");

/// The desk and the folder of the captures.
const D: &str = "0123456789abcdef0123456789abcdef";
const F: &str = "/home/example/.local/share/shirabe";

/// The deadline of a call: only a hang reaches it.
const LONG: Duration = Duration::from_secs(120);

/// `answer` with the field `name` of its job set to `value`.
fn with(answer: &str, name: &str, value: Value) -> String {
    let mut all: Value = serde_json::from_str(answer).unwrap();
    all["job"][name] = value;
    all.to_string()
}

/// A `none` with each of the three by itself.
fn none_with_more() -> [(&'static str, String); 3] {
    [
        ("question", json!({"id": "q1", "text": "Which tower?"})),
        ("page", json!("A made-up page")),
        ("reason", json!("time")),
    ]
    .map(|(name, value)| (name, with(NONE, name, value)))
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Case {
    root: PathBuf,
    now: Arc<Mutex<Timestamp>>,
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Case {
    /// A record that knows the folder F, and a command that notes each verb it is called with and
    /// prints the answer it has for it. A verb without an answer fails.
    fn new(name: &str) -> Case {
        let root = std::env::temp_dir().join(format!("kureha-397-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let case = Case {
            root: root.canonicalize().unwrap(),
            now: Arc::new(Mutex::new("2026-03-15T12:00:00Z".parse().unwrap())),
        };
        store::open(&case.path()).unwrap();
        case.db()
            .execute(
                "INSERT INTO desk_folder (account, path, at) VALUES (1, ?1, '2026-01-01T00:00:00Z')",
                [F],
            )
            .unwrap();
        for (verb, answer) in [
            ("who", WHO),
            ("ask", WAITING),
            ("show", WORKING),
            ("cancel", CANCEL_WAITING),
        ] {
            case.say(verb, answer);
        }
        let text = format!(
            "#!/bin/sh\ncd '{}' || exit 9\necho \"$1\" >> runs\ncat > /dev/null\n\
             cat \"$1\" 2>/dev/null\n",
            case.root.display()
        );
        let command = case.root.join("desk");
        std::fs::write(&command, text).unwrap();
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755)).unwrap();
        case
    }

    fn path(&self) -> PathBuf {
        self.root.join("kureha.db")
    }

    fn db(&self) -> Connection {
        Connection::open(self.path()).unwrap()
    }

    fn command(&self) -> Vec<String> {
        vec![self.root.join("desk").display().to_string()]
    }

    fn say(&self, verb: &str, answer: &str) {
        std::fs::write(self.root.join(verb), answer).unwrap();
    }

    fn runs(&self, verb: &str) -> usize {
        let runs = std::fs::read_to_string(self.root.join("runs")).unwrap_or_default();
        runs.lines().filter(|l| *l == verb).count()
    }

    fn jobs(&self) -> Arc<Jobs> {
        let limits = Limits {
            job_minutes: 7,
            job_cost_micros: 1_250_000,
            wait_hours: 5,
            month_cost_micros: 3_000_000,
            currency: "USD".to_string(),
            stop_work_minutes: 11,
            stop_hours: 13,
        };
        let command = self.command();
        let settings = Settings::On { command, limits };
        let log = Arc::new(Quiet);
        let caller = Caller::within(log.clone(), LONG);
        let jobs = Jobs::new(&self.path(), settings, TimeZone::UTC, caller, log).unwrap();
        let now = self.now.clone();
        Arc::new(jobs.with_clock(move || *now.lock().unwrap()))
    }

    /// `seconds` later, one pass and the end of all its questions.
    fn pass_after(&self, jobs: &Arc<Jobs>, seconds: i64) {
        *self.now.lock().unwrap() += SignedDuration::from_secs(seconds);
        for thread in jobs.pass().unwrap() {
            thread.join().unwrap();
        }
    }

    fn get(&self, id: i64, column: &str) -> Option<String> {
        let text = format!("SELECT CAST({column} AS TEXT) FROM job WHERE id = ?1");
        self.db().query_row(&text, [id], |r| r.get(0)).unwrap()
    }

    /// A job handed over; where the desk has no answer to `ask`, it ends `unknown`.
    fn handed(&self, jobs: &Jobs, ends: Stage) -> i64 {
        let who = jobs.who().unwrap();
        let id = jobs.make("A made-up request", &who).unwrap();
        if ends == Stage::Unknown {
            std::fs::remove_file(self.root.join("ask")).unwrap();
        }
        let over = jobs.begin(&Children::new(), id, &who, &mut || false);
        assert_eq!(jobs.finish(over.ok().unwrap()).unwrap(), ends);
        id
    }
}

#[test]
fn a_none_that_carries_a_question_a_page_or_a_reason_does_not_read() {
    let case = Case::new("reader");
    let caller = Caller::within(Arc::new(Quiet), LONG);
    let show = |answer: &str| {
        case.say("show", answer);
        caller.reach(None, &case.command(), D, &"0".repeat(32), Verb::Show)
    };
    let read: Vec<&str> = none_with_more()
        .iter()
        .filter(|(_, answer)| show(answer).is_ok())
        .map(|(name, _)| *name)
        .collect();
    assert!(read.is_empty(), "read with: {read:?}");

    // With them null it reads, as without them.
    let nulls = ["question", "page", "reason"]
        .iter()
        .fold(NONE.to_string(), |answer, name| {
            with(&answer, name, Value::Null)
        });
    for answer in [NONE, &nulls] {
        assert!(show(answer).is_ok(), "{answer}");
    }
}

#[test]
fn a_none_that_carries_more_neither_closes_an_unknown_row_nor_ends_an_open_one() {
    let mut wrong = Vec::new();
    for (name, answer) in none_with_more() {
        let case = Case::new(&format!("unknown-{name}"));
        let jobs = case.jobs();
        let id = case.handed(&jobs, Stage::Unknown);
        case.say("show", &answer);
        // The first question is past 60 s; a second pass would send the `cancel` it asked for.
        case.pass_after(&jobs, 61);
        case.pass_after(&jobs, 30);
        if case.get(id, "state").as_deref() != Some("unknown")
            || case.get(id, "cancel_asked_at").is_some()
            || case.runs("cancel") != 0
        {
            wrong.push(("unknown", name));
        }

        let case = Case::new(&format!("open-{name}"));
        let jobs = case.jobs();
        let id = case.handed(&jobs, Stage::Open);
        case.say("show", &answer);
        case.pass_after(&jobs, 30);
        if case.get(id, "state").as_deref() != Some("open") || case.runs("cancel") != 0 {
            wrong.push(("open", name));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}
