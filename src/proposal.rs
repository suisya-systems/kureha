//! What the AI proposes to put in front of the person, read through a schema.
//!
//! A [`Proposal`] has three fields and refuses any other: there is no field for approval,
//! permission, recipient, deadline or count, so a proposal cannot carry one. [`check`] then keeps
//! only the proposals whose every observation id was handed to the AI and is still current.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// The id of a recorded observation, as the AI was handed it.
pub type ObservationId = i64;

/// One thing the AI proposes the person should decide.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    /// What the person is asked to decide, in the person's words.
    pub decide: String,
    /// Why it needs the person now.
    pub why_now: String,
    /// The observations the proposal rests on, each from the set handed to the AI.
    pub observation_ids: Vec<ObservationId>,
}

/// The JSON schema of a [`Proposal`], as `kureha schema proposal` prints it.
pub fn schema() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(Proposal)).expect("a schema is JSON")
}

/// Reads the proposals the AI returned: a JSON array of [`Proposal`].
pub fn read(text: &str) -> Result<Vec<Proposal>, serde_json::Error> {
    serde_json::from_str(text)
}

/// Why a proposal was dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// It names an observation id that was not handed to the AI.
    NotHanded(ObservationId),
    /// It names an observation id that was handed but is no longer current.
    NotCurrent(ObservationId),
}

/// A proposal [`check`] dropped, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dropped {
    pub proposal: Proposal,
    pub reason: Reason,
}

/// What [`check`] kept and what it dropped, each in the order given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Checked {
    pub kept: Vec<Proposal>,
    pub dropped: Vec<Dropped>,
}

/// Keeps each proposal whose every observation id is in `handed` and in `current`; drops the
/// others, each with the first id that fails (an id outside `handed` is named as such even when it
/// is also not current).
pub fn check(
    proposals: Vec<Proposal>,
    handed: &BTreeSet<ObservationId>,
    current: &BTreeSet<ObservationId>,
) -> Checked {
    let mut checked = Checked::default();
    for proposal in proposals {
        let reason = proposal.observation_ids.iter().find_map(|id| {
            if !handed.contains(id) {
                Some(Reason::NotHanded(*id))
            } else if !current.contains(id) {
                Some(Reason::NotCurrent(*id))
            } else {
                None
            }
        });
        match reason {
            Some(reason) => checked.dropped.push(Dropped { proposal, reason }),
            None => checked.kept.push(proposal),
        }
    }
    checked
}
