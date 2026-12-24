//! kureha#263: a button of the about-you, approval and methods pages works in a browser. The
//! `Origin` posted here is not written by hand: it is what a browser sends for the referrer policy
//! the page was served with, so changing the policy or the check alone fails.
//!
//! The browser's side is the standards' rule, not a browser: no browser runs here.

use jiff::Timestamp;
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError, Outgoing,
};
use kureha::bot::{about_you, approval, methods};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PERSON: u64 = 7;

// ---- what a browser does ----

/// The `Origin` of a form posted by a page of `origin` (plain http) to itself, under `policy`:
/// Fetch, "append a request `Origin` header", for a navigation that is neither GET nor HEAD.
fn origin_on_post(policy: &str, origin: &str) -> String {
    match policy {
        "no-referrer" => "null".to_string(),
        // The https-to-http cases do not arise from http, and the target is the page's own.
        "no-referrer-when-downgrade"
        | "strict-origin"
        | "strict-origin-when-cross-origin"
        | "same-origin"
        | "origin"
        | "origin-when-cross-origin"
        | "unsafe-url" => origin.to_string(),
        other => panic!("not a referrer policy: {other}"),
    }
}

/// Whether under `policy` the page's whole address, token included, can go to another site
/// (Referrer Policy, "determine request's referrer").
fn address_leaves(policy: &str) -> bool {
    matches!(policy, "unsafe-url" | "no-referrer-when-downgrade")
}

/// The policy the served page is under: its header and its `meta` tag, which must agree.
fn policy_of(response: &str) -> String {
    let (head, body) = response.split_once("\r\n\r\n").expect("a head");
    let header: Vec<&str> = head
        .lines()
        .filter_map(|l| l.strip_prefix("Referrer-Policy: "))
        .collect();
    let meta: Vec<&str> = body
        .split("<meta name=\"referrer\" content=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect();
    assert_eq!(header.len(), 1, "{head}");
    assert_eq!(meta, header, "the header and the meta tag say the same");
    header[0].to_string()
}

/// Sends one request to `addr` and returns the whole reply.
async fn http(addr: &str, request: &str) -> String {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(request.as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out
}

fn status(response: &str) -> &str {
    response.split_whitespace().nth(1).expect("a status")
}

/// A page opened from its link.
struct Opened {
    addr: String,
    query: String,
    page: String,
}

async fn open(link: &str) -> Opened {
    let rest = &link[link.find("http://").expect("a link") + "http://".len()..];
    let (addr, query) = rest.split_once('/').unwrap();
    let (addr, query) = (addr.to_string(), query.trim().to_string());
    let page = http(
        &addr,
        &format!("GET /{query} HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
    )
    .await;
    assert_eq!(status(&page), "200", "{page}");
    Opened { addr, query, page }
}

/// Presses a button of the opened page as a browser does, after the posts that must still be
/// refused: `Origin: null`, another site's, another port's, another `Host`, and a form without
/// the page's nonce. Returns the accepted reply.
async fn press_button(opened: &Opened, path: &str, form: &str) -> String {
    let Opened { addr, query, page } = opened;
    let policy = policy_of(page);
    assert!(!address_leaves(&policy), "{policy}");
    let own = format!("http://{addr}");
    let origin = origin_on_post(&policy, &own);
    let post = |host: &str, origin: &str, form: &str| {
        format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\n\
             Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{form}",
            form.len()
        )
    };

    let done_first = [
        post(addr, "null", form),
        post(addr, "http://example.com", form),
        post(addr, "http://127.0.0.1:1", form),
        post("example.com", "http://example.com", form),
        post(addr, &own, &form.replace("n=", "n=00")),
    ];
    for refused in done_first {
        let r = http(addr, &refused).await;
        assert_eq!(status(&r), "403", "{refused}\n{r}");
    }

    // The browser also names the page it came from where the policy lets it.
    let referer = if policy == "no-referrer" {
        String::new()
    } else {
        format!("Referer: {own}/{query}\r\n")
    };
    let request = post(addr, &origin, form).replacen("\r\n", &format!("\r\n{referer}"), 1);
    let done = http(addr, &request).await;
    assert_eq!(
        status(&done),
        "200",
        "under {policy} a browser posts `Origin: {origin}`: {done}"
    );
    done
}

/// The text of `page` after `mark`, up to the next `"`.
fn after<'a>(page: &'a str, mark: &str) -> &'a str {
    let i = page.find(mark).unwrap_or_else(|| panic!("{mark}: {page}")) + mark.len();
    page[i..].split('"').next().unwrap()
}

// ---- the stand-ins ----

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<Outgoing>>,
    answers: Mutex<Vec<String>>,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push(msg);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.answers.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.answers.lock().unwrap().push(msg.text);
        Ok(())
    }
}

struct NoModel;
impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok("[]".to_string())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

fn bot(path: &Path) -> (Bot<StandIn, NoModel>, Arc<StandIn>) {
    let discord = Arc::new(StandIn::default());
    let bot = Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(30),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        NoModel,
        Arc::new(Quiet),
        Arc::new(EventLog::open(path).unwrap()),
    );
    (bot, discord)
}

/// The first of `discord`'s DMs that `wanted` picks; the cap only catches a hang.
async fn dm(discord: &StandIn, wanted: impl Fn(&Outgoing) -> bool) -> Outgoing {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let found = discord
            .sent
            .lock()
            .unwrap()
            .iter()
            .find(|m| wanted(m))
            .cloned();
        if let Some(m) = found {
            return m;
        }
        assert!(Instant::now() < end, "no such DM");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("page-policy-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn state(path: &Path, sql: &str) -> String {
    Connection::open(path)
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
}

fn now() -> Timestamp {
    "2026-12-20T09:00:00Z".parse().unwrap()
}

// ---- the declared test, a button of each page ----

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_can_press_a_button_of_the_about_you_page() {
    let path = db("about-you");
    let id = about_you::propose(
        &Connection::open(&path).unwrap(),
        "likes short answers",
        now(),
    )
    .unwrap();
    let (bot, discord) = bot(&path);
    tokio::spawn(about_you::run(bot.clone(), path.clone()));
    let link = dm(&discord, |m| m.text.contains("http://")).await.text;

    let opened = open(&link).await;
    let form = format!("id={id}&n={}", after(&opened.page, "name=\"n\" value=\""));
    press_button(&opened, "/confirm", &form).await;
    assert_eq!(state(&path, "SELECT state FROM about_you"), "confirmed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_can_press_a_button_of_the_approval_page() {
    let path = db("approval");
    let c = Connection::open(&path).unwrap();
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', '<m1@example.com>', 'v1', 'Can we meet?',
                 '{\"thread\":\"t1\",\"from\":\"alice@example.com\",\"subject\":\"Meeting\"}', ?1)",
        params![now().to_string()],
    )
    .unwrap();
    c.execute(
        "INSERT INTO matter (account, kind, summary, state, written_by, created_at,
                             source_observation_id)
         VALUES (1, 'needs_reply', 'reply', 'open', 'ai', ?1, ?2)",
        params![now().to_string(), c.last_insert_rowid()],
    )
    .unwrap();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, 'Tuesday works.', '[\"alice@example.com\"]', 'v1', ?2)",
        params![c.last_insert_rowid(), now().to_string()],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    let (bot, discord) = bot(&path);
    tokio::spawn(approval::run(bot.clone(), path.clone()));
    // The draft's DM carries the button that gives the page's link.
    let is_page = |b: &str| b == "kureha:approval-page";
    dm(&discord, |m| {
        m.buttons.iter().any(|b| is_page(&b.custom_id))
    })
    .await;
    bot.handle(Incoming::Button {
        author: PERSON,
        guild: None,
        channel: 1000 + PERSON,
        interaction: InteractionRef {
            id: 1,
            token: "tok".to_string(),
        },
        custom_id: "kureha:approval-page".to_string(),
    })
    .await
    .unwrap();
    let link = discord
        .answers
        .lock()
        .unwrap()
        .iter()
        .find(|a| a.contains("http://"))
        .cloned()
        .expect("a link");

    let opened = open(&link).await;
    let as_is = &opened.page[opened.page.find("data-kind=\"as-is\"").expect("the form")..];
    let form = format!("id={id}&n={}", after(as_is, "name=\"n\" value=\""));
    press_button(&opened, "/approve", &form).await;
    assert_eq!(state(&path, "SELECT by FROM approval"), "screen");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_can_press_a_button_of_the_methods_page() {
    const KIND: &str = "Mail/Reply/1/OriginalParty/no-attachment/no-link";
    let path = db("methods");
    let c = Connection::open(&path).unwrap();
    c.execute(
        "INSERT INTO method (account, name, version, kind, form, body, summary, state, proposed_at)
         VALUES (1, ?1, 1, ?1, 'steps', 'BODY', 'SUMMARY', 'proposed', ?2)",
        params![KIND, now().to_string()],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    let (bot, discord) = bot(&path);
    tokio::spawn(methods::run(bot.clone(), path.clone()));
    let link = dm(&discord, |m| m.text.contains("http://")).await.text;

    let opened = open(&link).await;
    let form = format!(
        "n={}&do=decline&m={id}",
        after(&opened.page, "name=\"n\" value=\"")
    );
    press_button(&opened, "/decide", &form).await;
    assert_eq!(state(&path, "SELECT state FROM method"), "retired");
}
