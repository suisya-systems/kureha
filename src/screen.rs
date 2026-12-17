//! The part of `makiba screen model` kureha reads. The output is `{"interface": N, "model": {...}}`:
//! the interface version at the top, and under `"model"` the pending entries the screen draws for
//! the person (`answers.entries`, `merges`, `hand_merges`) and `ready`. Every other key
//! is ignored, and of an entry only its ids and the fields the ranking step uses are kept. The
//! ranking also reads `ready.not_ready`, whose reasons say which work holds which.
//!
//! The fields read only for the ranking or the DM line (`issue`, `deadline`, `heading`, `ready`)
//! are read leniently: a value
//! of another type reads as absent and never fails the read.

use crate::Error;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::Value;
use std::process::Command;

/// The interface version of `makiba screen` output this reader was written for.
pub const INTERFACE: i64 = 2;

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
    pub recommended_answer: Option<String>,
    pub stop_kind: Option<String>,
    /// The kind and the question in the person's words, as `answers.entries[].heading` states it
    /// (an answer entry only). Not part of [`Pending::version`].
    pub heading: Option<String>,
    /// The ref of the work the entry belongs to (`project#n`), when the screen states one. Not
    /// part of [`Pending::version`].
    pub issue: Option<String>,
    /// When the decision is due, when the screen states one as a time. Not part of
    /// [`Pending::version`].
    pub deadline: Option<Timestamp>,
}

/// One item of `ready.not_ready`: work that cannot start yet, and the screen's reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotReady {
    pub r#ref: Option<String>,
    /// The screen's kind of the item, such as `held`; `None` when it is not text.
    pub kind: Option<String>,
    /// `None` when the item is not an object or its reason is not text.
    pub reason: Option<String>,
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
    /// The version of this entry: a fingerprint of what is kept of it, apart from its age, which
    /// changes at every read. The screen gives entries no version of their own, so a change of
    /// any kept field is what makes a new version.
    pub fn version(&self) -> String {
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
    /// Read leniently: a value that is not text reads as absent.
    heading: Option<Value>,
    issue: Option<Value>,
    deadline: Option<Value>,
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
                let issue = issue_ref(e.issue, e.project.as_deref());
                Some(Pending {
                    part,
                    id: e.id?,
                    task_id: e.task_id,
                    project: e.project,
                    age_s: e.age_s,
                    recommended_answer: e.recommended_answer,
                    stop_kind: e.stop_kind,
                    heading: if part == "answer" {
                        e.heading.and_then(|v| v.as_str().map(str::to_string))
                    } else {
                        None
                    },
                    issue,
                    deadline: e
                        .deadline
                        .and_then(|v| v.as_str().and_then(|s| s.parse().ok())),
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
                    reason: text_of(item.get("reason")),
                })
                .collect()
        });
    Ok(View { entries, not_ready })
}

fn text_of(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_string)
}

/// Runs `makiba screen model` and returns what it printed.
pub fn read_from_makiba() -> Result<String, Error> {
    let out = Command::new("makiba").args(["screen", "model"]).output()?;
    if !out.status.success() {
        return Err(Error::Command(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| Error::Command(e.to_string()))
}
