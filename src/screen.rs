//! The entries that wait for the person, in kureha's own types. `src/makiba/screen.rs` reads them
//! from `makiba screen model`; its public names are given here too.

use std::collections::BTreeMap;

pub use crate::makiba::screen::{
    INTERFACE, READ_DEADLINE, offers, parse, read, read_command, read_from_makiba,
};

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
