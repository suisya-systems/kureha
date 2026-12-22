//! kureha#234: `kureha week` also says what became of the drafts, which mail threads were missed
//! and on which days the person did not use kureha, in their language. Counts only: nothing of a
//! mail. All mail here is made up.

use jiff::Timestamp;
use kureha::bot::{Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Incoming, Outgoing, approval};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 7;
const ANN: &str = "ann@example.com";
const ME: &str = "me@example.com";
/// The end of the week looked at: midnight, so that its last day (2027-01-07) is over.
const UNTIL: &str = "2027-01-08T00:00:00Z";

fn t(s: &str) -> Timestamp {
    s.parse().unwrap()
}

// ---- the record ----

struct Record(PathBuf);

impl Record {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("week-mail-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        store::open(&dir.join("kureha.db")).unwrap();
        Record(dir)
    }

    fn path(&self) -> PathBuf {
        self.0.join("kureha.db")
    }

    fn conn(&self) -> Connection {
        Connection::open(self.path()).unwrap()
    }

    /// A mail of `thread` written by `from` at `at` and read by kureha at once; its row id.
    fn mail(&self, thread: &str, from: &str, at: &str) -> i64 {
        let c = self.conn();
        let detail =
            json!({"thread": thread, "from": from, "subject": "Quarterly lunch", "date": at});
        c.execute(
            "INSERT INTO source_observation
                 (account, source, source_ref, version, body, detail, observed_at)
             VALUES (1, 'mail', ?1, 'v1', 'Can we meet on Tuesday?', ?2, ?3)",
            params![
                format!("<{thread}-{at}@example.com>"),
                detail.to_string(),
                at
            ],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    /// A matter naming mail row `row`, opened at `at`.
    fn matter(&self, row: i64, at: &str) -> i64 {
        let c = self.conn();
        c.execute(
            "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                                 created_at)
             VALUES (1, 'needs_reply', 'Quarterly lunch', ?1, 'open', 'ai', ?2)",
            params![row, at],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    fn close(&self, matter: i64, state: &str, at: &str) {
        self.conn()
            .execute(
                "UPDATE matter SET state = ?2, closed_at = ?3 WHERE id = ?1",
                params![matter, state, at],
            )
            .unwrap();
    }

    /// A mail, its matter and a draft shown to the person at `at`; the matter's and draft's ids.
    fn draft(&self, thread: &str, at: &str) -> (i64, i64) {
        let matter = self.matter(self.mail(thread, ANN, at), at);
        let c = self.conn();
        c.execute(
            "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
             VALUES (1, ?1, 'Tuesday works.', '[\"ann@example.com\"]', 'v1', ?2)",
            params![matter, at],
        )
        .unwrap();
        let draft = c.last_insert_rowid();
        self.event(at, approval::OFFER_SENT, &draft.to_string());
        (matter, draft)
    }

    /// The row the approval act writes.
    fn approved(&self, draft: i64, edited: bool, at: &str) {
        self.conn()
            .execute(
                "INSERT INTO track_record (account, kind, draft_id, stage, edited, edit_amount, by, at)
                 VALUES (1, 'Mail/Reply/1/OriginalParty/no-attachment/no-link', ?1, 'show_only',
                         ?2, ?3, 'screen', ?4)",
                params![draft, edited, i64::from(edited) * 4, at],
            )
            .unwrap();
    }

    fn event(&self, at: &str, kind: &str, reference: &str) {
        store::append(&self.conn(), t(at), kind, reference, "").unwrap();
    }

    fn acts(&self) -> Vec<(String, String)> {
        store::events(&self.conn(), None)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "person_act")
            .map(|e| (e.reference, e.detail))
            .collect()
    }

    /// `kureha week`, with a model that fails when asked and settings of its own.
    // It only reads the DB and exits at once, so waiting for it with `output` is bounded.
    #[allow(clippy::disallowed_methods)]
    fn week(&self, args: &[&str], envs: &[(&str, &str)]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
            .arg("week")
            .args(args)
            .env("KUREHA_DB", self.path())
            .env("KUREHA_MODEL", "[\"false\"]")
            .env("XDG_CONFIG_HOME", &self.0)
            .env_remove("KUREHA_MAIL_SELF")
            .env("KUREHA_TIME_ZONE", "UTC")
            .envs(envs.iter().copied())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{err}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn json_until(&self, until: &str) -> Value {
        let text = self.week(&["--json", "--until", until], &[("KUREHA_MAIL_SELF", ME)]);
        serde_json::from_str(&text).unwrap()
    }

    fn json(&self) -> Value {
        self.json_until(UNTIL)
    }
}

// ---- missed ----

#[test]
fn a_mail_the_person_answered_that_was_not_named_counts_as_missed() {
    let r = Record::new("missed");
    // Never named, answered.
    r.mail("a", ANN, "2027-01-02T09:00:00Z");
    r.mail("a", ME, "2027-01-02T12:00:00Z");
    assert_eq!(r.json()["missed"], 1);

    // Named before the answer: not missed, also when the person had dismissed it.
    let row = r.mail("b", ANN, "2027-01-02T09:00:00Z");
    r.matter(row, "2027-01-02T09:05:00Z");
    r.mail("b", ME, "2027-01-02T12:00:00Z");
    let row = r.mail("c", ANN, "2027-01-02T09:00:00Z");
    let c = r.matter(row, "2027-01-02T09:05:00Z");
    r.close(c, "dropped", "2027-01-02T10:00:00Z");
    r.mail("c", ME, "2027-01-02T12:00:00Z");
    assert_eq!(r.json()["missed"], 1);

    // Named only after the answer: missed.
    let row = r.mail("d", ANN, "2027-01-03T09:00:00Z");
    r.mail("d", ME, "2027-01-03T09:02:00Z");
    r.matter(row, "2027-01-03T09:05:00Z");
    assert_eq!(r.json()["missed"], 2);

    // Named for an earlier exchange only; two missed answers in one thread are one thread.
    r.mail("b", ANN, "2027-01-04T09:00:00Z");
    r.mail("b", ME, "2027-01-04T12:00:00Z");
    r.mail("b", ANN, "2027-01-05T09:00:00Z");
    r.mail("b", ME, "2027-01-05T12:00:00Z");
    assert_eq!(r.json()["missed"], 3);

    // Not an answer: a thread the person began, and a second mail of theirs in a row.
    r.mail("e", ME, "2027-01-04T09:00:00Z");
    r.mail("c", ME, "2027-01-04T09:00:00Z");
    // Not answered yet, and answered after the week.
    r.mail("f", ANN, "2027-01-05T09:00:00Z");
    r.mail("g", ANN, "2027-01-07T09:00:00Z");
    r.mail("g", ME, "2027-01-08T09:00:00Z");
    assert_eq!(r.json()["missed"], 3);
}

#[test]
fn an_answer_from_before_kureha_read_mail_is_not_missed() {
    let r = Record::new("before");
    r.mail("a", ANN, "2027-01-02T09:00:00Z");
    r.mail("a", ME, "2027-01-02T12:00:00Z");
    r.conn()
        .execute(
            "UPDATE source_observation SET observed_at = '2027-01-03T00:00:00Z'",
            [],
        )
        .unwrap();
    assert_eq!(r.json()["missed"], 0);
}

#[test]
fn missed_is_not_known_without_the_persons_addresses_or_mail() {
    let r = Record::new("unknown");
    r.mail("a", ANN, "2027-01-02T09:00:00Z");
    // No mail of the person's own is in the record: their sent folder is not read.
    assert_eq!(r.json()["missed"], Value::Null);
    let text = r.week(&["--until", UNTIL], &[("KUREHA_MAIL_SELF", ME)]);
    assert!(text.contains("分かりません"), "{text}");

    r.mail("a", ME, "2027-01-02T12:00:00Z");
    assert_eq!(r.json()["missed"], 1);
    let text = r.week(&["--until", UNTIL], &[]);
    assert!(text.contains("KUREHA_MAIL_SELF"), "{text}");

    // A shell that does not set it: the service's settings file does.
    std::fs::create_dir_all(r.0.join("kureha")).unwrap();
    std::fs::write(
        r.0.join("kureha/env"),
        format!("KUREHA_MAIL_SELF={ME}\nKUREHA_DB=/nonexistent/other.db\n"),
    )
    .unwrap();
    let json: Value = serde_json::from_str(&r.week(&["--json", "--until", UNTIL], &[])).unwrap();
    assert_eq!(json["missed"], 1);
}

// ---- the drafts ----

#[test]
fn each_draft_shown_in_the_week_is_in_one_count() {
    let r = Record::new("drafts");
    // Before the week, approved in it: not among the week's drafts.
    let (_, old) = r.draft("old", "2026-12-30T09:00:00Z");
    r.event(
        "2027-01-02T08:00:00Z",
        approval::OFFER_SENT,
        &old.to_string(),
    );
    r.approved(old, false, "2027-01-02T09:00:00Z");

    let (_, as_is) = r.draft("as-is", "2027-01-02T09:00:00Z");
    r.approved(as_is, false, "2027-01-02T10:00:00Z");
    // Approved twice: the latest act says how.
    let (_, edited) = r.draft("edited", "2027-01-02T09:00:00Z");
    r.approved(edited, false, "2027-01-02T10:00:00Z");
    r.approved(edited, true, "2027-01-02T11:00:00Z");
    // Approved, then dismissed.
    let (m, dismissed) = r.draft("dismissed", "2027-01-02T09:00:00Z");
    r.approved(dismissed, false, "2027-01-02T10:00:00Z");
    r.close(m, "dropped", "2027-01-02T11:00:00Z");
    // Left: nothing done, offered again at a start; answered by the person themself.
    let (_, left) = r.draft("left", "2027-01-02T09:00:00Z");
    r.event(
        "2027-01-03T09:00:00Z",
        approval::OFFER_SENT,
        &left.to_string(),
    );
    let (m, _) = r.draft("answered", "2027-01-02T09:00:00Z");
    r.close(m, "done", "2027-01-02T11:00:00Z");
    // Acted on only after the week: left in it.
    let (_, later) = r.draft("later", "2027-01-07T09:00:00Z");
    r.approved(later, false, "2027-01-08T10:00:00Z");
    // Forgotten since: in no count.
    r.event("2027-01-02T09:00:00Z", approval::OFFER_SENT, "9999");

    assert_eq!(
        r.json()["drafts"],
        json!({"offered": 6, "approved_as_is": 1, "approved_edited": 1, "dismissed": 1, "left": 3})
    );
}

// ---- unused days ----

/// The unused days and the days counted.
fn days(j: &Value) -> [i64; 2] {
    ["unused_days", "days_counted"].map(|k| j[k].as_i64().expect(k))
}

#[test]
fn a_day_without_a_press_a_message_or_a_page_is_unused() {
    let r = Record::new("days");
    // Nothing was recorded yet: no day can be judged.
    assert_eq!(days(&r.json()), [0, 0]);

    // Recorded since the 2nd, on which nothing was done: the 2nd is not judged, the 3rd to the
    // 7th are.
    r.event("2027-01-02T15:00:00Z", "person_act_recorded", "bot");
    r.event("2027-01-03T09:00:00Z", "person_act", "button");
    r.event("2027-01-03T09:01:00Z", "person_act", "message");
    r.event("2027-01-05T23:30:00Z", "person_act", "page");
    assert_eq!(days(&r.json()), [3, 5]);

    // In the person's zone the last act was on the 6th (and the week's last day, the 8th, runs).
    let text = r.week(
        &["--json", "--until", UNTIL],
        &[("KUREHA_TIME_ZONE", "Asia/Tokyo")],
    );
    // Judged: the 3rd (used), 4th, 5th, 6th (used), 7th. The 3rd began the record in that zone.
    assert_eq!(days(&serde_json::from_str(&text).unwrap()), [3, 5]);

    // A day still running is not unused yet, and used once something was done in it.
    let noon = "2027-01-07T12:00:00Z";
    assert_eq!(days(&r.json_until(noon)), [2, 4]);
    r.event("2027-01-07T10:00:00Z", "person_act", "button");
    assert_eq!(days(&r.json_until(noon)), [2, 5]);
}

struct Silent;

impl Discord for Silent {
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

struct NoModel;

impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Err(ModelError::Failed("no model here".into()))
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

fn bot(path: &Path) -> Bot<Silent, NoModel> {
    Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        Arc::new(Silent),
        NoModel,
        Arc::new(Lines::default()),
        Arc::new(EventLog::open(path).unwrap()),
    )
}

fn message(author: u64, guild: Option<u64>, text: &str) -> Incoming {
    Incoming::Message {
        author,
        guild,
        channel: 1000 + author,
        text: text.to_string(),
    }
}

#[tokio::test]
async fn only_what_the_person_does_in_their_dm_is_recorded_and_none_of_its_words() {
    let r = Record::new("acts");
    let bot = bot(&r.path());
    let other = message(PERSON + 1, None, "someone else");
    let guild = message(PERSON, Some(3), "in a guild");
    bot.handle(other).await.unwrap();
    bot.handle(guild).await.unwrap();
    assert_eq!(r.acts(), []);
    // Also what closes the gate, what is refused at a closed gate, and an old button.
    let refused = message(PERSON, None, "a secret question");
    bot.handle(message(PERSON, None, "stop")).await.unwrap();
    bot.handle(refused).await.unwrap();
    let press = Incoming::Button {
        author: PERSON,
        guild: None,
        channel: 1000 + PERSON,
        interaction: InteractionRef {
            id: 1,
            token: "tok".to_string(),
        },
        custom_id: "kureha:none-of-ours".to_string(),
    };
    bot.handle(press).await.unwrap();
    let act = |what: &str| (what.to_string(), String::new());
    assert_eq!(r.acts(), [act("message"), act("message"), act("button")]);
}

#[tokio::test]
async fn an_opened_page_is_recorded_and_a_refused_one_is_not() {
    use kureha::bot::page;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let r = Record::new("page");
    let listener = page::bind().await.unwrap();
    let addr = listener.local_addr().unwrap();
    let tokens = Arc::new(page::Tokens::new());
    let link = tokens.issue();
    let zone = jiff::tz::TimeZone::UTC;
    tokio::spawn(page::serve(listener, r.path(), tokens, zone));
    let get = |token: String| async move {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let request = format!("GET /?t={token} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        s.write_all(request.as_bytes()).await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        out
    };
    assert!(get("wrong".to_string()).await.starts_with("HTTP/1.1 403"));
    assert_eq!(r.acts(), []);
    assert!(get(link).await.starts_with("HTTP/1.1 200"));
    assert_eq!(r.acts(), [("page".to_string(), String::new())]);
}

// ---- what is printed ----

#[test]
fn the_lines_are_in_japanese_and_hold_nothing_of_a_mail() {
    let r = Record::new("lines");
    let (_, d) = r.draft("a", "2027-01-02T09:00:00Z");
    r.approved(d, true, "2027-01-02T10:00:00Z");
    r.mail("b", ANN, "2027-01-02T09:00:00Z");
    r.mail("b", ME, "2027-01-02T12:00:00Z");
    r.event("2026-12-20T09:00:00Z", "person_act_recorded", "bot");
    r.event("2027-01-02T10:00:00Z", "person_act", "button");
    let text = r.week(&["--until", UNTIL], &[("KUREHA_MAIL_SELF", ME)]);
    for line in text.lines() {
        assert!(
            line.chars()
                .any(|c| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}')),
            "not in the person's language: {line}"
        );
    }
    let value = |name: &str| {
        text.lines()
            .find(|l| l.contains(name))
            .and_then(|l| l.split_once('\t'))
            .map(|(_, v)| v.to_string())
            .unwrap_or_else(|| panic!("no line {name} in {text}"))
    };
    assert_eq!(value("見落とし"), "1件");
    assert_eq!(value("使わなかった日"), "6日（数えられた7日のうち）");
    let json = r.json().to_string();
    for out in [&text, &json] {
        for word in ["example.com", "ann", "Quarterly", "lunch", "Tuesday"] {
            assert!(!out.contains(word), "{word} in {out}");
        }
    }
    // No approval in the week: the new numbers are there all the same.
    let empty = Record::new("empty").json();
    assert_eq!(empty["drafts"]["offered"], 0);
    assert_eq!(empty["told"], 0);
}
