//! The serenity adapter: gateway events become [`Incoming`] values, and the bot's outward calls
//! become Discord HTTP calls. Nothing here decides anything; the core does.
//!
//! Only the DIRECT_MESSAGES intent is asked for: Discord delivers a DM's text to a bot without
//! the privileged MESSAGE_CONTENT intent, and no guild event is wanted.

use super::{Bot, Discord, Incoming, InteractionRef, Model, Outgoing};
use crate::Error;
use crate::bot::config::Token;
use serenity::all::{
    ButtonStyle, ChannelId, Context, CreateActionRow, CreateButton, CreateInteractionResponse,
    CreateInteractionResponseFollowup, CreateInteractionResponseMessage, CreateMessage,
    EditMessage, EventHandler, GatewayIntents, Http, Interaction, InteractionId, Message,
    MessageId,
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
            // Stop is drawn as the one that ends things; the put-off buttons plainly.
            let style = if b.custom_id == super::STOP_ID {
                ButtonStyle::Danger
            } else {
                ButtonStyle::Secondary
            };
            CreateButton::new(b.custom_id.clone())
                .label(b.label.clone())
                .style(style)
        })
        .collect();
    vec![CreateActionRow::Buttons(buttons)]
}

impl Discord for SerenityDiscord {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        let builder = CreateMessage::new()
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

    async fn send_note(&self, channel: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        let builder = CreateMessage::new()
            .content(msg.text.clone())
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
            .components(rows(&msg));
        ChannelId::new(channel)
            .edit_message(&*self.http, MessageId::new(id), builder)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn respond(&self, interaction: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        let message = CreateInteractionResponseMessage::new()
            .content(msg.text.clone())
            .components(rows(&msg));
        CreateInteractionResponse::Message(message)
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

    async fn followup(&self, interaction: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.ensure_application_id().await?;
        CreateInteractionResponseFollowup::new()
            .content(msg.text.clone())
            .components(rows(&msg))
            .execute(&*self.http, (None, &interaction.token))
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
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
