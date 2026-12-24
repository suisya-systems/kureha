//! kureha#9: what a press on an answer button sends to Discord, checked on the JSON that leaves, by
//! a local double of its HTTP API. The rules of the press are in `tests/answer.rs`.

use kureha::Error;
use kureha::bot::answer::{Call, Makiba, Outcome, Running};
use kureha::bot::config::read_token;
use kureha::bot::discord::SerenityDiscord;
use kureha::bot::{Bot, Children, Config, Incoming, InteractionRef, Log};
use kureha::bot::{Model, ModelError, Source};
use kureha::store::{self, EventLog};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const PERSON: u64 = 1;
const DM: u64 = 1001;
/// The flag of a message laid out in components.
const V2: u64 = 1 << 15;

/// Method, path and body of each request, in order.
type Seen = Arc<Mutex<Vec<(String, String, Value)>>>;

async fn serve(mut sock: TcpStream, seen: Seen) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16384];
    let (method, path, body) = loop {
        let n = sock.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&buf[..end]).to_string();
        let lower = head.to_ascii_lowercase();
        let len = lower
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if buf.len() < end + 4 + len {
            continue;
        }
        let mut words = head.split_whitespace().map(str::to_string);
        let body = serde_json::from_slice(&buf[end + 4..]).unwrap_or(Value::Null);
        break (words.next().unwrap(), words.next().unwrap(), body);
    };
    let user = json!({"id": PERSON.to_string(), "username": "person",
                      "discriminator": "0", "avatar": null});
    let (status, payload) = if path.ends_with("/users/@me/channels") {
        let dm = json!({"id": DM.to_string(), "type": 1, "recipients": [user]});
        (200, dm.to_string())
    } else if path.contains("/callback") {
        (204, String::new())
    } else {
        let message = json!({"id": "500", "channel_id": DM.to_string(), "content": "",
            "author": user, "timestamp": "2026-01-01T00:00:00.000000+00:00",
            "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
            "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0,
            "components": body["components"]});
        (200, message.to_string())
    };
    seen.lock().unwrap().push((method, path, body));
    let resp = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let _ = sock.write_all(resp.as_bytes()).await;
    let _ = sock.shutdown().await;
}

async fn wire(seen: &Seen) -> SerenityDiscord {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = seen.clone();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(serve(sock, served.clone()));
        }
    });
    let file = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("answer-discord.token");
    let _ = std::fs::remove_file(&file);
    std::fs::write(&file, "test-token\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    SerenityDiscord::with_base_url(&read_token(&file).unwrap(), &base)
}

struct NoModel;
impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Err(ModelError::Failed("not used".into()))
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// makiba with the captured entry, which records any answer to it.
struct Recording;

struct Recorded;
impl Running for Recorded {
    fn finish(self: Box<Self>) -> Outcome {
        Outcome {
            exit: Some(0),
            said: String::new(),
        }
    }
}

impl Makiba for Recording {
    fn screen(&self) -> Result<String, Error> {
        Ok(include_str!("fixtures/screen_model_answers.json").into())
    }
    fn start(&self, _: &Call) -> std::io::Result<Box<dyn Running>> {
        Ok(Box::new(Recorded))
    }
}

impl Source for Recording {
    fn read(&self) -> Result<String, Error> {
        self.screen()
    }
}

/// (style, label, custom id) of every answer button in `parts`.
fn buttons(parts: &Value) -> Vec<(u64, String, String)> {
    let mut out = Vec::new();
    for p in parts.as_array().into_iter().flatten() {
        if let Some(id) = p["custom_id"].as_str()
            && id.starts_with("kureha:answer:")
        {
            let label = p["label"].as_str().unwrap().to_string();
            out.push((p["style"].as_u64().unwrap(), label, id.to_string()));
        }
        out.extend(buttons(&p["components"]));
    }
    out
}

#[tokio::test]
async fn a_press_is_acknowledged_without_a_message_and_its_dm_is_edited() {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("answer-discord.db");
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    let mut conn = store::open(&path).unwrap();
    let seen = Seen::default();
    let bot = Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(60),
            stop_limit: Duration::from_secs(5),
        },
        Arc::new(wire(&seen).await),
        NoModel,
        Arc::new(Quiet),
        Arc::new(EventLog::open(&path).unwrap()),
    );
    bot.set_protected_person_key(Some("/keys/person.key".into()));
    bot.set_answer_buttons(Some(Arc::new(Recording)));

    let new = bot.announce_pending(&Arc::new(Recording), &mut conn).await;
    assert_eq!(new.unwrap(), 1);
    let sent = "SELECT count(*) FROM notice_message";
    for _ in 0..6000 {
        if conn.query_row(sent, [], |r| r.get::<_, i64>(0)).unwrap() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let of = |method: &str, part: &str| -> Vec<Value> {
        let seen = seen.lock().unwrap();
        seen.iter()
            .filter(|(m, p, _)| m == method && p.contains(part))
            .map(|(_, _, body)| body.clone())
            .collect()
    };
    let dms = of("POST", "/messages");
    assert_eq!(dms.len(), 1, "{dms:?}");
    let shown = buttons(&dms[0]["components"]);
    let look: Vec<(u64, &str)> = shown.iter().map(|b| (b.0, b.1.as_str())).collect();
    assert_eq!(look, [(3, "はい"), (4, "いいえ")]);

    let press = Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id: 900,
            token: "interaction-token".into(),
        },
        custom_id: shown[0].2.clone(),
    };
    bot.handle(press).await.unwrap();

    // Type 6: acknowledged, with no message that says "thinking".
    let acks = of("POST", "/callback");
    assert_eq!(acks.len(), 1, "{acks:?}");
    assert_eq!(acks[0]["type"], 6);
    assert_eq!(of("POST", "/webhooks/").len(), 0);
    let edits = of("PATCH", &format!("/channels/{DM}/messages/500"));
    let last = edits.last().expect("the DM is edited");
    assert_eq!(last["flags"].as_u64(), Some(V2));
    assert_eq!(last["allowed_mentions"], json!({"parse": []}));
    assert_eq!(buttons(&last["components"]), vec![]);
    let said = last["components"].to_string();
    assert!(said.contains("回答済み：はい"), "{said}");
}
