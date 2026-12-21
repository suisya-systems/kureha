//! The part of `makiba screen model` kureha reads. The output is `{"interface": N, "model": {...}}`:
//! the interface version at the top, and under `"model"` the pending entries the screen draws for
//! the person (`answers.entries`, `merges`, `hand_merges`) and `ready`. Every other key
//! is ignored, and of an entry only its ids and the fields the ranking step uses are kept. The
//! ranking also reads `ready.not_ready`, whose reasons say which work holds which.
//!
//! The fields read only for the ranking or the DM line (`issue`, `heading`, `ready`)
//! are read leniently: a value
//! of another type reads as absent and never fails the read.

use crate::Error;
use serde::Deserialize;
use serde_json::Value;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The interface version of `makiba screen` output this reader accepts. Interface 3 states
/// `blocked_by` on the `ready` rows and `version` and `asked_at` on the entries; any other number
/// is refused.
pub const INTERFACE: i64 = 3;

/// One pending entry as the screen showed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// Which list of the screen it came from: `answer`, `merge` or `hand_merge`.
    pub part: &'static str,
    /// makiba's id of the pending entry.
    pub id: i64,
    pub task_id: Option<String>,
    pub project: Option<String>,
    /// Seconds since makiba asked, at the time of the read.
    pub age_s: Option<i64>,
    /// The version makiba states for the entry; a change of it makes a new observation.
    pub version: String,
    /// When makiba asked, as it states it; `None` when it is absent or not a time.
    pub asked_at: Option<jiff::Timestamp>,
    /// The repository (`owner/name`) and number of the entry's issue, when the screen states
    /// them; what `blocked_by` names an entry by.
    pub issue_at: Option<(String, i64)>,
    pub recommended_answer: Option<String>,
    pub stop_kind: Option<String>,
    /// The kind and the question in the person's words, as `answers.entries[].heading` states it
    /// (an answer entry only). Not part of [`Pending::version`].
    pub heading: Option<String>,
    /// The ref of the work the entry belongs to (`project#n`), when the screen states one. Not
    /// part of [`Pending::version`].
    pub issue: Option<String>,
}

/// One item of `ready.not_ready`: work that cannot start yet, and the screen's reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotReady {
    pub r#ref: Option<String>,
    /// The screen's kind of the item, such as `held`; `None` when it is not text.
    pub kind: Option<String>,
    /// The open or closed Issues that block the item, as makiba states them; `None` when makiba
    /// did not read them (null) or the field is absent or not in the stated shape. An empty list
    /// is known.
    pub blocked_by: Option<Vec<Blocker>>,
}

/// One blocker of a not-ready item: an Issue, whether it is still open, and whether it alone
/// holds the item back (it is the one open blocker and nothing else read holds the item).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocker {
    pub repo: String,
    pub issue: i64,
    pub open: bool,
    pub alone: bool,
}

/// What the ranking reads of one `makiba screen model` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    /// The pending entries, in the screen's order.
    pub entries: Vec<Pending>,
    /// `ready.not_ready`; `None` when `ready` or its `not_ready` is absent or not a list.
    pub not_ready: Option<Vec<NotReady>>,
}

impl Pending {
    /// The version kureha computed before makiba stated one (a fingerprint of the kept fields,
    /// apart from the age). Used only by the store, to recognise an observation recorded under
    /// it and keep it as the same observation under makiba's version.
    pub fn legacy_version(&self) -> String {
        let fields = [
            Some(self.part),
            self.task_id.as_deref(),
            self.project.as_deref(),
            self.recommended_answer.as_deref(),
            self.stop_kind.as_deref(),
        ];
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut feed = |bytes: &[u8]| {
            for b in bytes {
                hash ^= u64::from(*b);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
        };
        feed(&self.id.to_le_bytes());
        for field in fields {
            match field {
                Some(s) => {
                    feed(&[1]);
                    feed(&(s.len() as u64).to_le_bytes());
                    feed(s.as_bytes());
                }
                None => feed(&[0]),
            }
        }
        format!("{hash:016x}")
    }
}

/// The top level of the output: the version, and the model under it.
#[derive(Deserialize)]
struct Output {
    interface: Option<i64>,
    /// Read as a [`Model`] only after the interface is checked: another interface may shape it
    /// differently.
    model: Option<Value>,
}

#[derive(Deserialize)]
struct Model {
    #[serde(default)]
    answers: Answers,
    #[serde(default)]
    merges: Vec<Entry>,
    #[serde(default)]
    hand_merges: Vec<Entry>,
    ready: Option<Value>,
}

#[derive(Deserialize, Default)]
struct Answers {
    #[serde(default)]
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    id: Option<i64>,
    task_id: Option<String>,
    project: Option<String>,
    age_s: Option<i64>,
    recommended_answer: Option<String>,
    stop_kind: Option<String>,
    /// Read leniently: a value that is not text reads as absent. An entry without a text
    /// `version` is not read: nothing says when it is a new one.
    version: Option<Value>,
    asked_at: Option<Value>,
    heading: Option<Value>,
    issue: Option<Value>,
}

/// The repository and number of an entry's `issue` object.
fn issue_at(issue: Option<&Value>) -> Option<(String, i64)> {
    let o = issue?.as_object()?;
    Some((
        o.get("repo")?.as_str()?.to_string(),
        o.get("number")?.as_i64()?,
    ))
}

fn blockers_of(value: Option<&Value>) -> Option<Vec<Blocker>> {
    value?
        .as_array()?
        .iter()
        .map(|b| {
            Some(Blocker {
                repo: b.get("repo")?.as_str()?.to_string(),
                issue: b.get("issue")?.as_i64()?,
                open: b.get("open")?.as_bool()?,
                alone: b.get("alone")?.as_bool()?,
            })
        })
        .collect()
}

/// The ref (`project#n`) of an entry's `issue`. The screen states it as an object with the issue's
/// `number` (its `repo` is the full repository name, not the project's name), or as text.
fn issue_ref(issue: Option<Value>, project: Option<&str>) -> Option<String> {
    match issue? {
        Value::String(s) => Some(s),
        Value::Object(o) => Some(format!("{}#{}", project?, o.get("number")?.as_i64()?)),
        _ => None,
    }
}

/// The pending entries of one `makiba screen model` output, in the screen's order.
pub fn parse(text: &str) -> Result<Vec<Pending>, Error> {
    Ok(read(text)?.entries)
}

/// The pending entries of one `makiba screen model` output, in the screen's order, and its
/// `ready.not_ready` list.
pub fn read(text: &str) -> Result<View, Error> {
    let output: Output = serde_json::from_str(text)?;
    if output.interface != Some(INTERFACE) {
        return Err(Error::Interface(output.interface));
    }
    let model: Model = serde_json::from_value(output.model.ok_or(Error::NoModel)?)?;
    let parts = [
        ("answer", model.answers.entries),
        ("merge", model.merges),
        ("hand_merge", model.hand_merges),
    ];
    let entries = parts
        .into_iter()
        .flat_map(|(part, entries)| {
            entries.into_iter().filter_map(move |e| {
                let version = e.version.as_ref().and_then(Value::as_str)?.to_string();
                let asked_at = e
                    .asked_at
                    .as_ref()
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse().ok());
                let issue_at = issue_at(e.issue.as_ref());
                let issue = issue_ref(e.issue, e.project.as_deref());
                Some(Pending {
                    part,
                    id: e.id?,
                    task_id: e.task_id,
                    project: e.project,
                    age_s: e.age_s,
                    version,
                    asked_at,
                    issue_at,
                    recommended_answer: e.recommended_answer,
                    stop_kind: e.stop_kind,
                    heading: if part == "answer" {
                        e.heading.and_then(|v| v.as_str().map(str::to_string))
                    } else {
                        None
                    },
                    issue,
                })
            })
        })
        .collect();
    let not_ready = model
        .ready
        .as_ref()
        .and_then(|r| r.get("not_ready"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| NotReady {
                    r#ref: text_of(item.get("ref")),
                    kind: text_of(item.get("kind")),
                    blocked_by: blockers_of(item.get("blocked_by")),
                })
                .collect()
        });
    Ok(View { entries, not_ready })
}

fn text_of(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_string)
}

/// How long one `makiba screen model` run may take before it is killed.
pub const READ_DEADLINE: Duration = Duration::from_secs(30);

/// Runs `makiba screen model` and returns what it printed, under [`READ_DEADLINE`].
pub fn read_from_makiba() -> Result<String, Error> {
    read_command("makiba", READ_DEADLINE)
}

/// Runs `<program> screen model` in a process group of its own. When `deadline` passes, the
/// whole group is killed and the child reaped, and the read fails: whatever came late is never
/// used. The output is collected under the same deadline, so a descendant that kept the pipe
/// open cannot hold the caller either.
pub fn read_command(program: &str, deadline: Duration) -> Result<String, Error> {
    let end = Instant::now() + deadline;
    // A binary that is being written or replaced (an upgrade, a test's stand-in) answers
    // "text file busy" for a moment: try again until the deadline instead of failing the read.
    let mut child = loop {
        let spawned = Command::new(program)
            .args(["screen", "model"])
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        match spawned {
            Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(20));
            }
            other => break other?,
        }
    };
    let (tx, rx) = mpsc::channel();
    // Not joined: a reader that a leftover descendant keeps blocked must not hold us.
    fn collect<R: Read + Send + 'static>(
        which: Pipe,
        pipe: Option<R>,
        tx: mpsc::Sender<(Pipe, Vec<u8>)>,
    ) {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            let _ = tx.send((which, bytes));
        });
    }
    collect(Pipe::Out, child.stdout.take(), tx.clone());
    collect(Pipe::Err, child.stderr.take(), tx);

    // The deadline is checked before an exit is accepted, so a child that finished after it is
    // late. The exit is only observed (not reaped) until its group has been killed, so the
    // group id cannot have been reused.
    loop {
        if Instant::now() >= end {
            kill_group(&child);
            let _ = child.wait();
            return Err(timed_out(deadline));
        }
        if has_exited(&child) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // A descendant of the group may still hold the pipes: end it, then reap the leader.
    kill_group(&child);
    let status = child.wait()?;
    let (mut out, mut err) = (None, None);
    while out.is_none() || err.is_none() {
        let left = end.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok((Pipe::Out, bytes)) => out = Some(bytes),
            Ok((Pipe::Err, bytes)) => err = Some(bytes),
            Err(_) => return Err(timed_out(deadline)),
        }
    }
    if Instant::now() > end {
        return Err(timed_out(deadline));
    }
    let (out, err) = (out.unwrap_or_default(), err.unwrap_or_default());
    if !status.success() {
        return Err(Error::Command(
            String::from_utf8_lossy(&err).trim().to_string(),
        ));
    }
    String::from_utf8(out).map_err(|e| Error::Command(e.to_string()))
}

#[derive(Clone, Copy)]
enum Pipe {
    Out,
    Err,
}

fn timed_out(deadline: Duration) -> Error {
    Error::Command(format!(
        "makiba screen model did not finish before its deadline of {} s and was killed",
        deadline.as_secs_f64()
    ))
}

/// Whether the child has exited, without reaping it (it stays a zombie until `wait`).
fn has_exited(child: &std::process::Child) -> bool {
    // SAFETY: `info` is zeroed and only written by waitid; WNOWAIT leaves the child unreaped.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let rc = libc::waitid(
            libc::P_PID,
            child.id() as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        );
        // An error (not our child any more) is read as exited, so the loop cannot spin forever.
        rc != 0 || info.si_pid() != 0
    }
}

/// SIGKILLs the process group of an unreaped leader. A pid below 2 names the caller's own group
/// or init, so it is refused.
fn kill_group(child: &std::process::Child) {
    let Ok(pgid) = i32::try_from(child.id()) else {
        return;
    };
    if pgid < 2 {
        return;
    }
    // SAFETY: killpg has no memory effects. The group exists as long as a member lives, so a
    // reused id can only be reached after the whole group is gone.
    unsafe {
        libc::killpg(pgid, libc::SIGKILL);
    }
}
