//! makiba's answer command (kureha#9): what a press asks of it, how it is run, and what its exit
//! means.
//!
//! This file alone builds the arguments of `makiba answer`. Who may press, the PIN, the record of a
//! press and the stop are in `src/bot/answer.rs`, which alone makes a [`Call`] or an [`ExplainCall`]
//! and starts one.

use super::screen;
use crate::Error;
use crate::bot::answer::State;
use crate::bot::deadline_run::Run;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// How long one `makiba answer` may take before it is killed and its result is unknown.
pub const ANSWER_DEADLINE: Duration = Duration::from_secs(60);

/// What makiba writes before its reason when the entry is no longer in the version shown. Its
/// exit alone (7) also stands for other reasons.
const NOT_OPEN: &str = "ANSWER_VERSION_NOT_OPEN: ";

/// One answer, as makiba is asked to record it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub entry_id: i64,
    pub yes: bool,
    /// The version the person was shown.
    pub version: String,
    /// The number of the press, `person_action.id`.
    pub action: i64,
    /// makiba's person key, as this start protected it.
    pub person_key: PathBuf,
}

/// One request for more explanation of an entry, as makiba is asked to record it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplainCall {
    pub entry_id: i64,
    /// The version the person was shown.
    pub version: String,
    /// The number of the press, `person_action.id`.
    pub action: i64,
    /// makiba's person key, as this start protected it.
    pub person_key: PathBuf,
}

/// How an answer command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// `None` for a signal, or an end that came too late.
    pub exit: Option<i32>,
    /// What it wrote to its standard error.
    pub said: String,
}

/// A started answer command.
pub trait Running: Send {
    /// Waits for its end, within its deadline.
    fn finish(self: Box<Self>) -> Outcome;
}

/// makiba as a press uses it.
pub trait Makiba: Send + Sync + 'static {
    /// The output of `makiba screen model`.
    fn screen(&self) -> Result<String, Error>;
    /// Starts the answer command. An error means that it did not start at all.
    fn start(&self, call: &Call) -> std::io::Result<Box<dyn Running>>;
    /// The same for the command that asks for more explanation. A makiba without it is one whose
    /// command does not start.
    fn start_explain(&self, _: &ExplainCall) -> std::io::Result<Box<dyn Running>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// The `makiba` on this machine.
pub struct MakibaCommand {
    program: Vec<OsString>,
    deadline: Duration,
}

impl MakibaCommand {
    pub fn new() -> Self {
        Self::with(vec!["makiba".into()], ANSWER_DEADLINE)
    }

    /// The same for another program with its first arguments; for tests against a stand-in.
    pub fn with(program: Vec<OsString>, deadline: Duration) -> Self {
        MakibaCommand { program, deadline }
    }

    /// The one command a press may run; `word` is makiba's for what the press asks: `yes`, `no` or
    /// `explain`.
    fn command(&self, entry_id: i64, word: &str, version: &str, key: &Path) -> Command {
        let mut command = Command::new(&self.program[0]);
        command
            .args(&self.program[1..])
            .arg("answer")
            .arg(entry_id.to_string())
            .arg(word)
            .arg("--shown")
            .arg(version)
            // With an actor named, makiba would take the answer as someone else's.
            .env_remove("MAKIBA_ACTOR")
            .env("MAKIBA_PERSON_KEY", key);
        command
    }

    fn run(&self, mut command: Command) -> std::io::Result<Box<dyn Running>> {
        let end = Instant::now() + self.deadline;
        let run = Run::start(&mut command, end)?;
        Ok(Box::new(Started(run)))
    }
}

impl Default for MakibaCommand {
    fn default() -> Self {
        Self::new()
    }
}

impl Makiba for MakibaCommand {
    fn screen(&self) -> Result<String, Error> {
        screen::read_from_makiba()
    }

    fn start(&self, call: &Call) -> std::io::Result<Box<dyn Running>> {
        let word = if call.yes { "yes" } else { "no" };
        let mut command = self.command(call.entry_id, word, &call.version, &call.person_key);
        command
            .arg("--control")
            .arg(format!("kureha DM button, action {}", call.action));
        self.run(command)
    }

    fn start_explain(&self, call: &ExplainCall) -> std::io::Result<Box<dyn Running>> {
        self.run(self.command(call.entry_id, "explain", &call.version, &call.person_key))
    }
}

struct Started(Run);

impl Running for Started {
    fn finish(self: Box<Self>) -> Outcome {
        match self.0.finish() {
            Ok(Some(ended)) => Outcome {
                exit: ended.status.code(),
                said: String::from_utf8_lossy(&ended.err).trim().to_string(),
            },
            Ok(None) => Outcome {
                exit: None,
                said: "no answer before the deadline".into(),
            },
            Err(e) => Outcome {
                exit: None,
                said: e.to_string(),
            },
        }
    }
}

/// The state an ended answer command leaves.
pub fn state_of(outcome: &Outcome) -> State {
    match outcome.exit {
        Some(0) => State::Taken,
        Some(7) if outcome.said.contains(NOT_OPEN) => State::RefusedChanged,
        Some(3 | 5 | 7) => State::RefusedGone,
        Some(4) => State::RefusedDenied,
        // makibad refuses an argument it does not know, and records nothing.
        Some(2) => State::RefusedTooOld,
        _ => State::Unknown,
    }
}
