//! The serenity adapter: gateway events become [`Incoming`] values, and the bot's outward calls
//! become Discord HTTP calls. Nothing here decides anything; the core does.
//!
//! Only the DIRECT_MESSAGES intent is asked for: Discord delivers a DM's text to a bot without
//! the privileged MESSAGE_CONTENT intent, and no guild event is wanted.

use super::pin::Typed;
use super::{Bot, Discord, Form, Incoming, InteractionRef, Laid, LaidError, Model, Outgoing};
use crate::Error;
use crate::bot::config::Token;
use serenity::all::{
    ActionRowComponent, ButtonStyle, ChannelId, Context, CreateActionRow, CreateAllowedMentions,
    CreateButton, CreateInputText, CreateInteractionResponse, CreateInteractionResponseFollowup,
    CreateInteractionResponseMessage, CreateMessage, CreateModal, EditMessage, EventHandler,
    GatewayIntents, Http, InputTextStyle, Interaction, InteractionId, InteractionResponseFlags,
    Message, MessageFlags, MessageId, ModalInteraction,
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

/// Discord's JSON code for "Request entity too large".
const ENTITY_TOO_LARGE: isize = 40005;
/// How its words begin when a message is over a size it does not document (kureha#395).
const SIZE_EXCEEDED: &str = "Message size exceeds maximum allowed";

/// A 400, a 413 and the answers that say the message is too large say that Discord refuses the
/// message as it is, and took nothing.
fn laid_error(e: serenity::Error) -> LaidError {
    let refused = match &e {
        serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(r)) => {
            matches!(r.status_code.as_u16(), 400 | 413)
                || r.error.code == ENTITY_TOO_LARGE
                || r.error.message.starts_with(SIZE_EXCEEDED)
        }
        _ => false,
    };
    if refused {
        LaidError::Refused(e.to_string())
    } else {
        LaidError::Failed(e.to_string())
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

    async fn ask_pin(&self, interaction: &InteractionRef, form: Form) -> Result<(), String> {
        modal(form)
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

/// The custom id of the one field of a form.
const FIELD: &str = "typed";

fn modal(form: Form) -> CreateInteractionResponse {
    let field = CreateInputText::new(InputTextStyle::Short, form.label, FIELD)
        .placeholder(form.hint)
        .min_length(form.least)
        .max_length(form.most)
        .required(true);
    CreateInteractionResponse::Modal(
        CreateModal::new(form.custom_id, form.title)
            .components(vec![CreateActionRow::InputText(field)]),
    )
}

/// A form that came back. What was typed goes into [`Typed`] at once and is printed nowhere.
fn submitted(m: ModalInteraction) -> Incoming {
    let typed = m
        .data
        .components
        .into_iter()
        .flat_map(|row| row.components)
        .find_map(|c| match c {
            ActionRowComponent::InputText(t) if t.custom_id == FIELD => t.value,
            _ => None,
        })
        .unwrap_or_default();
    Incoming::Form {
        author: m.user.id.get(),
        guild: m.guild_id.map(|g| g.get()),
        channel: m.channel_id.get(),
        interaction: InteractionRef {
            id: m.id.get(),
            token: m.token,
        },
        custom_id: m.data.custom_id,
        typed: Typed::new(&typed),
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
        let c = match interaction {
            Interaction::Component(c) => c,
            Interaction::Modal(m) if !m.user.bot => {
                self.bot.handle(submitted(m));
                return;
            }
            _ => return,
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

    /// As Discord sends it back from a DM whose message is laid out in components.
    #[test]
    fn a_submitted_form_is_read_and_what_was_typed_does_not_print() {
        let user = serde_json::json!({"id": "1", "username": "person", "discriminator": "0",
                                      "avatar": null});
        let frame = serde_json::json!({"type": 17, "accent_color": 1, "components": [
            {"type": 10, "content": "x"},
            {"type": 1, "components": [
                {"type": 2, "style": 3, "label": "x", "custom_id": "kureha:answer-pin:yes:x"}]}]});
        let raw = serde_json::json!({
            "id": "901", "application_id": "5", "type": 5, "token": "interaction-token",
            "version": 1, "channel_id": "1001", "user": user, "locale": "ja",
            "app_permissions": "0", "entitlements": [], "attachment_size_limit": 1,
            "channel": {"id": "1001", "type": 1},
            "message": {"id": "500", "channel_id": "1001", "content": "", "author": user,
                "timestamp": "2026-01-01T00:00:00.000000+00:00", "edited_timestamp": null,
                "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [],
                "attachments": [], "embeds": [], "pinned": false, "type": 0, "flags": 32768,
                "components": [frame]},
            "data": {"custom_id": "kureha:answer-form:t", "components": [
                {"type": 1, "components": [
                    {"type": 4, "custom_id": "typed", "value": "482913"}]}]}});
        let Interaction::Modal(m) = serde_json::from_str(&raw.to_string()).unwrap() else {
            panic!("not read as a form");
        };
        let ev = submitted(m);
        assert!(!format!("{ev:?}").contains("482913"));
        let want = Incoming::Form {
            author: 1,
            guild: None,
            channel: 1001,
            interaction: InteractionRef {
                id: 901,
                token: "interaction-token".into(),
            },
            custom_id: "kureha:answer-form:t".into(),
            typed: Typed::new("482913"),
        };
        assert!(ev == want);
    }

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
