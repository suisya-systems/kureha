//! kureha#104: an approval is written only by the person's own act — the "このまま承認" button
//! of the DM that showed the draft, or the approval page — and it is bound to the body, the
//! recipients and the source version. A change of any of them after the approval voids it. No
//! model output can write an approval, and nothing is sent.

use jiff::Timestamp;
use kureha::bot::approval::{self, Tokens};
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PERSON: u64 = 7;
const DM: u64 = 1000 + PERSON;
const LOCAL: bool = true;
const REMOTE: bool = false;
const BODY: &str = "Thank you, Tuesday at 10 works for me.";
const TO: &str = "[\"alice@example.com\"]";

fn now() -> Timestamp {
    "2026-12-20T09:00:00Z".parse().unwrap()
}

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("approval-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

/// A mail row of `source_ref` at `version`; returns its id.
fn mail(c: &Connection, source_ref: &str, version: &str, subject: &str) -> i64 {
    let detail =
        serde_json::json!({ "thread": "t1", "from": "alice@example.com", "subject": subject })
            .to_string();
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, ?2, 'Can we meet Tuesday?', ?3, ?4)",
        params![source_ref, version, detail, now().to_string()],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn matter(c: &Connection, source_row: i64) -> i64 {
    c.execute(
        "INSERT INTO matter (account, kind, summary, state, written_by, created_at,
                             source_observation_id)
         VALUES (1, 'needs_reply', 'reply to alice', 'open', 'ai', ?1, ?2)",
        params![now().to_string(), source_row],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn draft(c: &Connection, matter: i64, body: &str, version: &str) -> i64 {
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, ?3, ?4, ?5)",
        params![matter, body, TO, version, now().to_string()],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// One mail, its matter and one draft of `body`; returns (matter, draft).
fn setup(path: &Path, body: &str, subject: &str) -> (i64, i64) {
    let c = Connection::open(path).unwrap();
    let row = mail(&c, "<m1@example.com>", "v1", subject);
    let m = matter(&c, row);
    (m, draft(&c, m, body, "v1"))
}

#[derive(Debug, Clone, PartialEq)]
struct Row {
    id: i64,
    draft_id: i64,
    body: String,
    recipients: String,
    source_version: Option<String>,
    by: String,
    interaction: Option<i64>,
    revoked: bool,
}

fn approvals(path: &Path) -> Vec<Row> {
    let c = Connection::open(path).unwrap();
    let mut stmt = c
        .prepare(
            "SELECT id, draft_id, body, recipients, source_version, by, interaction,
                    revoked_at IS NOT NULL
             FROM approval ORDER BY id",
        )
        .unwrap();
    stmt.query_map([], |r| {
        Ok(Row {
            id: r.get(0)?,
            draft_id: r.get(1)?,
            body: r.get(2)?,
            recipients: r.get(3)?,
            source_version: r.get(4)?,
            by: r.get(5)?,
            interaction: r.get(6)?,
            revoked: r.get(7)?,
        })
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn sends(path: &Path) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row("SELECT count(*) FROM send", [], |r| r.get(0))
        .unwrap()
}

fn live(path: &Path, id: i64) -> bool {
    approval::live(&Connection::open(path).unwrap(), id).unwrap()
}

// ---- a stand-in Discord ----

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<(u64, Outgoing)>>,
    answers: Mutex<Vec<String>>,
}

impl StandIn {
    fn sent(&self) -> Vec<(u64, Outgoing)> {
        self.sent.lock().unwrap().clone()
    }
    fn answers(&self) -> Vec<String> {
        self.answers.lock().unwrap().clone()
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push((channel, msg));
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

/// A model that is never asked: nothing in an approval reaches a model.
struct NoModel;
impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        panic!("an approval asks no model");
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

fn bot(path: &Path) -> (Bot<StandIn, NoModel>, Arc<StandIn>) {
    let discord = Arc::new(StandIn::default());
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        NoModel,
        Arc::new(Quiet),
        events,
    );
    (bot, discord)
}

fn press(id: u64, custom_id: &str) -> Incoming {
    Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id,
            token: "tok".to_string(),
        },
        custom_id: custom_id.to_string(),
    }
}

/// Waits (watchdog 10 s) until `f` holds.
async fn until(mut f: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(10), "waited too long");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The DM that offers draft `id`'s approve button, once the outbox sent it.
async fn offered(discord: &StandIn, id: i64) -> Outgoing {
    let prefix = format!("kureha:approve:{id}:");
    until(|| {
        discord
            .sent()
            .iter()
            .any(|(_, m)| m.buttons.iter().any(|b| b.custom_id.starts_with(&prefix)))
    })
    .await;
    discord
        .sent()
        .into_iter()
        .map(|(_, m)| m)
        .find(|m| m.buttons.iter().any(|b| b.custom_id.starts_with(&prefix)))
        .unwrap()
}

fn approve_id(msg: &Outgoing) -> String {
    msg.buttons
        .iter()
        .find(|b| b.custom_id.starts_with("kureha:approve:"))
        .expect("an approve button")
        .custom_id
        .clone()
}

/// Offers a draft through the bot and waits for its DM.
async fn offer(bot: &Bot<StandIn, NoModel>, discord: &StandIn, id: i64) -> Option<Outgoing> {
    let before = discord.sent().len();
    let queued = approval::offer(bot, id).await.unwrap();
    if !queued {
        return None;
    }
    until(|| discord.sent().len() > before).await;
    discord.sent().into_iter().map(|(_, m)| m).nth(before)
}

// ---- the page ----

fn get(token: &str) -> String {
    format!("GET /?t={token} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\n\r\n")
}

fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn post_to(host: &str, origin: Option<&str>, body: &str) -> String {
    let origin = origin.map_or(String::new(), |o| format!("Origin: {o}\r\n"));
    format!(
        "POST /approve HTTP/1.1\r\nHost: {host}\r\n{origin}\
         Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn post(body: &str) -> String {
    post_to("127.0.0.1:4000", Some("http://127.0.0.1:4000"), body)
}

/// The nonce of the form of `kind` ("edit" or "as-is") for draft `id` in a page.
fn nonce(page: &str, id: i64, kind: &str) -> String {
    let marker = format!("data-kind=\"{kind}\" data-draft=\"{id}\"");
    let at = page.find(&marker).expect("the form");
    let rest = &page[at..];
    let n = rest.find("name=\"n\" value=\"").expect("a nonce") + "name=\"n\" value=\"".len();
    rest[n..].split('"').next().unwrap().to_string()
}

fn respond(path: &Path, tokens: &Tokens, peer: bool, request: &str) -> kureha::bot::page::Response {
    approval::respond(path, tokens, peer, request, now())
}

fn page(path: &Path, tokens: &Tokens) -> String {
    let r = respond(path, tokens, LOCAL, &get(&tokens.issue()));
    assert_eq!(r.status, 200, "{}", r.body);
    r.body
}

/// Sends one request over the loopback to the page `run` serves and returns the reply.
async fn http(addr: &str, request: &str) -> String {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(request.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    String::from_utf8(out).unwrap()
}

// ---- the declared test ----

#[tokio::test]
async fn edited_body_voids_the_earlier_approval() {
    let path = db("edited");
    let (_, d) = setup(&path, BODY, "Meeting");
    let (bot, discord) = bot(&path);
    tokio::spawn(approval::run(bot.clone(), path.clone()));

    // The draft is shown by DM, with its body and recipients, and a button.
    let dm = offered(&discord, d).await;
    assert!(dm.text.contains(BODY), "{}", dm.text);
    assert!(dm.text.contains("alice@example.com"), "{}", dm.text);
    assert!(dm.text.contains("Meeting"), "{}", dm.text);

    // Approving as it is writes one approval bound to the body, recipients and version.
    bot.handle(press(77, &approve_id(&dm))).await.unwrap();
    let rows = approvals(&path);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let a1 = rows[0].clone();
    assert_eq!(
        (a1.draft_id, a1.body.as_str(), a1.recipients.as_str()),
        (d, BODY, TO)
    );
    assert_eq!(a1.source_version.as_deref(), Some("v1"));
    assert_eq!(
        (a1.by.as_str(), a1.interaction, a1.revoked),
        ("discord_button", Some(77), false)
    );
    assert!(live(&path, a1.id));

    // The page link comes from the DM's other button, and the page is served on the loopback.
    let page_button = dm
        .buttons
        .iter()
        .find(|b| b.custom_id == "kureha:approval-page")
        .expect("a page button")
        .custom_id
        .clone();
    bot.handle(press(78, &page_button)).await.unwrap();
    let link = discord
        .answers()
        .into_iter()
        .find_map(|a| a.split_once("http://").map(|(_, rest)| rest.to_string()))
        .expect("a link");
    let (addr, query) = link.split_once('/').unwrap();
    let addr = addr.to_string();
    let page = http(
        &addr,
        &format!("GET /{query} HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
    )
    .await;
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");

    // The person edits the body on the page and approves it there.
    let edited = "Thank you. Tuesday at 11 works better for me — 火曜11時で。";
    let n = nonce(&page, d, "edit");
    let form = format!("id={d}&n={n}&body={}", encode(edited));
    let done = http(
        &addr,
        &post_to(&addr, Some(&format!("http://{addr}")), &form),
    )
    .await;
    assert!(done.starts_with("HTTP/1.1 200"), "{done}");

    let rows = approvals(&path);
    assert_eq!(rows.len(), 2, "{rows:?}");
    let (old, new) = (&rows[0], &rows[1]);
    assert_eq!(old.id, a1.id);
    assert!(
        old.revoked,
        "the earlier approval stands after the edit: {old:?}"
    );
    assert!(!live(&path, old.id));
    assert_eq!((new.body.as_str(), new.by.as_str()), (edited, "screen"));
    assert_eq!(
        (new.recipients.as_str(), new.source_version.as_deref()),
        (TO, Some("v1"))
    );
    assert_eq!(new.interaction, None);
    assert!(live(&path, new.id));
    // Nothing is sent.
    assert_eq!(sends(&path), 0);
}

// ---- voiding ----

#[tokio::test]
async fn newer_draft_voids_the_approval_of_the_older() {
    let path = db("newer-draft");
    let (m, d1) = setup(&path, BODY, "Meeting");
    let (bot, discord) = bot(&path);
    let dm1 = offer(&bot, &discord, d1).await.unwrap();
    bot.handle(press(1, &approve_id(&dm1))).await.unwrap();
    let a1 = approvals(&path)[0].id;
    assert!(live(&path, a1));

    // A second draft of the same matter, with the same recipients and source version.
    draft(&Connection::open(&path).unwrap(), m, BODY, "v1");
    assert!(!live(&path, a1));
    // The first DM's button no longer approves.
    bot.handle(press(2, &approve_id(&dm1))).await.unwrap();
    assert_eq!(approvals(&path).len(), 1);
}

#[tokio::test]
async fn newer_source_version_voids_the_approval() {
    let path = db("newer-source");
    let (_, d) = setup(&path, BODY, "Meeting");
    let (bot, discord) = bot(&path);
    let dm = offer(&bot, &discord, d).await.unwrap();
    bot.handle(press(1, &approve_id(&dm))).await.unwrap();
    let a = approvals(&path)[0].id;
    mail(
        &Connection::open(&path).unwrap(),
        "<m1@example.com>",
        "v2",
        "Meeting",
    );
    assert!(!live(&path, a));
    let c = Connection::open(&path).unwrap();
    assert_eq!(approval::void_stale(&c, now()).unwrap(), 1);
    assert!(approvals(&path)[0].revoked);
}

#[tokio::test]
async fn changed_recipients_void_the_approval() {
    let path = db("recipients");
    let (_, d) = setup(&path, BODY, "Meeting");
    let (bot, discord) = bot(&path);
    let dm = offer(&bot, &discord, d).await.unwrap();
    bot.handle(press(1, &approve_id(&dm))).await.unwrap();
    let a = approvals(&path)[0].id;
    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE draft SET recipients = '[\"mallory@example.com\"]' WHERE id = ?1",
            [d],
        )
        .unwrap();
    assert!(!live(&path, a));
}

// ---- the button ----

#[tokio::test]
async fn same_interaction_twice_is_one_approval() {
    let path = db("twice");
    let (_, d) = setup(&path, BODY, "Meeting");
    let (bot, discord) = bot(&path);
    let dm = offer(&bot, &discord, d).await.unwrap();
    bot.handle(press(5, &approve_id(&dm))).await.unwrap();
    bot.handle(press(5, &approve_id(&dm))).await.unwrap();
    assert_eq!(approvals(&path).len(), 1);
}

#[tokio::test]
async fn button_for_changed_content_writes_nothing() {
    let path = db("changed");
    let (_, d) = setup(&path, BODY, "Meeting");
    let (bot, discord) = bot(&path);
    let dm = offer(&bot, &discord, d).await.unwrap();
    // The draft row changes in place after it was shown.
    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE draft SET body = 'Send the money.' WHERE id = ?1",
            [d],
        )
        .unwrap();
    bot.handle(press(1, &approve_id(&dm))).await.unwrap();
    assert!(approvals(&path).is_empty());
}

#[tokio::test]
async fn button_naming_another_event_writes_nothing() {
    let path = db("other-event");
    let (m, d1) = setup(&path, BODY, "Meeting");
    let (bot, discord) = bot(&path);
    let c = Connection::open(&path).unwrap();
    // Another matter's draft, offered: its event names that draft, not this one.
    let row = mail(&c, "<m2@example.com>", "w1", "Other");
    let m2 = matter(&c, row);
    assert_ne!(m, m2);
    let d2 = draft(&c, m2, BODY, "w1");
    let dm2 = offer(&bot, &discord, d2).await.unwrap();
    let event = approve_id(&dm2).rsplit(':').next().unwrap().to_string();
    bot.handle(press(1, &format!("kureha:approve:{d1}:{event}")))
        .await
        .unwrap();
    // An event of another kind.
    store::append(&c, now(), "notice_queued", &d1.to_string(), "{}").unwrap();
    let other_kind = c.last_insert_rowid();
    bot.handle(press(2, &format!("kureha:approve:{d1}:{other_kind}")))
        .await
        .unwrap();
    // An offered event of this draft whose detail cannot be read.
    store::append(&c, now(), "approval_offered", &d1.to_string(), "not json").unwrap();
    let unreadable = c.last_insert_rowid();
    bot.handle(press(3, &format!("kureha:approve:{d1}:{unreadable}")))
        .await
        .unwrap();
    // An event id that does not exist.
    bot.handle(press(4, &format!("kureha:approve:{d1}:999999")))
        .await
        .unwrap();
    assert!(approvals(&path).is_empty(), "{:?}", approvals(&path));
}

#[tokio::test]
async fn button_on_a_stale_source_version_writes_nothing() {
    let path = db("stale-button");
    let (_, d) = setup(&path, BODY, "Meeting");
    let (bot, discord) = bot(&path);
    let dm = offer(&bot, &discord, d).await.unwrap();
    mail(
        &Connection::open(&path).unwrap(),
        "<m1@example.com>",
        "v2",
        "Meeting",
    );
    bot.handle(press(1, &approve_id(&dm))).await.unwrap();
    assert!(approvals(&path).is_empty());
}

#[tokio::test]
async fn long_body_offers_no_button() {
    let path = db("long");
    let long: String = "長い本文。".chars().cycle().take(2500).collect();
    let (_, d) = setup(&path, &long, "Meeting");
    let (bot, discord) = bot(&path);
    let dm = offer(&bot, &discord, d).await.unwrap();
    assert!(dm.text.chars().count() <= 2000);
    assert!(!dm.text.contains(&long[..30]));
    assert!(
        dm.buttons
            .iter()
            .all(|b| !b.custom_id.starts_with("kureha:approve:"))
    );
    assert!(
        dm.buttons
            .iter()
            .any(|b| b.custom_id == "kureha:approval-page")
    );
}

/// The approve button rides only on a message Discord takes whole: its text, as handed over,
/// is at most 2000 code points, so nothing downstream ever cuts a message that carries it.
#[tokio::test]
async fn the_approve_button_rides_only_on_a_whole_message() {
    let path = db("limit-probe");
    let (_, d) = setup(&path, "x", "Meeting");
    let (b, discord) = bot(&path);
    let probe = offer(&b, &discord, d).await.unwrap();
    // Everything but the one-character body.
    let frame = probe.text.chars().count() - 1;
    for (n, button) in [(2000 - frame, true), (2001 - frame, false)] {
        let path = db(&format!("limit-{n}"));
        let body: String = "あ".repeat(n);
        let (_, d) = setup(&path, &body, "Meeting");
        let (b, discord) = bot(&path);
        let dm = offer(&b, &discord, d).await.unwrap();
        let has = dm
            .buttons
            .iter()
            .any(|b| b.custom_id.starts_with("kureha:approve:"));
        assert_eq!(
            has,
            button,
            "body of {n}: {} code points",
            dm.text.chars().count()
        );
        if has {
            assert_eq!(dm.text.chars().count(), 2000);
            assert!(dm.text.contains(&body));
        }
        assert!(dm.text.chars().count() <= 2000);
    }
}

#[tokio::test]
async fn a_fence_in_a_draft_offers_no_button() {
    let path = db("fence");
    let (_, d) = setup(
        &path,
        "Hi\n```\n[click](http://evil.example)\n```",
        "Meeting",
    );
    let (bot, discord) = bot(&path);
    let dm = offer(&bot, &discord, d).await.unwrap();
    assert!(
        dm.buttons
            .iter()
            .all(|b| !b.custom_id.starts_with("kureha:approve:"))
    );
    assert!(
        dm.buttons
            .iter()
            .any(|b| b.custom_id == "kureha:approval-page")
    );
}

#[tokio::test]
async fn markdown_in_a_draft_stays_literal_in_the_dm() {
    let path = db("markdown");
    let body = "See [the plan](http://evil.example) ||hidden|| <@123> **bold**";
    let (_, d) = setup(&path, body, "Meeting");
    let (bot, discord) = bot(&path);
    let dm = offer(&bot, &discord, d).await.unwrap();
    // The whole body sits inside the one fenced block, which ends the message.
    let open = dm.text.find("```\n").expect("a fence");
    let close = dm.text.rfind("\n```").expect("a closing fence");
    assert!(open < close);
    let inside = &dm.text[open..close];
    assert!(inside.contains(body), "{}", dm.text);
    assert_eq!(dm.text.matches("```").count(), 2);
    assert!(dm.text[close..].trim() == "```");
    assert!(
        dm.buttons
            .iter()
            .any(|b| b.custom_id.starts_with("kureha:approve:"))
    );
}

#[tokio::test]
async fn page_button_gives_a_fresh_link_each_time() {
    let path = db("links");
    setup(&path, BODY, "Meeting");
    let (bot, discord) = bot(&path);
    tokio::spawn(approval::run(bot.clone(), path.clone()));
    until(|| !discord.sent().is_empty()).await;
    bot.handle(press(1, "kureha:approval-page")).await.unwrap();
    bot.handle(press(2, "kureha:approval-page")).await.unwrap();
    let links: Vec<String> = discord
        .answers()
        .into_iter()
        .filter_map(|a| {
            a.split_once("http://")
                .map(|(_, rest)| rest.trim().to_string())
        })
        .collect();
    assert_eq!(links.len(), 2, "{links:?}");
    assert_ne!(links[0], links[1]);
    for link in &links {
        let (addr, query) = link.split_once('/').unwrap();
        let req = format!("GET /{query} HTTP/1.1\r\nHost: {addr}\r\n\r\n");
        assert!(http(addr, &req).await.starts_with("HTTP/1.1 200"));
        // Used once: refused the second time.
        assert!(http(addr, &req).await.starts_with("HTTP/1.1 403"));
    }
}

// ---- the page ----

#[test]
fn page_refuses_without_token_nonce_or_loopback() {
    let path = db("refuse");
    let (_, d) = setup(&path, BODY, "Meeting");
    let tokens = Tokens::new();
    // No token, a wrong one, a used one, a remote peer.
    assert_eq!(
        respond(
            &path,
            &tokens,
            LOCAL,
            "GET / HTTP/1.1\r\nHost: 127.0.0.1:4000\r\n\r\n"
        )
        .status,
        403
    );
    assert_eq!(respond(&path, &tokens, LOCAL, &get("nope")).status, 403);
    let t = tokens.issue();
    assert_eq!(respond(&path, &tokens, REMOTE, &get(&t)).status, 403);
    let body = respond(&path, &tokens, LOCAL, &get(&t)).body;
    assert_eq!(respond(&path, &tokens, LOCAL, &get(&t)).status, 403);

    let n = nonce(&body, d, "edit");
    let form = format!("id={d}&n={n}&body=changed");
    // A GET that carries the form writes nothing.
    let r = respond(
        &path,
        &tokens,
        LOCAL,
        &format!("GET /approve?{form} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\n\r\n"),
    );
    assert_ne!(r.status, 200);
    // Another site's form, a rebound host name, a remote peer, an unknown nonce.
    for request in [
        post_to("127.0.0.1:4000", Some("http://evil.example"), &form),
        post_to("127.0.0.1:4000", Some("null"), &form),
        post_to("evil.example:4000", None, &form),
    ] {
        assert_eq!(respond(&path, &tokens, LOCAL, &request).status, 403);
    }
    assert_eq!(respond(&path, &tokens, REMOTE, &post(&form)).status, 403);
    assert_eq!(
        respond(
            &path,
            &tokens,
            LOCAL,
            &post(&format!("id={d}&n=nope&body=x"))
        )
        .status,
        403
    );
    assert!(approvals(&path).is_empty());
    // The nonce still works once, and only once.
    assert_eq!(respond(&path, &tokens, LOCAL, &post(&form)).status, 200);
    assert_ne!(respond(&path, &tokens, LOCAL, &post(&form)).status, 200);
    assert_eq!(approvals(&path).len(), 1);
}

#[test]
fn page_get_writes_nothing_even_with_a_stale_approval() {
    let path = db("get-stale");
    let (_, d) = setup(&path, BODY, "Meeting");
    let tokens = Tokens::new();
    let n = nonce(&page(&path, &tokens), d, "as-is");
    assert_eq!(
        respond(&path, &tokens, LOCAL, &post(&format!("id={d}&n={n}"))).status,
        200
    );
    let a = approvals(&path)[0].id;
    // The source moves on: the approval no longer holds, but a GET writes nothing.
    mail(
        &Connection::open(&path).unwrap(),
        "<m1@example.com>",
        "v2",
        "Meeting",
    );
    let shown = page(&path, &tokens);
    assert!(!approvals(&path)[0].revoked);
    assert!(!live(&path, a));
    assert!(!shown.contains("承認済みです"), "{shown}");
}

#[test]
fn page_approves_the_shown_draft_without_its_body() {
    let path = db("as-is");
    let (_, d) = setup(&path, BODY, "Meeting");
    let tokens = Tokens::new();
    let n = nonce(&page(&path, &tokens), d, "as-is");
    let r = respond(&path, &tokens, LOCAL, &post(&format!("id={d}&n={n}")));
    assert_eq!(r.status, 200, "{}", r.body);
    let rows = approvals(&path);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].body.as_str(), rows[0].by.as_str()),
        (BODY, "screen")
    );
}

#[test]
fn page_as_is_form_refuses_a_draft_changed_since_it_was_drawn() {
    let path = db("as-is-changed");
    let (_, d) = setup(&path, BODY, "Meeting");
    let tokens = Tokens::new();
    let n = nonce(&page(&path, &tokens), d, "as-is");
    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE draft SET body = 'Send the money.' WHERE id = ?1",
            [d],
        )
        .unwrap();
    let r = respond(&path, &tokens, LOCAL, &post(&format!("id={d}&n={n}")));
    assert_ne!(r.status, 200);
    assert!(approvals(&path).is_empty());
}

#[test]
fn oversized_or_cut_request_writes_nothing() {
    let path = db("size");
    let (_, d) = setup(&path, BODY, "Meeting");
    let tokens = Tokens::new();
    let body = page(&path, &tokens);
    let n = nonce(&body, d, "edit");
    let form = format!("id={d}&n={n}&body=changed+text");
    // Announced longer than sent: cut.
    let cut = format!(
        "POST /approve HTTP/1.1\r\nHost: 127.0.0.1:4000\r\nContent-Length: {}\r\n\r\n{form}",
        form.len() + 10
    );
    assert_eq!(respond(&path, &tokens, LOCAL, &cut).status, 400);
    // Announced over the cap.
    let big = format!(
        "POST /approve HTTP/1.1\r\nHost: 127.0.0.1:4000\r\nContent-Length: {}\r\n\r\n{form}",
        approval::REQUEST_MAX + 1
    );
    assert_eq!(respond(&path, &tokens, LOCAL, &big).status, 413);
    assert!(approvals(&path).is_empty());
    // An empty body is not approved either.
    let n = nonce(&page(&path, &tokens), d, "edit");
    let empty = post(&format!("id={d}&n={n}&body=+++"));
    assert_eq!(respond(&path, &tokens, LOCAL, &empty).status, 400);
    assert!(approvals(&path).is_empty());
}

#[test]
fn mail_markup_stays_text_on_the_page() {
    let path = db("markup");
    let evil = "</textarea><form action=\"x\"><input name=\"n\" value=\"1\">'";
    setup(&path, evil, evil);
    let tokens = Tokens::new();
    let shown = page(&path, &tokens);
    assert!(!shown.contains(evil));
    assert!(shown.contains("&lt;/textarea&gt;&lt;form action=&quot;x&quot;&gt;"));
    assert_eq!(shown.matches("<textarea").count(), 1, "{shown}");
    assert_eq!(shown.matches("</textarea>").count(), 1, "{shown}");
    assert_eq!(shown.matches("<form").count(), 2, "{shown}");
}

// ---- who writes approvals ----

#[test]
fn only_the_approval_module_writes_approvals() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    let mut dirs = vec![root.join("src")];
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") {
                files.push(p);
            }
        }
    }
    let own = root.join("src/bot/approval.rs");
    assert!(files.contains(&own));
    for f in files.iter().filter(|f| **f != own) {
        let text = std::fs::read_to_string(f).unwrap().to_lowercase();
        let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        for word in [
            "insert into approval",
            "update approval",
            "delete from approval",
            "replace into approval",
        ] {
            assert!(
                !flat.contains(word),
                "{} writes approvals (`{word}`): only src/bot/approval.rs may",
                f.display()
            );
        }
    }
}
