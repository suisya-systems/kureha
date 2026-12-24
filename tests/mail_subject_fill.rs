//! kureha#290: a mail stored without a subject gets it when its message is read again, under the
//! version an approval may already be bound to. So a subject that hides a character is not filled
//! in: nothing the person was not shown comes to stand on an approved reply. All mail is made up.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::approval::{self, Tokens};
use kureha::bot::gate::{self, Dispatched, Submitted, UNDO_WINDOW, dispatch_due, shown, submit};
use kureha::bot::mail;
use kureha::bot::sender::DryRunSender;
use kureha::bot::{
    Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ANN: &str = "ann@example.com";
const HOST: &str = "127.0.0.1:4000";
const REPLY: &str = "Friday works for me.";
/// One that changes the reading order, and a joiner, which the page may mark and approve.
const HIDING: [&str; 2] = ["Trip\u{202e} plan", "Trip\u{200d} plan"];

/// How an older kureha stored the row.
#[derive(Clone, Copy, Debug)]
enum Stored {
    /// With every key but `subject`.
    NoSubject,
    /// With `detail` `{}`.
    Empty,
}

fn now() -> Timestamp {
    "2026-12-20T10:00:00Z".parse().unwrap()
}

struct Record {
    dir: PathBuf,
    path: PathBuf,
}

/// An approval row as it is stored.
type Approval = (
    i64,
    i64,
    String,
    String,
    Option<String>,
    String,
    Option<String>,
);

impl Record {
    /// A mail folder with one message of `headers`, read once and put back to `stored`.
    fn new(name: &str, headers: &str, stored: Stored) -> Record {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("subject-fill-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("new")).unwrap();
        fs::create_dir_all(dir.join("cur")).unwrap();
        fs::write(
            dir.join("new/1.m"),
            format!("{headers}\n\nLunch on Friday?\n"),
        )
        .unwrap();
        let path = dir.join("kureha.db");
        store::open(&path).unwrap();
        let record = Record { dir, path };
        assert_eq!(record.read().new, 1);
        let c = record.conn();
        let put_back = match stored {
            Stored::NoSubject => {
                "UPDATE source_observation SET detail = json_remove(detail, '$.subject')"
            }
            Stored::Empty => "UPDATE source_observation SET detail = '{}'",
        };
        assert_eq!(c.execute(put_back, []).unwrap(), 1);
        record
    }

    /// The same, of a message from Ann with `subject`.
    fn from_ann(name: &str, subject: &str, stored: Stored) -> Record {
        let headers = format!(
            "Message-ID: <m1@example.com>\nFrom: Ann <{ANN}>\n\
             Date: Sat, 19 Dec 2026 09:00:00 +0000\nSubject: {subject}"
        );
        Record::new(name, &headers, stored)
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.path).unwrap()
    }

    fn read(&self) -> mail::Report {
        mail::read(&self.conn(), 1, &self.dir, now()).unwrap()
    }

    fn detail(&self) -> serde_json::Value {
        let c = self.conn();
        let text: String = c
            .query_row("SELECT detail FROM source_observation", [], |r| r.get(0))
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// Stores a reply to the mail, and approves it on the page as it is drawn there.
    fn approve(&self) -> Approval {
        let c = self.conn();
        c.execute(
            "INSERT INTO matter (account, kind, summary, state, written_by, created_at,
                                 source_observation_id)
             SELECT 1, 'needs_reply', 'reply to ann', 'open', 'ai', ?1, id
             FROM source_observation",
            [now().to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
             SELECT 1, m.id, ?1, ?2, s.version, ?3
             FROM matter m JOIN source_observation s ON s.id = m.source_observation_id",
            params![
                REPLY,
                serde_json::json!([ANN]).to_string(),
                now().to_string()
            ],
        )
        .unwrap();
        let tokens = Tokens::new();
        let get = format!(
            "GET /?t={} HTTP/1.1\r\nHost: {HOST}\r\n\r\n",
            tokens.issue()
        );
        let page = approval::respond(&self.path, &tokens, true, &get, now()).body;
        assert!(page.contains("件名: （なし）"), "{page}");
        let form = page.split_once("data-kind=\"as-is\"").expect("the form").1;
        let value = |name: &str| {
            let rest = form
                .split_once(&format!("name=\"{name}\" value=\""))
                .unwrap();
            rest.1.split('"').next().unwrap().to_string()
        };
        let body = format!("id={}&n={}&marked=1", value("id"), value("n"));
        let post = format!(
            "POST /approve HTTP/1.1\r\nHost: {HOST}\r\nOrigin: http://{HOST}\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let r = approval::respond(&self.path, &tokens, true, &post, now());
        assert_eq!(r.status, 200, "{}", r.body);
        self.approval()
    }

    /// The one approval row there is.
    fn approval(&self) -> Approval {
        let c = self.conn();
        let mut s = c
            .prepare(
                "SELECT id, draft_id, body, recipients, source_version, at, revoked_at
                 FROM approval",
            )
            .unwrap();
        let rows = s
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })
            .unwrap();
        let mut rows: Vec<Approval> = rows.map(Result::unwrap).collect();
        assert_eq!(rows.len(), 1, "{rows:?}");
        rows.remove(0)
    }

    /// Requires that the approval is `before`, not revoked, and holds.
    fn still_approved(&self, before: &Approval) {
        let after = self.approval();
        assert_eq!(&after, before);
        assert_eq!(after.6, None, "revoked");
        assert!(approval::live(&self.conn(), after.0).unwrap());
    }

    /// The one DM the gate sends about the approval `id`: its offer, with the send button.
    async fn offer(&self, id: i64) -> String {
        let discord = Arc::new(StandIn::default());
        let bot = Bot::with_events(
            Config {
                person: 7,
                defer_after: Duration::from_secs(3),
                stop_limit: Duration::from_secs(5),
            },
            discord.clone(),
            NoModel,
            Arc::new(Quiet),
            Arc::new(EventLog::open(&self.path).unwrap()),
        );
        assert!(gate::pass(&bot, true).await);
        let start = std::time::Instant::now();
        while discord.sent.lock().unwrap().is_empty() {
            assert!(start.elapsed() < Duration::from_secs(10), "no DM");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let sent = discord.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "{sent:?}");
        let send = format!("kureha:send:{id}");
        assert!(
            sent[0].buttons.iter().any(|b| b.custom_id == send),
            "{sent:?}"
        );
        sent[0].text.clone()
    }

    /// Requires that the send of approval `id` is numbered and goes after its window.
    fn goes(&self, id: i64) {
        let c = self.conn();
        let Submitted::Queued { number, .. } = submit(&c, id, now()).unwrap() else {
            panic!("not numbered");
        };
        shown(&c, number, now()).unwrap();
        let later = now() + UNDO_WINDOW + SignedDuration::from_mins(1);
        let out = dispatch_due(&c, &DryRunSender, later).unwrap();
        assert_eq!(out, [Dispatched::Delivered(number)]);
    }
}

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<Outgoing>>,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push(msg);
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
        panic!("the gate asks no model");
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// The person approves the reply to a mail stored without its `subject`, then the mail is read
/// again: the gate shows and sends what was approved, with no subject.
async fn stays_without(name: &str, subject: &str, stored: Stored) {
    let record = Record::from_ann(name, subject, stored);
    let before = record.approve();
    record.read();

    let detail = record.detail();
    assert_eq!(detail.get("subject"), None, "{stored:?} {subject:?}");
    // The rest of what the message says is there.
    assert_eq!(detail["from"], ANN);
    assert_eq!(detail["thread"], "m1@example.com");
    record.still_approved(&before);

    let offer = record.offer(before.0).await;
    assert!(offer.contains("件名: （なし）"), "{offer}");
    assert!(!offer.contains("Trip"), "{offer}");
    record.goes(before.0);
    record.still_approved(&before);

    // The next read has nothing to fill.
    assert_eq!(record.read().filled, 0);
    assert_eq!(record.detail(), detail);
}

#[tokio::test]
async fn a_reread_fills_in_no_subject_that_hides_a_character() {
    for (i, subject) in HIDING.into_iter().enumerate() {
        stays_without(&format!("hides-{i}"), subject, Stored::NoSubject).await;
    }
}

#[tokio::test]
async fn a_reread_fills_an_empty_detail_without_a_subject_that_hides_a_character() {
    for (i, subject) in HIDING.into_iter().enumerate() {
        stays_without(&format!("empty-{i}"), subject, Stored::Empty).await;
    }
}

#[test]
fn a_mail_that_gives_nothing_but_such_a_subject_fills_nothing() {
    let headers = format!("Subject: {}", HIDING[0]);
    let record = Record::new("bare", &headers, Stored::Empty);
    for _ in 0..2 {
        assert_eq!(record.read().filled, 0);
        assert_eq!(record.detail(), serde_json::json!({}));
    }
}

#[tokio::test]
async fn a_reread_still_fills_in_a_plain_subject() {
    for (name, stored) in [("plain", Stored::NoSubject), ("plain-empty", Stored::Empty)] {
        let record = Record::from_ann(name, "Trip plan", stored);
        let before = record.approve();
        assert_eq!(record.read().filled, 1);
        assert_eq!(record.detail()["subject"], "Trip plan");
        record.still_approved(&before);
        let offer = record.offer(before.0).await;
        assert!(offer.contains("件名: Trip plan"), "{offer}");
        record.goes(before.0);
        assert_eq!(record.read().filled, 0);
    }
}

/// A message read for the first time keeps its subject as it is: the page marks it (kureha#281).
#[test]
fn a_first_read_keeps_a_subject_that_hides_a_character() {
    let record = Record::from_ann("first", HIDING[1], Stored::NoSubject);
    fs::write(
        record.dir.join("new/2.m"),
        format!(
            "Message-ID: <m2@example.com>\nSubject: {}\n\nhi\n",
            HIDING[1]
        ),
    )
    .unwrap();
    assert_eq!(record.read().new, 1);
    let kept: String = record
        .conn()
        .query_row(
            "SELECT json_extract(detail, '$.subject') FROM source_observation
             WHERE source_ref = '2.m'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, HIDING[1]);
}
