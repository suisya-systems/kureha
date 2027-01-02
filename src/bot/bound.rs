//! The one place a message leaves the bot (kureha#138): every call that carries text to Discord
//! goes through [`Bounded`], so a text over Discord's length limit is cut there, with a mark,
//! whatever built it. Without it a message Discord refuses is refused again at every retry, and
//! the person is not told.

use super::{Discord, Form, InteractionRef, Laid, LaidError, Outgoing, Past, WordsForm};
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

fn fit_laid(msg: Laid) -> Laid {
    Laid {
        plain: fit(msg.plain),
        ..msg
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
    fn newest_messages(
        &self,
        channel: u64,
        before: Option<u64>,
    ) -> impl Future<Output = Result<Vec<Past>, String>> + Send {
        self.0.newest_messages(channel, before)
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
    // A layout is measured where it is made (`layout.rs`); its plain text is bounded here.
    fn send_laid(
        &self,
        channel: u64,
        msg: Laid,
    ) -> impl Future<Output = Result<(), LaidError>> + Send {
        self.0.send_laid(channel, fit_laid(msg))
    }
    fn send_laid_note(
        &self,
        channel: u64,
        msg: Laid,
    ) -> impl Future<Output = Result<Option<u64>, LaidError>> + Send {
        self.0.send_laid_note(channel, fit_laid(msg))
    }
    fn edit_laid(
        &self,
        channel: u64,
        id: u64,
        msg: Laid,
    ) -> impl Future<Output = Result<(), LaidError>> + Send {
        self.0.edit_laid(channel, id, fit_laid(msg))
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
    fn acknowledge(
        &self,
        interaction: &InteractionRef,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.0.acknowledge(interaction)
    }
    fn ask_pin(
        &self,
        interaction: &InteractionRef,
        form: Form,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.0.ask_pin(interaction, form)
    }
    fn ask_words(
        &self,
        interaction: &InteractionRef,
        form: WordsForm,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.0.ask_words(interaction, form)
    }
    fn followup(
        &self,
        interaction: &InteractionRef,
        msg: Outgoing,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.0.followup(interaction, fit(msg))
    }
    fn answer_deferred(
        &self,
        interaction: &InteractionRef,
        msg: Laid,
    ) -> impl Future<Output = Result<(), LaidError>> + Send {
        self.0.answer_deferred(interaction, fit_laid(msg))
    }
    fn followup_laid(
        &self,
        interaction: &InteractionRef,
        msg: Laid,
    ) -> impl Future<Output = Result<(), LaidError>> + Send {
        self.0.followup_laid(interaction, fit_laid(msg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Notes each laid-out call, and refuses it.
    #[derive(Default)]
    struct Layouts(std::sync::Mutex<Vec<(&'static str, serde_json::Value, usize)>>);

    impl Layouts {
        fn refuse<T>(&self, call: &'static str, msg: Laid) -> Result<T, LaidError> {
            let plain = msg.plain.text.chars().count();
            self.0.lock().unwrap().push((call, msg.components, plain));
            Err(LaidError::Refused("no".into()))
        }
    }

    impl Discord for Layouts {
        async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
            panic!("a layout was sent as plain text")
        }
        async fn send_note(&self, _: u64, _: Outgoing) -> Result<Option<u64>, String> {
            panic!("a layout was sent as plain text")
        }
        async fn edit(&self, _: u64, _: u64, _: Outgoing) -> Result<(), String> {
            panic!("a layout was edited as plain text")
        }
        async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
            self.refuse("send", msg)
        }
        async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
            self.refuse("note", msg)
        }
        async fn edit_laid(&self, _: u64, _: u64, msg: Laid) -> Result<(), LaidError> {
            self.refuse("edit", msg)
        }
        async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
            Ok(())
        }
        async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
            Ok(())
        }
        async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
            Ok(())
        }
    }

    /// The bot holds only the bounded Discord: a layout, and what became of it, pass through.
    #[tokio::test]
    async fn no_layout_is_lost_on_the_way_out() {
        let inner = Arc::new(Layouts::default());
        let bounded = Bounded(inner.clone());
        let laid = || Laid {
            components: serde_json::json!([{"type": 10, "content": "x"}]),
            plain: Outgoing::composed("x".repeat(3000)),
        };
        let refused = LaidError::Refused("no".into());
        assert_eq!(bounded.send_laid(1, laid()).await, Err(refused.clone()));
        assert_eq!(
            bounded.send_laid_note(1, laid()).await,
            Err(refused.clone())
        );
        assert_eq!(bounded.edit_laid(1, 2, laid()).await, Err(refused));
        let seen = inner.0.lock().unwrap();
        assert_eq!(
            seen.iter().map(|s| s.0).collect::<Vec<_>>(),
            ["send", "note", "edit"]
        );
        for (_, components, plain) in seen.iter() {
            assert_eq!(*components, laid().components);
            assert!(*plain <= MESSAGE_LIMIT);
        }
    }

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
