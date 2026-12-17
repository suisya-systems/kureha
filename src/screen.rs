//! The part of `makiba screen model` kureha reads: its interface version and the pending entries
//! the screen draws for the person (`answers.entries`, `merges`, `hand_merges`). Every other key
//! is ignored, and of an entry only its ids and the fields the ranking step uses are kept.

use crate::Error;
use serde::Deserialize;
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

#[derive(Deserialize)]
struct Model {
    interface: Option<i64>,
    #[serde(default)]
    answers: Answers,
    #[serde(default)]
    merges: Vec<Entry>,
    #[serde(default)]
    hand_merges: Vec<Entry>,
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
}

/// The pending entries of one `makiba screen model` output, in the screen's order.
pub fn parse(text: &str) -> Result<Vec<Pending>, Error> {
    let model: Model = serde_json::from_str(text)?;
    if model.interface != Some(INTERFACE) {
        return Err(Error::Interface(model.interface));
    }
    let parts = [
        ("answer", model.answers.entries),
        ("merge", model.merges),
        ("hand_merge", model.hand_merges),
    ];
    Ok(parts
        .into_iter()
        .flat_map(|(part, entries)| {
            entries.into_iter().filter_map(move |e| {
                Some(Pending {
                    part,
                    id: e.id?,
                    task_id: e.task_id,
                    project: e.project,
                    age_s: e.age_s,
                    recommended_answer: e.recommended_answer,
                    stop_kind: e.stop_kind,
                })
            })
        })
        .collect())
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
