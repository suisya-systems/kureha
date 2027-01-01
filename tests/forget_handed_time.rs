//! kureha#451: once a text was handed to a model provider, forget never says that it was not, also
//! when the handover was dated earlier than the row it names. A handover of a deleted row is never
//! said of a later row with the same id; one written before the record marked that is said to be not
//! certain where the times cannot tell.
//!
//! The forget is the built program or the local page. No network; everything is made up.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::about_you::{self, Tokens};
use kureha::bot::about_you_ask::Pass;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError, Outgoing,
};
use kureha::store::{self, EventLog, Who};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Said of entries that the record cannot settle.
const UNSURE: &str = "確かめられません";
/// The head of the certain entries of `forget --before`, and of the page's delete.
const HANDED: &str = "すでに渡してあります";
const PAGE_HANDED: &str = "すでに次のモデル提供元に渡してあります";
const NOT_HANDED: &str = "記録のうえでは、この内容は、モデル提供元には渡していません。";

struct StandIn;

impl Discord for StandIn {
    async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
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

/// Proposes nothing.
struct NoRows;

impl Model for NoRows {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok("[]".to_string())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Stopped(Timestamp);
impl Clock for Stopped {
    fn now(&self) -> Timestamp {
        self.0
    }
}

fn at(time: &str) -> Timestamp {
    time.parse().unwrap()
}

fn fresh_db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("handed-time-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

// `kureha forget` only reads and writes the DB and exits at once, so waiting for it is bounded.
#[allow(clippy::disallowed_methods)]
fn forget_says(path: &Path, args: &[&str]) -> (bool, String) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_kureha"))
        .env("KUREHA_DB", path)
        .env("KUREHA_TIME_ZONE", "UTC")
        .arg("forget")
        .args(args)
        .output()
        .unwrap();
    (out.status.success(), String::from_utf8(out.stdout).unwrap())
}

fn forget(path: &Path, args: &[&str]) -> String {
    let (ok, text) = forget_says(path, args);
    assert!(ok, "{text}");
    text
}

fn forget_all(path: &Path) -> String {
    forget(path, &["--before", "2999-01-01T00:00:00Z"])
}

/// Forgets decision `id`, with the code that the number alone shows (kureha#482), and returns what the
/// person is told.
fn forget_decision(path: &Path, id: i64) -> String {
    let id = id.to_string();
    let (ok, asked) = forget_says(path, &["--decision", &id]);
    assert!(!ok, "the number alone is not enough: {asked}");
    let (_, code) = asked.split_once(" --this ").expect(&asked);
    let code = code.split_whitespace().next().unwrap();
    forget(path, &["--decision", &id, "--this", code])
}

fn said(c: &Connection, time: &str, who: Who) -> i64 {
    store::utterance_add(c, at(time), who, "made up", false).unwrap()
}

/// A handover as every writer of one writes it: these columns and no other.
fn hand(c: &Connection, time: &str, provider: &str, table: &str, id: i64) {
    c.execute(
        "INSERT INTO handover (account, at, provider, model, source_table, source_id)
         VALUES (1, ?1, ?2, NULL, ?3, ?4)",
        params![time, provider, table, id],
    )
    .unwrap();
}

/// A confirmed "about you" row with this id.
fn about_row(c: &Connection, id: i64, proposed: &str, confirmed: &str) {
    c.execute(
        "INSERT INTO about_you (id, account, body, state, proposed_by, proposed_at, confirmed_at)
         VALUES (?1, 1, 'made up ' || ?1, 'confirmed', 'ai', ?2, ?3)",
        params![id, proposed, confirmed],
    )
    .unwrap();
}

/// The person deletes "about you" row `id` on the local page; returns the page they get back.
fn delete_on_page(path: &Path, id: i64) -> String {
    let tokens = Tokens::new();
    let now = at("2026-12-20T00:00:00Z");
    let answer =
        |request: &str| about_you::respond(path, &tokens, true, request, now, &TimeZone::UTC);
    let token = tokens.issue();
    let page = answer(&format!(
        "GET /?t={token} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\n\r\n"
    ));
    assert_eq!(page.status, 200);
    let marker = format!("name=\"id\" value=\"{id}\"");
    let form = page
        .body
        .split("action=\"/delete\"")
        .skip(1)
        .map(|after| after.split("</form>").next().unwrap())
        .find(|form| form.contains(&marker))
        .expect("a delete form for the row");
    let nonce = form.split("name=\"n\" value=\"").nth(1).unwrap();
    let nonce = nonce.split('"').next().unwrap();
    let body = format!("id={id}&n={nonce}");
    let done = answer(&format!(
        "POST /delete HTTP/1.1\r\nHost: 127.0.0.1:4000\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    ));
    assert_eq!(done.status, 200, "{}", done.body);
    done.body
}

/// A draft of a decision that names the answer `answer`, said at `time`.
fn decision_naming(c: &Connection, answer: i64, time: &str) -> i64 {
    c.execute(
        "INSERT INTO decision (account, title, what, why, words, decided_on, drafted_by, state,
                               made_at, name, channel, form, drawn, adrift, owed)
         VALUES (1, 'made up', 'x', 'x', '[]', '2026-12-01', 'x', 'draft', ?1, 'n', 1, '',
                 'draft', 0, '')",
        [time],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    c.execute(
        "INSERT INTO decision_handed (account, ref, at, decisions) VALUES (1, ?1, ?2, ?3)",
        params![answer, time, format!("[{id}]")],
    )
    .unwrap();
    id
}

/// The case seen: the message is recorded after the pass took its time, and the pass hands it over.
#[test]
fn a_message_recorded_after_the_pass_took_its_time_is_said_to_be_handed() {
    let path = fresh_db("pass");
    said(
        &Connection::open(&path).unwrap(),
        "2026-12-01T03:00:00.5Z",
        Who::Person,
    );
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let events = Arc::new(EventLog::open(&path).unwrap());
        let config = Config {
            person: 1,
            defer_after: Duration::from_secs(30),
            stop_limit: Duration::from_secs(5),
        };
        let bot = Bot::with_events(config, Arc::new(StandIn), NoRows, Arc::new(Quiet), events);
        bot.set_clock(Arc::new(Stopped(at("2026-12-01T03:00:00Z"))));
        bot.set_time_zone(TimeZone::UTC);
        let tokens = Tokens::new();
        let pass = bot.about_you_pass(&tokens, "127.0.0.1:4000").await.unwrap();
        assert_eq!(pass, Pass::Stored(0));
    });
    runtime.shutdown_background();

    let text = forget_all(&path);

    assert!(text.contains("model-command"), "{text}");
    assert!(text.contains(HANDED), "{text}");
    assert!(!text.contains(NOT_HANDED), "{text}");
    assert!(!text.contains(UNSURE), "{text}");
}

#[test]
fn the_page_names_a_handover_dated_earlier_than_its_row() {
    let path = fresh_db("page");
    let c = Connection::open(&path).unwrap();
    about_row(&c, 1, "2026-12-03T00:00:00Z", "2026-12-03T00:00:00Z");
    hand(&c, "2026-12-02T00:00:00Z", "provider-early", "about_you", 1);

    let page = delete_on_page(&path, 1);

    assert!(page.contains("provider-early"), "{page}");
    assert!(page.contains(PAGE_HANDED), "{page}");
    assert!(!page.contains(UNSURE), "{page}");
}

/// The clock stepped back: the new row is dated before the handover of the one that had its id.
#[test]
fn a_forgotten_messages_handover_is_not_said_of_the_next_one_with_its_id() {
    let path = fresh_db("reused");
    let c = Connection::open(&path).unwrap();
    assert_eq!(said(&c, "2026-12-01T00:00:00Z", Who::Person), 1);
    hand(&c, "2026-12-05T00:00:00Z", "provider-old", "utterance", 1);
    let text = forget(&path, &["--before", "2026-12-02T00:00:00Z"]);
    assert!(text.contains("provider-old"), "{text}");
    assert_eq!(said(&c, "2026-12-03T00:00:00Z", Who::Person), 1);

    let text = forget_all(&path);

    assert!(text.contains("forgot 1 utterance(s)"), "{text}");
    assert!(text.contains(NOT_HANDED), "{text}");
    assert!(!text.contains("provider-old"), "{text}");
}

#[test]
fn a_row_deleted_on_the_page_takes_its_handovers_with_it() {
    let path = fresh_db("page-mark");
    let c = Connection::open(&path).unwrap();
    about_row(&c, 1, "2026-12-01T00:00:00Z", "2026-12-01T00:00:00Z");
    hand(&c, "2026-12-05T00:00:00Z", "provider-old", "about_you", 1);
    assert!(delete_on_page(&path, 1).contains("provider-old"));
    about_row(&c, 1, "2026-12-03T00:00:00Z", "2026-12-03T00:00:00Z");

    let page = delete_on_page(&path, 1);

    assert!(!page.contains("provider-old"), "{page}");
    assert!(!page.contains(UNSURE), "{page}");
}

/// The answer that goes with a forgotten decision.
#[test]
fn an_answer_deleted_with_its_decision_takes_its_handovers_with_it() {
    let path = fresh_db("answer-mark");
    let c = Connection::open(&path).unwrap();
    assert_eq!(said(&c, "2026-12-01T00:00:00Z", Who::Kureha), 1);
    let decision = decision_naming(&c, 1, "2026-12-01T00:00:00Z");
    hand(&c, "2026-12-05T00:00:00Z", "provider-old", "utterance", 1);
    let text = forget_decision(&path, decision);
    assert!(text.contains("provider-old"), "{text}");
    assert_eq!(said(&c, "2026-12-03T00:00:00Z", Who::Person), 1);

    let text = forget_all(&path);

    assert!(text.contains(NOT_HANDED), "{text}");
    assert!(!text.contains("provider-old"), "{text}");
}

/// A database that has no mark of deleted rows yet, as `kureha` opens it: the column is taken away
/// where it is there, and the version is set back so that every later migration runs again.
fn put_back(path: &Path) {
    let c = Connection::open(path).unwrap();
    let marked: bool = c
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('handover') WHERE name = 'row_state')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    if marked {
        c.execute_batch("ALTER TABLE handover DROP COLUMN row_state;")
            .unwrap();
    }
    c.pragma_update(None, "user_version", 33).unwrap();
}

fn handover_count(path: &Path) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row("SELECT count(*) FROM handover", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn an_older_handover_that_the_times_cannot_settle_is_said_to_be_not_certain() {
    let path = fresh_db("older");
    put_back(&path);
    let c = Connection::open(&path).unwrap();
    // A message, and a handover of its id dated before it; and one of an id that no message has.
    assert_eq!(said(&c, "2026-12-10T00:00:00Z", Who::Person), 1);
    hand(&c, "2026-12-01T00:00:00Z", "provider-old", "utterance", 1);
    hand(&c, "2026-12-01T00:00:00Z", "provider-gone", "utterance", 99);
    drop(c);
    drop(store::open(&path).unwrap());
    assert_eq!(handover_count(&path), 2, "the rows are kept");
    // The id that had no row is taken later, dated before that handover.
    let c = Connection::open(&path).unwrap();
    c.execute(
        "INSERT INTO utterance (id, at, who, body, stopped)
         VALUES (99, '2026-11-01T00:00:00Z', 'person', 'made up', 0)",
        [],
    )
    .unwrap();

    let text = forget_all(&path);

    assert!(text.contains("forgot 2 utterance(s)"), "{text}");
    assert!(text.contains(UNSURE), "{text}");
    assert!(text.contains("provider-old"), "{text}");
    assert!(!text.contains("provider-gone"), "{text}");
    assert!(!text.contains(HANDED), "{text}");
    assert!(!text.contains(NOT_HANDED), "{text}");
}

#[test]
fn the_page_says_not_certain_of_an_older_handover() {
    let path = fresh_db("older-page");
    put_back(&path);
    let c = Connection::open(&path).unwrap();
    about_row(&c, 1, "2026-12-10T00:00:00Z", "2026-12-10T00:00:00Z");
    hand(&c, "2026-12-01T00:00:00Z", "provider-old", "about_you", 1);
    // A proposal that took a deleted row's id while the pass that proposed it was under way: dated
    // as the pass, whose handover of that id is of the deleted row, and confirmed later.
    about_row(&c, 2, "2026-12-01T00:00:00Z", "2026-12-03T00:00:00Z");
    hand(
        &c,
        "2026-12-01T00:00:00Z",
        "provider-reused",
        "about_you",
        2,
    );
    drop(c);
    drop(store::open(&path).unwrap());

    for (id, provider) in [(1, "provider-old"), (2, "provider-reused")] {
        let page = delete_on_page(&path, id);
        assert!(page.contains(UNSURE), "{page}");
        assert!(page.contains(provider), "{page}");
        assert!(!page.contains(PAGE_HANDED), "{page}");
    }
}

#[test]
fn a_decision_forget_counts_a_call_once_and_says_which_is_not_certain() {
    let path = fresh_db("older-decision");
    put_back(&path);
    let c = Connection::open(&path).unwrap();
    assert_eq!(said(&c, "2026-12-10T00:00:00Z", Who::Kureha), 1);
    let decision = decision_naming(&c, 1, "2026-12-10T00:00:00Z");
    // One call: the decision's row settles it, though the answer's row does not.
    let call = "2026-12-01T00:00:00Z";
    hand(&c, call, "provider-mixed", "decision", decision);
    hand(&c, call, "provider-mixed", "utterance", 1);
    hand(
        &c,
        "2026-12-02T00:00:00Z",
        "provider-unsure",
        "utterance",
        1,
    );
    drop(c);
    drop(store::open(&path).unwrap());

    let text = forget_decision(&path, decision);

    let (certain, unsure) = text.split_once(UNSURE).expect(&text);
    assert!(certain.contains("provider-mixed"), "{text}");
    assert!(unsure.contains("provider-unsure"), "{text}");
    assert!(!certain.contains("provider-unsure"), "{text}");
    assert_eq!(text.matches("provider-mixed").count(), 1, "{text}");
    assert!(unsure.contains("1回"), "{text}");
}
