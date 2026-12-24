//! kureha#277: what a press on a button that asks for the PIN sends to Discord, checked on the JSON
//! that leaves, by a local double of its HTTP API. The rules of the PIN are in
//! `tests/answer_pin.rs`.

use kureha::bot::config::read_token;
use kureha::bot::discord::SerenityDiscord;
use kureha::bot::{Discord, Form, InteractionRef};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Path and body of each request, in order.
type Seen = Arc<Mutex<Vec<(String, Value)>>>;

/// Takes one request and answers that there is no content.
async fn serve(mut sock: TcpStream, seen: Seen) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16384];
    loop {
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
        let path = head.split_whitespace().nth(1).unwrap().to_string();
        let body = serde_json::from_slice(&buf[end + 4..]).unwrap_or(Value::Null);
        seen.lock().unwrap().push((path, body));
        break;
    }
    let resp = "HTTP/1.1 204 X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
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
    let file = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("answer-pin-discord.token");
    let _ = std::fs::remove_file(&file);
    std::fs::write(&file, "test-token\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    SerenityDiscord::with_base_url(&read_token(&file).unwrap(), &base)
}

#[tokio::test]
async fn a_press_for_the_pin_is_answered_with_a_form_of_one_empty_field() {
    let seen = Seen::default();
    let discord = wire(&seen).await;
    let interaction = InteractionRef {
        id: 900,
        token: "interaction-token".into(),
    };
    let form = Form {
        custom_id: "kureha:answer-form:t".into(),
        title: "the title".into(),
        label: "the label".into(),
        hint: "the hint".into(),
        least: 6,
        most: 20,
    };
    discord.ask_pin(&interaction, form).await.unwrap();

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "{seen:?}");
    let (path, body) = &seen[0];
    assert!(
        path.ends_with("/interactions/900/interaction-token/callback"),
        "{path}"
    );
    // Type 9: a form. Nothing is filled in for the person.
    assert_eq!(body["type"], 9);
    assert_eq!(body["data"]["custom_id"], "kureha:answer-form:t");
    assert_eq!(body["data"]["title"], "the title");
    let rows = body["data"]["components"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{body}");
    let fields = rows[0]["components"].as_array().unwrap();
    assert_eq!(fields.len(), 1, "{body}");
    let field = &fields[0];
    assert_eq!((&field["type"], &field["style"]), (&json!(4), &json!(1)));
    assert_eq!(field["label"], "the label");
    assert_eq!(field["placeholder"], "the hint");
    assert_eq!(field["min_length"], 6);
    assert_eq!(field["max_length"], 20);
    assert_eq!(field["required"], true);
    assert!(field["value"].is_null(), "{body}");
}
