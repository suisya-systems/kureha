//! The values the bot core reads and writes, free of any Discord library type.

use super::pin::Typed;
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
    /// A form that a button press opened, sent back (kureha#277). `guild` is `None` for a DM.
    Form {
        author: u64,
        guild: Option<u64>,
        channel: u64,
        interaction: InteractionRef,
        custom_id: String,
        /// What was typed into it; it prints as `<redacted>`.
        typed: Typed,
    },
    /// A form for words that a button press opened, sent back (kureha#379): never one with the field of
    /// a PIN. `guild` is `None` for a DM.
    Words {
        author: u64,
        guild: Option<u64>,
        channel: u64,
        interaction: InteractionRef,
        custom_id: String,
        /// The two fields of a [`WordsForm`], as they came back.
        when: String,
        what: String,
    },
}

/// An event as it is taken in.
pub struct Taken {
    pub(super) ev: Incoming,
    /// The id that Discord gave it, of a message; a press holds its own.
    pub(super) message: Option<u64>,
}

impl From<Incoming> for Taken {
    fn from(ev: Incoming) -> Self {
        Taken { ev, message: None }
    }
}

impl Incoming {
    pub fn author(&self) -> u64 {
        match self {
            Incoming::Message { author, .. }
            | Incoming::Button { author, .. }
            | Incoming::Form { author, .. }
            | Incoming::Words { author, .. } => *author,
        }
    }

    pub fn guild(&self) -> Option<u64> {
        match self {
            Incoming::Message { guild, .. }
            | Incoming::Button { guild, .. }
            | Incoming::Form { guild, .. }
            | Incoming::Words { guild, .. } => *guild,
        }
    }

    pub fn channel(&self) -> u64 {
        match self {
            Incoming::Message { channel, .. }
            | Incoming::Button { channel, .. }
            | Incoming::Form { channel, .. }
            | Incoming::Words { channel, .. } => *channel,
        }
    }
}

/// A form with two filled-in fields that a button press opens (kureha#379): a time, and words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordsForm {
    pub custom_id: String,
    pub title: String,
    pub when: Field,
    pub what: Field,
}

/// A field of a [`WordsForm`], on one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub label: String,
    /// What stands in it as it opens.
    pub value: String,
    /// The most characters it takes.
    pub most: u16,
}

/// A form with one field that a button press opens. Its words are kureha's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form {
    pub custom_id: String,
    pub title: String,
    pub label: String,
    /// What the empty field shows.
    pub hint: String,
    /// The fewest and the most characters it takes.
    pub least: u16,
    pub most: u16,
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
