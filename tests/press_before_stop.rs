//! kureha#309: a press of "送る" or "警告を承知で送る" from before a stop queues nothing after the
//! resume, and the wait for its acknowledgement has a limit, after which the reply, with the cancel
//! button, goes to the DM. Discord is a stand-in; no test binds a port. All mail here is made up.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::checks::{Check, Checks, Mutator, Sample, Verdict};
use kureha::bot::gate::{self, Dispatched, Submitted};
use kureha::bot::sender::DryRunSender;
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, Semaphore};
use tokio::task::JoinHandle;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const ANN: &str = "ann@example.com";
const KIND: &str = "Mail/Reply/1/OriginalParty/no-attachment/no-link";
const CANCEL: &str = "kureha:send-cancel:1";
const CANCEL_LABEL: &str = "取り消す";
const ANYWAY_LABEL: &str = "警告を承知で送る";
const STOPPED_PRESS: &str = "止める操作があったため、受け付けていません。記録も送信もしていません。送るには、もう一度ボタンを押してください。";
const CLOSED: &str = "止めている間は、送信を受け付けません。";
const QUEUED: &str = "送信 #1 を受け付けました。";
const ALREADY: &str = "この承認の送信は、もう受け付けています（#1）。";

/// What Discord does with the acknowledgement of a press.
enum Ack {
    Never,
    /// Answers once the test releases it.
    Late,
    /// Refuses it, and then every followup.
    Refused,
}

struct StandIn {
    ack: Ack,
    release: Notify,
    asked: AtomicUsize,
    /// A DM with a cancel button is taken only once the test adds a permit.
    cancel_dms: Semaphore,
    /// Every layout sent to the DM is refused.
    refuse_layouts: AtomicBool,
    dms: Mutex<Vec<Outgoing>>,
    followups: Mutex<Vec<Outgoing>>,
}

fn has_cancel(msg: &Outgoing) -> bool {
    msg.buttons.iter().any(|b| b.custom_id == CANCEL)
}

impl StandIn {
    fn dms(&self) -> Vec<Outgoing> {
        self.dms.lock().unwrap().clone()
    }
    fn followups(&self) -> Vec<Outgoing> {
        self.followups.lock().unwrap().clone()
    }
    /// What the person was told, in the press's place or in the DM.
    fn said(&self, words: &str) -> bool {
        let all = [self.dms(), self.followups()].concat();
        all.iter().any(|m| m.text.contains(words))
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        assert_eq!(channel, DM);
        if has_cancel(&msg) {
            self.cancel_dms.acquire().await.unwrap().forget();
        }
        self.dms.lock().unwrap().push(msg);
        Ok(())
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        if self.refuse_layouts.load(Ordering::SeqCst) {
            return Err(LaidError::Refused("the stand-in takes no layout".into()));
        }
        self.send(channel, msg.plain)
            .await
            .map_err(LaidError::Failed)
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        match self.ack {
            Ack::Never => std::future::pending().await,
            Ack::Late => {
                self.release.notified().await;
                Ok(())
            }
            Ack::Refused => Err("the stand-in takes no acknowledgement".into()),
        }
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        if matches!(self.ack, Ack::Refused) {
            return Err("Unknown Webhook".into());
        }
        self.followups.lock().unwrap().push(msg);
        Ok(())
    }
}

struct NoModel;
impl Model for NoModel {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Err(ModelError::Failed("not used".into()))
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// Refuses a body with a digit its source does not hold.
struct NumberCheck;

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
        let unknown = |c: char| c.is_ascii_digit() && !d.source.contains(c);
        match d.body.chars().any(unknown) {
            true => Verdict::Refuse("元のメールにない数字があります".into()),
            false => Verdict::Pass,
        }
    }
}

// ---- the record ----

fn fresh_db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("press-before-stop-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn conn(path: &Path) -> Connection {
    store::open(path).unwrap()
}

/// Mail `n` with text `source`, its open matter, a draft written from it and the person's live
/// approval of the draft. Returns the approval's id.
fn approved(c: &Connection, n: u32, source: &str, body: &str) -> i64 {
    let detail = serde_json::json!({ "thread": format!("t{n}"), "from": ANN, "subject": "予定" });
    let recipients = serde_json::json!([ANN]).to_string();
    let when = "2026-12-20T09:40:00Z";
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', ?2, ?3, '2026-12-20T09:00:00Z')",
        params![
            format!("<m{n}@example.com>"),
            format!("Content-Type: text/plain; charset=utf-8\n\n{source}\n"),
            detail.to_string()
        ],
    )
    .unwrap();
    let mail = c.last_insert_rowid();
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', '予定', ?1, 'open', 'ai', '2026-12-20T09:00:00Z')",
        [mail],
    )
    .unwrap();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, ?3, 'v1', '2026-12-20T09:30:00Z')",
        params![c.last_insert_rowid(), body, recipients],
    )
    .unwrap();
    let draft = c.last_insert_rowid();
    c.execute(
        "INSERT INTO draft_source (account, draft_id, source_observation_id) VALUES (1, ?1, ?2)",
        params![draft, mail],
    )
    .unwrap();
    c.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
         VALUES (1, ?1, ?2, ?3, 'v1', 'discord_button', ?4)",
        params![draft, body, recipients, when],
    )
    .unwrap();
    let approval = c.last_insert_rowid();
    c.execute(
        "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, source_version, at)
         VALUES (1, ?1, 'bound', ?2, ?3, 'v1', ?4)",
        params![draft, body, recipients, when],
    )
    .unwrap();
    store::append(
        c,
        when.parse().unwrap(),
        "approval_bound",
        &approval.to_string(),
        &serde_json::json!({ "shown": c.last_insert_rowid() }).to_string(),
    )
    .unwrap();
    assert!(kureha::bot::approval::live(c, approval).unwrap());
    approval
}

fn count(path: &Path, sql: &str) -> i64 {
    conn(path).query_row(sql, [], |r| r.get(0)).unwrap()
}

fn sends(path: &Path) -> i64 {
    count(path, "SELECT count(*) FROM send")
}

fn control_dms(path: &Path, state: &str) -> i64 {
    count(
        path,
        &format!(
            "SELECT count(*) FROM event e JOIN notice n
             ON n.id = CAST(substr(e.detail, instr(e.detail, 'notice=') + 7) AS INTEGER)
             WHERE e.kind = 'send_control' AND n.state IN ({state})"
        ),
    )
}

/// How many sends a gate pass at `at` hands over.
fn delivered(path: &Path, at: Timestamp) -> usize {
    gate::dispatch_due(&conn(path), &DryRunSender, at)
        .unwrap()
        .iter()
        .filter(|d| matches!(d, Dispatched::Delivered(_)))
        .count()
}

fn after_the_window() -> Timestamp {
    Timestamp::now() + SignedDuration::from_mins(6)
}

// ---- the bot ----

/// The time cap is only a hang watchdog.
async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "watchdog: {what} not within 20 s"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn ended(task: JoinHandle<()>) {
    tokio::time::timeout(Duration::from_secs(20), task)
        .await
        .expect("watchdog: it never ended")
        .unwrap();
}

struct Running {
    bot: Bot<StandIn, NoModel>,
    discord: Arc<StandIn>,
    path: PathBuf,
    approval: i64,
}

/// A bot and one live approval with no send.
fn running(name: &str, ack: Ack) -> Running {
    let path = fresh_db(name);
    let approval = approved(&conn(&path), 1, "金曜はどうですか。", "金曜で結構です。");
    start(path, approval, ack)
}

fn start(path: PathBuf, approval: i64, ack: Ack) -> Running {
    let discord = Arc::new(StandIn {
        ack,
        release: Notify::new(),
        asked: AtomicUsize::new(0),
        cancel_dms: Semaphore::new(100),
        refuse_layouts: AtomicBool::new(false),
        dms: Mutex::default(),
        followups: Mutex::default(),
    });
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(600),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), NoModel, Arc::new(Quiet), events);
    Running {
        bot,
        discord,
        path,
        approval,
    }
}

impl Running {
    fn press(&self, custom_id: &str) -> JoinHandle<()> {
        self.bot.handle(Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id: 900,
                token: "interaction-token".into(),
            },
            custom_id: custom_id.into(),
        })
    }

    fn send_button(&self) -> String {
        format!("kureha:send:{}", self.approval)
    }

    async fn say(&self, text: &str) {
        ended(self.bot.handle(Incoming::Message {
            author: PERSON,
            guild: None,
            channel: DM,
            text: text.into(),
        }))
        .await;
    }

    async fn asked(&self, times: usize) {
        wait_for("the acknowledgement", || {
            self.discord.asked.load(Ordering::SeqCst) == times
        })
        .await;
    }
}

/// A press, then a stop and a resume, and only then Discord's answer to the acknowledgement.
async fn overtaken(r: &Running, button: &str) {
    let press = r.press(button);
    r.asked(1).await;
    r.say("停止").await;
    r.say("再開").await;
    r.discord.release.notify_one();
    ended(press).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_press_from_before_a_stop_numbers_nothing_after_the_resume() {
    let r = running("resumed", Ack::Late);
    overtaken(&r, &r.send_button()).await;
    assert_eq!(sends(&r.path), 0);
    assert!(r.discord.said(STOPPED_PRESS), "{:?}", r.discord.followups());

    // A second press, after the resume, sends.
    r.discord.release.notify_one();
    ended(r.press(&r.send_button())).await;
    assert_eq!(sends(&r.path), 1);
    assert!(r.discord.said(QUEUED));
    assert!(r.discord.followups().iter().any(has_cancel));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_anyway_press_from_before_a_stop_numbers_nothing_either() {
    let r = running("anyway", Ack::Late);
    overtaken(&r, &format!("kureha:send-anyway:{}:999", r.approval)).await;
    assert_eq!(sends(&r.path), 0);
    assert!(r.discord.said(STOPPED_PRESS));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_press_while_stopped_numbers_nothing_after_the_resume() {
    let r = running("while-stopped", Ack::Late);
    r.say("停止").await;
    let press = r.press(&r.send_button());
    r.asked(1).await;
    r.say("再開").await;
    r.discord.release.notify_one();
    ended(press).await;
    assert_eq!(sends(&r.path), 0);
    assert!(r.discord.said(STOPPED_PRESS));
}

/// A guard of what was so before kureha#309.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_press_overtaken_by_a_stop_that_still_holds_says_it_is_stopped() {
    let r = running("still-stopped", Ack::Late);
    let press = r.press(&r.send_button());
    r.asked(1).await;
    r.say("停止").await;
    r.discord.release.notify_one();
    ended(press).await;
    assert_eq!(sends(&r.path), 0);
    assert!(r.discord.said(CLOSED));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_acknowledgement_never_answered_ends_in_the_dm() {
    let r = running("never", Ack::Never);
    ended(r.press(&r.send_button())).await;
    assert_eq!(sends(&r.path), 1);
    wait_for("the DM with the cancel button", || {
        control_dms(&r.path, "'sent'") == 1
    })
    .await;
    let dms = r.discord.dms();
    assert!(dms.iter().any(|m| has_cancel(m)
        && m.text.starts_with(QUEUED)
        && m.buttons[0].label == CANCEL_LABEL));
    assert_eq!(delivered(&r.path, after_the_window()), 1);
}

/// Refused, not late: no test of kureha#309 alone, since the reply that failed sent the button to
/// the DM before too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_acknowledgement_numbers_and_sends_the_button_to_the_dm() {
    let r = running("refused", Ack::Refused);
    ended(r.press(&r.send_button())).await;
    assert_eq!(sends(&r.path), 1);
    wait_for("the DM with the cancel button", || {
        r.discord.dms().iter().any(has_cancel)
    })
    .await;
    assert!(r.discord.followups().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_undo_window_starts_with_the_dm_and_the_late_reply_has_no_button() {
    let r = running("held", Ack::Never);
    r.discord.cancel_dms.forget_permits(100);
    ended(r.press(&r.send_button())).await;
    let late = r.discord.followups();
    assert_eq!(late.len(), 1, "{late:?}");
    assert!(late[0].text.contains(ALREADY), "{late:?}");
    assert!(late[0].buttons.is_empty(), "{late:?}");
    assert_eq!(delivered(&r.path, after_the_window()), 0);

    r.discord.cancel_dms.add_permits(1);
    wait_for("the DM with the cancel button", || {
        control_dms(&r.path, "'sent'") == 1
    })
    .await;
    assert_eq!(delivered(&r.path, after_the_window()), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_warning_that_goes_to_the_dm_keeps_its_button() {
    let path = fresh_db("warning");
    let c = conn(&path);
    // Two past drafts whose digits are their sources', so that the check is admitted.
    for (n, source, body, minute) in [
        (101, "3 名でいかがですか。", "3 名で伺います。", 0),
        (102, "5 名はどうですか。", "5 名で結構です。", 10),
    ] {
        let at = "2026-12-20T10:00:00Z".parse::<Timestamp>().unwrap()
            + SignedDuration::from_mins(minute);
        let past = approved(&c, n, source, body);
        let Submitted::Queued { number, .. } = gate::submit(&c, past, at).unwrap() else {
            panic!("not queued");
        };
        gate::shown(&c, number, at).unwrap();
        assert_eq!(delivered(&path, at + SignedDuration::from_mins(5)), 1);
    }
    let approval = approved(&c, 1, "金曜の 3 時はどうですか。", "4 時に伺います。");
    let r = start(path, approval, Ack::Refused);
    r.bot
        .set_checks(Checks::new(vec![Arc::new(NumberCheck) as Arc<dyn Check>]));
    r.discord.refuse_layouts.store(true, Ordering::SeqCst);

    ended(r.press(&r.send_button())).await;
    let dms = r.discord.dms();
    let anyway = format!("kureha:send-anyway:{approval}:");
    assert!(
        dms.iter().any(|m| m
            .buttons
            .iter()
            .any(|b| b.label == ANYWAY_LABEL && b.custom_id.starts_with(&anyway))),
        "{dms:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_press_on_a_waiting_send_starts_no_new_window() {
    let path = fresh_db("second");
    let c = conn(&path);
    let approval = approved(&c, 1, "金曜はどうですか。", "金曜で結構です。");
    let t0 = Timestamp::now();
    let Submitted::Queued { number, .. } = gate::submit(&c, approval, t0).unwrap() else {
        panic!("not queued");
    };
    gate::shown(&c, number, t0).unwrap();
    let r = start(path, approval, Ack::Never);

    ended(r.press(&r.send_button())).await;
    let dms = r.discord.dms();
    assert!(
        dms.iter()
            .any(|m| has_cancel(m) && m.text.contains(ALREADY)),
        "{dms:?}"
    );
    assert_eq!(control_dms(&r.path, "'queued', 'sent', 'dropped'"), 0);
    assert_eq!(delivered(&r.path, t0 + SignedDuration::from_mins(5)), 1);
}
