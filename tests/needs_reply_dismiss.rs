//! kureha#229: the person says by one press that a mail needs no reply. It leaves the list, its
//! draft is not offered again, an approval of it is revoked and a send still waiting is cancelled,
//! all in one transaction, and the act is one event with ids only. The button is on the draft's DM
//! and on the DM that says no draft could be made. All mail here is made up.

use jiff::Timestamp;
use kureha::bot::needs_reply::{self, Settings};
use kureha::bot::{Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError};
use kureha::bot::{Button, Incoming, Outgoing};
use kureha::bot::{approval, gate, text};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 7;
const DM: u64 = 1000 + PERSON;
const ANN: &str = "ann@example.com";
const ME: &str = "me@example.com";
const LABEL: &str = "返信不要にする";
const DISMISSED: &str = "needs_reply_dismissed";

fn now() -> Timestamp {
    "2026-12-20T12:00:00Z".parse().unwrap()
}

// ---- the record ----

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dismiss-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn conn(path: &Path) -> Connection {
    Connection::open(path).unwrap()
}

/// A mail of `thread` from Ann at `hour` o'clock; returns its row id.
fn mail(path: &Path, thread: &str, subject: &str, hour: u32) -> i64 {
    let c = conn(path);
    let at = format!("2026-12-20T{hour:02}:00:00Z");
    let detail = serde_json::json!({"thread": thread, "from": ANN, "subject": subject, "date": at});
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', 'Can we meet?', ?2, ?3)",
        params![
            format!("<{thread}-{hour}@example.com>"),
            detail.to_string(),
            at
        ],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// An open matter for mail row `row`, judged as the needs-reply pass judges it.
fn matter(path: &Path, row: i64, summary: &str) -> i64 {
    let c = conn(path);
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', ?1, ?2, 'open', 'ai', '2026-12-20T11:00:00Z')",
        params![summary, row],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    store::append(
        &c,
        now(),
        needs_reply::JUDGED,
        &format!("mail-row@{row}"),
        &format!("outcome=yes handed={row}"),
    )
    .unwrap();
    id
}

fn draft(path: &Path, matter: i64, body: &str) -> i64 {
    let c = conn(path);
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, ?3, 'v1', '2026-12-20T11:30:00Z')",
        params![matter, body, serde_json::json!([ANN]).to_string()],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// A mail, its open matter and a draft; returns the matter's and the draft's id.
fn drafted(path: &Path, thread: &str, subject: &str, body: &str) -> (i64, i64) {
    let m = matter(path, mail(path, thread, subject, 9), subject);
    (m, draft(path, m, body))
}

fn state(path: &Path, matter: i64) -> (String, bool) {
    conn(path)
        .query_row(
            "SELECT state, closed_at IS NOT NULL FROM matter WHERE id = ?1",
            [matter],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

/// The matters the morning list would name.
fn listed(path: &Path) -> Vec<i64> {
    needs_reply::open_matters(&conn(path), 1)
        .unwrap()
        .iter()
        .map(|o| o.matter)
        .collect()
}

fn events(path: &Path, kind: &str) -> Vec<(String, String)> {
    let c = conn(path);
    let mut s = c
        .prepare("SELECT \"ref\", detail FROM event WHERE kind = ?1 ORDER BY id")
        .unwrap();
    s.query_map([kind], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// Whether approval `id` was revoked, and the state and result of its one send.
fn approval_and_send(path: &Path, id: i64) -> (bool, String, Option<String>) {
    conn(path)
        .query_row(
            "SELECT a.revoked_at IS NOT NULL, s.state, s.result
             FROM approval a JOIN send s ON s.approval_id = a.id WHERE a.id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
}

// ---- a stand-in Discord and model ----

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<Outgoing>>,
    answers: Mutex<Vec<String>>,
    /// Every send fails while it is set.
    down: AtomicBool,
}

impl StandIn {
    fn sent(&self) -> Vec<Outgoing> {
        self.sent.lock().unwrap().clone()
    }
    fn answers(&self) -> Vec<String> {
        self.answers.lock().unwrap().clone()
    }
    /// The DM whose text holds `text`, once it was sent.
    async fn dm(&self, text: &str) -> Outgoing {
        let find = || self.sent().into_iter().find(|m| m.text.contains(text));
        until(|| find().is_some()).await;
        find().unwrap()
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        if self.down.load(Ordering::SeqCst) {
            return Err("discord is down".into());
        }
        assert_eq!(channel, DM);
        self.sent.lock().unwrap().push(msg);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.answers.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.answers.lock().unwrap().push(msg.text);
        Ok(())
    }
}

/// A model whose every answer is no draft. With a path, the person dismisses every open matter of
/// that record while it is asked.
struct Unreadable(Option<PathBuf>);
impl Model for Unreadable {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        if let Some(path) = &self.0 {
            conn(path)
                .execute(
                    "UPDATE matter SET state = 'dropped' WHERE state = 'open'",
                    [],
                )
                .unwrap();
        }
        Ok("not a draft".to_string())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

fn make_bot(path: &Path) -> (Bot<StandIn, Unreadable>, Arc<StandIn>) {
    bot_with(path, Unreadable(None))
}

fn bot_with(path: &Path, model: Unreadable) -> (Bot<StandIn, Unreadable>, Arc<StandIn>) {
    let discord = Arc::new(StandIn::default());
    let events = Arc::new(EventLog::open(path).unwrap());
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::with_events(config, discord.clone(), model, Arc::new(Quiet), events);
    (bot, discord)
}

/// Waits (watchdog 10 s) until `f` holds.
async fn until(mut f: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(10), "waited too long");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn button<'a>(msg: &'a Outgoing, label: &str) -> &'a Button {
    msg.buttons
        .iter()
        .find(|b| b.label == label)
        .unwrap_or_else(|| panic!("no button {label}: {msg:?}"))
}

fn press_by(author: u64, guild: Option<u64>, id: u64, button: &Button) -> Incoming {
    Incoming::Button {
        author,
        guild,
        channel: DM,
        interaction: InteractionRef {
            id,
            token: "tok".to_string(),
        },
        custom_id: button.custom_id.clone(),
    }
}

fn press(id: u64, button: &Button) -> Incoming {
    press_by(PERSON, None, id, button)
}

/// Every line of an answer is a fixed text of the one table, so in the person's language.
fn assert_fixed(answer: &str) {
    for line in answer.lines() {
        assert!(text::is_from_table(line), "{line}");
    }
}

// ---- the tests ----

#[tokio::test]
async fn a_dismissed_mail_leaves_the_list_and_its_draft_is_not_offered_again() {
    let path = db("declared");
    let (wrong, wrong_draft) = drafted(&path, "t1", "Newsletter", "Thank you for the letter.");
    let (kept, _) = drafted(&path, "t2", "Meeting", "Yes, let us meet.");
    assert_eq!(listed(&path).len(), 2);

    // The start offers both drafts; each DM carries the button beside those it had.
    let (bot, discord) = make_bot(&path);
    let page = tokio::spawn(approval::run(bot.clone(), path.clone()));
    let dm = discord.dm("Thank you for the letter.").await;
    discord.dm("Yes, let us meet.").await;
    button(&dm, "このまま承認");
    button(&dm, "画面で直して承認");
    bot.handle(press(50, button(&dm, LABEL))).await.unwrap();

    let answers = discord.answers();
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert!(
        answers[0].starts_with("返信不要にしました。"),
        "{answers:?}"
    );
    assert_fixed(&answers[0]);

    // Off the list; the other mail stays. The act is one event with ids only.
    assert_eq!(state(&path, wrong), ("dropped".to_string(), true));
    assert_eq!(state(&path, kept), ("open".to_string(), false));
    assert_eq!(listed(&path), [kept]);
    assert_eq!(
        events(&path, DISMISSED),
        [(
            format!("matter@{wrong}"),
            format!("draft={wrong_draft} revoked= cancelled=")
        )]
    );

    // Approving from the old DM does nothing any more.
    bot.handle(press(51, button(&dm, "このまま承認")))
        .await
        .unwrap();
    let approvals: i64 = conn(&path)
        .query_row("SELECT count(*) FROM approval", [], |r| r.get(0))
        .unwrap();
    assert_eq!(approvals, 0);
    page.abort();

    // The next start offers only a draft no DM of which Discord accepted: drafts are offered
    // oldest first, so the dismissed one and the already accepted one would have come before it.
    drafted(&path, "t3", "Lunch", "Yes, lunch.");
    let (bot, discord) = make_bot(&path);
    let page = tokio::spawn(approval::run(bot.clone(), path.clone()));
    discord.dm("Yes, lunch.").await;
    let sent = discord.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    page.abort();
}

/// Offers `drafted`'s draft, approves it by the DM's button and numbers its send; returns the
/// DM and the approval's id.
async fn approved_and_waiting(
    bot: &Bot<StandIn, Unreadable>,
    discord: &StandIn,
    path: &Path,
    draft: i64,
    body: &str,
) -> (Outgoing, i64) {
    assert!(approval::offer(bot, draft).await.unwrap());
    let dm = discord.dm(body).await;
    let interaction = 100 + draft as u64;
    bot.handle(press(interaction, button(&dm, "このまま承認")))
        .await
        .unwrap();
    let c = conn(path);
    let id: i64 = c
        .query_row(
            "SELECT id FROM approval WHERE draft_id = ?1",
            [draft],
            |r| r.get(0),
        )
        .unwrap();
    assert!(approval::live(&c, id).unwrap());
    let queued = gate::submit(&c, id, now()).unwrap();
    assert!(
        matches!(queued, gate::Submitted::Queued { .. }),
        "{queued:?}"
    );
    (dm, id)
}

#[tokio::test]
async fn a_dismissal_revokes_the_approval_and_cancels_the_waiting_send() {
    let path = db("approved");
    let (m, d) = drafted(&path, "t1", "Settled by phone", "Let us talk soon.");
    let (_, other) = drafted(&path, "t2", "Meeting", "Yes, let us meet.");
    let (bot, discord) = make_bot(&path);
    let (dm, a) = approved_and_waiting(&bot, &discord, &path, d, "Let us talk soon.").await;
    let (_, b) = approved_and_waiting(&bot, &discord, &path, other, "Yes, let us meet.").await;
    let waiting = (false, "waiting".to_string(), None);
    assert_eq!(approval_and_send(&path, a), waiting);

    // One transaction: when its last write fails, nothing of it is left, and the answer says so.
    conn(&path)
        .execute_batch(&format!(
            "CREATE TRIGGER refuse BEFORE INSERT ON event WHEN NEW.kind = '{DISMISSED}'
             BEGIN SELECT RAISE(ABORT, 'refused'); END;"
        ))
        .unwrap();
    bot.handle(press(50, button(&dm, LABEL))).await.unwrap();
    assert_eq!(state(&path, m), ("open".to_string(), false));
    assert_eq!(approval_and_send(&path, a), waiting);
    assert!(events(&path, "send_cancelled").is_empty());
    let answer = discord.answers().pop().unwrap();
    assert!(answer.contains("返信不要にしていません"), "{answer}");
    assert_fixed(&answer);
    conn(&path).execute_batch("DROP TRIGGER refuse;").unwrap();

    bot.handle(press(51, button(&dm, LABEL))).await.unwrap();
    assert_eq!(state(&path, m), ("dropped".to_string(), true));
    assert_eq!(
        approval_and_send(&path, a),
        (true, "cancelled".to_string(), Some("person".to_string()))
    );
    assert_eq!(
        events(&path, "send_cancelled"),
        [("send@1".to_string(), "by=person".to_string())]
    );
    assert_eq!(
        events(&path, DISMISSED),
        [(
            format!("matter@{m}"),
            format!("draft={d} revoked={a} cancelled=1")
        )]
    );
    let answer = discord.answers().pop().unwrap();
    assert!(answer.contains("送信 #1 を取り消しました"), "{answer}");
    assert_fixed(&answer);
    // Another mail's approval and send are not touched.
    assert_eq!(approval_and_send(&path, b), waiting);
}

#[tokio::test]
async fn the_same_press_twice_is_one_record() {
    let path = db("twice");
    let (m, d) = drafted(&path, "t1", "Newsletter", "Thank you for the letter.");
    let (bot, discord) = make_bot(&path);
    assert!(approval::offer(&bot, d).await.unwrap());
    let dm = discord.dm("Thank you for the letter.").await;
    bot.handle(press(50, button(&dm, LABEL))).await.unwrap();
    let closed = |path: &Path| -> String {
        conn(path)
            .query_row("SELECT closed_at FROM matter WHERE id = ?1", [m], |r| {
                r.get(0)
            })
            .unwrap()
    };
    let at = closed(&path);
    // The same interaction again, and a later press.
    for id in [50, 51] {
        bot.handle(press(id, button(&dm, LABEL))).await.unwrap();
        let answer = discord.answers().pop().unwrap();
        assert_eq!(answer, "このメールは、もう返信不要にしてあります。");
        assert_fixed(&answer);
    }
    assert_eq!(events(&path, DISMISSED).len(), 1);
    assert_eq!(closed(&path), at);

    // A mail the person answered meanwhile is not dismissed.
    let (m, d) = drafted(&path, "t2", "Meeting", "Yes, let us meet.");
    assert!(approval::offer(&bot, d).await.unwrap());
    let dm = discord.dm("Yes, let us meet.").await;
    conn(&path)
        .execute(
            "UPDATE matter SET state = 'done', closed_at = '2026-12-20T12:00:00Z' WHERE id = ?1",
            [m],
        )
        .unwrap();
    bot.handle(press(52, button(&dm, LABEL))).await.unwrap();
    assert_eq!(state(&path, m).0, "done");
    assert_eq!(events(&path, DISMISSED).len(), 1);
    assert_fixed(&discord.answers().pop().unwrap());
}

#[tokio::test]
async fn a_matter_with_no_draft_is_dismissed_from_the_dm_that_says_so() {
    let path = db("no-draft");
    let first = matter(&path, mail(&path, "t1", "Odd mail", 9), "Odd mail");
    let (bot, discord) = make_bot(&path);
    assert_eq!(bot.draft_matters().await.unwrap().told, 1);
    let dm = discord.dm("件名: Odd mail").await;
    assert_eq!(dm.buttons.len(), 1, "{dm:?}");
    bot.handle(press(50, button(&dm, LABEL))).await.unwrap();
    assert_eq!(state(&path, first).0, "dropped");
    assert!(listed(&path).is_empty());
    assert_eq!(
        events(&path, DISMISSED),
        [(
            format!("matter@{first}"),
            "draft=none revoked= cancelled=".to_string()
        )]
    );

    // A DM Discord did not take before the bot ended is sent again at the start, button and all.
    let second = matter(&path, mail(&path, "t2", "Late mail", 10), "Late mail");
    discord.down.store(true, Ordering::SeqCst);
    assert_eq!(bot.draft_matters().await.unwrap().told, 1);
    drop(bot);
    let (bot, discord) = make_bot(&path);
    let mut c = store::open(&path).unwrap();
    assert_eq!(bot.resend_queued(&mut c).await.unwrap(), Some(1));
    let dm = discord.dm("件名: Late mail").await;
    bot.handle(press(51, button(&dm, LABEL))).await.unwrap();
    assert_eq!(state(&path, second).0, "dropped");
}

#[tokio::test]
async fn a_refusal_that_comes_after_the_dismissal_is_not_told() {
    let path = db("late-refusal");
    matter(&path, mail(&path, "t1", "Odd mail", 9), "Odd mail");
    let (bot, _) = bot_with(&path, Unreadable(Some(path.clone())));
    let pass = bot.draft_matters().await.unwrap();
    assert_eq!((pass.asked, pass.told), (1, 0));
    assert!(events(&path, "draft_refused").is_empty());
    let notices: i64 = conn(&path)
        .query_row("SELECT count(*) FROM notice", [], |r| r.get(0))
        .unwrap();
    assert_eq!(notices, 0);
}

#[tokio::test]
async fn only_the_persons_own_press_dismisses() {
    let path = db("others");
    let (m, d) = drafted(&path, "t1", "Newsletter", "Thank you for the letter.");
    let (bot, discord) = make_bot(&path);
    assert!(approval::offer(&bot, d).await.unwrap());
    let dm = discord.dm("Thank you for the letter.").await;
    let b = button(&dm, LABEL);
    for ev in [press_by(8, None, 50, b), press_by(PERSON, Some(3), 51, b)] {
        bot.handle(ev).await.unwrap();
    }
    assert!(discord.answers().is_empty());
    assert_eq!(state(&path, m).0, "open");
    assert!(events(&path, DISMISSED).is_empty());
    // The person's own does, also while kureha is stopped.
    bot.children().set_open(false);
    bot.handle(press(52, b)).await.unwrap();
    assert_eq!(state(&path, m).0, "dropped");
}

#[tokio::test]
async fn a_newer_mail_in_the_thread_is_judged_again() {
    let path = db("newer");
    let (m, d) = drafted(&path, "t1", "Newsletter", "Thank you for the letter.");
    let (bot, discord) = make_bot(&path);
    assert!(approval::offer(&bot, d).await.unwrap());
    let dm = discord.dm("Thank you for the letter.").await;
    bot.handle(press(50, button(&dm, LABEL))).await.unwrap();

    let log = EventLog::open(&path).unwrap();
    let settings = Settings {
        self_addrs: vec![ME.to_string()],
        model: Some("m1".to_string()),
    };
    let yes = |_: String| async { Ok(r#"{"needs_reply": true}"#.to_string()) };
    // The dismissed mail itself is not asked about again.
    let report = needs_reply::judge_new_mail(&log, &settings, now(), yes)
        .await
        .unwrap();
    assert_eq!((report.asked, report.matters), (0, 0));

    let newer = mail(&path, "t1", "Re: Newsletter", 11);
    let report = needs_reply::judge_new_mail(&log, &settings, now(), yes)
        .await
        .unwrap();
    assert_eq!((report.asked, report.matters), (1, 1));
    let (again, row): (i64, i64) = conn(&path)
        .query_row(
            "SELECT id, source_observation_id FROM matter WHERE state = 'open'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_ne!(again, m);
    assert_eq!(row, newer);
    assert_eq!(listed(&path), [again]);
}
