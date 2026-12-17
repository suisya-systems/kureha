//! The DM filter: only the person's DM gets through.

use super::Incoming;
use std::fmt;

/// Why an event was ignored. Its text names ids only, never the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ignored {
    pub reason: String,
    pub author: u64,
    pub guild: Option<u64>,
    pub channel: u64,
}

impl fmt::Display for Ignored {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guild = self.guild.map_or("-".to_string(), |g| g.to_string());
        write!(
            f,
            "ignored: {} (author {}, guild {guild}, channel {})",
            self.reason, self.author, self.channel
        )
    }
}

/// Accepts an event only when the person wrote it outside any guild, that is in a DM: a bot
/// is reached outside a guild only by DM.
pub fn filter(person: u64, ev: &Incoming) -> Result<(), Ignored> {
    let ignored = |reason: String| Ignored {
        reason,
        author: ev.author(),
        guild: ev.guild(),
        channel: ev.channel(),
    };
    if ev.author() != person {
        return Err(ignored(format!("other user {}", ev.author())));
    }
    if let Some(g) = ev.guild() {
        return Err(ignored(format!("guild {g}")));
    }
    Ok(())
}
