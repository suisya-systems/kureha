//! Whether each source of pending entries can be read (kureha#42): the time of its last good
//! read, and whether the person has been told it is unreadable. A failed read is a log line; the
//! person is told once when it has lasted past the limit, and once more when it reads again.

use std::collections::HashMap;
use std::time::Duration;
use tokio::time::Instant;

/// How long a source may stay unreadable before the person is told, unless the setting says
/// otherwise.
pub const DEFAULT_LIMIT: Duration = Duration::from_secs(600);

struct Entry {
    /// The last good read; for a source never read yet, when it was first tried.
    last_good: Instant,
    /// The person was told it is unreadable, and has not yet been told it is back.
    told: bool,
}

pub(super) struct Health {
    limit: Duration,
    sources: HashMap<String, Entry>,
}

impl Health {
    pub(super) fn new() -> Self {
        Health {
            limit: DEFAULT_LIMIT,
            sources: HashMap::new(),
        }
    }

    pub(super) fn set_limit(&mut self, limit: Duration) {
        self.limit = limit;
    }

    pub(super) fn limit(&self) -> Duration {
        self.limit
    }

    /// A read of `source` failed; true when the person is to be told now.
    pub(super) fn failed(&mut self, source: &str, now: Instant) -> bool {
        let limit = self.limit;
        let e = self.sources.entry(source.to_string()).or_insert(Entry {
            last_good: now,
            told: false,
        });
        !e.told && now.duration_since(e.last_good) >= limit
    }

    /// A read of `source` was good; true when the person was told it is unreadable and is to be
    /// told it is back.
    pub(super) fn good(&mut self, source: &str, now: Instant) -> bool {
        let e = self.sources.entry(source.to_string()).or_insert(Entry {
            last_good: now,
            told: false,
        });
        e.last_good = now;
        e.told
    }

    /// Forgets, for every source, that the person was told it is unreadable: a resume calls it,
    /// since the stop before it may have cancelled that DM before it was sent. A source still
    /// unreadable is told again; a recovery is told only after a new warning.
    pub(super) fn forget_told(&mut self) {
        for e in self.sources.values_mut() {
            e.told = false;
        }
    }

    /// Records whether the person has been told `source` is unreadable.
    pub(super) fn set_told(&mut self, source: &str, told: bool) {
        if let Some(e) = self.sources.get_mut(source) {
            e.told = told;
        }
    }
}
