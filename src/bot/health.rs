//! Whether each source of pending entries can be read (kureha#42): the time of its last good
//! read, and whether the person has been told it is unreadable. A failed read is a log line; the
//! person is told once when it has lasted past the limit, and once more when it reads again.
//!
//! This is the one owner of the told mark (kureha#71). The read path only says when a DM is due;
//! the outbox's sender asks [`Health::hand_over`] just before it hands a health DM to Discord and
//! calls [`Health::delivered`] once Discord took it. Nothing else writes the mark: a DM that is
//! cancelled, refused at a closed gate or refused by Discord leaves it as it was.

use super::mail_fetch::Unknown;
use std::collections::HashMap;
use std::time::Duration;
use tokio::time::Instant;

/// How long a source may stay unreadable before the person is told, unless the setting says
/// otherwise.
pub const DEFAULT_LIMIT: Duration = Duration::from_secs(600);

/// A DM about whether a source can be read: which source, and whether it says the source is
/// unreadable (`warning`) or readable again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HealthDm {
    pub(super) source: String,
    pub(super) warning: bool,
}

struct Entry {
    /// The last good read; for a source never read yet, when it was first tried.
    last_good: Instant,
    /// Whether the last read was good.
    readable: bool,
    /// Discord took a warning for it, and no recovery since.
    told: bool,
    /// Why the last read failed, for a source whose warning says it (the mail program's file).
    why: Option<Unknown>,
    /// For a source that is timed by its reader ([`Health::bad_for`]): how long the failure had
    /// lasted at the last read of it. It is judged in place of `last_good`.
    lasted: Option<Duration>,
    /// How many reads the reader has told of it by [`Health::bad_for`] and [`Health::well`].
    reads: u64,
    /// Nothing reads it any more ([`Health::unread`]): no warning is due until it is read again.
    void: bool,
}

impl Entry {
    fn over(&self, now: Instant, limit: Duration) -> bool {
        self.lasted
            .unwrap_or_else(|| now.duration_since(self.last_good))
            >= limit
    }
}

pub(super) struct Health {
    limit: Duration,
    sources: HashMap<String, Entry>,
    /// Whether makiba is connected in this run (kureha#360, `crate::makiba`): with it not
    /// connected nothing reads it, so it is never unreadable.
    makiba: bool,
    /// makiba was read well in this run, and the record does not hold the mark of it yet.
    unmarked: bool,
}

impl Health {
    pub(super) fn new() -> Self {
        Health {
            limit: DEFAULT_LIMIT,
            sources: HashMap::new(),
            makiba: true,
            unmarked: false,
        }
    }

    pub(super) fn set_unmarked(&mut self, unmarked: bool) {
        self.unmarked = unmarked;
    }

    pub(super) fn unmarked(&self) -> bool {
        self.unmarked
    }

    pub(super) fn set_makiba(&mut self, connected: bool) {
        self.makiba = connected;
    }

    pub(super) fn makiba(&self) -> bool {
        self.makiba
    }

    pub(super) fn set_limit(&mut self, limit: Duration) {
        self.limit = limit;
    }

    pub(super) fn limit(&self) -> Duration {
        self.limit
    }

    fn entry(&mut self, source: &str, now: Instant) -> &mut Entry {
        self.sources.entry(source.to_string()).or_insert(Entry {
            last_good: now,
            readable: true,
            told: false,
            why: None,
            lasted: None,
            reads: 0,
            void: false,
        })
    }

    /// A read of `source` was bad, and had been for `lasted` of the reader's own clock: the warning
    /// is due by that, not by the time since a good read (kureha#321).
    pub(super) fn bad_for(&mut self, source: &str, lasted: Duration, now: Instant) {
        let e = self.entry(source, now);
        e.readable = false;
        e.lasted = Some(lasted);
        e.reads += 1;
        e.void = false;
    }

    /// A read of `source`, a source that is timed by its reader, was good.
    pub(super) fn well(&mut self, source: &str, now: Instant) {
        self.good(source, now);
        let e = self.entry(source, now);
        e.lasted = None;
        e.reads += 1;
    }

    /// Nothing reads `source` any more: a warning that was not told is no longer due. A told one
    /// stays told until a good read, also one that Discord takes only after this.
    pub(super) fn unread(&mut self, source: &str) {
        if let Some(e) = self.sources.get_mut(source) {
            e.void = true;
        }
    }

    /// The count of reads of `source`.
    pub(super) fn reads(&self, source: &str) -> u64 {
        self.sources.get(source).map_or(0, |e| e.reads)
    }

    /// As [`Health::failed`], for a source whose warning says `why`.
    pub(super) fn failed_for(&mut self, source: &str, why: Unknown, now: Instant) -> bool {
        self.entry(source, now).why = Some(why);
        self.failed(source, now)
    }

    /// Whether a warning that says `why` still says why its source does not read: asked with
    /// [`Health::hand_over`], so that a reason that changed while the DM waited is not told.
    pub(super) fn still_for(&self, source: &str, why: Unknown) -> bool {
        self.sources.get(source).is_some_and(|e| e.why == Some(why))
    }

    /// A read of `source` failed; true when a warning is due now.
    pub(super) fn failed(&mut self, source: &str, now: Instant) -> bool {
        let limit = self.limit;
        let e = self.entry(source, now);
        e.readable = false;
        !e.told && e.over(now, limit)
    }

    /// A read of `source` was good; true when a recovery is due now.
    pub(super) fn good(&mut self, source: &str, now: Instant) -> bool {
        let e = self.entry(source, now);
        e.last_good = now;
        e.readable = true;
        e.told
    }

    /// Whether `dm` is still to go out now, just before it is handed to Discord: a warning while
    /// it is still due, a recovery while the person was told and the source reads well. A DM the
    /// source's state moved past while it waited is dropped.
    pub(super) fn hand_over(&self, dm: &HealthDm, now: Instant) -> bool {
        let Some(e) = self.sources.get(&dm.source) else {
            return false;
        };
        if dm.warning {
            !e.told && !e.readable && !e.void && e.over(now, self.limit)
        } else {
            e.told && e.readable
        }
    }

    /// Discord took `dm`: the one write of the told mark.
    pub(super) fn delivered(&mut self, dm: &HealthDm) {
        if let Some(e) = self.sources.get_mut(&dm.source) {
            e.told = dm.warning;
        }
    }
}
