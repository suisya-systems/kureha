//! kureha#176: the send gate runs the admitted checks of a send's kind on every path (the offer,
//! the press that numbers it, the claim before the sender), and counts per check the drafts it
//! refused and those of them the person then sent unchanged. Under "show only" a refused draft is
//! shown with a warning and a button that sends it anyway; at a higher step the refusal is hard.
//! All mail here is made up.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::checked::{self, Count};
use kureha::bot::checks::{Check, Checks, Mutator, Sample, Verdict};
use kureha::bot::gate::{
    self, Dispatched, Refused, Submitted, cancel, dispatch_due, dispatch_due_with, shown, submit,
    submit_with, tell_due,
};
use kureha::bot::sender::DryRunSender;
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError, Outgoing,
    forget,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ANN: &str = "ann@example.com";
const KIND: &str = "Mail/Reply/1/OriginalParty/no-attachment/no-link";
const PERSON: u64 = 7;
const NUMBER: &str = "数字";
const RESEND: &str = "再送";
const ANYWAY: &str = "警告を承知で送る";

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("checks-gate-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn conn(path: &Path) -> Connection {
    Connection::open(path).unwrap()
}

/// `minutes` after the start of these tests' day.
fn at(minutes: i64) -> Timestamp {
    "2026-12-20T10:00:00Z".parse::<Timestamp>().unwrap() + SignedDuration::from_mins(minutes)
}

// ---- the test checks ----

fn numbers(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|n| !n.is_empty())
        .collect()
}

/// Refuses a body with a number its source does not hold.
struct NumberCheck {
    name: &'static str,
    reason: String,
}

impl Check for NumberCheck {
    fn name(&self) -> &'static str {
        self.name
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
            Some(n) => Verdict::Refuse(format!("{n}{}", self.reason)),
            None => Verdict::Pass,
        }
    }
}

/// Refuses the body sent last in the thread.
struct ResendCheck;

impl Check for ResendCheck {
    fn name(&self) -> &'static str {
        RESEND
    }
    fn kind(&self) -> &str {
        KIND
    }
    fn catches(&self) -> &'static [Mutator] {
        &[Mutator::Resend]
    }
    fn judge(&self, d: &Sample) -> Verdict {
        if d.previous.as_ref() == Some(&d.body) {
            Verdict::Refuse("前回と同じ本文です".into())
        } else {
            Verdict::Pass
        }
    }
}

fn number_check() -> Arc<dyn Check> {
    Arc::new(NumberCheck {
        name: NUMBER,
        reason: " が元のメールにありません".into(),
    })
}

fn number() -> Checks {
    Checks::new(vec![number_check()])
}

fn resend() -> Checks {
    Checks::new(vec![Arc::new(ResendCheck)])
}

// ---- the record ----

/// Mail `n` of thread `thread` with text `source`, its open matter, a draft written from it and
/// the person's approval of the draft as it is. Returns (draft id, approval id).
fn approved(c: &Connection, n: u32, thread: &str, source: &str, body: &str) -> (i64, i64) {
    let detail = serde_json::json!({ "thread": thread, "from": ANN, "subject": "予定" });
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
        params![
            c.last_insert_rowid(),
            body,
            serde_json::json!([ANN]).to_string()
        ],
    )
    .unwrap();
    let draft = c.last_insert_rowid();
    c.execute(
        "INSERT INTO draft_source (account, draft_id, source_observation_id) VALUES (1, ?1, ?2)",
        params![draft, mail],
    )
    .unwrap();
    (draft, approve(c, draft, body))
}

/// The person's approval of `draft` with `body` (edited, when it is not the draft's), bound the
/// way `approval.rs` binds it.
fn approve(c: &Connection, draft: i64, body: &str) -> i64 {
    let when = "2026-12-20T09:40:00Z";
    c.execute(
        "UPDATE approval SET revoked_at = ?2 WHERE draft_id = ?1 AND revoked_at IS NULL",
        params![draft, when],
    )
    .unwrap();
    c.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
         SELECT 1, id, ?2, recipients, 'v1', 'screen', ?3 FROM draft WHERE id = ?1",
        params![draft, body, when],
    )
    .unwrap();
    let approval = c.last_insert_rowid();
    c.execute(
        "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, source_version, at)
         SELECT 1, id, 'bound', body, recipients, 'v1', ?2 FROM draft WHERE id = ?1",
        params![draft, when],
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

/// Sends `approval` with no check in the way: a real past draft.
fn went(c: &Connection, approval: i64, minute: i64) {
    let Submitted::Queued { number, .. } = submit(c, approval, at(minute)).unwrap() else {
        panic!("not queued");
    };
    shown(c, number, at(minute)).unwrap();
    assert_eq!(
        dispatch_due(c, &DryRunSender, at(minute + 5)).unwrap(),
        vec![Dispatched::Delivered(number)]
    );
}

/// Two past drafts whose numbers are their sources'.
fn past(c: &Connection) {
    let (_, a) = approved(c, 101, "p1", "3 名でいかがですか。", "3 名で伺います。");
    went(c, a, 0);
    let (_, a) = approved(c, 102, "p2", "14 時はどうですか。", "14 時で結構です。");
    went(c, a, 10);
}

/// A draft in a thread of its own whose number is not its source's.
fn refused_draft(c: &Connection, n: u32) -> (i64, i64) {
    approved(
        c,
        n,
        &format!("t{n}"),
        "金曜の 3 時はどうですか。",
        "4 時に伺います。",
    )
}

fn stage(c: &Connection, stage: &str) {
    c.execute(
        "INSERT INTO kind_stage (account, kind, stage, since) VALUES (1, ?1, ?2, ?3)
         ON CONFLICT (account, kind) DO UPDATE SET stage = ?2",
        params![KIND, stage, at(0).to_string()],
    )
    .unwrap();
}

fn warned(s: Submitted) -> Outgoing {
    match s {
        Submitted::Warned(msg) => msg,
        other => panic!("not warned: {other:?}"),
    }
}

fn queued(s: Submitted) -> i64 {
    match s {
        Submitted::Queued { number, .. } => number,
        other => panic!("not queued: {other:?}"),
    }
}

/// The event the message's one button, "send anyway" of `approval`, names.
fn event_of(msg: &Outgoing, approval: i64) -> i64 {
    assert_eq!(msg.buttons.len(), 1, "{msg:?}");
    assert_eq!(msg.buttons[0].label, ANYWAY);
    msg.buttons[0]
        .custom_id
        .strip_prefix(&format!("kureha:send-anyway:{approval}:"))
        .expect("the button names the approval")
        .parse()
        .unwrap()
}

fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// (refusals, false rejects) of the number check.
fn numbers_of(c: &Connection) -> (usize, usize) {
    let all = checked::counts(c, &number()).unwrap();
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].check, NUMBER);
    (all[0].refused, all[0].false_rejects)
}

/// Warned, sent anyway at `minute` and its cancel button shown; the send's number.
fn send_anyway(c: &Connection, checks: &Checks, approval: i64, minute: i64) -> i64 {
    let msg = warned(submit_with(c, checks, approval, None, at(minute)).unwrap());
    let event = event_of(&msg, approval);
    let number = queued(submit_with(c, checks, approval, Some(event), at(minute)).unwrap());
    shown(c, number, at(minute)).unwrap();
    number
}

#[test]
fn a_refused_draft_sent_unchanged_counts_as_a_false_reject() {
    let path = db("count");
    let mut c = conn(&path);
    past(&c);
    let checks = number();
    // A known check with no refusal is listed with zeros.
    assert_eq!(numbers_of(&c), (0, 0));

    // Refused, shown with a warning, and sent unchanged.
    let (_, a) = refused_draft(&c, 1);
    let msg = warned(submit_with(&c, &checks, a, None, at(100)).unwrap());
    assert!(msg.text.contains("検査「数字」"), "{}", msg.text);
    assert_eq!(numbers_of(&c), (1, 0));
    let n = send_anyway(&c, &checks, a, 101);
    // The same draft refused again is one refusal; a waiting send is no false reject yet.
    assert_eq!(numbers_of(&c), (1, 0));
    assert_eq!(
        dispatch_due_with(&c, &checks, &DryRunSender, at(106)).unwrap(),
        vec![Dispatched::Delivered(n)]
    );
    assert_eq!(numbers_of(&c), (1, 1));

    // The false reject does not put the check out of use. Cancelled: a refusal only.
    let (_, a) = refused_draft(&c, 2);
    let n = send_anyway(&c, &checks, a, 110);
    cancel(&c, n, at(111)).unwrap();
    assert_eq!(numbers_of(&c), (2, 1));

    // Edited after the refusal and then sent: a refusal only.
    let (d, a) = refused_draft(&c, 3);
    warned(submit_with(&c, &checks, a, None, at(120)).unwrap());
    let a = approve(&c, d, "3 時に伺います。");
    let n = queued(submit_with(&c, &checks, a, None, at(121)).unwrap());
    shown(&c, n, at(121)).unwrap();
    assert_eq!(
        dispatch_due_with(&c, &checks, &DryRunSender, at(126)).unwrap(),
        vec![Dispatched::Delivered(n)]
    );
    assert_eq!(numbers_of(&c), (3, 1));

    // Approved again unchanged, refused again, and sent: one refused draft, one false reject.
    let (d, a) = refused_draft(&c, 4);
    warned(submit_with(&c, &checks, a, None, at(130)).unwrap());
    let a = approve(&c, d, "4 時に伺います。");
    let n = send_anyway(&c, &checks, a, 131);
    assert_eq!(numbers_of(&c), (4, 1));
    assert_eq!(
        dispatch_due_with(&c, &checks, &DryRunSender, at(136)).unwrap(),
        vec![Dispatched::Delivered(n)]
    );
    assert_eq!(numbers_of(&c), (4, 2));
    assert_eq!(
        count(
            &c,
            "SELECT count(*) FROM event WHERE kind = 'check_refused'"
        ),
        5
    );

    // Forgetting the mails changes no number.
    for n in [1, 4] {
        forget::forget(
            &mut c,
            1,
            "mail",
            &format!("<m{n}@example.com>"),
            at(140 + n),
        )
        .unwrap();
    }
    assert_eq!(numbers_of(&c), (4, 2));

    // A check no longer known keeps its numbers, and what is printed is names and counts only.
    let all = checked::counts(&c, &Checks::program()).unwrap();
    assert_eq!(
        all,
        vec![Count {
            check: NUMBER.into(),
            refused: 4,
            false_rejects: 2
        }]
    );
    let text = checked::render(&all);
    assert!(
        text.ends_with("検査「数字」: 止めた 4 件、そのまま送られた 2 件\n"),
        "{text}"
    );
    assert!(!text.contains(ANN), "{text}");
    assert_eq!(checked::render(&[]), "検査の記録はまだありません。\n");
}

#[test]
fn the_events_hold_ids_and_the_checks_name_only() {
    let path = db("events");
    let c = conn(&path);
    past(&c);
    let (_, a) = refused_draft(&c, 1);
    let n = send_anyway(&c, &number(), a, 100);
    let rows: Vec<(String, String, String)> = c
        .prepare(
            "SELECT kind, \"ref\", detail FROM event
             WHERE kind IN ('check_refused', 'check_warned', 'send_over_refusal') ORDER BY id",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let refusal = format!("{{\"check\":\"数字\",\"first\":{a}}}");
    let on = |kind: &str, reference: String, detail: &str| {
        (kind.to_string(), reference, detail.to_string())
    };
    assert_eq!(
        rows,
        vec![
            on("check_refused", format!("approval@{a}"), &refusal),
            on(
                "check_warned",
                format!("approval@{a}"),
                "{\"checks\":[\"数字\"]}"
            ),
            on("send_over_refusal", format!("send@{n}"), &refusal),
        ]
    );
}

#[test]
fn a_check_with_no_whole_past_draft_is_not_admitted() {
    let path = db("no-past");
    let c = conn(&path);
    // Nothing was sent yet: the check stops nothing.
    let (_, a) = refused_draft(&c, 1);
    let n = queued(submit_with(&c, &number(), a, None, at(0)).unwrap());
    cancel(&c, n, at(0)).unwrap();
    // Sent drafts whose mails have expired are none either.
    past(&c);
    c.execute_batch(
        "UPDATE source_observation SET body = '', body_expired_at = '2026-12-20T12:00:00Z'
         WHERE source_ref LIKE '<m10%'",
    )
    .unwrap();
    let (_, a) = refused_draft(&c, 2);
    let n = queued(submit_with(&c, &number(), a, None, at(100)).unwrap());
    cancel(&c, n, at(100)).unwrap();
    assert_eq!(numbers_of(&c), (0, 0));

    // The check is in use again, and the draft's own mail has expired: it cannot be checked, so
    // it is not let through, and that is no refusal of the check's.
    let (_, a) = approved(&c, 103, "p3", "7 名ですか。", "7 名です。");
    went(&c, a, 110);
    let (_, a) = approved(&c, 3, "t3", "3 時はどうですか。", "3 時に伺います。");
    c.execute_batch(
        "UPDATE source_observation SET body = '', body_expired_at = '2026-12-20T12:00:00Z'
         WHERE source_ref = '<m3@example.com>'",
    )
    .unwrap();
    let msg = warned(submit_with(&c, &number(), a, None, at(120)).unwrap());
    assert!(
        msg.text
            .contains("元のメールの本文が残っていないため、確かめられません。"),
        "{}",
        msg.text
    );
    assert_eq!(numbers_of(&c), (0, 0));
}

#[test]
fn a_press_goes_over_the_checks_its_warning_named_and_no_other() {
    let path = db("named");
    let c = conn(&path);
    past(&c);
    let (_, a) = refused_draft(&c, 1);
    let event = event_of(
        &warned(submit_with(&c, &number(), a, None, at(100)).unwrap()),
        a,
    );
    // Another check refuses by the time of the press: a new warning names both.
    let other: Arc<dyn Check> = Arc::new(NumberCheck {
        name: "時刻",
        reason: String::new(),
    });
    let both = Checks::new(vec![number_check(), other]);
    let msg = warned(submit_with(&c, &both, a, Some(event), at(101)).unwrap());
    assert!(msg.text.contains("検査「数字」"), "{}", msg.text);
    assert!(msg.text.contains("検査「時刻」"), "{}", msg.text);
    // The warning of one approval does not send another.
    let (_, b) = refused_draft(&c, 2);
    warned(submit_with(&c, &number(), b, Some(event), at(102)).unwrap());
    assert_eq!(
        count(&c, "SELECT count(*) FROM send WHERE state = 'waiting'"),
        0
    );
    // Shown both, the person sends.
    let event = event_of(&msg, a);
    queued(submit_with(&c, &both, a, Some(event), at(103)).unwrap());
}

#[test]
fn a_higher_step_refuses_hard_and_an_absence_warns() {
    for step in ["delayed", "delegated"] {
        let path = db(&format!("hard-{step}"));
        let c = conn(&path);
        past(&c);
        let (_, a) = refused_draft(&c, 1);
        let event = event_of(
            &warned(submit_with(&c, &number(), a, None, at(100)).unwrap()),
            a,
        );
        stage(&c, step);
        for over in [None, Some(event)] {
            assert_eq!(
                submit_with(&c, &number(), a, over, at(101)).unwrap(),
                Submitted::Refused(Refused::Check),
                "{step}"
            );
        }
        assert_eq!(
            count(&c, "SELECT count(*) FROM send WHERE state = 'waiting'"),
            0
        );
        assert_eq!(numbers_of(&c), (1, 0));

        // Sent anyway under "show only"; the kind rises before the claim.
        stage(&c, "show_only");
        let n = queued(submit_with(&c, &number(), a, Some(event), at(102)).unwrap());
        shown(&c, n, at(102)).unwrap();
        stage(&c, step);
        assert_eq!(
            dispatch_due_with(&c, &number(), &DryRunSender, at(107)).unwrap(),
            vec![Dispatched::Cancelled(n, Refused::Check)],
            "{step}"
        );
        let told = tell_due(&c, at(108)).unwrap();
        assert_eq!(told.len(), 1);
        assert!(told[0].1.contains("検査が止めました。"), "{}", told[0].1);

        // While an absence is current every kind acts at "show only".
        c.execute(
            "INSERT INTO absence (account, starts_at, written_by) VALUES (1, ?1, 'person')",
            [at(110).to_string()],
        )
        .unwrap();
        warned(submit_with(&c, &number(), a, None, at(111)).unwrap());
    }
}

#[test]
fn a_warning_names_every_check_within_one_message() {
    let path = db("budget");
    let c = conn(&path);
    past(&c);
    let (_, a) = refused_draft(&c, 1);
    let (mut with_reasons, mut names_only, mut no_button) = (0, 0, 0);
    for n in 1..=30 {
        let names: Vec<&'static str> = (0..n)
            .map(|i| &*format!("{i:03}{}", "名".repeat(80)).leak())
            .collect();
        let checks = Checks::new(
            names
                .iter()
                .map(|name| {
                    Arc::new(NumberCheck {
                        name,
                        reason: "理由[".repeat(200),
                    }) as Arc<dyn Check>
                })
                .collect(),
        );
        let before = count(&c, "SELECT count(*) FROM event WHERE kind = 'check_warned'");
        let msg = warned(submit_with(&c, &checks, a, None, at(100)).unwrap());
        let after = count(&c, "SELECT count(*) FROM event WHERE kind = 'check_warned'");
        assert!(msg.text.chars().count() <= 2000, "{n} checks");
        assert!(msg.text.contains("宛先: "), "{n} checks: {}", msg.text);
        if msg.buttons.is_empty() {
            no_button += 1;
            assert_eq!(after, before);
            assert!(msg.text.contains("ここに表示しきれない"), "{}", msg.text);
            continue;
        }
        assert_eq!(after, before + 1);
        for name in &names {
            assert!(msg.text.contains(&format!("検査「{name}」")), "{n} checks");
        }
        if msg.text.contains("理由") {
            with_reasons += 1;
        } else {
            names_only += 1;
            assert!(!msg.text.contains('…'), "{}", msg.text);
        }
    }
    assert!(
        with_reasons > 0 && names_only > 0 && no_button > 0,
        "{with_reasons} {names_only} {no_button}"
    );
    assert_eq!(
        count(&c, "SELECT count(*) FROM send WHERE state = 'waiting'"),
        0
    );
}

// ---- the running bot ----

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<Outgoing>>,
    followups: Mutex<Vec<Outgoing>>,
}

impl StandIn {
    /// The DMs sent since the last call.
    async fn take(&self) -> Vec<Outgoing> {
        tokio::time::sleep(Duration::from_millis(300)).await;
        std::mem::take(&mut self.sent.lock().unwrap())
    }
    fn answer(&self) -> Outgoing {
        self.followups.lock().unwrap().pop().expect("an answer")
    }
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
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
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

fn make_bot(path: &Path, checks: Checks) -> (Bot<StandIn, NoModel>, Arc<StandIn>) {
    let discord = Arc::new(StandIn::default());
    let bot = Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        NoModel,
        Arc::new(Quiet),
        Arc::new(EventLog::open(path).unwrap()),
    );
    bot.set_checks(checks);
    (bot, discord)
}

fn press(id: u64, custom_id: &str) -> Incoming {
    Incoming::Button {
        author: PERSON,
        guild: None,
        channel: 1000 + PERSON,
        interaction: InteractionRef {
            id,
            token: "token".into(),
        },
        custom_id: custom_id.into(),
    }
}

#[tokio::test]
async fn the_bot_warns_at_the_offer_and_at_the_press() {
    let path = db("bot");
    let c = conn(&path);
    past(&c);
    let (_, a) = refused_draft(&c, 1);
    let (bot, discord) = make_bot(&path, number());

    // The offer carries the warning, not the plain button.
    gate::pass(&bot, true).await;
    let dms = discord.take().await;
    assert_eq!(dms.len(), 1, "{dms:?}");
    let text = &dms[0].text;
    assert!(
        text.starts_with(
            "この返信には検査の警告があります。内容を確かめてから決めてください。\n\
             ・検査「数字」: 4 が元のメールにありません\n「警告を承知で送る」を押すと"
        ),
        "{text}"
    );
    assert!(text.contains(ANN), "{text}");
    event_of(&dms[0], a);
    assert_eq!(numbers_of(&c), (1, 0));

    // An old plain button answers with the warning too, and numbers nothing.
    let sends = "SELECT count(*) FROM send WHERE state = 'waiting'";
    bot.handle(press(1, &format!("kureha:send:{a}")))
        .await
        .unwrap();
    let answer = discord.answer();
    event_of(&answer, a);
    assert_eq!(count(&c, sends), 0);

    // "Send anyway" numbers it, and its answer carries the cancel button.
    bot.handle(press(2, &dms[0].buttons[0].custom_id))
        .await
        .unwrap();
    let answer = discord.answer();
    assert!(answer.text.contains("を受け付けました"), "{}", answer.text);
    assert_eq!(answer.buttons[0].label, "取り消す");
    assert_eq!(count(&c, sends), 1);

    // At a higher step the offer is a refusal that names the check, with no button.
    let (_, b) = refused_draft(&c, 2);
    stage(&c, "delayed");
    gate::pass(&bot, false).await;
    let dms = discord.take().await;
    assert_eq!(dms.len(), 1, "{dms:?}");
    assert!(
        dms[0].text.starts_with(
            "この返信は送信にできません: 検査が止めました。\n・検査「数字」: 4 が元のメールにありません\n"
        ),
        "{}",
        dms[0].text
    );
    assert!(dms[0].buttons.is_empty(), "{dms:?}");
    bot.handle(press(3, &format!("kureha:send:{b}")))
        .await
        .unwrap();
    let answer = discord.answer();
    assert_eq!(
        answer.text,
        "この返信は送信にできません: 検査が止めました。"
    );
}

#[tokio::test]
async fn a_check_that_refuses_only_at_the_claim_cancels_and_is_offered_again() {
    let path = db("claim");
    let c = conn(&path);
    // Two past replies in the thread, so the check of a resend has what to be tried on.
    let (_, a) = approved(&c, 1, "t", "いつがよいですか。", "金曜でお願いします。");
    went(&c, a, 0);
    let (_, a) = approved(&c, 2, "t", "場所はどこですか。", "駅前でお願いします。");
    went(&c, a, 10);
    // Two mails of the thread answered with the same words: neither was sent before.
    let same = "承知しました。";
    let (_, a3) = approved(&c, 3, "t", "では金曜に。", same);
    let (_, a4) = approved(&c, 4, "t", "では駅前で。", same);
    let (bot, discord) = make_bot(&path, resend());
    gate::pass(&bot, true).await;
    let dms = discord.take().await;
    assert_eq!(dms.len(), 2, "{dms:?}");
    assert!(dms.iter().all(|m| m.buttons[0].label == "送る"), "{dms:?}");

    let n3 = queued(submit_with(&c, &resend(), a3, None, at(100)).unwrap());
    shown(&c, n3, at(100)).unwrap();
    let n4 = queued(submit_with(&c, &resend(), a4, None, at(100)).unwrap());
    shown(&c, n4, at(100)).unwrap();
    // The first one goes, and with that the second is last time's draft again.
    assert_eq!(
        dispatch_due_with(&c, &resend(), &DryRunSender, at(105)).unwrap(),
        vec![
            Dispatched::Delivered(n3),
            Dispatched::Cancelled(n4, Refused::Check)
        ]
    );
    assert_eq!(
        checked::counts(&c, &resend()).unwrap(),
        vec![Count {
            check: RESEND.into(),
            refused: 1,
            false_rejects: 0
        }]
    );

    // It is offered again, once, with the warning.
    gate::pass(&bot, false).await;
    let dms = discord.take().await;
    let offers: Vec<_> = dms.iter().filter(|m| !m.buttons.is_empty()).collect();
    assert_eq!(offers.len(), 1, "{dms:?}");
    event_of(offers[0], a4);
    assert!(
        dms.iter()
            .any(|m| m.text.contains(&format!("送信 #{n4} は取り消しました"))),
        "{dms:?}"
    );
    gate::pass(&bot, false).await;
    assert!(discord.take().await.is_empty());

    // Sent anyway it gets a new number, and the claim lets it go.
    let event = event_of(offers[0], a4);
    let n5 = queued(submit_with(&c, &resend(), a4, Some(event), at(120)).unwrap());
    assert!(n5 > n4);
    shown(&c, n5, at(120)).unwrap();
    assert_eq!(
        submit_with(&c, &resend(), a4, Some(event), at(121)).unwrap(),
        Submitted::Already {
            number: n5,
            waiting: true
        }
    );
    assert_eq!(
        dispatch_due_with(&c, &resend(), &DryRunSender, at(125)).unwrap(),
        vec![Dispatched::Delivered(n5)]
    );
    assert_eq!(
        checked::counts(&c, &resend()).unwrap()[0].false_rejects,
        1,
        "the false reject"
    );
}
