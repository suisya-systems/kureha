//! The one place a message leaves the bot (kureha#138): every call that carries text to Discord
//! goes through [`Bounded`], so a text over Discord's length limit is cut there, with a mark,
//! whatever built it. Without it a message Discord refuses is refused again at every retry, and
//! the person is not told.

use super::{Discord, InteractionRef, Outgoing};
use std::future::Future;
use std::sync::Arc;

/// Discord refuses message content over this many characters.
pub const MESSAGE_LIMIT: usize = 2000;

/// `text` as it is, or cut to [`MESSAGE_LIMIT`] characters ending in an ellipsis.
pub fn bounded(text: String) -> String {
    if text.chars().count() <= MESSAGE_LIMIT {
        return text;
    }
    // Room for the mark, and for a closing code fence when the cut lands inside one.
    let mut cut: String = text.chars().take(MESSAGE_LIMIT - 5).collect();
    if open_fence(&cut) {
        cut.push_str("…\n```");
    } else {
        cut.push('…');
    }
    cut
}

/// Whether `text` ends inside a code fence: counts the fence delimiters (three backticks) that
/// are not escaped by a backslash, left to right.
fn open_fence(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let (mut i, mut open) = (0, false);
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 2,
            '`' if chars[i..].starts_with(&['`', '`', '`']) => {
                open = !open;
                i += 3;
            }
            _ => i += 1,
        }
    }
    open
}

fn fit(msg: Outgoing) -> Outgoing {
    Outgoing {
        text: bounded(msg.text),
        buttons: msg.buttons,
    }
}

/// A [`Discord`] that holds every text it is handed within the limit before the real one sees it.
pub struct Bounded<D>(pub Arc<D>);

impl<D: Discord> Discord for Bounded<D> {
    fn send(&self, channel: u64, msg: Outgoing) -> impl Future<Output = Result<(), String>> + Send {
        self.0.send(channel, fit(msg))
    }
    fn open_dm(&self, user: u64) -> impl Future<Output = Result<u64, String>> + Send {
        self.0.open_dm(user)
    }
    fn send_note(
        &self,
        channel: u64,
        msg: Outgoing,
    ) -> impl Future<Output = Result<Option<u64>, String>> + Send {
        self.0.send_note(channel, fit(msg))
    }
    fn edit(
        &self,
        channel: u64,
        id: u64,
        msg: Outgoing,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.0.edit(channel, id, fit(msg))
    }
    fn respond(
        &self,
        interaction: &InteractionRef,
        msg: Outgoing,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.0.respond(interaction, fit(msg))
    }
    fn defer(
        &self,
        interaction: &InteractionRef,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.0.defer(interaction)
    }
    fn followup(
        &self,
        interaction: &InteractionRef,
        msg: Outgoing,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.0.followup(interaction, fit(msg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_inside_a_code_fence_closes_it_within_the_limit() {
        let text = format!("```\n{}", "あ".repeat(3000));
        let cut = bounded(text);
        assert!(cut.chars().count() <= MESSAGE_LIMIT);
        assert!(cut.ends_with("…\n```"));
        assert_eq!(cut.matches("```").count() % 2, 0);
    }

    #[test]
    fn an_escaped_fence_delimiter_opens_nothing() {
        assert!(!open_fence("a \\``` b"));
        assert!(open_fence("a \\``` b ```\ncode"));
        assert!(!open_fence("```\ncode\n``` done"));
        let text = format!("\\``` ```\n{}", "x".repeat(3000));
        let cut = bounded(text);
        assert!(cut.chars().count() <= MESSAGE_LIMIT);
        assert!(cut.ends_with("…\n```"));
    }

    #[test]
    fn a_plain_cut_ends_in_the_mark() {
        let cut = bounded("x".repeat(3000));
        assert_eq!(cut.chars().count(), MESSAGE_LIMIT - 4);
        assert!(cut.ends_with('…'));
    }
}
