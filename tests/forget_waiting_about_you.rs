//! "About you" rows that wait for confirmation do not outlive the messages they were made from
//! (no. 383): `kureha forget --before` empties each one whose call was handed a message that is
//! gone, and leaves what the person confirmed.
//!
//! The rows are made by the bot's own pass with a stand-in model, and the forget is the built
//! command. All words here are made up; nothing reaches a network.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::about_you::{self, Tokens};
use kureha::bot::about_you_ask::Pass;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError, Outgoing,
};
use kureha::store::{self, EventLog, Who};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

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

struct Says(&'static str);

impl Model for Says {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok(self.0.to_string())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct At(Timestamp);
impl Clock for At {
    fn now(&self) -> Timestamp {
        self.0
    }
}

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn fresh_db(name: &str) -> PathBuf {
    let dir =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("forget-waiting-about-you-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

/// One pass of a fresh bot at `now`, whose model answers `answer`.
fn pass(path: &Path, now: &str, answer: &'static str) -> Pass {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let done = rt.block_on(async {
        let bot = Bot::with_events(
            Config {
                person: 1,
                defer_after: Duration::from_secs(30),
                stop_limit: Duration::from_secs(5),
            },
            Arc::new(StandIn),
            Says(answer),
            Arc::new(Quiet),
            Arc::new(EventLog::open(path).unwrap()),
        );
        bot.set_clock(Arc::new(At(at(now))));
        bot.set_time_zone(TimeZone::UTC);
        bot.about_you_pass(&Tokens::new(), "127.0.0.1:4000")
            .await
            .unwrap()
    });
    rt.shutdown_background();
    done
}

/// The words of every row that waits for the person's confirmation.
fn waiting(path: &Path) -> Vec<String> {
    Connection::open(path)
        .unwrap()
        .prepare("SELECT body FROM about_you WHERE state = 'proposed' ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn say(path: &Path, when: &str, words: &str) -> i64 {
    let conn = Connection::open(path).unwrap();
    store::utterance_add(&conn, at(when), Who::Person, words, false).unwrap()
}

fn run(path: &Path, sql: &str) {
    Connection::open(path).unwrap().execute(sql, []).unwrap();
}

/// How many rows of any state hold `words`.
fn holding(path: &Path, words: &str) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM about_you WHERE body = ?1",
            [words],
            |r| r.get(0),
        )
        .unwrap()
}

/// What `kureha forget --before <before>` prints.
// It works on the record alone and ends by itself.
#[allow(clippy::disallowed_methods)]
fn forget(path: &Path, before: &str) -> String {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_kureha"))
        .env("KUREHA_DB", path)
        .args(["forget", "--before", before])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// What a forget of a kureha before this change did: the messages go, the waiting rows stay.
fn old_forget(path: &Path, before: &str) {
    run(
        path,
        &format!("DELETE FROM utterance WHERE at < '{before}'"),
    );
    let conn = Connection::open(path).unwrap();
    let detail = format!("count=1 before={before}");
    let now = at("2026-05-02T04:00:00Z");
    store::append(&conn, now, "forget", "utterance", &detail).unwrap();
}

const MONDAYS: &str = r#"[{"body":"Takes Mondays off"}]"#;
const SHORT: &str = r#"[{"body":"Likes short answers"}]"#;
const HEAD: &str = "「あなたについて」の確認待ちの項目";

#[test]
fn a_waiting_row_goes_with_one_of_the_messages_it_was_made_from() {
    let path = fresh_db("goes");
    say(&path, "2026-05-01T01:00:00Z", "I take Mondays off");
    say(&path, "2026-05-01T05:00:00Z", "and I like tea");
    assert_eq!(
        pass(&path, "2026-05-02T03:00:00Z", MONDAYS),
        Pass::Stored(1)
    );
    assert_eq!(waiting(&path), ["Takes Mondays off"]);

    let text = forget(&path, "2026-05-01T03:00:00Z");
    assert!(text.contains("forgot 1 utterance(s)"), "{text}");
    assert_eq!(waiting(&path), Vec::<String>::new());
    assert_eq!(holding(&path, "Takes Mondays off"), 0);
    assert!(!text.contains("Mondays"), "{text}");
    let line = "「あなたについて」の確認待ちの項目 1件の文も消しました。もとになったメッセージが記録に残っていないか、残っていると確かめられないためです。確認済みの項目は消していません。消した文は、これまでに取ったバックアップと、いま開いている「あなたについて」のページには、残っていることがあります。";
    assert!(text.lines().any(|l| l == line), "{text}");
    // Below what is said of the provider, which is said of the messages and not of these rows.
    let provider = text.rfind("モデル提供元").expect("a line on the provider");
    assert!(provider < text.find(line).unwrap(), "{text}");
    // The event names the row and holds no words.
    let event: (String, String) = Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT \"ref\", detail FROM event WHERE kind = 'about_you_emptied'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(event, ("about_you@1".to_string(), String::new()));

    // Said once: nothing waits any more.
    let again = forget(&path, "2026-05-01T03:00:00Z");
    assert!(!again.contains(HEAD), "{again}");
}

#[test]
fn a_waiting_row_whose_messages_are_all_there_stays() {
    let path = fresh_db("stays");
    say(&path, "2026-05-01T01:00:00Z", "I take Mondays off");
    assert_eq!(
        pass(&path, "2026-05-02T03:00:00Z", MONDAYS),
        Pass::Stored(1)
    );
    // Said a moment after the second pass took its time, and still handed to it.
    say(&path, "2026-05-03T03:00:00.5Z", "keep it short");
    assert_eq!(pass(&path, "2026-05-03T03:00:00Z", SHORT), Pass::Stored(1));

    let text = forget(&path, "2026-05-01T00:00:00Z");
    assert_eq!(waiting(&path), ["Takes Mondays off", "Likes short answers"]);
    assert!(!text.contains(HEAD), "{text}");

    // Only the first call was handed what this one deletes.
    let text = forget(&path, "2026-05-02T00:00:00Z");
    assert_eq!(waiting(&path), ["Likes short answers"]);
    assert!(text.contains(&format!("{HEAD} 1件")), "{text}");
}

#[test]
fn what_the_person_confirmed_or_replaced_stays_beside_a_waiting_row_that_goes() {
    let path = fresh_db("confirmed");
    say(&path, "2026-05-01T01:00:00Z", "I take Mondays off");
    let three =
        r#"[{"body":"Takes Mondays off"},{"body":"Has Mondays free"},{"body":"Rests on Mondays"}]"#;
    assert_eq!(pass(&path, "2026-05-02T03:00:00Z", three), Pass::Stored(3));
    for (state, id) in [("confirmed", 1), ("replaced", 2)] {
        run(
            &path,
            &format!(
                "UPDATE about_you SET state = '{state}', confirmed_at = '2026-05-02T04:00:00Z' WHERE id = {id}"
            ),
        );
    }
    let text = forget(&path, "2026-05-02T00:00:00Z");
    assert!(text.contains(&format!("{HEAD} 1件")), "{text}");
    assert_eq!(holding(&path, "Rests on Mondays"), 0);
    let kept: Vec<(String, String)> = Connection::open(&path)
        .unwrap()
        .prepare("SELECT state, body FROM about_you WHERE body <> '' ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let kept: Vec<(&str, &str)> = kept.iter().map(|(s, b)| (&**s, &**b)).collect();
    assert_eq!(
        kept,
        [
            ("confirmed", "Takes Mondays off"),
            ("replaced", "Has Mondays free")
        ]
    );
}

#[test]
fn a_row_left_by_an_earlier_forget_goes_with_the_next_one() {
    // The freed id is given to a later message, or to one said at the very same time: neither
    // stands for the one that is gone.
    for (name, when) in [
        ("left-later", "2026-05-02T05:00:00Z"),
        ("left-same-time", "2026-05-01T01:00:00Z"),
    ] {
        let path = fresh_db(name);
        let id = say(&path, "2026-05-01T01:00:00Z", "I take Mondays off");
        assert_eq!(
            pass(&path, "2026-05-02T03:00:00Z", MONDAYS),
            Pass::Stored(1)
        );
        old_forget(&path, "2026-05-02T00:00:00Z");
        assert_eq!(say(&path, when, "keep it short"), id);
        assert_eq!(waiting(&path), ["Takes Mondays off"]);

        let text = forget(&path, "2026-01-01T00:00:00Z");
        assert!(text.contains("forgot 0 utterance(s)"), "{name}: {text}");
        assert!(text.contains(&format!("{HEAD} 1件")), "{name}: {text}");
        assert_eq!(waiting(&path), Vec::<String>::new(), "{name}");
    }
}

/// The clock went back between two messages of one call, so the last one said has the lower id and
/// outlives the earlier version's forget; the freed id goes to a message said between the two.
#[test]
fn a_freed_id_above_the_last_message_of_the_call_stands_for_nothing() {
    let path = fresh_db("clock-back");
    say(&path, "2026-05-01T12:00:00Z", "and I like tea");
    let id = say(&path, "2026-05-01T10:00:00Z", "I take Mondays off");
    assert_eq!(
        pass(&path, "2026-05-02T03:00:00Z", MONDAYS),
        Pass::Stored(1)
    );
    old_forget(&path, "2026-05-01T11:00:00Z");
    assert_eq!(say(&path, "2026-05-01T11:30:00Z", "keep it short"), id);

    let text = forget(&path, "2026-01-01T00:00:00Z");
    assert!(text.contains(&format!("{HEAD} 1件")), "{text}");
    assert_eq!(waiting(&path), Vec::<String>::new());
}

#[test]
fn a_waiting_row_with_no_call_in_the_record_goes() {
    let path = fresh_db("no-call");
    run(
        &path,
        "INSERT INTO about_you (account, body, state, proposed_by, proposed_at)
         VALUES (1, 'Reads at night', 'proposed', 'ai', '2026-05-02T06:00:00Z')",
    );
    let text = forget(&path, "2026-01-01T00:00:00Z");
    assert!(text.contains(&format!("{HEAD} 1件")), "{text}");
    assert_eq!(waiting(&path), Vec::<String>::new());
}

#[test]
fn a_form_drawn_for_an_emptied_row_confirms_no_later_one() {
    let path = fresh_db("form");
    say(&path, "2026-05-01T01:00:00Z", "I take Mondays off");
    assert_eq!(
        pass(&path, "2026-05-02T03:00:00Z", MONDAYS),
        Pass::Stored(1)
    );
    let tokens = Tokens::new();
    let ask = |request: &str| {
        let now = at("2026-05-02T04:00:00Z");
        about_you::respond(&path, &tokens, true, request, now, &TimeZone::UTC)
    };
    let get = |token: String| format!("GET /?t={token} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\n\r\n");
    let page = ask(&get(tokens.issue())).body;
    let nonce = page.split("name=\"n\" value=\"").nth(1).unwrap();
    let nonce = nonce.split('"').next().unwrap();

    forget(&path, "2026-05-02T00:00:00Z");
    say(&path, "2026-05-02T05:00:00Z", "keep it short");
    assert_eq!(pass(&path, "2026-05-03T03:00:00Z", SHORT), Pass::Stored(1));

    let form = format!("id=1&n={nonce}");
    let done = ask(&format!(
        "POST /confirm HTTP/1.1\r\nHost: 127.0.0.1:4000\r\nContent-Length: {}\r\n\r\n{form}",
        form.len()
    ));
    assert_eq!(done.status, 409, "{}", done.body);
    assert_eq!(waiting(&path), ["Likes short answers"]);
    // The page shows the later row alone, and nothing of the emptied one.
    let page = ask(&get(tokens.issue())).body;
    assert_eq!(page.matches("action=\"/confirm\"").count(), 1, "{page}");
}
