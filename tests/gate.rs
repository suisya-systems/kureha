//! kureha#105: the send gate. A send passes only with a live approval bound to exactly its body,
//! recipients and source version; the gate computes the kind itself and refuses new recipients,
//! attachments and links; every send gets a number and waits for the undo window, in which the
//! person can cancel it; a send whose result is unknown is shown to the person and never sent
//! again. All mail here is made up.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::forget;
use kureha::bot::gate::{
    self, Cancelled, Dispatched, Refused, Submitted, UNDO_WINDOW, cancel, dispatch_due, refusal,
    shown, submit, tell_due,
};
use kureha::bot::kind::{Audience, Connector, Kind, Operation};
use kureha::bot::sender::{DryRunSender, Outgoing as SendOut, Sender};
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ANN: &str = "ann@example.com";
const BOB: &str = "bob@example.com";
const PERSON: u64 = 7;
const DM: u64 = 1000 + PERSON;

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("gate-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn conn(path: &Path) -> Connection {
    Connection::open(path).unwrap()
}

fn t(s: &str) -> Timestamp {
    s.parse().unwrap()
}

const T0: &str = "2026-12-20T10:00:00Z";

/// A mail from `from` in thread `t1`, its open needs-reply matter, a draft to `to` with `body`,
/// and the person's approval of it as it is, bound the way `approval.rs` binds it. Returns
/// (draft id, approval id).
fn approved(c: &Connection, n: u32, from: &str, to: &str, body: &str) -> (i64, i64) {
    let detail = serde_json::json!({
        "thread": "t1",
        "from": from,
        "subject": "Lunch",
        "date": "2026-12-20T09:00:00Z",
    })
    .to_string();
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', 'Lunch on Friday?', ?2, '2026-12-20T09:00:00Z')",
        params![format!("<m{n}@example.com>"), detail],
    )
    .unwrap();
    let row = c.last_insert_rowid();
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', 'Lunch', ?1, 'open', 'ai', '2026-12-20T09:00:00Z')",
        [row],
    )
    .unwrap();
    let matter = c.last_insert_rowid();
    let recipients = serde_json::json!([to]).to_string();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, ?3, 'v1', '2026-12-20T09:30:00Z')",
        params![matter, body, recipients],
    )
    .unwrap();
    let draft = c.last_insert_rowid();
    c.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
         VALUES (1, ?1, ?2, ?3, 'v1', 'discord_button', '2026-12-20T09:40:00Z')",
        params![draft, body, recipients],
    )
    .unwrap();
    let approval = c.last_insert_rowid();
    c.execute(
        "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, source_version, at)
         VALUES (1, ?1, 'bound', ?2, ?3, 'v1', '2026-12-20T09:40:00Z')",
        params![draft, body, recipients],
    )
    .unwrap();
    let shown_row = c.last_insert_rowid();
    store::append(
        c,
        t("2026-12-20T09:40:00Z"),
        "approval_bound",
        &approval.to_string(),
        &serde_json::json!({ "shown": shown_row }).to_string(),
    )
    .unwrap();
    assert!(kureha::bot::approval::live(c, approval).unwrap());
    (draft, approval)
}

fn state(c: &Connection, number: i64) -> (String, Option<String>) {
    c.query_row(
        "SELECT state, result FROM send WHERE number = ?1",
        [number],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}

fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Numbers the send of `approval` at `at` and shows its cancel button then.
fn queue_shown(c: &Connection, approval: i64, at: Timestamp) -> i64 {
    let Submitted::Queued { number, send_after } = submit(c, approval, at).unwrap() else {
        panic!("not queued");
    };
    assert_eq!(send_after, at + UNDO_WINDOW);
    shown(c, number, at).unwrap();
    number
}

/// A sender that fails every time, counting its calls.
#[derive(Default)]
struct Failing(AtomicUsize);

impl Sender for Failing {
    fn send(&self, _: &Connection, _: &SendOut) -> Result<i64, kureha::Error> {
        unreachable!("the gate hands sends over by deliver")
    }
    fn deliver(&self, _: &Connection, _: i64, _: &SendOut) -> Result<(), kureha::Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(kureha::Error::Config("the line dropped".into()))
    }
}

/// A sender that would succeed, counting its calls.
#[derive(Default)]
struct Counting(AtomicUsize);

impl Sender for Counting {
    fn send(&self, _: &Connection, _: &SendOut) -> Result<i64, kureha::Error> {
        unreachable!("the gate hands sends over by deliver")
    }
    fn deliver(&self, c: &Connection, n: i64, o: &SendOut) -> Result<(), kureha::Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        DryRunSender.deliver(c, n, o)
    }
}

#[test]
fn unknown_result_is_shown_not_resent() {
    let path = db("unknown");
    let c = conn(&path);
    let (_, a) = approved(&c, 1, ANN, ANN, "Friday works for me.");
    let t0 = t(T0);
    let number = queue_shown(&c, a, t0);
    assert_eq!(number, 1);

    // Within the window nothing is handed over.
    let failing = Failing::default();
    let out = dispatch_due(&c, &failing, t0 + SignedDuration::from_mins(4)).unwrap();
    assert!(out.is_empty(), "{out:?}");
    assert_eq!(failing.0.load(Ordering::SeqCst), 0);
    assert_eq!(state(&c, 1).0, "waiting");

    // After it the sender fails: the result is unknown.
    let out = dispatch_due(&c, &failing, t0 + SignedDuration::from_mins(6)).unwrap();
    assert_eq!(out, vec![Dispatched::Unknown(1)]);
    assert_eq!(failing.0.load(Ordering::SeqCst), 1);
    assert_eq!(state(&c, 1).0, "unknown");

    // Never handed over again, not even to a sender that would succeed.
    let counting = Counting::default();
    let out = dispatch_due(&c, &counting, t0 + SignedDuration::from_mins(30)).unwrap();
    assert!(out.is_empty(), "{out:?}");
    assert_eq!(counting.0.load(Ordering::SeqCst), 0);
    assert_eq!(state(&c, 1).0, "unknown");

    // The person is shown the case once.
    let told = tell_due(&c, t0 + SignedDuration::from_mins(7)).unwrap();
    assert_eq!(told.len(), 1, "{told:?}");
    let text = &told[0].1;
    assert!(text.contains("送信 #1 "), "{text}");
    assert!(text.contains("やり直しません"), "{text}");
    assert!(text.contains("相手には何も届いていません"), "{text}");
    assert!(!text.contains(ANN), "{text}");
    let queued: String = c
        .query_row("SELECT state FROM notice WHERE id = ?1", [told[0].0], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(queued, "queued");
    assert!(
        tell_due(&c, t0 + SignedDuration::from_mins(8))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn the_liveness_check_runs_where_the_send_is_numbered() {
    let path = db("live-numbered");
    let c = conn(&path);
    let (d, a) = approved(&c, 1, ANN, ANN, "Friday works for me.");
    // The draft changes after the approval; nothing has written `revoked_at` yet.
    c.execute(
        "UPDATE draft SET body = 'Saturday instead.' WHERE id = ?1",
        [d],
    )
    .unwrap();
    let revoked: Option<String> = c
        .query_row("SELECT revoked_at FROM approval WHERE id = ?1", [a], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(revoked, None);
    assert_eq!(submit(&c, a, t(T0)).unwrap(), Submitted::NotLive);
    assert_eq!(count(&c, "SELECT count(*) FROM send"), 0);
}

#[test]
fn the_liveness_check_runs_again_where_the_send_goes() {
    let path = db("live-goes");
    let c = conn(&path);
    let (d, a) = approved(&c, 1, ANN, ANN, "Friday works for me.");
    let t0 = t(T0);
    let number = queue_shown(&c, a, t0);
    // In the window the draft changes.
    c.execute(
        "UPDATE draft SET body = 'Saturday instead.' WHERE id = ?1",
        [d],
    )
    .unwrap();
    let counting = Counting::default();
    let out = dispatch_due(&c, &counting, t0 + SignedDuration::from_mins(6)).unwrap();
    assert_eq!(out, vec![Dispatched::Cancelled(number, Refused::NotLive)]);
    assert_eq!(counting.0.load(Ordering::SeqCst), 0);
    assert_eq!(
        state(&c, number),
        (
            "cancelled".to_string(),
            Some("refused:not-live".to_string())
        )
    );
    let told = tell_due(&c, t0 + SignedDuration::from_mins(7)).unwrap();
    assert_eq!(told.len(), 1);
    assert!(
        told[0].1.contains("記録も送信もしていません"),
        "{}",
        told[0].1
    );
}

#[test]
fn the_gate_refuses_new_recipients_attachments_and_links() {
    let path = db("refuses");
    let c = conn(&path);
    let t0 = t(T0);
    // A recipient who is not a party of the thread.
    let (_, a) = approved(&c, 1, ANN, BOB, "Friday works for me.");
    assert_eq!(
        submit(&c, a, t0).unwrap(),
        Submitted::Refused(Refused::NewRecipient)
    );
    // A link in the body.
    let (_, a) = approved(&c, 2, ANN, ANN, "See https://example.com/menu");
    assert_eq!(
        submit(&c, a, t0).unwrap(),
        Submitted::Refused(Refused::Link)
    );
    assert_eq!(count(&c, "SELECT count(*) FROM send"), 0);
    // An attachment, on a kind as the gate computes it.
    let kind = Kind {
        connector: Connector::Mail,
        operation: Operation::Reply,
        account: "1".into(),
        audience: Audience::OriginalParty,
        has_attachment: true,
        has_link: false,
    };
    assert_eq!(refusal(&kind), Some(Refused::Attachment));
    assert_eq!(
        refusal(&Kind {
            has_attachment: false,
            ..kind.clone()
        }),
        None
    );
    assert_eq!(
        refusal(&Kind {
            has_attachment: false,
            operation: Operation::Forward,
            ..kind
        }),
        Some(Refused::Operation)
    );
    // A plain reply to the thread's party passes; the kind is the gate's own.
    let (_, a) = approved(&c, 3, "Ann@Example.com", ANN, "Friday works for me.");
    assert!(matches!(
        submit(&c, a, t0).unwrap(),
        Submitted::Queued { .. }
    ));
    let kind: String = c
        .query_row("SELECT kind FROM send", [], |r| r.get(0))
        .unwrap();
    assert_eq!(kind, "Mail/Reply/1/OriginalParty/no-attachment/no-link");
}

#[test]
fn each_send_is_numbered_waits_the_window_and_can_be_cancelled() {
    let path = db("numbered");
    let c = conn(&path);
    let t0 = t(T0);
    let (_, a1) = approved(&c, 1, ANN, ANN, "Friday works for me.");
    let (_, a2) = approved(&c, 2, ANN, ANN, "Thanks, see you then.");
    let n1 = queue_shown(&c, a1, t0);
    let n2 = queue_shown(&c, a2, t0);
    assert_eq!((n1, n2), (1, 2));
    // The same approval again is the same send.
    assert_eq!(
        submit(&c, a1, t0).unwrap(),
        Submitted::Already {
            number: 1,
            waiting: true
        }
    );

    // #1 is cancelled in the window and never goes.
    assert_eq!(
        cancel(&c, n1, t0 + SignedDuration::from_mins(2)).unwrap(),
        Cancelled::Done
    );
    assert_eq!(state(&c, n1), ("cancelled".into(), Some("person".into())));
    let counting = Counting::default();
    let out = dispatch_due(&c, &counting, t0 + SignedDuration::from_mins(6)).unwrap();
    assert_eq!(out, vec![Dispatched::Delivered(n2)]);
    assert_eq!(counting.0.load(Ordering::SeqCst), 1);
    assert_eq!(state(&c, n2), ("sent".into(), Some("dry-run".into())));

    // Too late to cancel #2; #1 is cancelled already; no #3.
    assert_eq!(
        cancel(&c, n2, t0 + SignedDuration::from_mins(7)).unwrap(),
        Cancelled::AlreadySent
    );
    assert_eq!(
        cancel(&c, n1, t0 + SignedDuration::from_mins(7)).unwrap(),
        Cancelled::AlreadyCancelled
    );
    assert_eq!(
        cancel(&c, 3, t0 + SignedDuration::from_mins(7)).unwrap(),
        Cancelled::NoSuch
    );
    // The person's own cancel is not told again.
    assert!(
        tell_due(&c, t0 + SignedDuration::from_mins(8))
            .unwrap()
            .is_empty()
    );
    // What the dry-run sender wrote can be listed.
    let list = kureha::bot::sender::list_sends(&c).unwrap();
    assert!(list.contains("#2"), "{list}");
    assert!(!list.contains("#1 "), "{list}");
}

#[test]
fn a_stop_cancels_waiting_sends_with_the_closed_gate() {
    let path = db("stop");
    let t0 = t(T0);
    let number = {
        let c = conn(&path);
        let (_, a) = approved(&c, 1, ANN, ANN, "Friday works for me.");
        queue_shown(&c, a, t0)
    };
    {
        let events = EventLog::open(&path).unwrap();
        assert_eq!(events.gate_closed().unwrap(), 1);
        // A resume before any `stop` event was written.
        let dropped = events.gate_opened().unwrap();
        assert_eq!(dropped.sends, 1);
    }
    // A restart: a fresh connection on the same file.
    let c = conn(&path);
    assert_eq!(
        state(&c, number),
        ("cancelled".into(), Some("stopped".into()))
    );
    let counting = Counting::default();
    let out = dispatch_due(&c, &counting, t0 + SignedDuration::from_mins(30)).unwrap();
    assert!(out.is_empty(), "{out:?}");
    assert_eq!(counting.0.load(Ordering::SeqCst), 0);
    let told = tell_due(&c, t0 + SignedDuration::from_mins(31)).unwrap();
    assert_eq!(told.len(), 1);
    assert!(told[0].1.contains("止める操作"), "{}", told[0].1);
    // A send asked for while the gate is closed is refused.
    let events = EventLog::open(&path).unwrap();
    events.gate_closed().unwrap();
    let (_, a) = approved(&c, 2, ANN, ANN, "Thanks.");
    assert_eq!(submit(&c, a, t0).unwrap(), Submitted::Closed);
}

#[test]
fn a_send_after_a_resume_survives_a_late_stop_event() {
    let path = db("late-stop");
    let c = conn(&path);
    let t0 = t(T0);
    let events = EventLog::open(&path).unwrap();
    // A stop closes the gate, and a resume opens it before the stop's event is written.
    events.gate_closed().unwrap();
    events.gate_opened().unwrap();
    let (_, a) = approved(&c, 1, ANN, ANN, "Friday works for me.");
    let number = queue_shown(&c, a, t0);
    events.record(store::kind::STOP, "bot", "stop word");
    let counting = Counting::default();
    let out = dispatch_due(&c, &counting, t0 + SignedDuration::from_mins(6)).unwrap();
    assert_eq!(out, vec![Dispatched::Delivered(number)]);
}

#[test]
fn the_window_starts_when_the_cancel_button_was_shown() {
    let path = db("window");
    let c = conn(&path);
    let t0 = t(T0);
    let (_, a) = approved(&c, 1, ANN, ANN, "Friday works for me.");
    let Submitted::Queued { number, .. } = submit(&c, a, t0).unwrap() else {
        panic!("not queued");
    };
    let counting = Counting::default();
    // Never shown (Discord refused every message): it waits, however long.
    let out = dispatch_due(&c, &counting, t0 + SignedDuration::from_hours(2)).unwrap();
    assert!(out.is_empty(), "{out:?}");
    // A control DM whose notice Discord accepted at T: the window runs from T.
    let shown_at = t0 + SignedDuration::from_hours(2);
    c.execute(
        "INSERT INTO notice (state, body, created_at, sent_at) VALUES ('sent', 'x', ?1, ?1)",
        [shown_at.to_string()],
    )
    .unwrap();
    let notice = c.last_insert_rowid();
    store::append(
        &c,
        shown_at,
        gate::CONTROL_EVENT,
        "send@1",
        &format!("notice={notice}"),
    )
    .unwrap();
    let out = dispatch_due(&c, &counting, shown_at + SignedDuration::from_mins(4)).unwrap();
    assert!(out.is_empty(), "{out:?}");
    // A restart in between: what was shown before it no longer counts.
    store::append(&c, shown_at, store::kind::START, "bot", "").unwrap();
    let out = dispatch_due(&c, &counting, shown_at + SignedDuration::from_mins(6)).unwrap();
    assert!(out.is_empty(), "{out:?}");
    // Shown again after the start: it goes a full window later.
    let again = shown_at + SignedDuration::from_mins(10);
    shown(&c, number, again).unwrap();
    let out = dispatch_due(&c, &counting, again + SignedDuration::from_mins(4)).unwrap();
    assert!(out.is_empty(), "{out:?}");
    let out = dispatch_due(&c, &counting, again + SignedDuration::from_mins(5)).unwrap();
    assert_eq!(out, vec![Dispatched::Delivered(number)]);
}

#[test]
fn an_unknown_send_of_a_forgotten_mail_is_still_told() {
    let path = db("forgotten");
    let mut c = conn(&path);
    let t0 = t(T0);
    let (_, a) = approved(&c, 1, ANN, ANN, "Friday works for me.");
    let number = queue_shown(&c, a, t0);
    dispatch_due(&c, &Failing::default(), t0 + SignedDuration::from_mins(6)).unwrap();
    forget::forget(
        &mut c,
        1,
        "mail",
        "<m1@example.com>",
        t0 + SignedDuration::from_mins(7),
    )
    .unwrap();
    assert_eq!(count(&c, "SELECT count(*) FROM approval"), 0);
    assert_eq!(state(&c, number).0, "unknown");
    let told = tell_due(&c, t0 + SignedDuration::from_mins(8)).unwrap();
    assert_eq!(told.len(), 1);
    assert!(told[0].1.contains("送信 #1 "), "{}", told[0].1);
    assert_eq!(
        count(
            &c,
            "SELECT count(*) FROM notice WHERE body LIKE '%@example.com%'"
        ),
        0
    );
}

#[test]
fn only_the_gate_reaches_the_sender_and_its_limit_is_written() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let gate_file = root.join("src/gate/gate.rs");
    let sender_file = root.join("src/bot/sender.rs");
    let mut stack = vec![root.join("src")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs")
                && path != gate_file
                && path != sender_file
            {
                let text = std::fs::read_to_string(&path).unwrap();
                for word in ["DryRunSender", ".deliver("] {
                    assert!(
                        !text.contains(word),
                        "{} names `{word}`: only the gate reaches the sender",
                        path.display()
                    );
                }
            }
        }
    }
    let doc: String = std::fs::read_to_string(&gate_file)
        .unwrap()
        .lines()
        .take_while(|l| l.starts_with("//!"))
        .map(|l| l.trim_start_matches("//!").trim())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        doc.contains(
            "they stop data being carried out through new channels (new recipients, attachments, \
             links); they do not stop text in a mail from steering what the AI writes."
        ),
        "{doc}"
    );
}

// ---- the running bot ----

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<(u64, Outgoing)>>,
    followups: Mutex<Vec<Outgoing>>,
    /// How many of the next followups fail.
    fail_followups: AtomicUsize,
}

impl StandIn {
    fn sent(&self) -> Vec<Outgoing> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .map(|(_, m)| m.clone())
            .collect()
    }
    fn followups(&self) -> Vec<Outgoing> {
        self.followups.lock().unwrap().clone()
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
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        #[allow(deprecated)]
        let failing = self
            .fail_followups
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if failing {
            return Err("discord is down".into());
        }
        self.followups.lock().unwrap().push(msg);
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

fn make_bot(path: &Path) -> (Bot<StandIn, NoModel>, Arc<StandIn>) {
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
            token: "token".into(),
        },
        custom_id: custom_id.into(),
    }
}

fn say(text: &str) -> Incoming {
    Incoming::Message {
        author: PERSON,
        guild: None,
        channel: DM,
        text: text.into(),
    }
}

fn button_ids(msg: &Outgoing) -> Vec<String> {
    msg.buttons.iter().map(|b| b.custom_id.clone()).collect()
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(300)).await;
}

#[tokio::test]
async fn the_bot_offers_numbers_and_cancels_by_buttons() {
    let path = db("bot-buttons");
    let a = approved(&conn(&path), 1, ANN, ANN, "Friday works for me.").1;
    let (bot, discord) = make_bot(&path);
    gate::pass(&bot, true).await;
    settle().await;
    let offers = discord.sent();
    assert_eq!(offers.len(), 1, "{offers:?}");
    assert!(
        offers[0].text.contains("「送る」を押すと番号を付け"),
        "{}",
        offers[0].text
    );
    assert!(
        offers[0].text.contains("実際には誰にも送りません"),
        "{}",
        offers[0].text
    );
    assert!(offers[0].text.contains(ANN), "{}", offers[0].text);
    assert_eq!(button_ids(&offers[0]), vec![format!("kureha:send:{a}")]);
    // Not offered again by a later pass.
    gate::pass(&bot, false).await;
    settle().await;
    assert_eq!(discord.sent().len(), 1);

    bot.handle(press(1, &format!("kureha:send:{a}")))
        .await
        .unwrap();
    let f = discord.followups();
    assert_eq!(f.len(), 1);
    assert!(
        f[0].text.starts_with("送信 #1 を受け付けました。5分後（"),
        "{}",
        f[0].text
    );
    assert!(f[0].text.contains("実際には送りません"), "{}", f[0].text);
    assert_eq!(button_ids(&f[0]), vec!["kureha:send-cancel:1".to_string()]);
    let c = conn(&path);
    assert_eq!(
        count(
            &c,
            "SELECT count(*) FROM event WHERE kind = 'send_shown' AND \"ref\" = 'send@1'"
        ),
        1
    );

    bot.handle(press(2, "kureha:send-cancel:1")).await.unwrap();
    let f = discord.followups();
    assert_eq!(
        f[1].text,
        "送信 #1 を取り消しました。記録も送信もしていません。"
    );
    assert_eq!(state(&c, 1), ("cancelled".into(), Some("person".into())));
}

#[tokio::test]
async fn a_stop_counts_the_sends_it_cancelled() {
    let path = db("bot-stop");
    let a = approved(&conn(&path), 1, ANN, ANN, "Friday works for me.").1;
    {
        let (bot, discord) = make_bot(&path);
        bot.handle(press(1, &format!("kureha:send:{a}")))
            .await
            .unwrap();
        bot.handle(say("stop")).await.unwrap();
        let replies: Vec<String> = discord.sent().into_iter().map(|m| m.text).collect();
        assert!(
            replies
                .iter()
                .any(|r| r.contains("待機中の送信を1件取り消し")),
            "{replies:?}"
        );
    }
    // A restart, then the resume word.
    let (bot, discord) = make_bot(&path);
    bot.handle(say("再開")).await.unwrap();
    let replies: Vec<String> = discord.sent().into_iter().map(|m| m.text).collect();
    assert!(
        replies
            .iter()
            .any(|r| r.contains("停止で取り消した送信は1件")),
        "{replies:?}"
    );
    assert_eq!(
        state(&conn(&path), 1),
        ("cancelled".into(), Some("stopped".into()))
    );
}

#[tokio::test]
async fn the_cancel_button_comes_back() {
    let path = db("bot-control");
    let a = approved(&conn(&path), 1, ANN, ANN, "Friday works for me.").1;
    {
        let (bot, discord) = make_bot(&path);
        // The answer to the press is refused: the cancel button goes again as a DM.
        discord.fail_followups.store(1, Ordering::SeqCst);
        bot.handle(press(1, &format!("kureha:send:{a}")))
            .await
            .unwrap();
        settle().await;
        let dms = discord.sent();
        assert_eq!(dms.len(), 1, "{dms:?}");
        assert!(
            dms[0].text.starts_with("送信 #1 を受け付けました。"),
            "{}",
            dms[0].text
        );
        assert_eq!(
            button_ids(&dms[0]),
            vec!["kureha:send-cancel:1".to_string()]
        );
        // "送る" again: already accepted, with the cancel button.
        bot.handle(press(2, &format!("kureha:send:{a}")))
            .await
            .unwrap();
        let f = discord.followups();
        assert_eq!(f[0].text, "この承認の送信は、もう受け付けています（#1）。");
        assert_eq!(button_ids(&f[0]), vec!["kureha:send-cancel:1".to_string()]);
    }
    // A restart: what was shown before it does not count, and the button comes again.
    conn(&path)
        .execute(
            "INSERT INTO event (at, kind, \"ref\", detail) VALUES (?1, 'start', 'bot', '')",
            [Timestamp::now().to_string()],
        )
        .unwrap();
    let (bot, discord) = make_bot(&path);
    let c = conn(&path);
    let out = dispatch_due(
        &c,
        &Counting::default(),
        Timestamp::now() + SignedDuration::from_mins(6),
    )
    .unwrap();
    assert!(out.is_empty(), "{out:?}");
    gate::pass(&bot, true).await;
    settle().await;
    let dms = discord.sent();
    assert!(
        dms.iter()
            .any(|m| button_ids(m) == vec!["kureha:send-cancel:1".to_string()]),
        "{dms:?}"
    );
    // Once that DM was accepted, the send goes a full window later.
    let out = dispatch_due(
        &c,
        &Counting::default(),
        Timestamp::now() + SignedDuration::from_mins(6),
    )
    .unwrap();
    assert_eq!(out, vec![Dispatched::Delivered(1)]);
}
