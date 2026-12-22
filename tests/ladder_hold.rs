//! kureha#230: until something sends by a kind's step (kureha#187), the bot's start holds every
//! kind at "show only": a warning can always be overruled by the person, whatever step the kind
//! has earned. The earned step is still computed and kept, and samples shown meanwhile are
//! recorded at "show only". All mail here is made up.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::approval::{self, Tokens};
use kureha::bot::checks::{Check, Checks, Mutator, Sample, Verdict};
use kureha::bot::gate::{self, Dispatched, Submitted, dispatch_due_with, shown, submit_with};
use kureha::bot::ladder::{self, RISE_AFTER, Stage};
use kureha::bot::sender::DryRunSender;
use kureha::bot::{
    Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ANN: &str = "ann@example.com";
const KIND: &str = "Mail/Reply/1/OriginalParty/no-attachment/no-link";
const ANYWAY: &str = "警告を承知で送る";

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("ladder-hold-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

/// `minutes` after the start of these tests' day.
fn at(minutes: i64) -> Timestamp {
    "2026-12-20T10:00:00Z".parse::<Timestamp>().unwrap() + SignedDuration::from_mins(minutes)
}

/// What the program does with the ladder at its start.
fn start(c: &Connection, minute: i64) {
    ladder::on_start(c, &["model".to_string()], at(minute)).unwrap();
}

/// Refuses a body with a number its source does not hold.
struct NumberCheck;

fn numbers(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|n| !n.is_empty())
        .collect()
}

impl Check for NumberCheck {
    fn name(&self) -> &'static str {
        "数字"
    }
    fn kind(&self) -> &str {
        KIND
    }
    fn catches(&self) -> &'static [Mutator] {
        &[Mutator::ChangeNumber]
    }
    fn judge(&self, d: &Sample) -> Verdict {
        let source = numbers(&d.source);
        match numbers(&d.body).iter().find(|n| !source.contains(n)) {
            Some(n) => Verdict::Refuse(format!("{n} が元のメールにありません")),
            None => Verdict::Pass,
        }
    }
}

fn checks() -> Checks {
    Checks::new(vec![Arc::new(NumberCheck)])
}

/// Mail `n` in a thread of its own with text `source`, its open matter and a draft written from
/// it at `minute`; returns the draft's id.
fn draft(c: &Connection, n: i64, source: &str, body: &str, minute: i64) -> i64 {
    let when = at(minute).to_string();
    let detail = serde_json::json!({ "thread": format!("t{n}"), "from": ANN, "subject": "予定" });
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', ?2, ?3, ?4)",
        params![
            format!("<m{n}@example.com>"),
            format!("Content-Type: text/plain; charset=utf-8\n\n{source}\n"),
            detail.to_string(),
            when
        ],
    )
    .unwrap();
    let mail = c.last_insert_rowid();
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', '予定', ?1, 'open', 'ai', ?2)",
        params![mail, when],
    )
    .unwrap();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, ?3, 'v1', ?4)",
        params![
            c.last_insert_rowid(),
            body,
            serde_json::json!([ANN]).to_string(),
            when
        ],
    )
    .unwrap();
    let draft = c.last_insert_rowid();
    c.execute(
        "INSERT INTO draft_source (account, draft_id, source_observation_id) VALUES (1, ?1, ?2)",
        params![draft, mail],
    )
    .unwrap();
    draft
}

/// The person approves draft `d` as it is, on the approval page; returns the approval's id.
fn approve(path: &Path, c: &Connection, d: i64, minute: i64) -> i64 {
    let tokens = Tokens::new();
    let get = format!(
        "GET /?t={} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\n\r\n",
        tokens.issue()
    );
    let page = approval::respond(path, &tokens, true, &get, at(minute));
    assert_eq!(page.status, 200, "{}", page.body);
    let form = &page.body[page
        .body
        .find(&format!("data-kind=\"as-is\" data-draft=\"{d}\""))
        .expect("the form")..];
    let marker = "name=\"n\" value=\"";
    let nonce = form[form.find(marker).expect("a nonce") + marker.len()..]
        .split('"')
        .next()
        .unwrap();
    let body = format!("id={d}&n={nonce}");
    let request = format!(
        "POST /approve HTTP/1.1\r\nHost: 127.0.0.1:4000\r\nOrigin: http://127.0.0.1:4000\r\n\
         Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let r = approval::respond(path, &tokens, true, &request, at(minute));
    assert_eq!(r.status, 200, "{}", r.body);
    c.query_row(
        "SELECT id FROM approval WHERE draft_id = ?1 AND revoked_at IS NULL",
        [d],
        |r| r.get(0),
    )
    .unwrap()
}

fn queued(s: Submitted) -> i64 {
    match s {
        Submitted::Queued { number, .. } => number,
        other => panic!("not queued: {other:?}"),
    }
}

/// The steps the samples were recorded at, oldest first.
fn sample_steps(c: &Connection) -> Vec<String> {
    c.prepare("SELECT stage FROM track_record WHERE kind = ?1 ORDER BY id")
        .unwrap()
        .query_map([KIND], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

// ---- the running bot ----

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
        Err(ModelError::Failed("no model here".into()))
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// The DMs of one pass of the gate.
async fn offers(path: &Path) -> Vec<Outgoing> {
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
        Arc::new(EventLog::open(path).unwrap()),
    );
    bot.set_checks(checks());
    gate::pass(&bot, false).await;
    // The outbox sends on a task of its own; the time is only a cap.
    for _ in 0..200 {
        if !discord.sent.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    std::mem::take(&mut *discord.sent.lock().unwrap())
}

// ---- the declared test ----

#[tokio::test]
async fn a_kind_with_five_unedited_approvals_still_offers_send_anyway() {
    let path = db("five");
    let c = Connection::open(&path).unwrap();
    start(&c, 0);

    // Unedited approvals in a row, each sent: the kind earns the next step.
    let mut minute = 10;
    for n in 1..=RISE_AFTER as i64 {
        assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::ShowOnly);
        let d = draft(
            &c,
            n,
            &format!("{n} 時はどうですか。"),
            &format!("{n} 時に伺います。"),
            minute,
        );
        let a = approve(&path, &c, d, minute + 1);
        let number = queued(submit_with(&c, &checks(), a, None, at(minute + 2)).unwrap());
        shown(&c, number, at(minute + 2)).unwrap();
        assert_eq!(
            dispatch_due_with(&c, &checks(), &DryRunSender, at(minute + 7)).unwrap(),
            vec![Dispatched::Delivered(number)]
        );
        minute += 10;
    }
    // The earned step is computed and kept; the kind acts at "show only" all the same.
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delayed);
    assert_eq!(
        ladder::effective_stage(&c, KIND, at(minute)).unwrap(),
        Stage::ShowOnly
    );

    // The next draft, which a check refuses, is offered with the warning and the button.
    let d = draft(
        &c,
        100,
        "金曜の 3 時はどうですか。",
        "4 時に伺います。",
        minute,
    );
    let a = approve(&path, &c, d, minute + 1);
    let dms = offers(&path).await;
    assert_eq!(dms.len(), 1, "{dms:?}");
    assert_eq!(dms[0].buttons.len(), 1, "{dms:?}");
    assert_eq!(dms[0].buttons[0].label, ANYWAY);
    let event: i64 = dms[0].buttons[0]
        .custom_id
        .strip_prefix(&format!("kureha:send-anyway:{a}:"))
        .expect("the button names the approval")
        .parse()
        .unwrap();

    // Sent anyway, it is numbered, and the claim before the sender lets it go.
    let number = queued(submit_with(&c, &checks(), a, Some(event), at(minute + 2)).unwrap());
    shown(&c, number, at(minute + 2)).unwrap();
    assert_eq!(
        dispatch_due_with(&c, &checks(), &DryRunSender, at(minute + 7)).unwrap(),
        vec![Dispatched::Delivered(number)]
    );

    // The sample shown after the rise is recorded at "show only", and the step is still there.
    assert_eq!(sample_steps(&c), vec!["show_only"; RISE_AFTER + 1]);
    assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delayed);
}

#[test]
fn a_step_earned_before_the_start_is_held_and_kept() {
    let path = db("earned");
    let c = Connection::open(&path).unwrap();
    c.execute(
        "INSERT INTO kind_stage (account, kind, stage, since) VALUES (1, ?1, 'delegated', ?2)",
        params![KIND, at(0).to_string()],
    )
    .unwrap();
    for n in 1..=ladder::PULL_BACK_EVERY as i64 {
        c.execute(
            "INSERT INTO send (account, approval_id, kind, connector, operation, state,
                               queued_at, send_after)
             VALUES (1, ?1, ?2, 'mail', 'reply', 'sent', ?3, ?3)",
            params![n, KIND, at(0).to_string()],
        )
        .unwrap();
    }
    assert!(ladder::pull_back_due_at(&c, KIND, at(0)).unwrap());
    // At every start, not only at the first.
    for minute in [1, 2] {
        start(&c, minute);
        // Every draft is shown anyway, so none is pulled back.
        assert!(!ladder::pull_back_due_at(&c, KIND, at(minute)).unwrap());
        assert_eq!(
            ladder::effective_stage(&c, KIND, at(minute)).unwrap(),
            Stage::ShowOnly
        );
        assert_eq!(ladder::stage_of(&c, KIND).unwrap(), Stage::Delegated);
    }
}
