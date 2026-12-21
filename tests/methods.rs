//! kureha#109: methods are versioned rows the program selects by kind. Candidates come from the
//! person's edits; the person approves them in a batch on the page; an unapproved one is never
//! selected; the program counts whether one is eligible; a new version drops a delegated kind.
//!
//! Nothing here reaches a network: Discord and the model are stand-ins, and the page is asked
//! through `methods::respond`.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::draft::{self, Provider};
use kureha::bot::methods::{self, Pass, Tokens};
use kureha::bot::{Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Outgoing, approval, forget, ladder};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const KIND: &str = "Mail/Reply/1/OriginalParty/no-attachment/no-link";
const OTHER: &str = "Mail/Reply/1/NewRecipient/no-attachment/no-link";
const DRAFT: &str = "Dear Alice, Tuesday at 10 works for me. Kind regards";
const ANSWER: &str =
    r#"{"summary": "Shorter, no greeting", "steps": ["Leave out the greeting", "One sentence"]}"#;
const PROVIDER: Provider = Provider {
    name: "stand-in",
    model: Some("m1"),
};

fn at(day: i8, hour: i8) -> Timestamp {
    format!("2026-12-{day:02}T{hour:02}:00:00Z")
        .parse()
        .unwrap()
}

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("methods-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn conn(path: &Path) -> Connection {
    Connection::open(path).unwrap()
}

/// One made-up mail `<name@example.com>` and its open matter; returns the matter's id.
fn matter(path: &Path, name: &str) -> i64 {
    let c = conn(path);
    let detail = serde_json::json!({
        "thread": format!("t-{name}"), "from": "alice@example.com", "subject": "Lunch",
        "date": "2026-12-19T09:00:00Z"
    });
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', 'MAIL-BODY', ?2, ?3)",
        params![
            format!("<{name}@example.com>"),
            detail.to_string(),
            at(19, 9).to_string()
        ],
    )
    .unwrap();
    let row = c.last_insert_rowid();
    c.execute(
        "INSERT INTO matter (account, kind, summary, state, written_by, created_at,
                             source_observation_id)
         VALUES (1, 'needs_reply', 'Lunch', 'open', 'ai', ?1, ?2)",
        params![at(19, 9).to_string(), row],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// The text of the page after `mark`, up to the next `"`.
fn after<'a>(page: &'a str, mark: &str) -> &'a str {
    let i = page.find(mark).unwrap_or_else(|| panic!("{mark}: {page}")) + mark.len();
    page[i..].split('"').next().unwrap()
}

fn get(token: &str) -> String {
    format!("GET /?t={token} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\n\r\n")
}

fn post(path: &str, form: &str) -> String {
    format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\nOrigin: http://127.0.0.1:4000\r\n\
         Content-Length: {}\r\n\r\n{form}",
        form.len()
    )
}

/// A mail with a draft that the person approved on the approval page: with the body `approved`,
/// or as it was. Returns the draft's id.
fn approved_draft(path: &Path, name: &str, approved: Option<&str>) -> i64 {
    let m = matter(path, name);
    let c = conn(path);
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, '[\"alice@example.com\"]', 'v1', ?3)",
        params![m, DRAFT, at(20, 9).to_string()],
    )
    .unwrap();
    let d = c.last_insert_rowid();
    approve(path, d, approved);
    d
}

/// The person approves draft `d` on the approval page.
fn approve(path: &Path, d: i64, approved: Option<&str>) {
    let tokens = approval::Tokens::new();
    let page = approval::respond(path, &tokens, true, &get(&tokens.issue()), at(20, 9)).body;
    let form = if approved.is_some() { "edit" } else { "as-is" };
    let form = format!("data-kind=\"{form}\" data-draft=\"{d}\"");
    let rest = &page[page.find(&form).expect("the draft's form")..];
    let mut body = format!("id={d}&n={}", after(rest, "name=\"n\" value=\""));
    if let Some(text) = approved {
        body.push_str(&format!("&body={}", text.replace(' ', "+")));
    }
    let r = approval::respond(path, &tokens, true, &post("/approve", &body), at(20, 9));
    assert_eq!(r.status, 200, "{}", r.body);
}

/// Three drafts the person edited, named `<prefix>1` to `<prefix>3`; returns their ids.
fn three_edits(path: &Path, prefix: &str) -> Vec<i64> {
    (1..=3)
        .map(|i| {
            approved_draft(
                path,
                &format!("{prefix}{i}"),
                Some(&format!("Tuesday {i} works")),
            )
        })
        .collect()
}

/// A candidate row as the pass writes it, learned from `drafts`; returns its id.
fn candidate(path: &Path, kind: &str, version: i64, body: &str, drafts: &[i64]) -> i64 {
    let c = conn(path);
    c.execute(
        "INSERT INTO method (account, name, version, kind, form, body, summary, state, proposed_at)
         VALUES (1, ?1, ?2, ?1, 'steps', ?3, 'SUMMARY', 'proposed', ?4)",
        params![kind, version, body, at(20, 10).to_string()],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    store::append(
        &c,
        at(20, 10),
        methods::PROPOSED,
        &format!("method@{id}"),
        &serde_json::json!({ "drafts": drafts, "from": null }).to_string(),
    )
    .unwrap();
    id
}

/// The person opens the methods page, ticks `ids` and presses the button `act`; returns the
/// status and the page.
fn decide(path: &Path, ids: &[i64], act: &str) -> (u16, String) {
    let tokens = Tokens::new();
    let page = methods::respond(path, &tokens, true, &get(&tokens.issue()), at(20, 11));
    assert_eq!(page.status, 200, "{}", page.body);
    let mut form = format!("n={}&do={act}", after(&page.body, "name=\"n\" value=\""));
    for id in ids {
        form.push_str(&format!("&m={id}"));
    }
    let r = methods::respond(path, &tokens, true, &post("/decide", &form), at(20, 11));
    (r.status, r.body)
}

fn state(path: &Path, id: i64) -> String {
    conn(path)
        .query_row("SELECT state FROM method WHERE id = ?1", [id], |r| r.get(0))
        .unwrap()
}

fn selected(path: &Path, kind: &str) -> Option<i64> {
    methods::select(&conn(path), 1, kind).unwrap().map(|m| m.id)
}

fn count(path: &Path, sql: &str) -> i64 {
    conn(path).query_row(sql, [], |r| r.get(0)).unwrap()
}

// ---- the stand-ins ----

struct StandIn(Mutex<Vec<String>>);

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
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

/// Answers every prompt with one text, after running `before`.
struct Scripted {
    answer: String,
    prompts: Arc<Mutex<Vec<String>>>,
    before: Box<dyn Fn() + Send + Sync>,
}

impl Model for Scripted {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.prompts.lock().unwrap().push(prompt);
        (self.before)();
        Ok(self.answer.clone())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Fixed(Timestamp);
impl Clock for Fixed {
    fn now(&self) -> Timestamp {
        self.0
    }
}

struct Ran {
    pass: Pass,
    prompts: Vec<String>,
    sent: Vec<String>,
}

/// One pass of a bot at `now` whose model answers `answer`.
async fn pass(path: &Path, now: Timestamp, answer: &str) -> Ran {
    pass_with(path, now, answer, || ()).await
}

async fn pass_with(
    path: &Path,
    now: Timestamp,
    answer: &str,
    before: impl Fn() + Send + Sync + 'static,
) -> Ran {
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let discord = Arc::new(StandIn(Mutex::new(Vec::new())));
    let bot = Bot::with_events(
        Config {
            person: 1,
            defer_after: Duration::from_secs(30),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        Scripted {
            answer: answer.to_string(),
            prompts: prompts.clone(),
            before: Box::new(before),
        },
        Arc::new(Quiet),
        Arc::new(EventLog::open(path).unwrap()),
    );
    bot.set_clock(Arc::new(Fixed(now)));
    bot.set_time_zone(TimeZone::UTC);
    let pass = bot
        .method_pass(&Tokens::new(), "127.0.0.1:4000")
        .await
        .unwrap();
    // The DM goes through the outbox's own task; the cap only catches a hang.
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while pass == Pass::Proposed && discord.0.lock().unwrap().is_empty() {
        assert!(std::time::Instant::now() < end, "no DM");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ran {
        pass,
        prompts: prompts.lock().unwrap().clone(),
        sent: discord.0.lock().unwrap().clone(),
    }
}

// ---- the selection ----

#[tokio::test]
async fn unapproved_method_is_never_selected() {
    let path = db("unapproved");
    three_edits(&path, "a");
    let ran = pass(&path, at(20, 10), ANSWER).await;
    assert_eq!(ran.pass, Pass::Proposed);
    let first: i64 = conn(&path)
        .query_row("SELECT id FROM method", [], |r| r.get(0))
        .unwrap();
    assert_eq!(state(&path, first), "proposed");

    // Proposed: not selected, and a draft is written without it.
    let m = matter(&path, "next");
    let hand = |c: &Connection| draft::hand_over(c, 1, m, PROVIDER, at(20, 10)).unwrap();
    assert_eq!(selected(&path, KIND), None);
    let handed = hand(&conn(&path));
    assert_eq!(handed.method_id, None);
    assert!(
        !handed.prompt.contains("Leave out the greeting"),
        "{}",
        handed.prompt
    );

    // Declined: never selected either.
    assert_eq!(decide(&path, &[first], "decline").0, 200);
    assert_eq!(state(&path, first), "retired");
    assert_eq!(selected(&path, KIND), None);

    // The next candidate is approved on the page: the draft of its kind is written with it, the
    // draft's row names it, and it is recorded as handed.
    three_edits(&path, "b");
    let ran = pass(&path, at(21, 10), ANSWER).await;
    assert_eq!(ran.pass, Pass::Proposed);
    let second: i64 = conn(&path)
        .query_row("SELECT id FROM method WHERE version = 2", [], |r| r.get(0))
        .unwrap();
    assert_eq!(selected(&path, KIND), None);
    let (status, page) = decide(&path, &[second], "approve");
    assert_eq!(status, 200, "{page}");
    assert_eq!(selected(&path, KIND), Some(second));
    assert_eq!(selected(&path, OTHER), None);

    let log = EventLog::open(&path).unwrap();
    let model = Scripted {
        answer: r#"{"body": "ok"}"#.to_string(),
        prompts: Arc::default(),
        before: Box::new(|| ()),
    };
    let children = Arc::new(Children::new());
    let d = draft::write(&log, &model, &children, 1, m, PROVIDER, at(21, 11))
        .await
        .unwrap();
    assert!(model.prompts.lock().unwrap()[0].contains("Leave out the greeting"));
    let named: Option<i64> = conn(&path)
        .query_row("SELECT method_id FROM draft WHERE id = ?1", [d], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(named, Some(second));
    assert_eq!(
        count(
            &path,
            "SELECT count(*) FROM handover WHERE source_table = 'method' AND source_id = 2"
        ),
        1
    );

    // A candidate newer than the approved version changes nothing until it is approved.
    candidate(&path, KIND, 3, "NEWER", &[]);
    assert_eq!(selected(&path, KIND), Some(second));
}

// ---- the candidates ----

#[tokio::test]
async fn a_candidate_comes_from_the_edits_the_program_counts() {
    let path = db("candidates");
    // Two edits and one approval as it was: too few, no call.
    let e1 = approved_draft(&path, "e1", Some("Tuesday works"));
    let e2 = approved_draft(&path, "e2", Some("Fine by me"));
    approved_draft(&path, "asis", None);
    let ran = pass(&path, at(20, 10), ANSWER).await;
    assert_eq!(ran.pass, Pass::NotAsked);
    assert!(ran.prompts.is_empty());

    // The third edit: one call, with each draft and what the person approved instead, and
    // nothing of the mail. One handover row per row handed.
    let e3 = approved_draft(&path, "e3", Some("See you then"));
    let ran = pass(&path, at(20, 10), ANSWER).await;
    assert_eq!(ran.pass, Pass::Proposed);
    let prompt = &ran.prompts[0];
    assert!(prompt.starts_with(methods::PROMPT_HEAD));
    for text in [DRAFT, "Tuesday works", "Fine by me", "See you then"] {
        assert!(prompt.contains(text), "{text}: {prompt}");
    }
    for text in ["MAIL-BODY", "alice@example.com"] {
        assert!(!prompt.contains(text), "{text}: {prompt}");
    }
    let handed: Vec<(String, i64)> = conn(&path)
        .prepare(
            "SELECT source_table, source_id FROM handover WHERE source_table = 'draft' ORDER BY id",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(handed, [e1, e2, e3].map(|d| ("draft".to_string(), d)));
    assert_eq!(
        count(
            &path,
            "SELECT count(*) FROM handover WHERE source_table = 'approval'"
        ),
        3
    );
    let row: (String, i64, String, String, String, Option<String>) = conn(&path)
        .query_row(
            "SELECT kind, version, form, body, state, approved_at FROM method",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        row,
        (
            KIND.to_string(),
            1,
            "steps".to_string(),
            "- Leave out the greeting\n- One sentence".to_string(),
            "proposed".to_string(),
            None
        )
    );
    // One DM in the person's language, with a link and nothing of the edits.
    assert_eq!(ran.sent.len(), 1);
    assert!(
        ran.sent[0].contains("http://127.0.0.1:4000/?t="),
        "{:?}",
        ran.sent
    );
    assert!(ran.sent[0].contains("承認を待っています"), "{:?}", ran.sent);
    assert!(!ran.sent[0].contains("greeting"), "{:?}", ran.sent);

    // While it waits for the person nothing more is asked, on a later day too.
    three_edits(&path, "more");
    let ran = pass(&path, at(22, 10), ANSWER).await;
    assert_eq!(ran.pass, Pass::NotAsked);
}

#[tokio::test]
async fn an_answer_with_another_field_is_refused_and_not_asked_again_that_day() {
    let path = db("port");
    three_edits(&path, "a");
    for (day, answer) in [
        r#"{"summary": "s", "steps": ["a"], "state": "approved"}"#,
        r#"{"summary": "s", "steps": ["a"], "eligible": true}"#,
        r#"{"summary": "s", "steps": []}"#,
        r#"{"summary": "", "steps": ["a"]}"#,
        r#"["s", ["a"]]"#,
        "sure!",
    ]
    .into_iter()
    .enumerate()
    {
        let now = at(20 + day as i8, 10);
        assert_eq!(pass(&path, now, answer).await.pass, Pass::Refused);
        assert_eq!(pass(&path, now, ANSWER).await.pass, Pass::NotAsked);
    }
    assert_eq!(count(&path, "SELECT count(*) FROM method"), 0);
}

// ---- the approval on the page ----

#[test]
fn the_person_approves_a_batch_all_or_nothing() {
    let path = db("batch");
    let drafts = three_edits(&path, "a");
    let a = candidate(&path, KIND, 1, "FIRST", &drafts);
    let b = candidate(&path, KIND, 2, "SECOND <b>", &drafts);
    // Counted by the program: no edited draft of its kind is behind it.
    let short = candidate(&path, OTHER, 1, "SHORT", &drafts);

    let tokens = Tokens::new();
    let page = methods::respond(&path, &tokens, true, &get(&tokens.issue()), at(20, 11));
    assert_eq!(page.body.matches("type=\"checkbox\"").count(), 3);
    assert!(!page.body.contains("checked"), "{}", page.body);
    assert!(page.body.contains("SECOND &lt;b&gt;"), "{}", page.body);

    // One that is not eligible leaves the whole batch as it was.
    assert_eq!(decide(&path, &[a, short], "approve").0, 409);
    assert_eq!(state(&path, a), "proposed");
    assert_eq!(state(&path, short), "proposed");
    // Nothing ticked changes nothing.
    assert_eq!(decide(&path, &[], "approve").0, 400);

    // Both at once: the newer version is the one in use.
    let (status, body) = decide(&path, &[a, b], "approve");
    assert_eq!(status, 200, "{body}");
    assert_eq!(state(&path, a), "retired");
    assert_eq!(state(&path, b), "approved");
    assert_eq!(state(&path, short), "proposed");
    assert_eq!(selected(&path, KIND), Some(b));
}

#[test]
fn eligibility_is_counted_again_when_the_person_approves() {
    let path = db("eligible");
    let drafts = three_edits(&path, "a");
    let id = candidate(&path, KIND, 1, "BODY", &drafts);
    // The person takes one edit back: two edits are left behind the candidate.
    approve(&path, drafts[0], None);
    assert_eq!(decide(&path, &[id], "approve").0, 409);
    assert_eq!(state(&path, id), "proposed");
    assert_eq!(selected(&path, KIND), None);
    approve(&path, drafts[0], Some("Tuesday again"));
    assert_eq!(decide(&path, &[id], "approve").0, 200);
    assert_eq!(selected(&path, KIND), Some(id));
}

#[test]
fn only_the_form_the_person_was_shown_approves() {
    let path = db("page");
    let drafts = three_edits(&path, "a");
    let id = candidate(&path, KIND, 1, "BODY", &drafts);
    let tokens = Tokens::new();
    let ask = |loopback: bool, request: &str| {
        methods::respond(&path, &tokens, loopback, request, at(20, 11))
    };

    // No token, a token used before, a peer or a host that is not the loopback.
    let t = tokens.issue();
    assert_eq!(ask(false, &get(&t)).status, 403);
    assert_eq!(
        ask(true, &get(&t).replace("127.0.0.1", "example.com")).status,
        403
    );
    assert_eq!(ask(true, &get("nope")).status, 403);
    let page = ask(true, &get(&t));
    assert_eq!(page.status, 200);
    assert_eq!(ask(true, &get(&t)).status, 403);

    let n = after(&page.body, "name=\"n\" value=\"").to_string();
    let form = format!("n={n}&do=approve&m={id}");
    // Another site's form, a peer that is not the loopback, a made-up nonce, no button, a body
    // cut short, another verb.
    let good = post("/decide", &form);
    let foreign = good.replace(
        "Origin: http://127.0.0.1:4000",
        "Origin: http://example.com",
    );
    assert_eq!(ask(true, &foreign).status, 403);
    assert_eq!(ask(false, &good).status, 403);
    let made_up = post("/decide", &format!("n=00&do=approve&m={id}"));
    assert_eq!(ask(true, &made_up).status, 403);
    assert_eq!(
        ask(true, &post("/decide", &format!("n={n}&m={id}"))).status,
        400
    );
    assert_eq!(ask(true, &good[..good.len() - 1]).status, 400);
    assert_eq!(
        ask(
            true,
            &format!("GET /decide?{form} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\n\r\n")
        )
        .status,
        405
    );
    assert_eq!(state(&path, id), "proposed");

    // A candidate the form did not show; the nonce is spent by it.
    let later = candidate(&path, OTHER, 1, "LATER", &drafts);
    let unseen = post("/decide", &format!("n={n}&do=approve&m={later}"));
    assert_eq!(ask(true, &unseen).status, 403);
    assert_eq!(ask(true, &good).status, 403);
    assert_eq!(state(&path, id), "proposed");

    // A text changed after the page showed it approves nothing.
    let page = ask(true, &get(&tokens.issue()));
    let n = after(&page.body, "name=\"n\" value=\"").to_string();
    conn(&path)
        .execute("UPDATE method SET body = 'OTHER' WHERE id = ?1", [id])
        .unwrap();
    let r = ask(true, &post("/decide", &format!("n={n}&do=approve&m={id}")));
    assert_eq!(r.status, 409);
    assert_eq!(state(&path, id), "proposed");
}

/// The status of one GET over the socket the page listens on.
async fn open(link: &str) -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let at = link.find("http://").expect("a link") + "http://".len();
    let (addr, token) = link[at..].split_once("/?t=").unwrap();
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(get(token.trim()).as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_page_word_gives_a_fresh_link_while_a_candidate_waits() {
    let path = db("page-word");
    let drafts = three_edits(&path, "a");
    let id = candidate(&path, KIND, 1, "BODY", &drafts);
    let discord = Arc::new(StandIn(Mutex::new(Vec::new())));
    let bot = Bot::with_events(
        Config {
            person: 1,
            defer_after: Duration::from_secs(30),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        Scripted {
            answer: ANSWER.to_string(),
            prompts: Arc::default(),
            before: Box::new(|| ()),
        },
        Arc::new(Quiet),
        Arc::new(EventLog::open(&path).unwrap()),
    );
    tokio::spawn(methods::run(bot.clone(), path.clone()));
    let links = || -> Vec<String> {
        let sent = discord.0.lock().unwrap();
        sent.iter()
            .filter(|t| t.contains("書き方の候補"))
            .cloned()
            .collect()
    };
    // The start's link; the cap only catches a hang.
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while links().is_empty() {
        assert!(std::time::Instant::now() < end, "no link at start");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let first = links().remove(0);
    assert_eq!(open(&first).await, 200);
    // Opened and closed: that link is spent, and the page word gives another.
    assert_eq!(open(&first).await, 403);
    let word = || {
        bot.handle(kureha::bot::Incoming::Message {
            channel: 1001,
            guild: None,
            author: 1,
            text: "画面".into(),
        })
    };
    word().await.unwrap();
    assert_eq!(links().len(), 2);
    assert_eq!(open(&links()[1]).await, 200);
    // Nothing waits any more: no link.
    assert_eq!(decide(&path, &[id], "decline").0, 200);
    word().await.unwrap();
    assert_eq!(links().len(), 2);
}

// ---- the ladder ----

#[test]
fn a_new_version_drops_a_delegated_kind_one_step() {
    let path = db("ladder");
    let drafts = three_edits(&path, "a");
    let c = conn(&path);
    for kind in [KIND, OTHER] {
        c.execute(
            "INSERT INTO kind_stage (account, kind, stage, since) VALUES (1, ?1, 'delegated', ?2)
             ON CONFLICT (account, kind) DO UPDATE SET stage = 'delegated'",
            params![kind, at(20, 9).to_string()],
        )
        .unwrap();
    }
    ladder::methods_changed(&c, at(20, 9)).unwrap();
    let stage = |kind: &str| -> String {
        c.query_row(
            "SELECT stage FROM kind_stage WHERE kind = ?1",
            [kind],
            |r| r.get(0),
        )
        .optional()
        .unwrap()
        .unwrap_or_default()
    };
    let one = candidate(&path, KIND, 1, "ONE", &drafts);
    let two = candidate(&path, KIND, 2, "TWO", &drafts);

    // Declining changes no step; approving drops the kind that uses the method, and no other.
    assert_eq!(decide(&path, &[one], "decline").0, 200);
    assert_eq!(stage(KIND), "delegated");
    let (status, page) = decide(&path, &[two], "approve");
    assert_eq!(status, 200);
    assert!(page.contains("段階を1つ下げました"), "{page}");
    assert_eq!(stage(KIND), "delayed");
    assert_eq!(stage(OTHER), "delegated");
}

// ---- forget ----

#[tokio::test]
async fn forgetting_a_mail_empties_what_was_learned_from_it() {
    let path = db("forget");
    three_edits(&path, "a");
    assert_eq!(pass(&path, at(20, 10), ANSWER).await.pass, Pass::Proposed);
    assert_eq!(decide(&path, &[1], "approve").0, 200);
    // The second version is made from the first: the steps in use are handed with the new edits.
    three_edits(&path, "b");
    let ran = pass(&path, at(21, 10), ANSWER).await;
    assert_eq!(ran.pass, Pass::Proposed);
    assert!(ran.prompts[0].contains("Leave out the greeting"));
    assert!(!ran.prompts[0].contains("a1"), "{}", ran.prompts[0]);

    let mut c = conn(&path);
    c.execute("UPDATE kind_stage SET stage = 'delegated'", [])
        .unwrap();
    let told = forget::forget(&mut c, 1, "mail", "<a1@example.com>", at(22, 9)).unwrap();
    // The method in use went away with it: the ladder takes that in at once.
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), ladder::Stage::Delayed);
    // Both calls were handed something of it: the draft and the approval, then the method.
    assert_eq!(
        told.handovers.iter().map(|h| h.rows).collect::<Vec<_>>(),
        [2, 1]
    );
    let left: Vec<(i64, String, Option<String>, String)> = c
        .prepare("SELECT id, body, summary, state FROM method ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        left,
        [
            (1, String::new(), None, "retired".to_string()),
            (2, String::new(), None, "retired".to_string()),
        ]
    );
    assert_eq!(selected(&path, KIND), None);
    // What is left of the edits can be learned from again.
    assert_eq!(pass(&path, at(22, 10), ANSWER).await.pass, Pass::Proposed);
}

/// A bot at `now` whose model answers every draft with `body`, after running `before`; and the
/// prompts it is asked.
#[allow(clippy::type_complexity)]
fn drafting(
    path: &Path,
    now: Timestamp,
    body: &str,
    before: impl Fn() + Send + Sync + 'static,
) -> (Bot<StandIn, Scripted>, Arc<Mutex<Vec<String>>>) {
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let bot = Bot::with_events(
        Config {
            person: 1,
            defer_after: Duration::from_secs(30),
            stop_limit: Duration::from_secs(5),
        },
        Arc::new(StandIn(Mutex::new(Vec::new()))),
        Scripted {
            answer: serde_json::json!({ "body": body }).to_string(),
            prompts: prompts.clone(),
            before: Box::new(before),
        },
        Arc::new(Quiet),
        Arc::new(EventLog::open(path).unwrap()),
    );
    bot.set_clock(Arc::new(Fixed(now)));
    bot.set_time_zone(TimeZone::UTC);
    (bot, prompts)
}

/// The drafts of matter `m`: id, body, method.
fn drafts_of(path: &Path, m: i64) -> Vec<(i64, String, Option<i64>)> {
    conn(path)
        .prepare("SELECT id, body, method_id FROM draft WHERE matter_id = ?1 ORDER BY id")
        .unwrap()
        .query_map([m], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[tokio::test]
async fn forgetting_a_mail_deletes_the_unapproved_drafts_of_its_method_and_they_are_written_again()
{
    let path = db("forget-others");
    let drafts = three_edits(&path, "a");
    let id = candidate(&path, KIND, 1, "METHOD-STEPS", &drafts);
    assert_eq!(decide(&path, &[id], "approve").0, 200);

    // Three other mails, each drafted with the method: one is approved, one was approved and
    // its approval revoked since, one waits.
    let [approved, revoked, waits] = ["b", "c", "d"].map(|n| matter(&path, n));
    let (bot, _) = drafting(&path, at(21, 9), "WITH-METHOD", || ());
    assert_eq!(bot.draft_matters().await.unwrap().drafts, 3);
    let of = |m: i64| drafts_of(&path, m);
    for m in [approved, revoked, waits] {
        assert_eq!(of(m)[0].2, Some(id));
    }
    let (kept, was, gone) = (of(approved)[0].0, of(revoked)[0].0, of(waits)[0].0);
    approve(&path, kept, None);
    approve(&path, was, None);
    let mut c = conn(&path);
    c.execute(
        "UPDATE approval SET revoked_at = ?2 WHERE draft_id = ?1",
        params![was, at(21, 9).to_string()],
    )
    .unwrap();

    let told = forget::forget(&mut c, 1, "mail", "<a1@example.com>", at(22, 9)).unwrap();
    assert_eq!(
        told.with_method,
        Some(forget::WithMethod {
            kept: 2,
            deleted: 1
        })
    );
    let words = forget::words(&told);
    assert!(words.contains("承認済みの 2 件は残し"), "{words}");
    assert!(words.contains("承認していない 1 件は削除"), "{words}");
    // What the person approved is there as it was; the other draft went with all it had.
    for (m, d) in [(approved, kept), (revoked, was)] {
        assert_eq!(of(m), [(d, "WITH-METHOD".to_string(), Some(id))]);
        assert_eq!(
            count(
                &path,
                &format!("SELECT count(*) FROM approval WHERE draft_id = {d}")
            ),
            1
        );
    }
    assert_eq!(of(waits), []);
    assert_eq!(
        count(
            &path,
            &format!("SELECT count(*) FROM approval_shown WHERE draft_id = {gone}")
        ),
        0
    );

    // The next pass writes that one again, without the method, under an id of its own, and
    // nothing else.
    let (bot, prompts) = drafting(&path, at(22, 10), "AGAIN", || ());
    assert_eq!(bot.draft_matters().await.unwrap().drafts, 1);
    assert_eq!(prompts.lock().unwrap().len(), 1);
    assert!(!prompts.lock().unwrap()[0].contains("METHOD-STEPS"));
    let again = of(waits);
    assert_eq!(again.len(), 1);
    assert!(again[0].0 > gone);
    assert_eq!((again[0].1.as_str(), again[0].2), ("AGAIN", None));

    // A mail no method was learned from: no word of methods in the answer.
    let told = forget::forget(&mut c, 1, "mail", "<d@example.com>", at(22, 11)).unwrap();
    assert_eq!(told.with_method, None);
    assert!(!forget::words(&told).contains("書き方"));
}

#[tokio::test]
async fn a_draft_whose_method_is_forgotten_meanwhile_is_not_kept_and_is_written_again() {
    let path = db("draft-meanwhile");
    let drafts = three_edits(&path, "a");
    let id = candidate(&path, KIND, 1, "METHOD-STEPS", &drafts);
    assert_eq!(decide(&path, &[id], "approve").0, 200);
    let m = matter(&path, "b");
    let p = path.clone();
    let (bot, prompts) = drafting(&path, at(21, 9), "WITH-METHOD", move || {
        forget::forget(&mut conn(&p), 1, "mail", "<a1@example.com>", at(21, 9)).unwrap();
    });
    let pass = bot.draft_matters().await.unwrap();
    assert_eq!((pass.asked, pass.drafts, pass.told), (1, 0, 0));
    assert!(prompts.lock().unwrap()[0].contains("METHOD-STEPS"));
    assert_eq!(drafts_of(&path, m), []);

    // Not taken for a refusal of the mail: the next pass writes it, without the method.
    let (bot, prompts) = drafting(&path, at(21, 10), "AGAIN", || ());
    assert_eq!(bot.draft_matters().await.unwrap().drafts, 1);
    assert!(!prompts.lock().unwrap()[0].contains("METHOD-STEPS"));
    let again = drafts_of(&path, m);
    assert_eq!((again[0].1.as_str(), again[0].2), ("AGAIN", None));
}

#[tokio::test]
async fn an_answer_learned_from_a_mail_forgotten_meanwhile_is_not_kept() {
    let path = db("forgotten-meanwhile");
    three_edits(&path, "a");
    let p = path.clone();
    let ran = pass_with(&path, at(20, 10), ANSWER, move || {
        forget::forget(&mut conn(&p), 1, "mail", "<a1@example.com>", at(20, 10)).unwrap();
    })
    .await;
    assert_eq!(ran.prompts.len(), 1);
    assert_eq!(ran.pass, Pass::Refused);
    assert_eq!(count(&path, "SELECT count(*) FROM method"), 0);
}
