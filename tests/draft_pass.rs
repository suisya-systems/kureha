//! kureha#140: the running bot starts one executor for each new `needs_reply` matter, through the
//! bot's model path (gate, day's count, money caps), stores the draft and offers it to the person
//! by #104's DM. A draft that cannot be made is told to the person once per matter and outcome,
//! as a queued notice. The selection cases the review of #100 named are held here too. All mail
//! here is made up.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::awaited;
use kureha::bot::draft::{self, Provider, Refused};
use kureha::bot::money::{Price, Priced};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, InteractionRef, Log, Model, ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 7;
const DM: u64 = 1000 + PERSON;
const ANN: &str = "ann@example.com";
const HEAD: &str =
    "返信の下書きです。内容を確かめて、承認してください（承認しても、まだ何も送られません）。";

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("draft-pass-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn conn(path: &Path) -> Connection {
    Connection::open(path).unwrap()
}

/// One version of a mail message; returns its row id.
#[allow(clippy::too_many_arguments)]
fn mail_row(
    c: &Connection,
    account: i64,
    source: &str,
    source_ref: &str,
    version: &str,
    thread: &str,
    subject: &str,
    body: &str,
    hour: u32,
) -> i64 {
    let detail = serde_json::json!({
        "thread": thread,
        "from": ANN,
        "subject": subject,
        "date": format!("2026-12-20T{hour:02}:00:00Z"),
    })
    .to_string();
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            account,
            source,
            source_ref,
            version,
            body,
            detail,
            format!("2026-12-20T{hour:02}:00:00Z")
        ],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn mail(
    c: &Connection,
    source_ref: &str,
    thread: &str,
    subject: &str,
    body: &str,
    hour: u32,
) -> i64 {
    mail_row(
        c,
        1,
        "mail",
        source_ref,
        &format!("v-{source_ref}"),
        thread,
        subject,
        body,
        hour,
    )
}

fn matter(c: &Connection, row: i64, summary: &str) -> i64 {
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', ?1, ?2, 'open', 'ai', '2026-12-20T12:00:00Z')",
        params![summary, row],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn expire(c: &Connection, row: i64) {
    c.execute(
        "UPDATE source_observation SET body = '', body_expired_at = '2026-12-20T13:00:00Z'
         WHERE id = ?1",
        [row],
    )
    .unwrap();
}

fn forget(c: &Connection, row: i64) {
    let (source, source_ref, version): (String, String, String) = c
        .query_row(
            "SELECT source, source_ref, version FROM source_observation WHERE id = ?1",
            [row],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    c.execute(
        "INSERT INTO deleted (account, at, source_table, source_id, source, source_ref, version)
         VALUES (1, '2026-12-20T13:00:00Z', 'source_observation', ?1, ?2, ?3, ?4)",
        params![row, source, source_ref, version],
    )
    .unwrap();
}

fn count(path: &Path, sql: &str) -> i64 {
    conn(path).query_row(sql, [], |r| r.get(0)).unwrap()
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

fn notices(path: &Path) -> Vec<(String, String)> {
    let c = conn(path);
    let mut s = c
        .prepare("SELECT state, body FROM notice ORDER BY id")
        .unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

// ---- a stand-in Discord and a scripted model ----

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<(u64, Outgoing)>>,
    /// How many of the next sends fail.
    fail_sends: AtomicUsize,
}

impl StandIn {
    fn sent(&self) -> Vec<(u64, Outgoing)> {
        self.sent.lock().unwrap().clone()
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        #[allow(deprecated)]
        let failing = self
            .fail_sends
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if failing {
            return Err("discord is down".into());
        }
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
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
}

type Answer = dyn Fn(&str) -> Result<String, ModelError> + Send + Sync;

/// A model whose answer depends on the prompt; it keeps every prompt it was asked.
#[derive(Clone)]
struct Script {
    answer: Arc<Mutex<Arc<Answer>>>,
    prompts: Arc<Mutex<Vec<String>>>,
}

impl Script {
    fn new(answer: impl Fn(&str) -> Result<String, ModelError> + Send + Sync + 'static) -> Self {
        Script {
            answer: Arc::new(Mutex::new(Arc::new(answer))),
            prompts: Arc::new(Mutex::new(Vec::new())),
        }
    }
    fn set(&self, answer: impl Fn(&str) -> Result<String, ModelError> + Send + Sync + 'static) {
        *self.answer.lock().unwrap() = Arc::new(answer);
    }
    fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }
}

impl Model for Script {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.prompts.lock().unwrap().push(prompt.clone());
        let answer = self.answer.lock().unwrap().clone();
        answer(&prompt)
    }
}

fn body(text: &str) -> Result<String, ModelError> {
    Ok(serde_json::json!({ "body": text }).to_string())
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

fn make_bot<M: Model>(path: &Path, model: M) -> (Bot<StandIn, M>, Arc<StandIn>) {
    let discord = Arc::new(StandIn::default());
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        model,
        Arc::new(Quiet),
        events,
    );
    bot.set_handover_model(Some("m1".to_string()));
    (bot, discord)
}

/// Lets the outbox's sender run (the clock is paused, so this also moves it on).
async fn settle(wait: Duration) {
    tokio::time::sleep(wait).await;
}

fn texts(discord: &StandIn) -> Vec<String> {
    discord.sent().into_iter().map(|(_, m)| m.text).collect()
}

// ---- the tests ----

#[tokio::test(start_paused = true)]
async fn a_new_matter_gets_one_draft_offered_to_the_person() {
    let path = db("offered");
    let m = {
        let c = conn(&path);
        mail(
            &c,
            "<a1@example.com>",
            "t1",
            "Meeting",
            "Can we meet on Tuesday?",
            9,
        );
        let own = mail(
            &c,
            "<a2@example.com>",
            "t1",
            "Re: Meeting",
            "Or Wednesday?",
            10,
        );
        mail(
            &c,
            "<b1@example.com>",
            "t2",
            "Other",
            "SECRET of thread two",
            11,
        );
        matter(&c, own, "Re: Meeting")
    };
    let script = Script::new(|_| body("Tuesday at 10 works for me."));
    let (bot, discord) = make_bot(&path, script.clone());

    let pass = bot.draft_matters().await.unwrap();
    assert_eq!(pass.asked, 1);
    assert_eq!(pass.drafts, 1);
    settle(Duration::from_secs(1)).await;

    // One draft, bound to the version of the mail it answers, recipients from the record.
    let c = conn(&path);
    let (matter_id, draft_body, recipients, version): (i64, String, String, String) = c
        .query_row(
            "SELECT matter_id, body, recipients, source_version FROM draft",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(matter_id, m);
    assert_eq!(draft_body, "Tuesday at 10 works for me.");
    assert_eq!(recipients, format!("[\"{ANN}\"]"));
    assert_eq!(version, "v-<a2@example.com>");
    // Only the thread was handed, each row recorded, with the provider the needs-reply pass names.
    let prompts = script.prompts();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("Can we meet on Tuesday?"));
    assert!(prompts[0].contains("Or Wednesday?"));
    assert!(!prompts[0].contains("SECRET"));
    assert_eq!(
        count(
            &path,
            "SELECT count(*) FROM handover WHERE provider = 'model-command' AND model = 'm1'"
        ),
        2
    );

    // One DM, to the person's own channel: #104's offer, with its approve and page buttons.
    let sent = discord.sent();
    assert_eq!(sent.len(), 1, "{:?}", texts(&discord));
    let (channel, msg) = &sent[0];
    assert_eq!(*channel, DM);
    assert!(msg.text.starts_with(HEAD), "{}", msg.text);
    assert!(msg.text.contains("Tuesday at 10 works for me."));
    let ids: Vec<&str> = msg.buttons.iter().map(|b| b.custom_id.as_str()).collect();
    assert!(
        ids.iter().any(|id| id.starts_with("kureha:approve:1:")),
        "{ids:?}"
    );
    assert!(ids.contains(&"kureha:approval-page"), "{ids:?}");

    // Nothing is sent to anyone, and nothing approves.
    assert_eq!(count(&path, "SELECT count(*) FROM send"), 0);
    assert_eq!(count(&path, "SELECT count(*) FROM approval"), 0);

    // A second pass asks nothing and says nothing: the matter has its draft.
    let again = bot.draft_matters().await.unwrap();
    assert_eq!(again.asked, 0);
    settle(Duration::from_secs(1)).await;
    assert_eq!(script.prompts().len(), 1);
    assert_eq!(discord.sent().len(), 1);
    assert_eq!(count(&path, "SELECT count(*) FROM draft"), 1);
}

#[tokio::test(start_paused = true)]
async fn drafts_stay_inside_the_money_caps() {
    let path = db("money");
    {
        let c = conn(&path);
        let own = mail(
            &c,
            "<a1@example.com>",
            "t1",
            "Invoice",
            "Please confirm the invoice.",
            9,
        );
        matter(&c, own, "Invoice");
    }
    let script = Script::new(|_| body("Confirmed."));
    let settings = kureha::bot::money::Settings {
        model: Some("m1".to_string()),
        prices: BTreeMap::from([(
            "m1".to_string(),
            Price {
                currency: "USD".to_string(),
                per_call_micros: 20_000,
            },
        )]),
        currency: Some("USD".to_string()),
        // Below the price of one call.
        day_cap_micros: Some(10_000),
        month_cap_micros: Some(10_000_000),
        zone: TimeZone::UTC,
    };
    let priced = Priced::new(script.clone(), &path, settings).unwrap();
    let (bot, _discord) = make_bot(&path, priced);

    let pass = bot.draft_matters().await.unwrap();
    assert_eq!(pass.drafts, 0);
    assert!(
        script.prompts().is_empty(),
        "the model was asked past the cap"
    );
    assert_eq!(count(&path, "SELECT count(*) FROM draft"), 0);
    assert!(!events(&path, "money_call_refused").is_empty());
    assert_eq!(events(&path, draft::FAILED).len(), 1);
    assert_eq!(count(&path, "SELECT count(*) FROM spend"), 0);
}

#[tokio::test(start_paused = true)]
async fn a_closed_gate_drafts_nothing() {
    let path = db("gate");
    {
        let c = conn(&path);
        let own = mail(&c, "<a1@example.com>", "t1", "Hello", "Are you there?", 9);
        matter(&c, own, "Hello");
    }
    let script = Script::new(|_| body("Yes."));
    let (bot, discord) = make_bot(&path, script.clone());
    bot.children().set_open(false);

    let pass = bot.draft_matters().await.unwrap();
    assert_eq!(pass.asked, 0);
    settle(Duration::from_secs(1)).await;
    assert!(script.prompts().is_empty());
    assert_eq!(count(&path, "SELECT count(*) FROM draft"), 0);
    assert!(events(&path, draft::FAILED).is_empty());
    assert!(events(&path, draft::REFUSED).is_empty());
    assert!(events(&path, draft::TOLD).is_empty());
    assert!(discord.sent().is_empty());
}

/// The DM a refusal is told with: its text, then the matter's summary.
fn told(words: &str, summary: &str) -> String {
    format!("{words}\n{}{summary}", draft::SUBJECT)
}

#[tokio::test(start_paused = true)]
async fn each_refusal_is_told_once_with_its_text() {
    let path = db("refusals");
    let (expired, forgotten, unreadable, failing, unstored) = {
        let c = conn(&path);
        let r1 = mail(&c, "<e@example.com>", "te", "Expired one", "TEXT-E", 1);
        let r2 = mail(&c, "<f@example.com>", "tf", "Forgotten one", "TEXT-F", 2);
        let r3 = mail(&c, "<u@example.com>", "tu", "Odd answer", "TEXT-U", 3);
        let r4 = mail(&c, "<m@example.com>", "tm", "Model down", "TEXT-M", 4);
        let r5 = mail(&c, "<s@example.com>", "ts", "Not stored", "TEXT-S", 5);
        expire(&c, r1);
        forget(&c, r2);
        (
            (matter(&c, r1, "Expired one"), r1),
            matter(&c, r2, "Forgotten one"),
            matter(&c, r3, "Odd answer"),
            (matter(&c, r4, "Model down"), r4),
            matter(&c, r5, "Not stored"),
        )
    };
    let script = Script::new(|p| {
        if p.contains("TEXT-U") {
            Ok(r#"{"body": "hi", "to": "eve@example.com"}"#.to_string())
        } else if p.contains("TEXT-M") {
            Err(ModelError::Failed("the model exited with 1".into()))
        } else {
            body("ok")
        }
    });
    let (bot, discord) = make_bot(&path, script.clone());

    // Pass 1: the expired and forgotten matters are refused before any call; the odd answer is
    // refused; the failing model ends the pass.
    bot.draft_matters().await.unwrap();
    settle(Duration::from_secs(1)).await;
    // Pass 2: the matter not yet tried (its draft refused by the record), then the failing one.
    conn(&path)
        .execute_batch(
            "CREATE TRIGGER no_draft BEFORE INSERT ON draft
             BEGIN SELECT RAISE(ABORT, 'the record refuses'); END;",
        )
        .unwrap();
    bot.draft_matters().await.unwrap();
    settle(Duration::from_secs(1)).await;

    let want = [
        told(
            &format!(
                "案件 {} の元のメールは本文の保存期間が過ぎたため、下書きを作れません。",
                expired.0
            ),
            "Expired one",
        ),
        told(
            &format!("案件 {forgotten} には、返信の下書きに使えるメールがありません。"),
            "Forgotten one",
        ),
        told(
            "モデルの答えが下書きの形式に合わなかったため、使いませんでした。",
            "Odd answer",
        ),
        told("下書きを作るモデルが答えませんでした。", "Model down"),
        told("下書きを記録に書けませんでした。", "Not stored"),
    ];
    let mut got = texts(&discord);
    got.sort();
    let mut sorted = want.to_vec();
    sorted.sort();
    assert_eq!(got, sorted);
    for (state, _) in notices(&path) {
        assert_eq!(state, "sent");
    }
    assert_eq!(events(&path, draft::TOLD).len(), 5);
    // Every DM went to the person's own channel.
    assert!(discord.sent().iter().all(|(c, _)| *c == DM));
    // The failing model was asked twice (once a pass); the expired and forgotten mails never.
    let asked = script.prompts();
    assert_eq!(asked.iter().filter(|p| p.contains("TEXT-M")).count(), 2);
    assert!(
        !asked
            .iter()
            .any(|p| p.contains("TEXT-E") || p.contains("TEXT-F"))
    );
    assert_eq!(asked.iter().filter(|p| p.contains("TEXT-U")).count(), 1);
    assert_eq!(asked.iter().filter(|p| p.contains("TEXT-S")).count(), 1);
    let refused: Vec<String> = events(&path, draft::REFUSED)
        .into_iter()
        .map(|(r, _)| r)
        .collect();
    for m in [expired.0, forgotten, unreadable, unstored] {
        assert!(refused.contains(&format!("matter@{m}")), "{refused:?}");
    }
    assert_eq!(events(&path, draft::FAILED).len(), 2);

    // A third pass tells nothing again; the failing matter is asked once more.
    bot.draft_matters().await.unwrap();
    settle(Duration::from_secs(1)).await;
    assert_eq!(discord.sent().len(), 5);
    assert_eq!(
        script
            .prompts()
            .iter()
            .filter(|p| p.contains("TEXT-M"))
            .count(),
        3
    );

    // Its mail then expires: the next pass tells that outcome once, and never again.
    expire(&conn(&path), failing.1);
    bot.draft_matters().await.unwrap();
    bot.draft_matters().await.unwrap();
    settle(Duration::from_secs(1)).await;
    let late: Vec<String> = texts(&discord).into_iter().skip(5).collect();
    assert_eq!(
        late,
        vec![told(
            &format!(
                "案件 {} の元のメールは本文の保存期間が過ぎたため、下書きを作れません。",
                failing.0
            ),
            "Model down",
        )]
    );
    assert_eq!(
        script
            .prompts()
            .iter()
            .filter(|p| p.contains("TEXT-M"))
            .count(),
        3
    );
    assert_eq!(count(&path, "SELECT count(*) FROM send"), 0);
}

#[tokio::test(start_paused = true)]
async fn a_refused_tell_is_sent_again() {
    let path = db("retold");
    {
        let c = conn(&path);
        let r = mail(&c, "<e@example.com>", "te", "Old mail", "TEXT-E", 1);
        expire(&c, r);
        matter(&c, r, "Old mail");
    }
    let script = Script::new(|_| body("ok"));
    let (bot, discord) = make_bot(&path, script);
    discord.fail_sends.store(1, Ordering::SeqCst);

    bot.draft_matters().await.unwrap();
    settle(Duration::from_secs(1)).await;
    // Discord refused it: the notice is still queued, and the pass does not tell it twice.
    assert!(discord.sent().is_empty());
    assert_eq!(notices(&path)[0].0, "queued");
    bot.draft_matters().await.unwrap();
    assert_eq!(events(&path, draft::TOLD).len(), 1);
    assert_eq!(notices(&path).len(), 1);
    // The outbox sends it again, and only then is it marked sent.
    settle(Duration::from_secs(120)).await;
    assert_eq!(discord.sent().len(), 1);
    assert_eq!(notices(&path)[0].0, "sent");

    // A tell whose queueing a closed gate refused is dropped, never replayed at a start.
    let path = db("retold-gate");
    {
        let c = conn(&path);
        let r = mail(&c, "<u@example.com>", "tu", "Odd answer", "TEXT-U", 1);
        matter(&c, r, "Odd answer");
    }
    let script = Script::new(|_| body("ok"));
    let (bot, discord) = make_bot(&path, script.clone());
    // The pass starts with the gate open; a stop closes it while the model is asked, and the
    // answer does not read, so the tell meets a closed outbox.
    let gate = bot.children().clone();
    script.set(move |_| {
        gate.set_open(false);
        Ok(r#"{"body": "hi", "to": "eve@example.com"}"#.to_string())
    });
    bot.draft_matters().await.unwrap();
    settle(Duration::from_secs(1)).await;
    assert!(discord.sent().is_empty());
    assert_eq!(notices(&path)[0].0, "dropped");
    assert_eq!(events(&path, "notice_dropped").len(), 1);
    assert!(store::queued_notices(&conn(&path)).unwrap().is_empty());
}

#[test]
fn the_selection_cases_of_100() {
    let path = db("selection");
    let c = conn(&path);
    c.execute("INSERT INTO account (account, label) VALUES (2, NULL)", [])
        .unwrap();
    // The named message, in two versions; the matter names the older one.
    let old_own = mail_row(&c, 1, "mail", "<own>", "v1", "t1", "Q", "OWN-OLD", 9);
    mail_row(&c, 1, "mail", "<own>", "v2", "t1", "Q", "OWN-NEW", 10);
    // A sibling in two versions.
    mail_row(&c, 1, "mail", "<sib>", "v1", "t1", "Q", "SIB-OLD", 7);
    mail_row(&c, 1, "mail", "<sib>", "v2", "t1", "Q", "SIB-NEW", 8);
    // A sibling whose newest version expired; its older version still has a body.
    mail_row(&c, 1, "mail", "<gone>", "v1", "t1", "Q", "GONE-OLD", 5);
    let gone_new = mail_row(&c, 1, "mail", "<gone>", "v2", "t1", "Q", "GONE-NEW", 6);
    expire(&c, gone_new);
    // A forgotten sibling.
    let forgot = mail_row(&c, 1, "mail", "<forgot>", "v1", "t1", "Q", "FORGOT", 4);
    forget(&c, forgot);
    // The same thread key in another account and in another source.
    mail_row(
        &c,
        2,
        "mail",
        "<other-account>",
        "v1",
        "t1",
        "Q",
        "OTHER-ACCOUNT",
        3,
    );
    mail_row(
        &c,
        1,
        "calendar",
        "<other-source>",
        "v1",
        "t1",
        "Q",
        "OTHER-SOURCE",
        2,
    );
    let m = matter(&c, old_own, "Q");

    let now: Timestamp = "2026-12-20T14:00:00Z".parse().unwrap();
    let provider = Provider {
        name: "model-command",
        model: Some("m1"),
    };
    let handed = draft::hand_over(&c, 1, m, provider, now).unwrap();
    for word in ["OWN-NEW", "SIB-NEW"] {
        assert!(handed.prompt.contains(word), "{word} not handed");
    }
    for word in [
        "OWN-OLD",
        "SIB-OLD",
        "GONE-OLD",
        "GONE-NEW",
        "FORGOT",
        "OTHER-ACCOUNT",
        "OTHER-SOURCE",
    ] {
        assert!(!handed.prompt.contains(word), "{word} was handed");
    }
    assert_eq!(handed.source_version, "v2");
    assert_eq!(handed.row_ids.len(), 2);
    let recorded: i64 = c
        .query_row("SELECT count(*) FROM handover", [], |r| r.get(0))
        .unwrap();
    assert_eq!(recorded, 2);

    // The newest version of the named message expired: no draft, nothing handed.
    let path = db("selection-expired");
    let c = conn(&path);
    let old = mail_row(&c, 1, "mail", "<own>", "v1", "t1", "Q", "OWN-OLD", 9);
    let new = mail_row(&c, 1, "mail", "<own>", "v2", "t1", "Q", "OWN-NEW", 10);
    expire(&c, new);
    let m = matter(&c, old, "Q");
    assert!(matches!(
        draft::hand_over(&c, 1, m, provider, now),
        Err(Refused::Expired(_))
    ));
    // Forgotten: no source.
    let path = db("selection-forgotten");
    let c = conn(&path);
    let own = mail_row(&c, 1, "mail", "<own>", "v1", "t1", "Q", "OWN", 9);
    forget(&c, own);
    let m = matter(&c, own, "Q");
    assert!(matches!(
        draft::hand_over(&c, 1, m, provider, now),
        Err(Refused::NoSource(_))
    ));
    let none: i64 = c
        .query_row("SELECT count(*) FROM handover", [], |r| r.get(0))
        .unwrap();
    assert_eq!(none, 0);
}

/// A clock that stands still at one time.
struct Fixed(Timestamp);

impl Clock for Fixed {
    fn now(&self) -> Timestamp {
        self.0
    }
}

/// A Maildir folder with one made-up mail from someone else, asking a question.
fn maildir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("draft-pass-mail-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("cur")).unwrap();
    std::fs::create_dir_all(dir.join("new")).unwrap();
    std::fs::write(
        dir.join("cur").join("1.bob:2,S"),
        "From: Bob <bob@example.com>\r\nTo: me@example.com\r\nSubject: Lunch next week\r\n\
         Date: Fri, 18 Dec 2026 10:00:00 +0900\r\nMessage-ID: <b1@example.com>\r\n\r\n\
         Can you do Tuesday?\r\n",
    )
    .unwrap();
    dir
}

#[tokio::test(start_paused = true)]
async fn the_mail_loop_makes_one_judgement_and_one_draft_for_one_matter_and_no_more() {
    let path = db("loop");
    let script = Script::new(|p| {
        if p.contains("\"needs_reply\"") {
            Ok(r#"{"needs_reply": true}"#.to_string())
        } else {
            body("Tuesday works for me.")
        }
    });
    let (bot, discord) = make_bot(&path, script.clone());
    bot.set_clock(Arc::new(Fixed("2026-12-19T00:00:00Z".parse().unwrap())));
    bot.set_awaited(awaited::Settings {
        mail_dir: Some(maildir("loop")),
        self_addrs: vec!["me@example.com".to_string()],
        days: 3,
    });
    bot.set_mail_interval(Duration::from_secs(60));
    let mailer = bot.clone();
    tokio::spawn(async move { mailer.mail_loop().await });

    // The first turn judges the thread, writes the matter and drafts it; the cap only catches a
    // hang.
    let mut waited = 0;
    while count(&path, "SELECT count(*) FROM draft") == 0 {
        waited += 1;
        assert!(waited < 10_000, "watchdog: no draft was written");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Ten more turns of the loop: no further call for the same thread or matter.
    settle(Duration::from_secs(600)).await;
    let prompts = script.prompts();
    assert_eq!(prompts.len(), 2, "every model call costs money");
    assert!(prompts[0].contains("\"needs_reply\""), "{}", prompts[0]);
    assert!(!prompts[1].contains("\"needs_reply\""), "{}", prompts[1]);
    assert!(prompts[1].contains("Can you do Tuesday?"));
    assert_eq!(count(&path, "SELECT count(*) FROM matter"), 1);
    assert_eq!(count(&path, "SELECT count(*) FROM draft"), 1);
    // One DM: the draft's offer.
    let sent = texts(&discord);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].starts_with(HEAD), "{}", sent[0]);
    assert_eq!(count(&path, "SELECT count(*) FROM send"), 0);
}

#[tokio::test(start_paused = true)]
async fn at_most_three_drafts_a_pass_and_a_failure_ends_it() {
    let path = db("per-pass");
    {
        let c = conn(&path);
        for n in 1..=5u32 {
            let r = mail(
                &c,
                &format!("<m{n}@example.com>"),
                &format!("t{n}"),
                &format!("S{n}"),
                &format!("TEXT-{n}"),
                n,
            );
            matter(&c, r, &format!("S{n}"));
        }
    }
    let script = Script::new(|_| Err(ModelError::Failed("down".into())));
    let (bot, _discord) = make_bot(&path, script.clone());
    let text = |p: &String| {
        (1..=5)
            .find(|n| p.contains(&format!("TEXT-{n}")))
            .expect("a known mail")
    };

    // A failing model: one call, and the pass ends.
    let pass = bot.draft_matters().await.unwrap();
    assert_eq!(pass.asked, 1);
    assert_eq!(
        script.prompts().iter().map(text).collect::<Vec<_>>(),
        vec![1]
    );

    // A working model: three a pass, the matters never tried first (oldest first), then the
    // failed one.
    script.set(|_| body("ok"));
    let pass = bot.draft_matters().await.unwrap();
    assert_eq!(pass.asked, draft::PER_PASS);
    assert_eq!(pass.drafts, 3);
    let pass = bot.draft_matters().await.unwrap();
    assert_eq!(pass.asked, 2);
    let order: Vec<_> = script.prompts().iter().map(text).collect();
    assert_eq!(order, vec![1, 2, 3, 4, 5, 1]);
    assert_eq!(count(&path, "SELECT count(*) FROM draft"), 5);
}
