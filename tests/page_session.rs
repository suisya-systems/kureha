//! kureha#133: the person asks for a fresh link to the localhost page with a word in the DM; a
//! reload of an opened page works for a bounded time without making the link reusable; a failed
//! read of the record does not spend the token. A new link replaces the earlier unspent one.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::page::{self, SESSION_SECS, Tokens};
use kureha::bot::text::{self, Text};
use kureha::bot::{Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model};
use kureha::bot::{ModelError, Outgoing};
use kureha::store;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const REMOTE: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7));

fn at(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn dir(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("kureha-page-session-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn get(token: Option<&str>, cookie: Option<&str>) -> String {
    let target = token.map_or("/".to_string(), |t| format!("/?t={t}"));
    let cookie = cookie.map_or(String::new(), |c| {
        format!("Cookie: other=1; kureha_page={c}\r\n")
    });
    format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n{cookie}\r\n")
}

#[test]
fn a_failed_read_does_not_spend_the_token() {
    let d = dir("failed-read");
    let db = d.join("kureha.db");
    let tokens = Tokens::new();
    let t = tokens.issue();
    let zone = TimeZone::UTC;
    let now = at("2026-05-02T03:00:00Z");

    // No record yet: the read fails, and the same link is still good.
    let failed = page::respond(&db, &tokens, LOCAL, &get(Some(&t), None), now, &zone);
    assert_eq!(failed.status, 500);
    store::open(&db).unwrap();
    let ok = page::respond(&db, &tokens, LOCAL, &get(Some(&t), None), now, &zone);
    assert_eq!(ok.status, 200);
    // Once the page was given, the token is spent.
    let again = page::respond(&db, &tokens, LOCAL, &get(Some(&t), None), now, &zone);
    assert_eq!(again.status, 403);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_reload_works_in_the_session_for_a_bounded_time_and_the_link_stays_single_use() {
    let d = dir("session");
    let db = d.join("kureha.db");
    store::open(&db).unwrap();
    let tokens = Tokens::new();
    let t = tokens.issue();
    let zone = TimeZone::UTC;
    let now = at("2026-05-02T03:00:00Z");

    let (first, session) =
        page::respond_session(&db, &tokens, LOCAL, &get(Some(&t), None), now, &zone);
    assert_eq!(first.status, 200);
    let session = session.expect("the first open sets a session");

    // A reload sends the same link and the session: it works, and sets no new session.
    let (reload, again) = page::respond_session(
        &db,
        &tokens,
        LOCAL,
        &get(Some(&t), Some(&session)),
        now + Duration::from_secs(60),
        &zone,
    );
    assert_eq!(reload.status, 200);
    assert!(again.is_none());
    // Also at the address with no token.
    let bare = page::respond(
        &db,
        &tokens,
        LOCAL,
        &get(None, Some(&session)),
        now + Duration::from_secs(60),
        &zone,
    );
    assert_eq!(bare.status, 200);

    // The link itself is not reusable: with no session it is refused.
    let reuse = page::respond(&db, &tokens, LOCAL, &get(Some(&t), None), now, &zone);
    assert_eq!(reuse.status, 403);
    // A made-up session is refused.
    let made_up = page::respond(&db, &tokens, LOCAL, &get(None, Some("nope")), now, &zone);
    assert_eq!(made_up.status, 403);
    // The session is bound to loopback and to GET.
    let remote = page::respond(&db, &tokens, REMOTE, &get(None, Some(&session)), now, &zone);
    assert_eq!(remote.status, 403);
    let post = format!("POST / HTTP/1.1\r\nCookie: kureha_page={session}\r\n\r\n");
    assert_eq!(
        page::respond(&db, &tokens, LOCAL, &post, now, &zone).status,
        405
    );
    // After the bounded time it ends.
    let late = now + Duration::from_secs(SESSION_SECS as u64 + 1);
    let expired = page::respond(&db, &tokens, LOCAL, &get(None, Some(&session)), late, &zone);
    assert_eq!(expired.status, 403);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_new_token_replaces_the_unspent_one() {
    let d = dir("replace");
    let db = d.join("kureha.db");
    store::open(&db).unwrap();
    let tokens = Tokens::new();
    let old = tokens.issue();
    let new = tokens.issue();
    let zone = TimeZone::UTC;
    let now = at("2026-05-02T03:00:00Z");
    let r = page::respond(&db, &tokens, LOCAL, &get(Some(&old), None), now, &zone);
    assert_eq!(r.status, 403, "the earlier unspent link stops working");
    let r = page::respond(&db, &tokens, LOCAL, &get(Some(&new), None), now, &zone);
    assert_eq!(r.status, 200);
    let _ = std::fs::remove_dir_all(&d);
}

struct StandIn(Mutex<Vec<String>>);

impl StandIn {
    fn texts(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

impl Discord for StandIn {
    async fn send(&self, _channel: u64, msg: Outgoing) -> Result<(), String> {
        self.0.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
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

fn bot() -> (Bot<StandIn, NoModel>, Arc<StandIn>) {
    let discord = Arc::new(StandIn(Mutex::new(Vec::new())));
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::new(config, discord.clone(), NoModel, Arc::new(Quiet));
    (bot, discord)
}

fn dm(word: &str) -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: PERSON,
        text: word.into(),
    }
}

/// Waits until `done` holds; the cap only catches a hang.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The link in a DM text: from `http://` to the end of the text.
fn link_of(text: &str) -> &str {
    &text[text.find("http://").expect("the text holds a link")..]
}

async fn fetch(link: &str, cookie: Option<&str>) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let rest = link.strip_prefix("http://").unwrap();
    let (host, target) = rest.split_once('/').unwrap();
    let cookie = cookie.map_or(String::new(), |c| format!("Cookie: {c}\r\n"));
    let req = format!("GET /{target} HTTP/1.1\r\nHost: {host}\r\n{cookie}\r\n");
    let mut s = tokio::net::TcpStream::connect(host).await.unwrap();
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out
}

#[tokio::test]
async fn a_page_word_sends_a_fresh_link_that_opens_the_page_and_ends_the_earlier_one() {
    let d = dir("word");
    let db = d.join("kureha.db");
    store::open(&db).unwrap();
    let (bot, discord) = bot();
    tokio::spawn(page::run(bot.clone(), db));
    until("the first link", || {
        discord.texts().iter().any(|t| t.contains("http://"))
    })
    .await;
    let first = link_of(&discord.texts()[0]).to_string();

    bot.handle(dm(text::PAGE_WORDS[0])).await.unwrap();
    let sent = discord.texts();
    let second_text = sent.last().unwrap();
    let second = link_of(second_text).to_string();
    assert_ne!(first, second, "a new token");
    assert_eq!(
        *second_text,
        Text::PageLink {
            url: second.clone()
        }
        .render(),
        "the fixed text from the table"
    );

    // The earlier unspent link stopped working; the new one opens the page, once, with a session.
    assert!(fetch(&first, None).await.starts_with("HTTP/1.1 403"));
    let opened = fetch(&second, None).await;
    assert!(opened.starts_with("HTTP/1.1 200"));
    let set = opened
        .lines()
        .find_map(|l| l.strip_prefix("Set-Cookie: "))
        .expect("the open sets a session cookie");
    let cookie = set.split(';').next().unwrap();
    assert!(set.contains("HttpOnly") && set.contains("SameSite=Strict"));
    assert!(fetch(&second, None).await.starts_with("HTTP/1.1 403"));
    assert!(
        fetch(&second, Some(cookie))
            .await
            .starts_with("HTTP/1.1 200"),
        "a reload works"
    );

    // Asking again, in the other language, after the page was opened, gives another link.
    bot.handle(dm(text::PAGE_WORDS[1])).await.unwrap();
    let third = link_of(discord.texts().last().unwrap()).to_string();
    assert!(fetch(&third, None).await.starts_with("HTTP/1.1 200"));
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn a_page_word_is_answered_in_the_table_when_the_page_does_not_run() {
    let (bot, discord) = bot();
    bot.handle(dm(text::PAGE_WORDS[0])).await.unwrap();
    assert_eq!(discord.texts(), vec![Text::PageUnavailable.render()]);
}
