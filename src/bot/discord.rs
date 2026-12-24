//! The serenity adapter: gateway events become [`Incoming`] values, and the bot's outward calls
//! become Discord HTTP calls. Nothing here decides anything; the core does.
//!
//! Only the DIRECT_MESSAGES intent is asked for: Discord delivers a DM's text to a bot without
//! the privileged MESSAGE_CONTENT intent, and no guild event is wanted.

use super::{Bot, Discord, Incoming, InteractionRef, Laid, LaidError, Model, Outgoing};
use crate::Error;
use crate::bot::config::Token;
use serenity::all::{
    ButtonStyle, ChannelId, Context, CreateActionRow, CreateAllowedMentions, CreateButton,
    CreateInteractionResponse, CreateInteractionResponseFollowup, CreateInteractionResponseMessage,
    CreateMessage, EditMessage, EventHandler, GatewayIntents, Http, Interaction, InteractionId,
    InteractionResponseFlags, Message, MessageFlags, MessageId,
};
use serenity::builder::Builder;
use std::sync::Arc;

/// Discord over serenity's HTTP client.
pub struct SerenityDiscord {
    http: Arc<Http>,
}

impl SerenityDiscord {
    pub fn new(token: &Token) -> Self {
        SerenityDiscord {
            http: Arc::new(Http::new(token.expose())),
        }
    }

    /// The same, with every call sent to `base_url` (`http://host:port`) instead of Discord; for
    /// tests against a local double.
    pub fn with_base_url(token: &Token, base_url: &str) -> Self {
        SerenityDiscord {
            http: Arc::new(
                serenity::http::HttpBuilder::new(token.expose())
                    .proxy(base_url)
                    .ratelimiter_disabled(true)
                    .build(),
            ),
        }
    }

    /// Makes sure the application id is known. This client is built apart from the gateway
    /// client, so it never sees the id the gateway reports at Ready; a call that needs it (a
    /// followup) would fail with "Application id was expected but missing". Ask Discord once.
    async fn ensure_application_id(&self) -> Result<(), String> {
        if self.http.application_id().is_some() {
            return Ok(());
        }
        let app = self
            .http
            .get_current_application_info()
            .await
            .map_err(|e| format!("application id lookup: {e}"))?;
        self.http.set_application_id(app.id);
        Ok(())
    }
}

fn rows(msg: &Outgoing) -> Vec<CreateActionRow> {
    if msg.buttons.is_empty() {
        return Vec::new();
    }
    let buttons = msg
        .buttons
        .iter()
        .map(|b| {
            let style = ButtonStyle::from(super::layout::button_style(&b.custom_id));
            CreateButton::new(b.custom_id.clone())
                .label(b.label.clone())
                .style(style)
        })
        .collect();
    vec![CreateActionRow::Buttons(buttons)]
}

/// The flag of a message laid out in components; Discord then takes no plain content.
const COMPONENTS_V2: u32 = 1 << 15;

/// A laid-out message as Discord takes it; no word in it can mention anyone.
fn laid_body(msg: &Laid) -> serde_json::Value {
    serde_json::json!({
        "flags": COMPONENTS_V2,
        "allowed_mentions": {"parse": []},
        "components": msg.components,
    })
}

/// Only a 400 says that Discord refuses the message as it is, and took nothing.
fn laid_error(e: serenity::Error) -> LaidError {
    match &e {
        serenity::Error::Http(http) if http.status_code().is_some_and(|s| s.as_u16() == 400) => {
            LaidError::Refused(e.to_string())
        }
        _ => LaidError::Failed(e.to_string()),
    }
}

impl Discord for SerenityDiscord {
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(|_| ())
    }

    async fn send_laid_note(&self, channel: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        self.http
            .send_message(ChannelId::new(channel), Vec::new(), &laid_body(&msg))
            .await
            .map(|m| Some(m.id.get()))
            .map_err(laid_error)
    }

    async fn edit_laid(&self, channel: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.http
            .edit_message(
                ChannelId::new(channel),
                MessageId::new(id),
                &laid_body(&msg),
                Vec::new(),
            )
            .await
            .map(|_| ())
            .map_err(laid_error)
    }

    // No plain message (this, `send_note`, `respond`, `followup`) lets Discord draw a link's
    // preview: it is a box with a coloured edge, made of a stranger's words, and a frame is to be
    // kureha's own word (kureha#275).
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        let builder = CreateMessage::new()
            .flags(MessageFlags::SUPPRESS_EMBEDS)
            .content(msg.text.clone())
            .components(rows(&msg));
        ChannelId::new(channel)
            .send_message(&*self.http, builder)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        serenity::model::id::UserId::new(user)
            .create_dm_channel(&*self.http)
            .await
            .map(|c| c.id.get())
            .map_err(|e| e.to_string())
    }

    // A layout's plain stand-in is sent and edited by these two: they mention no one either.
    async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        let builder = CreateMessage::new()
            .flags(MessageFlags::SUPPRESS_EMBEDS)
            .content(msg.text.clone())
            .allowed_mentions(CreateAllowedMentions::new())
            .components(rows(&msg));
        ChannelId::new(channel)
            .send_message(&*self.http, builder)
            .await
            .map(|m| Some(m.id.get()))
            .map_err(|e| e.to_string())
    }

    async fn edit(&self, channel: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        let builder = EditMessage::new()
            .content(msg.text.clone())
            .allowed_mentions(CreateAllowedMentions::new())
            .components(rows(&msg));
        ChannelId::new(channel)
            .edit_message(&*self.http, MessageId::new(id), builder)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn respond(&self, interaction: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        CreateInteractionResponse::Message(response(&msg))
            .execute(
                &*self.http,
                (InteractionId::new(interaction.id), &interaction.token),
            )
            .await
            .map_err(|e| e.to_string())
    }

    async fn defer(&self, interaction: &InteractionRef) -> Result<(), String> {
        CreateInteractionResponse::Defer(CreateInteractionResponseMessage::new())
            .execute(
                &*self.http,
                (InteractionId::new(interaction.id), &interaction.token),
            )
            .await
            .map_err(|e| e.to_string())
    }

    async fn acknowledge(&self, interaction: &InteractionRef) -> Result<(), String> {
        CreateInteractionResponse::Acknowledge
            .execute(
                &*self.http,
                (InteractionId::new(interaction.id), &interaction.token),
            )
            .await
            .map_err(|e| e.to_string())
    }

    async fn followup(&self, interaction: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.ensure_application_id().await?;
        followup_body(&msg)
            .execute(&*self.http, (None, &interaction.token))
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    // The acknowledgement cannot say that its message will be laid out; the edit of it can.
    async fn answer_deferred(
        &self,
        interaction: &InteractionRef,
        msg: Laid,
    ) -> Result<(), LaidError> {
        self.ensure_application_id()
            .await
            .map_err(LaidError::Failed)?;
        self.http
            .edit_original_interaction_response(&interaction.token, &laid_body(&msg), Vec::new())
            .await
            .map(|_| ())
            .map_err(laid_error)
    }

    async fn followup_laid(
        &self,
        interaction: &InteractionRef,
        msg: Laid,
    ) -> Result<(), LaidError> {
        self.ensure_application_id()
            .await
            .map_err(LaidError::Failed)?;
        self.http
            .create_followup_message(&interaction.token, &laid_body(&msg), Vec::new())
            .await
            .map(|_| ())
            .map_err(laid_error)
    }
}

/// The plain answer to an interaction.
fn response(msg: &Outgoing) -> CreateInteractionResponseMessage {
    CreateInteractionResponseMessage::new()
        .flags(InteractionResponseFlags::SUPPRESS_EMBEDS)
        .content(msg.text.clone())
        .components(rows(msg))
}

/// The plain answer to a deferred interaction.
fn followup_body(msg: &Outgoing) -> CreateInteractionResponseFollowup {
    CreateInteractionResponseFollowup::new()
        .flags(MessageFlags::SUPPRESS_EMBEDS)
        .content(msg.text.clone())
        .components(rows(msg))
}

struct Handler<M: Model> {
    bot: Bot<SerenityDiscord, M>,
}

#[serenity::async_trait]
impl<M: Model> EventHandler for Handler<M> {
    async fn message(&self, _ctx: Context, msg: Message) {
        if msg.author.bot {
            return;
        }
        self.bot.handle(Incoming::Message {
            author: msg.author.id.get(),
            guild: msg.guild_id.map(|g| g.get()),
            channel: msg.channel_id.get(),
            text: msg.content,
        });
    }

    async fn interaction_create(&self, _ctx: Context, interaction: Interaction) {
        let Interaction::Component(c) = interaction else {
            return;
        };
        if c.user.bot {
            return;
        }
        self.bot.handle(Incoming::Button {
            author: c.user.id.get(),
            guild: c.guild_id.map(|g| g.get()),
            channel: c.channel_id.get(),
            interaction: InteractionRef {
                id: c.id.get(),
                token: c.token.clone(),
            },
            custom_id: c.data.custom_id.clone(),
        });
    }
}

/// Connects to the gateway and runs until the connection ends or SIGINT/SIGTERM arrives; then
/// stops every model process before returning.
pub async fn run<M: Model>(token: Token, bot: Bot<SerenityDiscord, M>) -> Result<(), Error> {
    let mut client = serenity::Client::builder(token.expose(), GatewayIntents::DIRECT_MESSAGES)
        .event_handler(Handler { bot: bot.clone() })
        .await
        .map_err(|e| Error::Gateway(e.to_string()))?;
    drop(token);
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(Error::Io)?;
    let result = tokio::select! {
        r = client.start() => r.map_err(|e| Error::Gateway(e.to_string())),
        _ = tokio::signal::ctrl_c() => Ok(()),
        _ = term.recv() => Ok(()),
    };
    bot.shutdown().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A warning can name a mail's subject, and that a stranger's address.
    #[test]
    fn an_answer_to_a_button_goes_with_no_link_preview() {
        let msg = Outgoing::model_answer("「https://evil.example/a」は送信待ちです。");
        for body in [
            serde_json::to_value(response(&msg)).unwrap(),
            serde_json::to_value(followup_body(&msg)).unwrap(),
        ] {
            assert_eq!(body["flags"], 1 << 2, "{body}");
            assert_eq!(body["content"], msg.text);
        }
    }
}
