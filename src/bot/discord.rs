//! The serenity adapter: gateway events become [`Incoming`] values, and the bot's outward calls
//! become Discord HTTP calls. Nothing here decides anything; the core does.
//!
//! Only the DIRECT_MESSAGES intent is asked for: Discord delivers a DM's text to a bot without
//! the privileged MESSAGE_CONTENT intent, and no guild event is wanted.

use super::pin::Typed;
use super::{
    Bot, Discord, Field, Form, Incoming, InteractionRef, Laid, LaidError, Model, Outgoing,
    PAST_PAGE, Past, WordsForm,
};
use crate::Error;
use crate::bot::config::Token;
use serenity::all::{
    ActionRowComponent, ButtonStyle, ChannelId, Context, CreateActionRow, CreateAllowedMentions,
    CreateButton, CreateInputText, CreateInteractionResponse, CreateInteractionResponseFollowup,
    CreateInteractionResponseMessage, CreateMessage, CreateModal, EditMessage, EventHandler,
    GatewayIntents, Http, InputTextStyle, Interaction, InteractionId, InteractionResponseFlags,
    Message, MessageFlags, MessageId, ModalInteraction, Ready,
};
use serenity::builder::Builder;
use serenity::http::MessagePagination;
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
    let button = |b: &super::Button| {
        let style = ButtonStyle::from(super::layout::button_style(&b.custom_id));
        CreateButton::new(b.custom_id.clone())
            .label(b.label.clone())
            .style(style)
    };
    msg.buttons
        .chunks(super::layout::ROW_LIMIT)
        .map(|row| CreateActionRow::Buttons(row.iter().map(button).collect()))
        .collect()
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

    async fn newest_messages(
        &self,
        channel: u64,
        before: Option<u64>,
    ) -> Result<Vec<Past>, String> {
        let before = before.map(|id| MessagePagination::Before(MessageId::new(id)));
        let past = |m: Message| Past {
            id: m.id.get(),
            author: m.author.id.get(),
            text: m.content,
            edited: m.edited_timestamp.is_some(),
        };
        self.http
            .get_messages(ChannelId::new(channel), before, Some(PAST_PAGE))
            .await
            .map(|page| page.into_iter().map(past).collect())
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

    async fn ask_words(&self, interaction: &InteractionRef, form: WordsForm) -> Result<(), String> {
        words_modal(form)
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

/// The custom ids of the two fields of a [`WordsForm`].
const WHEN: &str = "when";
const WHAT: &str = "what";

fn words_modal(form: WordsForm) -> CreateInteractionResponse {
    let row = |field: Field, id: &str| {
        CreateActionRow::InputText(
            CreateInputText::new(InputTextStyle::Short, field.label, id)
                .value(field.value)
                .min_length(1)
                .max_length(field.most)
                .required(true),
        )
    };
    CreateInteractionResponse::Modal(
        CreateModal::new(form.custom_id, form.title)
            .components(vec![row(form.when, WHEN), row(form.what, WHAT)]),
    )
}

/// A form that came back. What was typed for a PIN goes into [`Typed`] at once and is printed nowhere;
/// a form with that field is never taken for one of words.
fn submitted(m: ModalInteraction) -> Incoming {
    let (mut typed, mut when, mut what) = (None, None, None);
    for part in m.data.components.into_iter().flat_map(|row| row.components) {
        if let ActionRowComponent::InputText(t) = part {
            let value = t.value.unwrap_or_default();
            match t.custom_id.as_str() {
                FIELD => typed = Some(Typed::new(&value)),
                WHEN => when = Some(value),
                WHAT => what = Some(value),
                _ => {}
            }
        }
    }
    let (author, guild) = (m.user.id.get(), m.guild_id.map(|g| g.get()));
    let (channel, custom_id) = (m.channel_id.get(), m.data.custom_id);
    let interaction = InteractionRef {
        id: m.id.get(),
        token: m.token,
    };
    if typed.is_none() && (when.is_some() || what.is_some()) {
        return Incoming::Words {
            author,
            guild,
            channel,
            interaction,
            custom_id,
            when: when.unwrap_or_default(),
            what: what.unwrap_or_default(),
        };
    }
    Incoming::Form {
        author,
        guild,
        channel,
        interaction,
        custom_id,
        typed: typed.unwrap_or_else(|| Typed::new("")),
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
    /// A new session, whose events begin now; after a resumed one (`resume`) Discord sends what was
    /// missed.
    async fn ready(&self, _ctx: Context, _: Ready) {
        self.bot.new_session();
    }

    async fn message(&self, _ctx: Context, msg: Message) {
        if msg.author.bot {
            return;
        }
        let ev = Incoming::Message {
            author: msg.author.id.get(),
            guild: msg.guild_id.map(|g| g.get()),
            channel: msg.channel_id.get(),
            text: msg.content,
        };
        self.bot.handle_message(msg.id.get(), ev);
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

    /// A form sent back with `fields`, by the ids and what stands in them.
    fn back(fields: &[(&str, &str)]) -> Incoming {
        let user = serde_json::json!({"id": "1", "username": "person", "discriminator": "0",
                                      "avatar": null});
        let field = |(id, value): &(&str, &str)| {
            serde_json::json!({"type": 1, "components": [
                {"type": 4, "custom_id": id, "value": value}]})
        };
        let raw = serde_json::json!({
            "id": "901", "application_id": "5", "type": 5, "token": "interaction-token",
            "version": 1, "channel_id": "1001", "user": user, "locale": "ja",
            "app_permissions": "0", "entitlements": [], "attachment_size_limit": 1,
            "channel": {"id": "1001", "type": 1},
            "data": {"custom_id": "kureha:remind:form:t",
                     "components": fields.iter().map(field).collect::<Vec<_>>()}});
        let Interaction::Modal(m) = serde_json::from_str(&raw.to_string()).unwrap() else {
            panic!("not read as a form");
        };
        submitted(m)
    }

    #[test]
    fn a_form_for_words_opens_filled_in_and_comes_back_as_one() {
        let field = |label: &str, value: &str, most| Field {
            label: label.into(),
            value: value.into(),
            most,
        };
        let form = WordsForm {
            custom_id: "kureha:remind:form:t".into(),
            title: "x".into(),
            when: field("a", "1月5日9:00", 100),
            what: field("b", "振込", 600),
        };
        let body = serde_json::to_value(words_modal(form)).unwrap();
        assert_eq!(body["type"], 9, "{body}");
        let rows = body["data"]["components"].as_array().unwrap();
        let fields = [("when", "1月5日9:00", 100), ("what", "振込", 600)];
        assert_eq!(rows.len(), 2, "{body}");
        for (row, (id, value, most)) in rows.iter().zip(fields) {
            let input = &row["components"][0];
            assert_eq!(input["custom_id"], id);
            assert_eq!(input["value"], value);
            assert_eq!(input["max_length"], most);
        }
        let want = Incoming::Words {
            author: 1,
            guild: None,
            channel: 1001,
            interaction: InteractionRef {
                id: 901,
                token: "interaction-token".into(),
            },
            custom_id: "kureha:remind:form:t".into(),
            when: "明日9:00".into(),
            what: "振込".into(),
        };
        assert!(back(&[("when", "明日9:00"), ("what", "振込")]) == want);
        // The field of a PIN makes it a form for one, whatever else is there.
        let both = back(&[("when", "482913"), ("typed", "482913"), ("what", "482913")]);
        assert!(matches!(both, Incoming::Form { .. }));
        assert!(!format!("{both:?}").contains("482913"));
    }

    /// Against a local double of Discord, which answers one call after the other.
    #[tokio::test]
    async fn a_page_of_the_dm_is_asked_for_and_read() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let message = |id: &str, text: &str, edited: Option<&str>| {
            serde_json::json!({"id": id, "channel_id": "1001", "content": text,
                "author": {"id": "1", "username": "person", "discriminator": "0", "avatar": null},
                "timestamp": "2026-01-01T00:00:00.000000+00:00", "edited_timestamp": edited,
                "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [],
                "attachments": [], "embeds": [], "pinned": false, "type": 0})
        };
        let page = serde_json::json!([
            message("502", "再開", Some("2026-01-01T00:01:00.000000+00:00")),
            message("501", "停止", None),
        ])
        .to_string();
        let double = tokio::spawn(async move {
            let mut asked = Vec::new();
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (mut head, mut chunk) = (Vec::new(), [0u8; 4096]);
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = sock.read(&mut chunk).await.unwrap();
                    assert!(n > 0, "the call was cut off");
                    head.extend_from_slice(&chunk[..n]);
                }
                let head = String::from_utf8(head).unwrap();
                asked.push(head.lines().next().unwrap().to_string());
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{page}",
                    page.len()
                );
                sock.write_all(answer.as_bytes()).await.unwrap();
                sock.shutdown().await.unwrap();
            }
            asked
        });
        let http = serenity::http::HttpBuilder::new("test-token")
            .proxy(base)
            .ratelimiter_disabled(true)
            .build();
        let discord = SerenityDiscord {
            http: Arc::new(http),
        };
        for before in [None, Some(503)] {
            let page = discord.newest_messages(1001, before).await.unwrap();
            let read: Vec<_> = page
                .iter()
                .map(|m| (m.id, m.author, m.text.as_str(), m.edited))
                .collect();
            assert_eq!(read, [(502, 1, "再開", true), (501, 1, "停止", false)]);
        }
        let asked = double.await.unwrap();
        let want = [vec!["limit=100"], vec!["limit=100", "before=503"]];
        for (line, want) in asked.iter().zip(want) {
            let (path, query) = line.split_once('?').unwrap();
            assert_eq!(path, "GET /api/v10/channels/1001/messages");
            // serenity begins the query with an empty part: `?&limit=100`.
            let query = query.strip_suffix(" HTTP/1.1").unwrap();
            let parts: Vec<_> = query.split('&').filter(|p| !p.is_empty()).collect();
            assert_eq!(parts, want, "{line}");
        }
    }

    /// Discord takes five buttons in one row.
    #[test]
    fn many_buttons_of_a_plain_message_stand_in_rows() {
        let button = |n: usize| super::super::Button {
            custom_id: format!("kureha:x:{n}"),
            label: n.to_string(),
        };
        let row_lengths = |n: usize| {
            let msg = Outgoing {
                text: "x".into(),
                buttons: (0..n).map(button).collect(),
            };
            let body = serde_json::to_value(followup_body(&msg)).unwrap();
            let rows = body["components"].as_array().unwrap().clone();
            let length = |r: &serde_json::Value| r["components"].as_array().unwrap().len();
            rows.iter().map(length).collect::<Vec<_>>()
        };
        assert_eq!(row_lengths(17), [5, 5, 5, 2]);
        assert_eq!(row_lengths(5), [5]);
        assert_eq!(row_lengths(0), [0; 0]);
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
