//! The localhost page (kureha#90): a read-only screen of what is pending, what was put off and
//! what was told today, read from the record. Later screens add one view each.
//!
//! It listens on the loopback interface only and opens with a one-time token that kureha hands
//! the person in the DM. A request with no token, a wrong or used one, from a non-loopback
//! address, or with a method other than GET is refused, and the refusal shows nothing of the
//! record. The peer and the method are checked before the token, so a refused request never
//! spends one. The record is opened read-only, so the page cannot change it.
//!
//! The page's own texts are here, in the person's language (Japanese).

use super::{Bot, Discord, Model, Outgoing};
use crate::Error;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use rusqlite::{Connection, OpenFlags};
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;

// The page's fixed texts.
const TITLE: &str = "kureha の画面";
const H_PENDING: &str = "保留中";
const H_LATER: &str = "後回し";
const H_TOLD: &str = "今日お伝えしたこと";
const NONE: &str = "なし";
const BACK_AT: &str = "戻る時刻";
const REFUSED: &str = "このページは開けません。DMでお渡ししたリンクを、1度だけ開けます。";
const BAD_METHOD: &str = "この画面は見るだけです。";
const DM_LINK: &str = "画面を開くリンクです（1度だけ、この端末の中でだけ開けます）：";
const NO_RECORD: &str = "記録を読めませんでした。";

/// The one-time tokens that have been handed out and not yet used.
#[derive(Default)]
pub struct Tokens(Mutex<HashSet<String>>);

impl Tokens {
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes a new token: 128 random bits, hex.
    pub fn issue(&self) -> String {
        let mut raw = [0u8; 16];
        let filled = std::fs::File::open("/dev/urandom")
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut raw));
        // Without a source of randomness no token is handed out that could be guessed.
        filled.expect("/dev/urandom must be readable");
        let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        self.0.lock().unwrap().insert(token.clone());
        token
    }

    /// Uses a token: true once, for a token that was issued.
    fn redeem(&self, token: &str) -> bool {
        self.0.lock().unwrap().remove(token)
    }
}

/// An answer to a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: String,
}

impl Response {
    fn refused(status: u16, text: &str) -> Self {
        Response {
            status,
            body: html(text, ""),
        }
    }

    fn to_bytes(&self) -> Vec<u8> {
        let reason = match self.status {
            200 => "OK",
            403 => "Forbidden",
            405 => "Method Not Allowed",
            500 => "Internal Server Error",
            _ => "Error",
        };
        format!(
            "HTTP/1.1 {} {reason}\r\nContent-Type: text/html; charset=utf-8\r\n\
             Content-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n\
             Connection: close\r\n\r\n{}",
            self.status,
            self.body.len(),
            self.body
        )
        .into_bytes()
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn html(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"ja\"><head><meta charset=\"utf-8\">\
         <meta name=\"referrer\" content=\"no-referrer\"><title>{t}</title></head>\
         <body><h1>{t}</h1>{body}</body></html>",
        t = escape(title)
    )
}

/// Answers one request from `peer`. The peer and the method are checked first, then the token,
/// which is spent only by a request that gets the page.
pub fn respond(
    db: &Path,
    tokens: &Tokens,
    peer: IpAddr,
    request: &str,
    now: Timestamp,
    zone: &TimeZone,
) -> Response {
    if !peer.to_canonical().is_loopback() {
        return Response::refused(403, REFUSED);
    }
    let line = request.lines().next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if method != "GET" {
        return Response::refused(405, BAD_METHOD);
    }
    let token = target
        .split_once('?')
        .map(|(_, q)| q)
        .into_iter()
        .flat_map(|q| q.split('&'))
        .find_map(|kv| kv.strip_prefix("t="));
    match token {
        Some(t) if tokens.redeem(t) => {}
        _ => return Response::refused(403, REFUSED),
    }
    match read_page(db, now, zone) {
        Ok(body) => Response {
            status: 200,
            body: html(TITLE, &body),
        },
        Err(_) => Response::refused(500, NO_RECORD),
    }
}

/// The three sections, read from the record through a read-only handle.
fn read_page(db: &Path, now: Timestamp, zone: &TimeZone) -> Result<String, Error> {
    let conn = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let entry = |r: &rusqlite::Row| -> rusqlite::Result<(String, Option<String>)> {
        let task: Option<String> = r.get(0)?;
        let project: Option<String> = r.get(1)?;
        let rec: Option<String> = r.get(2)?;
        let label = match (project, task) {
            (Some(p), Some(t)) => format!("{p} {t}"),
            (None, Some(t)) | (Some(t), None) => t,
            (None, None) => "-".to_string(),
        };
        Ok((label, rec))
    };
    let pending: Vec<(String, Option<String>)> = conn
        .prepare(
            "SELECT o.task_id, o.project, o.recommended_answer FROM present p
             JOIN observation o ON o.id = p.observation_id
             WHERE NOT EXISTS (SELECT 1 FROM promise pr
                 JOIN observation o2 ON o2.id = pr.observation_id
                 WHERE pr.state = 'waiting' AND o2.source_id = o.source_id)
             ORDER BY o.id",
        )?
        .query_map([], entry)?
        .collect::<Result<_, _>>()?;
    let later: Vec<(String, Option<String>, String)> = conn
        .prepare(
            "SELECT o.task_id, o.project, o.recommended_answer, pr.review_at FROM promise pr
             JOIN observation made ON made.id = pr.observation_id
             JOIN present p ON p.source_id = made.source_id
             JOIN observation o ON o.id = p.observation_id
             WHERE pr.state = 'waiting' ORDER BY pr.review_at, pr.id",
        )?
        .query_map([], |r| {
            let (label, rec) = entry(r)?;
            Ok((label, rec, r.get::<_, String>(3)?))
        })?
        .collect::<Result<_, _>>()?;
    let day = zone.to_datetime(now).date();
    let told: Vec<String> = conn
        .prepare("SELECT body, sent_at FROM notice WHERE state = 'sent' ORDER BY sent_at, id")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|(_, at)| {
            at.parse::<Timestamp>()
                .is_ok_and(|t| zone.to_datetime(t).date() == day)
        })
        .map(|(body, _)| body)
        .collect();

    let mut out = String::new();
    let list = |out: &mut String, heading: &str, items: Vec<String>| {
        out.push_str(&format!("<h2>{heading}</h2>"));
        if items.is_empty() {
            out.push_str(&format!("<p>{NONE}</p>"));
        } else {
            out.push_str("<ul>");
            for i in items {
                out.push_str(&format!("<li style=\"white-space:pre-wrap\">{i}</li>"));
            }
            out.push_str("</ul>");
        }
    };
    let with_rec = |label: &str, rec: &Option<String>| match rec {
        Some(r) => format!("{} — {}", escape(label), escape(r)),
        None => escape(label),
    };
    list(
        &mut out,
        H_PENDING,
        pending.iter().map(|(l, r)| with_rec(l, r)).collect(),
    );
    list(
        &mut out,
        H_LATER,
        later
            .iter()
            .map(|(l, r, at)| {
                let when = at
                    .parse::<Timestamp>()
                    .map(|t| zone.to_datetime(t).strftime("%Y-%m-%d %H:%M").to_string())
                    .unwrap_or_else(|_| at.clone());
                format!("{} （{BACK_AT}: {}）", with_rec(l, r), escape(&when))
            })
            .collect(),
    );
    list(&mut out, H_TOLD, told.iter().map(|b| escape(b)).collect());
    Ok(out)
}

/// Binds the loopback interface on a port the system picks.
pub async fn bind() -> Result<TcpListener, Error> {
    Ok(TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await?)
}

/// Serves requests from `listener` until the task is dropped.
pub async fn serve(listener: TcpListener, db: PathBuf, tokens: Arc<Tokens>, zone: TimeZone) {
    loop {
        let Ok((stream, peer)) = listener.accept().await else {
            continue;
        };
        let (db, tokens, zone) = (db.clone(), tokens.clone(), zone.clone());
        tokio::spawn(async move {
            let _ = tokio::time::timeout(
                Duration::from_secs(10),
                answer(stream, peer.ip(), &db, &tokens, &zone),
            )
            .await;
        });
    }
}

async fn answer<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    peer: IpAddr,
    db: &Path,
    tokens: &Tokens,
    zone: &TimeZone,
) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 8192 {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let request = String::from_utf8_lossy(&buf);
    let response = respond(db, tokens, peer, &request, Timestamp::now(), zone);
    let _ = stream.write_all(&response.to_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Runs the page for a bot: binds the loopback interface, hands the person one link in the DM and
/// serves until dropped. A start that cannot bind or cannot send is a log line.
pub async fn run<D: Discord, M: Model>(bot: Bot<D, M>, db: PathBuf) {
    let listener = match bind().await {
        Ok(l) => l,
        Err(e) => {
            bot.inner
                .log
                .line(&format!("the page could not start: {e}"));
            return;
        }
    };
    let Ok(addr) = listener.local_addr() else {
        return;
    };
    let tokens = Arc::new(Tokens::new());
    let url = format!("http://{addr}/?t={}", tokens.issue());
    match bot.dm_channel().await {
        Some(channel) => {
            let msg = Outgoing::model_answer(format!("{DM_LINK}{url}"));
            bot.inner.outbox.enqueue(channel, msg);
        }
        None => bot
            .inner
            .log
            .line("the page's link could not be sent: no DM channel"),
    }
    serve(listener, db, tokens, bot.inner.zone()).await;
}
