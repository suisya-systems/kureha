//! The values the bot core reads and writes, free of any Discord library type.

use super::text::Text;

/// An event from Discord, as the adapter hands it to the bot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming {
    /// A message. `guild` is `None` for a DM.
    Message {
        author: u64,
        guild: Option<u64>,
        channel: u64,
        text: String,
    },
    /// A button press. `guild` is `None` for a DM.
    Button {
        author: u64,
        guild: Option<u64>,
        channel: u64,
        interaction: InteractionRef,
        custom_id: String,
    },
}

impl Incoming {
    pub fn author(&self) -> u64 {
        match self {
            Incoming::Message { author, .. } | Incoming::Button { author, .. } => *author,
        }
    }

    pub fn guild(&self) -> Option<u64> {
        match self {
            Incoming::Message { guild, .. } | Incoming::Button { guild, .. } => *guild,
        }
    }

    pub fn channel(&self) -> u64 {
        match self {
            Incoming::Message { channel, .. } | Incoming::Button { channel, .. } => *channel,
        }
    }
}

/// What is needed to answer an interaction: its id and its own short-lived token (not the
/// bot's token).
#[derive(Clone, PartialEq, Eq)]
pub struct InteractionRef {
    pub id: u64,
    pub token: String,
}

impl std::fmt::Debug for InteractionRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InteractionRef")
            .field("id", &self.id)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// A message the bot sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub text: String,
    pub buttons: Vec<Button>,
}

impl Outgoing {
    /// A fixed message, in the person's language, with no buttons.
    pub fn fixed(text: Text) -> Self {
        Outgoing {
            text: text.render(),
            buttons: Vec::new(),
        }
    }

    /// A fixed message that carries the stop button.
    pub fn fixed_with_stop(text: Text) -> Self {
        Outgoing {
            text: text.render(),
            buttons: vec![Button {
                custom_id: super::STOP_ID.to_string(),
                label: Text::StopLabel.render(),
            }],
        }
    }

    /// The model's own answer text, shown as it is, with no buttons. Not a fixed text.
    pub fn model_answer(text: impl Into<String>) -> Self {
        Outgoing {
            text: text.into(),
            buttons: Vec::new(),
        }
    }

    /// A fixed message already composed from table texts (the pending list).
    pub(super) fn composed(text: String) -> Self {
        Outgoing {
            text,
            buttons: Vec::new(),
        }
    }
}

/// A button on a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
    pub custom_id: String,
    pub label: String,
}
