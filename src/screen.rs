//! The part of `makiba screen model` kureha reads. The output is `{"interface": N, "model": {...}}`:
//! the interface version at the top, and under `"model"` the pending entries the screen draws for
//! the person (`answers.entries`, `merges`, `hand_merges`) and `ready`. Every other key
//! is ignored, and of an entry only its ids and the fields the ranking step uses are kept. The
//! ranking also reads `ready.not_ready`, whose reasons say which work holds which.
//!
//! The fields read only for the ranking or the DM (`issue`, `heading`, `ready`, and the texts of
//! [`Words`]) are read leniently: a value
//! of another type reads as absent and never fails the read.

use crate::Error;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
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
    /// What the DM's layout shows of the entry. Not part of [`Pending::version`].
    pub words: Words,
}

/// The texts of a pending entry that the DM lays out (kureha#271), each `None` when makiba does
/// not state it. An answer entry's come from its `plain` (the person's language) where that is
/// stated, else from the entry's own fields, as they were asked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Words {
    /// Whether the entry states `plain`.
    pub plain: bool,
    /// The question; lines below its first are part of what is decided.
    pub question: Option<String>,
    /// What a merge is about: the title of its card.
    pub subject: Option<String>,
    pub if_yes: Option<String>,
    pub if_no: Option<String>,
    pub recommend: Option<String>,
    pub why: Option<String>,
    pub background: Option<String>,
    /// Beside `plain`: the question as it was asked and its background, in one text.
    pub original: Option<String>,
    /// A merge's checks and warnings, as makiba words them.
    pub checks: Option<String>,
    pub warnings: Option<String>,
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
    /// Its answer entries, by id, as [`offers`] tells of them.
    pub offers: BTreeMap<i64, Offer>,
    /// The answer entries that state a version and share their id with no other entry, by id.
    pub explains: BTreeMap<i64, Explain>,
}

/// What the screen says of the explanation of an answer entry (kureha#276).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Explain {
    pub version: String,
    /// Whether makiba takes a request for more explanation of it: `lines.explain` is stated.
    pub asked_by_button: bool,
    /// The explanation makiba holds, and when the request it answers was made; `None` also while
    /// makiba waits for a newer one.
    pub explained: Option<(jiff::Timestamp, String)>,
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
    question: Option<Value>,
    background: Option<Value>,
    if_yes: Option<Value>,
    if_no: Option<Value>,
    recommend: Option<Value>,
    why: Option<Value>,
    plain: Option<Value>,
    card: Option<Value>,
    row: Option<Value>,
    if_yes_words: Option<Value>,
    if_no_words: Option<Value>,
}

/// A text that says something; a blank one, or a value of another type, is not stated.
fn stated(value: Option<&Value>) -> Option<String> {
    text_of(value).filter(|s| !s.trim().is_empty())
}

/// The texts of an entry of the screen's list `part`, read leniently.
fn words_of(part: &str, e: &Entry) -> Words {
    let card = |key: &str| stated(e.card.as_ref().and_then(|c| c.get(key)));
    match part {
        "answer" => {
            // Without a question of its own `plain` is not in the shape makiba writes.
            let plain = e
                .plain
                .as_ref()
                .filter(|p| stated(p.get("question")).is_some());
            let of = |key: &str| stated(plain.and_then(|p| p.get(key)));
            let own = stated(e.background.as_ref());
            // Beside `plain`, the entry's own background holds the question as asked, too.
            let (background, original) = match plain {
                Some(_) => (of("background"), own),
                None => (own, None),
            };
            Words {
                plain: plain.is_some(),
                question: of("question").or_else(|| stated(e.question.as_ref())),
                if_yes: of("if_yes").or_else(|| stated(e.if_yes.as_ref())),
                if_no: of("if_no").or_else(|| stated(e.if_no.as_ref())),
                recommend: of("recommend").or_else(|| stated(e.recommend.as_ref())),
                why: of("why").or_else(|| stated(e.why.as_ref())),
                background,
                original,
                ..Words::default()
            }
        }
        "merge" => Words {
            question: card("ask_words"),
            subject: card("title"),
            if_yes: card("if_yes_words"),
            if_no: card("if_no_words"),
            checks: card("gate_words"),
            warnings: card("warnings_words"),
            ..Words::default()
        },
        _ => Words {
            question: stated(e.row.as_ref().and_then(|r| r.get("title"))),
            if_yes: stated(e.if_yes_words.as_ref()),
            if_no: stated(e.if_no_words.as_ref()),
            ..Words::default()
        },
    }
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
                let words = words_of(part, &e);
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
                    words,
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
    let (offers, explains) = offers_in(&serde_json::from_str(text)?);
    Ok(View {
        entries,
        not_ready,
        offers,
        explains,
    })
}

/// What the screen says of one of its answer entries, for the yes and no buttons (kureha#9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// `None` when the entry states no text version.
    pub version: Option<String>,
    /// Whether a button may carry the person's yes or no to it.
    pub by_button: bool,
    /// Whether a button may, once the person has typed the PIN (kureha#277). Never true together
    /// with `by_button`.
    pub by_pin: bool,
}

/// The stops of makiba's own whose question a button may answer. A `stop_line` that is null is a
/// question that is none of makiba's stops, and may be answered too; any other one lets something
/// through or gives an agent more, and gets no button, also one that is new.
const BUTTON_STOPS: &[&str] = &["ended", "budget", "decision", "starved_project"];

/// The stops that let something through and that a button may answer with the PIN: their question
/// names in its first line all that a yes lets through (`transfer`: the file, its size and the
/// task; `read_path`: the project and the path). Not here, and so answered by the command alone:
/// those whose details stand below the question (`admit`, `push_gate`, `local_proof`, `auto_mode`,
/// `tests`, `tracked_write`, `gate`), of which no capture shows the shape yet; `pause` and
/// `deps_fetch`, which ask for something at the machine; `test_first`, whose words were not seen.
const PIN_STOPS: &[&str] = &["transfer", "read_path"];

/// The fields of an answer entry as makiba 0.8.1 writes them, and those of its `plain`. One that
/// is not here may say something of the question that the DM does not show.
const KNOWN: &[&str] = &[
    "age_s",
    "asked_at",
    "background",
    "explain",
    "heading",
    "id",
    "if_no",
    "if_yes",
    "issue",
    "lines",
    "original",
    "plain",
    "project",
    "question",
    "range_id",
    "recommend",
    "recommended_answer",
    "row",
    "shell",
    "stop_kind",
    "stop_line",
    "summary",
    "task_id",
    "version",
    "why",
];
const KNOWN_PLAIN: &[&str] = &[
    "background",
    "if_no",
    "if_yes",
    "question",
    "recommend",
    "why",
];

/// Whether every field of `object` that is not null is one of `known`.
fn only(object: &Value, known: &[&str]) -> bool {
    object.as_object().is_some_and(|o| {
        o.iter()
            .all(|(key, value)| value.is_null() || known.contains(&key.as_str()))
    })
}

/// Whether the DM, which shows the words of `plain`, asks what the entry itself asks: `plain`
/// states the question and what yes and no lead to, each as the entry's own text in the same
/// place. No field is there that kureha does not know.
fn says_itself(e: &Value) -> bool {
    let Some(plain) = e.get("plain") else {
        return false;
    };
    let same = |key: &str| stated(plain.get(key)).is_some() && e.get(key) == plain.get(key);
    only(e, KNOWN)
        && only(plain, KNOWN_PLAIN)
        && ["question", "if_yes", "if_no"].into_iter().all(same)
}

/// The answer entries of one `makiba screen model` output, by id. It is read from the lists as
/// makiba gives them, not from [`read`]'s entries: one that has no version is dropped there, and
/// would no longer show that its id is shared. A field that is missing or of another type is
/// never taken for null.
pub fn offers(text: &str) -> Result<BTreeMap<i64, Offer>, Error> {
    Ok(read(text)?.offers)
}

/// The [`Explain`] of the answer entry `e`, read leniently; `None` without a version.
fn explain_of(e: &Value) -> Option<Explain> {
    let version = stated(e.get("version"))?;
    // makiba tells by `waiting`, from the order of its events and not from their times, whether the
    // newest explanation came after the newest request.
    let done = e.get("explain");
    let done = done.filter(|x| x.get("waiting") == Some(&Value::Bool(false)));
    let explained = done.and_then(|x| {
        let asked = text_of(x.get("asked")?.get("at"))?.parse().ok()?;
        Some((asked, stated(x.get("explained")?.get("text"))?))
    });
    Some(Explain {
        version,
        asked_by_button: stated(e.get("lines").and_then(|l| l.get("explain"))).is_some(),
        explained,
    })
}

fn offers_in(output: &Value) -> (BTreeMap<i64, Offer>, BTreeMap<i64, Explain>) {
    let model = output.get("model");
    let list = |v: Option<&Value>| v.and_then(Value::as_array).cloned().unwrap_or_default();
    let answers = list(
        model
            .and_then(|m| m.get("answers"))
            .and_then(|a| a.get("entries")),
    );
    let merges = list(model.and_then(|m| m.get("merges")));
    let by_hand = list(model.and_then(|m| m.get("hand_merges")));
    let id_of = |e: &Value| e.get("id").and_then(Value::as_i64);
    let mut times: BTreeMap<i64, usize> = BTreeMap::new();
    for id in [&answers, &merges, &by_hand]
        .into_iter()
        .flatten()
        .filter_map(id_of)
    {
        *times.entry(id).or_default() += 1;
    }
    let offer = |e: &Value| {
        let id = id_of(e)?;
        let version = text_of(e.get("version"));
        let lines = e.get("lines");
        let line = |v: Option<&Value>| stated(v).is_some();
        let (press, pin) = match e.get("stop_line") {
            Some(Value::Null) => (true, false),
            Some(Value::String(s)) => (
                BUTTON_STOPS.contains(&s.as_str()),
                PIN_STOPS.contains(&s.as_str()),
            ),
            _ => (false, false),
        };
        let open = times.get(&id) == Some(&1)
            && version.as_ref().is_some_and(|v| !v.trim().is_empty())
            && line(lines.and_then(|l| l.get("yes")))
            && line(lines.and_then(|l| l.get("no")))
            && line(lines.and_then(|l| l.get("explain")))
            && e.get("shell").is_some_and(Value::is_null);
        let offer = Offer {
            version,
            by_button: open && press,
            by_pin: open && pin && !press && says_itself(e),
        };
        Some((id, offer))
    };
    let explain = |e: &Value| {
        let id = id_of(e).filter(|id| times.get(id) == Some(&1))?;
        Some((id, explain_of(e)?))
    };
    (
        answers.iter().filter_map(offer).collect(),
        answers.iter().filter_map(explain).collect(),
    )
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
    let run = loop {
        match Run::start(Command::new(program).args(["screen", "model"]), end) {
            Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(20));
            }
            other => break other?,
        }
    };
    let Some(ended) = run.finish()? else {
        return Err(timed_out(deadline));
    };
    if !ended.status.success() {
        return Err(Error::Command(
            String::from_utf8_lossy(&ended.err).trim().to_string(),
        ));
    }
    String::from_utf8(ended.out).map_err(|e| Error::Command(e.to_string()))
}

/// How a command that ended before its deadline ended.
pub(crate) struct Ended {
    pub(crate) status: ExitStatus,
    pub(crate) out: Vec<u8>,
    pub(crate) err: Vec<u8>,
}

/// A command started in a process group of its own, which is killed and reaped at `end`.
pub(crate) struct Run {
    child: Child,
    pipes: mpsc::Receiver<(Pipe, Vec<u8>)>,
    end: Instant,
}

impl Run {
    /// Starts `command` with its output collected; an error means that it did not start.
    pub(crate) fn start(command: &mut Command, end: Instant) -> std::io::Result<Run> {
        let mut child = command
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (tx, pipes) = mpsc::channel();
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
        Ok(Run { child, pipes, end })
    }

    /// Waits for its end; `None` when the deadline passed first, whatever came late.
    pub(crate) fn finish(mut self) -> std::io::Result<Option<Ended>> {
        // The deadline is checked before an exit is accepted, so a child that finished after it
        // is late. The exit is only observed (not reaped) until its group has been killed, so
        // the group id cannot have been reused.
        loop {
            if Instant::now() >= self.end {
                kill_group(&self.child);
                let _ = self.child.wait();
                return Ok(None);
            }
            if has_exited(&self.child) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // A descendant of the group may still hold the pipes: end it, then reap the leader.
        kill_group(&self.child);
        let status = self.child.wait()?;
        let (mut out, mut err) = (None, None);
        while out.is_none() || err.is_none() {
            let left = self.end.saturating_duration_since(Instant::now());
            match self.pipes.recv_timeout(left) {
                Ok((Pipe::Out, bytes)) => out = Some(bytes),
                Ok((Pipe::Err, bytes)) => err = Some(bytes),
                Err(_) => return Ok(None),
            }
        }
        if Instant::now() > self.end {
            return Ok(None);
        }
        Ok(Some(Ended {
            status,
            out: out.unwrap_or_default(),
            err: err.unwrap_or_default(),
        }))
    }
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
    // An error (not our child any more) is read as exited, so the loop cannot spin forever.
    exit_seen(child).unwrap_or(true)
}

/// As [`has_exited`], but an error is told: then the child may be gone and its id another's, so
/// its group may not be signalled any more.
pub(crate) fn exit_seen(child: &std::process::Child) -> std::io::Result<bool> {
    // SAFETY: `info` is zeroed and only written by waitid; WNOWAIT leaves the child unreaped.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let rc = libc::waitid(
            libc::P_PID,
            child.id() as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        );
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(info.si_pid() != 0)
    }
}

/// SIGKILLs the process group of an unreaped leader. A pid below 2 names the caller's own group
/// or init, so it is refused.
pub(crate) fn kill_group(child: &std::process::Child) {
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
