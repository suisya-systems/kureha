//! makiba as the one who takes the person's requests (kureha#378). This file alone knows the setting,
//! the command and what each of its ends means; `gate/request.rs` knows a [`Receiver`] and no name.
//!
//! What is relied on is in `makiba request --help`. Only 0 with the promised line says that the text is
//! held, and only 2, 4 and 5 say that nothing was written; every other end is not known.
//!
//! A text is handed over again only by the person's press after such an end, as the help has it: the same
//! command with the same key and the same text (kureha#381). Then 0 says that it is held, now or from
//! before, and 5 that the key holds another text, so this one never arrived; 2 and 4 speak of the further
//! call alone.
//!
//! **Not closed here.** [`waits_for_the_person`] reads what the program on `PATH` says of itself. Whether
//! the makibad that runs is of the same build cannot be asked; the README tells the person to look.

use super::request::{NotStarted, Outcome, Receiver, Waiting, Words};
use super::stdin_run::{self, Ended, Finished, Running};
use super::{Bot, Discord, Log, Model};
use serde_json::Value;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The setting that turns requests on: the most a day, a whole number from 1.
pub const SETTING: &str = "KUREHA_MAKIBA_REQUESTS";

/// What the person writes before a colon.
pub const WORD: &str = "makiba";

/// makiba gives up on a silent makibad after 30 seconds; `request::LONGEST` is later than this.
pub const DEADLINE: Duration = Duration::from_secs(45);
/// How long the help may take.
const HELP_DEADLINE: Duration = Duration::from_secs(10);
/// The most bytes of each output.
const MOST: usize = 64 * 1024;

/// What the help says once the start of work for a request waits for the person's yes.
const WAITS: &str = "Since makiba#2908";

// ---- the setting

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    /// Not there, or empty.
    Unset,
    /// The most a day.
    On(u32),
    Wrong,
}

pub fn setting(value: Option<&OsStr>) -> Setting {
    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return Setting::Unset;
    };
    let digits = value
        .to_str()
        .filter(|v| v.bytes().all(|b| b.is_ascii_digit()));
    match digits.and_then(|v| v.parse().ok()) {
        Some(most) if most > 0 => Setting::On(most),
        _ => Setting::Wrong,
    }
}

/// Why requests are off although the setting is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Off {
    Wrong,
    NotConnected,
    /// The person key was not protected at this start.
    NoKey,
    /// makiba does not say that the start of work waits for the person.
    Old,
}

impl Off {
    /// The end of the line in the log.
    fn line(self) -> &'static str {
        match self {
            Off::Wrong => "is no whole number from 1",
            Off::NotConnected => "is set but makiba is not connected",
            Off::NoKey => "is set but makiba's person key was not protected at this start",
            Off::Old => "is set but this makiba does not say that it holds makiba#2908",
        }
    }

    /// What `kureha doctor` found and what to do.
    pub(crate) fn told(self) -> (&'static str, &'static str) {
        match self {
            Off::Wrong => (
                "1 以上の整数ではないため、DM の頼みごとは切れています（ほかの機能はそのまま動きます）",
                "1日に渡せる回数を整数で書き（最初は 10）、kureha を再起動してください。使わないなら KUREHA_MAKIBA_REQUESTS を消してください",
            ),
            // `kureha doctor` cannot see the key's protection, so it never says `NoKey`.
            Off::NotConnected | Off::NoKey => (
                "makiba につないでいないため、DM の頼みごとは切れています（ほかの機能はそのまま動きます）",
                "makiba をつないで kureha を再起動してください。使わないなら KUREHA_MAKIBA_REQUESTS を消してください",
            ),
            Off::Old => (
                "この makiba が、頼みごとから始まる作業を承認なしに始めないと確かめられないため、DM の頼みごとは切れています（ほかの機能はそのまま動きます）",
                "makiba を新しくして kureha を再起動してください。使わないなら KUREHA_MAKIBA_REQUESTS を消してください",
            ),
        }
    }

    /// The same as a thing the service lacks.
    pub(crate) fn lacks(self) -> &'static str {
        match self {
            Off::Wrong => "KUREHA_MAKIBA_REQUESTS（1 以上の整数）",
            Off::NotConnected | Off::NoKey => "KUREHA_MAKIBA_REQUESTS に要る makiba とのつなぎ",
            Off::Old => {
                "頼みごとから始まる作業を承認なしに始めないと確かめられる makiba（KUREHA_MAKIBA_REQUESTS に要ります）"
            }
        }
    }
}

/// What `kureha doctor` says when requests are on.
pub(crate) fn on_words(most: u32) -> String {
    format!("DM の頼みごとを makiba に渡します（1日{most}回まで）")
}

/// Whether requests can be on: `None` with the setting unset, else the most a day or why not.
/// `waits` is asked last, as it runs makiba.
pub fn judge(
    value: Option<&OsStr>,
    connected: bool,
    waits: impl FnOnce() -> bool,
) -> Option<Result<u32, Off>> {
    let most = match setting(value) {
        Setting::Unset => return None,
        Setting::Wrong => return Some(Err(Off::Wrong)),
        Setting::On(most) => most,
    };
    Some(match (connected, connected && waits()) {
        (false, _) => Err(Off::NotConnected),
        (true, false) => Err(Off::Old),
        (true, true) => Ok(most),
    })
}

/// Whether `program` says that it holds what the setting needs. Help that cannot be read says no.
/// `path` is the `PATH` it runs with, where that is not this process's.
pub fn waits_for_the_person(program: &[OsString], path: Option<&OsStr>) -> bool {
    waits_within(program, path, HELP_DEADLINE)
}

/// The same with another deadline, for the tests.
pub fn waits_within(program: &[OsString], path: Option<&OsStr>, deadline: Duration) -> bool {
    let Some((name, first)) = program.split_first() else {
        return false;
    };
    let mut command = Command::new(name);
    command.args(first).args(["request", "--help"]);
    if let Some(path) = path {
        command.env("PATH", path);
    }
    let end = Instant::now() + deadline;
    let run = stdin_run::start(&mut command, Vec::new(), end, MOST, &mut || true);
    match run.map(Running::finish) {
        Ok(Ok(Finished::Ended(ended))) => {
            ended.status.success() && String::from_utf8_lossy(&ended.out).contains(WAITS)
        }
        _ => false,
    }
}

// ---- the command

/// Hands a request to makiba.
pub struct ToMakiba {
    program: Vec<OsString>,
    /// makiba's person key, at the path this start protected.
    key: PathBuf,
    most: u32,
    deadline: Duration,
    log: Arc<dyn Log>,
}

impl ToMakiba {
    pub fn new(key: PathBuf, most: u32, log: Arc<dyn Log>) -> Self {
        Self::with(vec![WORD.into()], key, most, DEADLINE, log)
    }

    /// The same for another program with its first arguments; for tests against a stand-in.
    pub fn with(
        program: Vec<OsString>,
        key: PathBuf,
        most: u32,
        deadline: Duration,
        log: Arc<dyn Log>,
    ) -> Self {
        ToMakiba {
            program,
            key,
            most,
            deadline,
            log,
        }
    }

    /// Runs the command; `again` is whether an earlier run with this key ended not known.
    fn hand_over(
        &self,
        key: &str,
        text: &str,
        again: bool,
        may: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted> {
        let mut command = Command::new(&self.program[0]);
        command
            .args(&self.program[1..])
            .args(["request", "--key", key])
            .args(["--from", "kureha", "--words-by", "person"])
            // With an actor named, makiba would take the request as someone else's.
            .env_remove("MAKIBA_ACTOR")
            .env("MAKIBA_PERSON_KEY", &self.key);
        let end = Instant::now() + self.deadline;
        let bytes = text.as_bytes().to_vec();
        match stdin_run::start(&mut command, bytes, end, MOST, may) {
            Ok(run) => Ok(Box::new(Started {
                run,
                key: key.to_string(),
                again,
                log: self.log.clone(),
            })),
            Err(stdin_run::NotStarted::Held) => Err(NotStarted::Stopped),
            Err(stdin_run::NotStarted::Failed(e)) => Err(NotStarted::Failed(e.to_string())),
        }
    }
}

impl Receiver for ToMakiba {
    fn words(&self) -> Words {
        Words {
            word: WORD.to_string(),
            name: "makiba".to_string(),
            then: "makiba の秘書（AI）が読み、GitHub の Issue にすることがあります。公開のリポジトリの Issue は、だれでも読めます。".to_string(),
            care: "名前、メールアドレス、パスワード、鍵など、公開されて困るものが入っていないか見てください。".to_string(),
        }
    }

    fn takes(&self) -> Option<String> {
        let work = "new work on the person's own software projects: a change, a fix, or something to \
                    look into there";
        Some(work.to_string())
    }

    fn a_day(&self) -> Option<u32> {
        Some(self.most)
    }

    fn look(&self) -> String {
        "makiba の秘書に、届いているか聞いてください。".to_string()
    }

    fn start(
        &self,
        key: &str,
        text: &str,
        may: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted> {
        self.hand_over(key, text, false, may)
    }

    fn takes_once(&self) -> bool {
        true
    }

    fn start_again(
        &self,
        key: &str,
        text: &str,
        may: &mut dyn FnMut() -> bool,
    ) -> Result<Box<dyn Waiting>, NotStarted> {
        self.hand_over(key, text, true, may)
    }
}

struct Started {
    run: Running,
    key: String,
    again: bool,
    log: Arc<dyn Log>,
}

impl Waiting for Started {
    /// What makiba printed is not logged: it could quote the text.
    fn finish(self: Box<Self>) -> Outcome {
        let (outcome, how) = match self.run.finish() {
            Ok(Finished::Ended(ended)) => (
                means(&ended, &self.key, self.again),
                match ended.status.code() {
                    Some(code) => format!("exit code {code}"),
                    None => "ended by a signal".to_string(),
                },
            ),
            Ok(Finished::TooMuch) => (Outcome::Unknown, "too much output".to_string()),
            Ok(Finished::TimedOut) => (Outcome::Unknown, "no end in time".to_string()),
            Err(_) => (Outcome::Unknown, "its output was not read".to_string()),
        };
        if outcome != Outcome::Held {
            let name = match outcome {
                Outcome::Refused => "refused",
                Outcome::Silent => "refused when handed over again",
                _ => "not known",
            };
            self.log
                .line(&format!("a request to makiba: {name} ({how})"));
        }
        outcome
    }
}

fn means(ended: &Ended, key: &str, again: bool) -> Outcome {
    match ended.status.code() {
        Some(0) if ended.wrote && holds(&ended.out, key) => Outcome::Held,
        Some(2 | 4) if again => Outcome::Silent,
        // "This call wrote no request."
        Some(2 | 4 | 5) => Outcome::Refused,
        _ => Outcome::Unknown,
    }
}

/// Whether `out` is the promised line, about this request.
fn holds(out: &[u8], key: &str) -> bool {
    serde_json::from_slice::<Value>(out)
        .is_ok_and(|line| line["key"] == key && line["new"].is_boolean())
}

// ---- the start

/// Turns requests on or off at the start of the bot, as the environment says, and logs which.
pub fn set_on<D: Discord, M: Model>(bot: &Bot<D, M>, connected: bool, log: Arc<dyn Log>) {
    let value = std::env::var_os(SETTING);
    let (key, program) = (bot.protected_person_key(), [WORD.into()]);
    let Some((receiver, line)) = at_start(value.as_deref(), connected, key, &program, log.clone())
    else {
        return;
    };
    log.line(&line);
    match receiver {
        Ok(receiver) => bot.set_receiver(Some(Arc::new(receiver))),
        Err(_) => bot.set_requests_off(WORD),
    }
}

/// Who takes requests or why nobody does, and the line for the log; `None` with the setting unset.
pub fn at_start(
    value: Option<&OsStr>,
    connected: bool,
    key: Option<PathBuf>,
    program: &[OsString],
    log: Arc<dyn Log>,
) -> Option<(Result<ToMakiba, Off>, String)> {
    let judged = judge(value, connected, || {
        key.is_none() || waits_for_the_person(program, None)
    })?;
    let on = judged.and_then(|most| Ok((key.ok_or(Off::NoKey)?, most)));
    Some(match on {
        Ok((key, most)) => (
            Ok(ToMakiba::with(program.to_vec(), key, most, DEADLINE, log)),
            format!("requests to makiba are on, at most {most} a day"),
        ),
        Err(off) => (
            Err(off),
            format!("{SETTING} {}: requests to makiba are off", off.line()),
        ),
    })
}
