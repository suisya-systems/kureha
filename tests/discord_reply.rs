//! The serenity adapter against a local double of Discord's HTTP API. Unlike the stand-in of
//! tests/bot.rs, this double behaves as real Discord does about the application id: a call
//! that needs it (the webhook routes) is refused when its path carries none, and the id is
//! served only by `GET /oauth2/applications/@me`.

use kureha::bot::config::read_token;
use kureha::bot::discord::SerenityDiscord;
use kureha::bot::{Bot, ChildModel, Incoming, InteractionRef, Log, STOP_ID};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const PERSON: u64 = 1;
const APP_ID: u64 = 4242;

type Requests = Arc<Mutex<Vec<(String, String, String)>>>;

/// One request per connection: (method, path, body). Answers like Discord would.
async fn serve(mut sock: TcpStream, seen: Requests) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let (head_end, len) = loop {
        let n = sock.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..i]).to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            break (i + 4, len);
        }
    };
    while buf.len() < head_end + len {
        let n = sock.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let text = String::from_utf8_lossy(&buf).to_string();
    let first = text.lines().next().unwrap_or("").to_string();
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let body = String::from_utf8_lossy(&buf[head_end..]).to_string();
    seen.lock()
        .unwrap()
        .push((method.clone(), path.clone(), body));

    let (status, payload) = if path.ends_with("/oauth2/applications/@me") {
        (
            200,
            format!(
                "{{\"id\":\"{APP_ID}\",\"name\":\"kureha\",\"icon\":null,\"description\":\"\",\"bot_public\":false,\"bot_require_code_grant\":false,\"owner\":null,\"verify_key\":\"00\",\"team\":null}}"
            ),
        )
    } else if path.contains("/callback") {
        (204, String::new())
    } else if let Some(rest) = path.split("/webhooks/").nth(1) {
        // The application id is the first segment; Discord refuses a missing or zero one.
        let id = rest.split('/').next().unwrap_or("");
        if id == APP_ID.to_string() {
            (
                200,
                "{\"id\":\"1\",\"channel_id\":\"10\",\"content\":\"x\",\"author\":{\"id\":\"4242\",\"username\":\"kureha\",\"discriminator\":\"0\",\"avatar\":null},\"timestamp\":\"2026-01-01T00:00:00.000000+00:00\",\"edited_timestamp\":null,\"tts\":false,\"mention_everyone\":false,\"mentions\":[],\"mention_roles\":[],\"attachments\":[],\"embeds\":[],\"pinned\":false,\"type\":0}".to_string(),
            )
        } else {
            (
                404,
                "{\"code\":10002,\"message\":\"Unknown Application\"}".to_string(),
            )
        }
    } else {
        (
            404,
            "{\"code\":0,\"message\":\"404: Not Found\"}".to_string(),
        )
    };
    let reason = if status < 300 { "OK" } else { "Error" };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let _ = sock.write_all(resp.as_bytes()).await;
    let _ = sock.shutdown().await;
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stop_button_is_answered_with_the_application_id() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen: Requests = Arc::default();
    let server_seen = seen.clone();
    tokio::spawn(async move {
        loop {
            let (sock, _) = listener.accept().await.unwrap();
            tokio::spawn(serve(sock, server_seen.clone()));
        }
    });

    let dir = std::env::temp_dir().join(format!("kureha-reply-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("token");
    std::fs::write(&file, "test-token\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let token = read_token(&file).unwrap();
    let discord = Arc::new(SerenityDiscord::with_base_url(&token, &base));
    let log = Arc::new(Lines::default());
    let config = kureha::bot::Config {
        person: PERSON,
        defer_after: Duration::from_secs(60),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::new(
        config,
        discord,
        ChildModel::new(vec!["true".into()]),
        log.clone(),
    );

    bot.handle(Incoming::Button {
        author: PERSON,
        guild: None,
        channel: 10,
        interaction: InteractionRef {
            id: 77,
            token: "tok77".into(),
        },
        custom_id: STOP_ID.to_string(),
    })
    .await
    .unwrap();

    let lines = log.0.lock().unwrap().clone();
    let reqs = seen.lock().unwrap().clone();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        !lines.iter().any(|l| l.contains("stop reply failed")),
        "log: {lines:?}; requests: {reqs:?}"
    );
    let followup = reqs
        .iter()
        .find(|(m, p, _)| m == "POST" && p.contains(&format!("/webhooks/{APP_ID}/tok77")))
        .unwrap_or_else(|| panic!("no follow-up reached the double: {reqs:?}"));
    assert!(followup.2.contains("Stopped."), "{}", followup.2);
    assert!(
        reqs.iter()
            .any(|(m, p, _)| m == "POST" && p.contains("/interactions/77/tok77/callback")),
        "the press is acknowledged: {reqs:?}"
    );
}
