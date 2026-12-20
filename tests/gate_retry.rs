//! kureha#105, the send gate in the running bot: what the gate writes to the person is not lost
//! to a Discord failure. An offer whose send Discord refused goes again with its button, and the
//! notices a pass writes while the DM channel cannot be opened are written and handed over once
//! it opens. All mail here is made up.

use jiff::Timestamp;
use kureha::bot::gate::{self, Submitted, dispatch_due, shown, submit};
use kureha::bot::sender::{Outgoing as SendOut, Sender};
use kureha::bot::{
    Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ANN: &str = "ann@example.com";
const PERSON: u64 = 7;

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("gate-retry-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn t(s: &str) -> Timestamp {
    s.parse().unwrap()
}

/// A mail from Ann in thread `t1`, its open needs-reply matter, a draft back to her and the
/// person's approval of it, bound the way `approval.rs` binds it. Returns the approval's id.
fn approved(c: &Connection, n: u32) -> i64 {
    let body = "Friday works for me.";
    let detail = serde_json::json!({ "thread": "t1", "from": ANN, "subject": "Lunch" }).to_string();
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
    let recipients = serde_json::json!([ANN]).to_string();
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
    approval
}

/// A sender that fails every time.
struct Failing;

impl Sender for Failing {
    fn send(&self, _: &Connection, _: &SendOut) -> Result<i64, kureha::Error> {
        unreachable!("the gate hands sends over by deliver")
    }
    fn deliver(&self, _: &Connection, _: i64, _: &SendOut) -> Result<(), kureha::Error> {
        Err(kureha::Error::Config("the line dropped".into()))
    }
}

/// Takes one from `n` when it is above zero: true while failures are left. (`fetch_update` is
/// `try_update` on newer toolchains; the local one has only the old name.)
#[allow(deprecated)]
fn take(n: &AtomicUsize) -> bool {
    n.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
        .is_ok()
}

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<Outgoing>>,
    /// How many of the next sends Discord refuses.
    fail_sends: AtomicUsize,
    /// How many of the next DM opens fail.
    fail_opens: AtomicUsize,
}

impl StandIn {
    fn sent(&self) -> Vec<Outgoing> {
        self.sent.lock().unwrap().clone()
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        if take(&self.fail_sends) {
            return Err("discord is down".into());
        }
        self.sent.lock().unwrap().push(msg);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        if take(&self.fail_opens) {
            return Err("discord is down".into());
        }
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

fn make_bot(path: &Path, discord: Arc<StandIn>) -> Bot<StandIn, NoModel> {
    Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        discord,
        NoModel,
        Arc::new(Quiet),
        Arc::new(EventLog::open(path).unwrap()),
    )
}

fn button_ids(msg: &Outgoing) -> Vec<String> {
    msg.buttons.iter().map(|b| b.custom_id.clone()).collect()
}

#[tokio::test(start_paused = true)]
async fn an_offer_discord_refused_goes_again_with_its_button() {
    let path = db("offer");
    let a = approved(&Connection::open(&path).unwrap(), 1);
    let discord = Arc::new(StandIn::default());
    discord.fail_sends.store(1, Ordering::SeqCst);
    let bot = make_bot(&path, discord.clone());
    gate::pass(&bot, true).await;
    // The outbox's retry waits; later passes come meanwhile.
    for _ in 0..8 {
        tokio::time::sleep(Duration::from_secs(15)).await;
        gate::pass(&bot, false).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let offers: Vec<Outgoing> = discord
        .sent()
        .into_iter()
        .filter(|m| button_ids(m) == vec![format!("kureha:send:{a}")])
        .collect();
    assert_eq!(offers.len(), 1, "{:?}", discord.sent());
}

/// Writes a queued gate DM of an earlier run: a notice row and the event `kind` naming it.
fn queued_gate_dm(c: &Connection, kind: &str, reference: &str) -> i64 {
    c.execute(
        "INSERT INTO notice (state, body, created_at)
         VALUES ('queued', 'old', '2026-12-20T10:00:00Z')",
        [],
    )
    .unwrap();
    let notice = c.last_insert_rowid();
    store::append(
        c,
        t("2026-12-20T10:00:00Z"),
        kind,
        reference,
        &format!("notice={notice}"),
    )
    .unwrap();
    notice
}

#[test]
fn the_generic_replay_leaves_the_gate_dms_to_the_gate() {
    let path = db("replay");
    let c = Connection::open(&path).unwrap();
    let offer = queued_gate_dm(&c, gate::OFFERED_EVENT, "approval@1");
    let control = queued_gate_dm(&c, gate::CONTROL_EVENT, "send@1");
    let told = queued_gate_dm(&c, gate::TOLD_EVENT, "send@2");
    let ids: Vec<i64> = store::queued_notices(&c)
        .unwrap()
        .into_iter()
        .map(|q| q.id)
        .collect();
    for gate_dm in [offer, control, told] {
        assert!(!ids.contains(&gate_dm), "{ids:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_start_whose_dm_opens_late_still_offers_again() {
    let path = db("late-start");
    let c = Connection::open(&path).unwrap();
    let a = approved(&c, 1);
    // An offer an earlier run left queued, then a start.
    queued_gate_dm(&c, gate::OFFERED_EVENT, &format!("approval@{a}"));
    store::append(&c, t("2026-12-20T10:07:00Z"), store::kind::START, "bot", "").unwrap();
    let discord = Arc::new(StandIn::default());
    discord.fail_opens.store(1, Ordering::SeqCst);
    let bot = make_bot(&path, discord.clone());
    let gate_task = tokio::spawn(gate::run(bot.clone()));
    tokio::time::sleep(Duration::from_secs(40)).await;
    gate_task.abort();
    let sent = discord.sent();
    assert!(
        sent.iter()
            .any(|m| button_ids(m) == vec![format!("kureha:send:{a}")]),
        "{sent:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn what_a_pass_could_not_hand_over_goes_once_the_dm_opens() {
    let path = db("dm-open");
    let c = Connection::open(&path).unwrap();
    let t0 = t("2026-12-20T10:00:00Z");
    // #1: shown, then the sender failed: its result is unknown.
    let a1 = approved(&c, 1);
    let Submitted::Queued { number: n1, .. } = submit(&c, a1, t0).unwrap() else {
        panic!("not queued");
    };
    shown(&c, n1, t0).unwrap();
    dispatch_due(&c, &Failing, t("2026-12-20T10:06:00Z")).unwrap();
    // #2: waiting, numbered in an earlier run.
    let a2 = approved(&c, 2);
    let Submitted::Queued { number: n2, .. } = submit(&c, a2, t0).unwrap() else {
        panic!("not queued");
    };
    store::append(&c, t("2026-12-20T10:07:00Z"), store::kind::START, "bot", "").unwrap();

    let discord = Arc::new(StandIn::default());
    discord.fail_opens.store(1, Ordering::SeqCst);
    let bot = make_bot(&path, discord.clone());
    gate::pass(&bot, true).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(discord.sent().is_empty(), "{:?}", discord.sent());

    gate::pass(&bot, false).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let sent = discord.sent();
    assert!(
        sent.iter()
            .any(|m| m.text.contains(&format!("送信 #{n1} ")) && m.text.contains("やり直しません")),
        "{sent:?}"
    );
    assert!(
        sent.iter()
            .any(|m| button_ids(m) == vec![format!("kureha:send-cancel:{n2}")]),
        "{sent:?}"
    );
}
