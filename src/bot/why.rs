//! The AI's checked "why now" for the pending DM (kureha#7).
//!
//! One model call per DM: the program hands the model the current entries and the schema of
//! [`crate::proposal`], reads the answer through that schema, and keeps a `why_now` only when
//! every id its proposal names was handed over and is still current, and the proposal names
//! exactly one entry. Counts, ages and refs on the DM line never come from the model.

use crate::order::{self, Item};
use crate::proposal::{self, ObservationId};
use crate::screen::View;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// The longest the DM waits for the model; after it the DM goes out without a "why now".
pub const LIMIT: Duration = Duration::from_secs(20);

/// The longest the DM waits for the second read of the screen that tells which entries are still
/// current.
pub const REREAD_LIMIT: Duration = Duration::from_secs(3);

/// What is handed to the model for one DM.
pub struct Handed {
    /// The whole prompt, for the model's stdin.
    pub prompt: String,
    /// The ids of the entries handed over.
    pub ids: BTreeSet<ObservationId>,
    /// The list (`answer`, `merge`, `hand_merge`) each handed id came from.
    parts: BTreeMap<ObservationId, &'static str>,
}

impl Handed {
    /// The handed ids still current in `view`: the same id in the same list, and no other entry
    /// carrying that id, so an id now meaning another entry is not current.
    pub fn current(&self, view: &View) -> BTreeSet<ObservationId> {
        view.entries
            .iter()
            .filter(|e| self.parts.get(&e.id) == Some(&e.part))
            .filter(|e| view.entries.iter().filter(|o| o.id == e.id).count() == 1)
            .map(|e| e.id)
            .collect()
    }
}

/// The prompt for the entries of `view`, or `None` when there is nothing to hand over.
///
/// An id that more than one entry carries (the screen's lists number their entries apart) is
/// not handed over: a proposal naming it could not say which entry it means.
pub fn handed(view: &View) -> Option<Handed> {
    let items = order::items(view);
    let mut count: BTreeMap<i64, usize> = BTreeMap::new();
    for item in &items {
        *count.entry(item.pending.id).or_default() += 1;
    }
    let entries: Vec<serde_json::Value> = items
        .iter()
        .filter(|i| count[&i.pending.id] == 1)
        .map(|i| entry(view, i))
        .collect();
    if entries.is_empty() {
        return None;
    }
    let parts: BTreeMap<ObservationId, &'static str> = items
        .iter()
        .filter(|i| count[&i.pending.id] == 1)
        .map(|i| (i.pending.id, i.pending.part))
        .collect();
    let ids = parts.keys().copied().collect();
    let schema = proposal::schema();
    let prompt = format!(
        "You help one person decide which pending decisions to look at first.\n\
         Below are the pending entries as JSON. For the entries that need the person now, answer \
         with a JSON array of proposals and nothing else (no prose, no code fence), each matching \
         this JSON schema:\n{schema}\n\
         Name in `observation_ids` only the `id` of the one entry the proposal is about, copied \
         exactly. Write `why_now` in Japanese, one short line: why this entry needs the person \
         now. Do not state counts, ages or refs; the program adds them.\n\
         Entries:\n{}\n",
        serde_json::Value::Array(entries)
    );
    Some(Handed { prompt, ids, parts })
}

fn entry(view: &View, item: &Item) -> serde_json::Value {
    let p = &item.pending;
    // What holds this entry's own work back, as makiba states it: the open blockers of its row.
    let blockers: Vec<String> = match p.issue.as_deref() {
        Some(own) => view
            .not_ready
            .iter()
            .flatten()
            .filter(|n| n.r#ref.as_deref() == Some(own))
            .filter_map(|n| n.blocked_by.as_ref())
            .flatten()
            .filter(|b| b.open)
            .map(|b| format!("{}#{}", b.repo, b.issue))
            .collect(),
        None => Vec::new(),
    };
    json!({
        "id": p.id,
        "heading": p.heading,
        "recommendation": p.recommended_answer,
        "age_s": p.age_s,
        "blockers": blockers,
        "holds_up": item.affects,
    })
}

/// The `why_now` of each entry the model's `answer` names validly: read through the schema, then
/// checked against `handed` and `current`. An answer that is not the schema's JSON gives none.
pub fn shown(
    answer: &str,
    handed: &BTreeSet<ObservationId>,
    current: &BTreeSet<ObservationId>,
) -> BTreeMap<ObservationId, String> {
    let Ok(proposals) = proposal::read(answer) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for p in proposal::check(proposals, handed, current).kept {
        // A proposal about no entry, or about several, is not put under any one of them.
        if let [id] = p.observation_ids[..] {
            out.entry(id).or_insert(p.why_now);
        }
    }
    out
}
