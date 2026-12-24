//! kureha#274: drafts, send offers, their outcomes, refusals to draft and the partner's notices are
//! laid out: a frame whose first line says the state in words. An approve button is there only
//! when both forms of the DM show the draft whole; what a check found is kept nowhere; the answer
//! to a deferred press takes the place of the acknowledgement.
//!
//! All but the last tests run on tokio's paused clock with a Discord in the process. The last ones
//! press a button on the real client, before a local double of Discord's HTTP API. All mail here
//! is made up.

use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::bot::approval;
use kureha::bot::checks::{Check, Checks, Mutator, Sample, Verdict};
use kureha::bot::config::read_token;
use kureha::bot::discord::SerenityDiscord;
use kureha::bot::gate::{self, Dispatched, Submitted, dispatch_due, shown, submit};
use kureha::bot::sender::DryRunSender;
use kureha::bot::{
    Bot, Button, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log,
    Model, ModelError, Outgoing, Source, forget,
};
use kureha::store::{self, EventLog};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const ANN: &str = "ann@example.com";
const KIND: &str = "Mail/Reply/1/OriginalParty/no-attachment/no-link";
const PERSON: u64 = 7;
const DM: u64 = 1007;
/// In the text of a mail, and in what the check says of a draft made from it.
const SECRET: &str = "すみれの間";
const SUBJECT: &str = "春の旅行";
/// The flag of a message laid out in components.
const V2: u64 = 1 << 15;
/// The styles of a button.
const BLUE: u64 = 1;
const GREY: u64 = 2;
const GREEN: u64 = 3;
const RED: u64 = 4;

// ---- the record

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dm-layout-drafts-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn conn(path: &Path) -> Connection {
    let c = Connection::open(path).unwrap();
    c.busy_timeout(Duration::from_secs(10)).unwrap();
    c
}

fn at(minutes: i64) -> Timestamp {
    "2026-12-20T10:00:00Z".parse::<Timestamp>().unwrap() + SignedDuration::from_mins(minutes)
}

/// Mail `n`, in a thread of its own, with its open matter. Returns (row id, matter id).
fn mail(c: &Connection, n: u32, subject: &str, text: &str) -> (i64, i64) {
    let detail = json!({
        "thread": format!("t{n}"), "from": ANN, "subject": subject, "date": "2026-12-20T09:00:00Z",
    });
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', ?2, ?3, '2026-12-20T09:00:00Z')",
        params![
            format!("<m{n}@example.com>"),
            format!("Content-Type: text/plain; charset=utf-8\n\n{text}\n"),
            detail.to_string()
        ],
    )
    .unwrap();
    let row = c.last_insert_rowid();
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', ?1, ?2, 'open', 'ai', '2026-12-20T09:00:00Z')",
        params![subject, row],
    )
    .unwrap();
    (row, c.last_insert_rowid())
}

/// A draft `body` to `to` for `matter`, written from the mail `from`. Returns its id.
fn draft(c: &Connection, matter: i64, from: i64, to: &str, body: &str) -> i64 {
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, ?3, 'v1', '2026-12-20T09:30:00Z')",
        params![matter, body, json!([to]).to_string()],
    )
    .unwrap();
    let draft = c.last_insert_rowid();
    c.execute(
        "INSERT INTO draft_source (account, draft_id, source_observation_id) VALUES (1, ?1, ?2)",
        params![draft, from],
    )
    .unwrap();
    draft
}

/// Mail `n` with a draft `body` the person approved as it is, the way `approval.rs` binds it.
/// Returns the approval's id.
fn approved(c: &Connection, n: u32, subject: &str, text: &str, body: &str) -> i64 {
    let (row, matter) = mail(c, n, subject, text);
    let draft = draft(c, matter, row, ANN, body);
    let to = json!([ANN]).to_string();
    let when = "2026-12-20T09:40:00Z";
    c.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
         VALUES (1, ?1, ?2, ?3, 'v1', 'screen', ?4)",
        params![draft, body, to, when],
    )
    .unwrap();
    let approval = c.last_insert_rowid();
    c.execute(
        "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, source_version, at)
         VALUES (1, ?1, 'bound', ?2, ?3, 'v1', ?4)",
        params![draft, body, to, when],
    )
    .unwrap();
    store::append(
        c,
        when.parse().unwrap(),
        "approval_bound",
        &approval.to_string(),
        &json!({ "shown": c.last_insert_rowid() }).to_string(),
    )
    .unwrap();
    approval
}

/// A real past draft, so that a check is in use.
fn past(c: &Connection) {
    let approval = approved(c, 100, "予定", "3 名でいかがですか。", "3 名で伺います。");
    let number = numbered(c, approval, at(0));
    shown(c, number, at(0)).unwrap();
    assert_eq!(
        dispatch_due(c, &DryRunSender, at(5)).unwrap(),
        vec![Dispatched::Delivered(number)]
    );
}

fn numbered(c: &Connection, approval: i64, now: Timestamp) -> i64 {
    let Submitted::Queued { number, .. } = submit(c, approval, now).unwrap() else {
        panic!("not queued");
    };
    number
}

/// Every table that has a text value containing `text`.
fn holding(c: &Connection, text: &str) -> Vec<String> {
    let tables: Vec<String> = c
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(tables.iter().any(|t| t == "notice"));
    tables
        .into_iter()
        .filter(|table| {
            let mut stmt = c.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
            let columns = stmt.column_count();
            let mut rows = stmt.query([]).unwrap();
            let mut found = false;
            while let Some(row) = rows.next().unwrap() {
                found |= (0..columns).any(|i| match row.get_ref(i).unwrap() {
                    ValueRef::Text(t) | ValueRef::Blob(t) => {
                        String::from_utf8_lossy(t).contains(text)
                    }
                    _ => false,
                });
            }
            found
        })
        .collect()
}

fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn events(c: &Connection, kind: &str) -> i64 {
    count(
        c,
        &format!("SELECT count(*) FROM event WHERE kind = '{kind}'"),
    )
}

// ---- the checks

fn numbers(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|n| !n.is_empty())
        .collect()
}

/// Refuses a body with a number its source does not hold, and quotes the source.
struct QuotingCheck(&'static str);

impl Check for QuotingCheck {
    fn name(&self) -> &'static str {
        self.0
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
            Some(n) => Verdict::Refuse(format!("{n} は次の文にありません: {}", d.source.trim())),
            None => Verdict::Pass,
        }
    }
}

fn check(name: &'static str) -> Arc<dyn Check> {
    Arc::new(QuotingCheck(name))
}

// ---- reading what was sent

fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

/// Every component of `parts`, nested ones too.
fn all(parts: &Value) -> Vec<&Value> {
    let mut out = Vec::new();
    for p in list(parts) {
        out.push(p);
        out.extend(all(&p["components"]));
    }
    out
}

fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

/// The texts of a laid-out message, one per component.
fn texts(components: &Value) -> Vec<&str> {
    all(components)
        .into_iter()
        .filter_map(|p| p["content"].as_str())
        .collect()
}

fn text(components: &Value) -> String {
    texts(components).join("\n")
}

/// The buttons of a laid-out message: label, style, custom id.
fn buttons(components: &Value) -> Vec<(&str, u64, &str)> {
    let of = |p: &'_ Value, key: &str| -> bool { p[key].is_string() };
    all(components)
        .into_iter()
        .filter(|p| p["type"] == 2)
        .inspect(|p| assert!(of(p, "label") && of(p, "custom_id")))
        .map(|p| {
            let style = p["style"].as_u64().unwrap();
            let (label, id) = (p["label"].as_str(), p["custom_id"].as_str());
            (label.unwrap(), style, id.unwrap())
        })
        .collect()
}

fn labels(components: &Value) -> Vec<(&str, u64)> {
    let all = buttons(components);
    all.into_iter().map(|(l, s, _)| (l, s)).collect()
}

/// The first line of the one frame of a laid-out message: its state. Requires the message to be
/// within Discord's limits, and the frame's colour to be the one of the state's mark.
fn state(components: &Value) -> String {
    let parts = all(components);
    assert!(parts.len() <= 40, "{} components", parts.len());
    let size: usize = texts(components).iter().map(|t| units(t)).sum();
    assert!(size <= 4000, "{size} units");
    assert!(texts(components).iter().all(|t| !t.trim().is_empty()));
    let frames: Vec<&Value> = list(components)
        .iter()
        .filter(|p| p["type"] == 17)
        .collect();
    assert_eq!(frames.len(), 1, "{components}");
    let first = texts(&frames[0]["components"])[0].lines().next().unwrap();
    let state = first.strip_prefix("-# ").expect("a small first line");
    let colour = match state.chars().next().unwrap() {
        '🔵' => 0x58_65F2,
        '🟡' => 0xF1_C40F,
        '🟢' => 0x2D_9D5C,
        '🟠' => 0xE6_7E22,
        '🟣' => 0x9B_59B6,
        '⚪' => 0x80_848E,
        mark => panic!("no mark: {mark}"),
    };
    assert_eq!(frames[0]["accent_color"], colour, "{state}");
    state.to_string()
}

// ---- a Discord in the process

#[derive(Debug, Clone)]
enum Call {
    /// A laid-out DM, and what it carries for a Discord without layouts.
    Laid(Value, Outgoing),
    Plain(Outgoing),
    EditLaid(Value),
    Edit(Outgoing),
}

#[derive(Default)]
struct Double {
    calls: Mutex<Vec<Call>>,
    /// Refuses every laid-out DM as it is.
    refuse: AtomicBool,
    /// Fails every DM.
    down: AtomicBool,
    /// How many of the next plain DMs, and of the next edits, fail.
    fail_plain: AtomicUsize,
    fail_edits: AtomicUsize,
    /// How many of the next laid-out edits are refused as they are.
    refuse_edits: AtomicUsize,
}

/// Counts one down; whether there was one.
fn one_of(n: &AtomicUsize) -> bool {
    let down = |n: usize| n.checked_sub(1);
    n.fetch_update(Ordering::SeqCst, Ordering::SeqCst, down)
        .is_ok()
}

impl Double {
    fn keep(&self, call: Call) -> Option<u64> {
        let mut calls = self.calls.lock().unwrap();
        calls.push(call);
        Some(500 + calls.len() as u64)
    }
    fn take(&self) -> Vec<Call> {
        std::mem::take(&mut self.calls.lock().unwrap())
    }
    /// The laid-out DMs since the last look; requires that there was nothing else.
    fn laid(&self) -> Vec<Value> {
        let calls = self.take();
        let laid = calls.iter().map(|call| match call {
            Call::Laid(components, _) => components.clone(),
            other => panic!("not laid out: {other:?}"),
        });
        laid.collect()
    }
    fn one(&self) -> Value {
        let mut laid = self.laid();
        assert_eq!(laid.len(), 1, "{laid:?}");
        laid.remove(0)
    }
}

impl Discord for Double {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.send_note(channel, msg).await.map(|_| ())
    }
    async fn send_note(&self, _: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        let id = self.keep(Call::Plain(msg));
        if self.down.load(Ordering::SeqCst) || one_of(&self.fail_plain) {
            return Err("discord is down".into());
        }
        Ok(id)
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.send_laid_note(channel, msg).await.map(|_| ())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let id = self.keep(Call::Laid(msg.components, msg.plain));
        if self.down.load(Ordering::SeqCst) {
            return Err(LaidError::Failed("discord is down".into()));
        }
        if self.refuse.load(Ordering::SeqCst) {
            return Err(LaidError::Refused("invalid form body".into()));
        }
        Ok(id)
    }
    async fn edit(&self, _: u64, _: u64, msg: Outgoing) -> Result<(), String> {
        self.keep(Call::Edit(msg));
        match one_of(&self.fail_edits) {
            true => Err("no answer".into()),
            false => Ok(()),
        }
    }
    async fn edit_laid(&self, _: u64, _: u64, msg: Laid) -> Result<(), LaidError> {
        self.keep(Call::EditLaid(msg.components));
        if one_of(&self.fail_edits) {
            return Err(LaidError::Failed("no answer".into()));
        }
        match one_of(&self.refuse_edits) {
            true => Err(LaidError::Refused("invalid form body".into())),
            false => Ok(()),
        }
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

/// A model with one answer; none: it fails.
struct Says(Option<String>);
impl Model for Says {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        let none = || ModelError::Failed("no model here".into());
        self.0.clone().ok_or_else(none)
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

fn bot_on<D: Discord>(path: &Path, discord: Arc<D>, says: Option<String>) -> Bot<D, Says> {
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(path).unwrap());
    Bot::with_events(config, discord, Says(says), Arc::new(Quiet), events)
}

fn make_bot(path: &Path) -> (Bot<Double, Says>, Arc<Double>) {
    let discord = Arc::new(Double::default());
    (bot_on(path, discord.clone(), None), discord)
}

/// Long enough on the paused clock for the outbox's longest wait before a retry.
async fn a_while() {
    tokio::time::sleep(Duration::from_secs(3600)).await;
}

async fn press<D: Discord>(bot: &Bot<D, Says>, custom_id: &str) {
    bot.handle(Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id: 77,
            token: "tok77".into(),
        },
        custom_id: custom_id.to_string(),
    })
    .await
    .unwrap();
}

/// The custom id that starts with `prefix`.
fn id_of(components: &Value, prefix: &str) -> String {
    let all = buttons(components);
    let found = all.iter().find(|(_, _, id)| id.starts_with(prefix));
    found.expect(prefix).2.to_string()
}

// ---- drafts

/// The draft's DM, sent through a bot of its own.
async fn offered(path: &Path, draft: i64) -> (Bot<Double, Says>, Arc<Double>) {
    let (bot, discord) = make_bot(path);
    assert!(approval::offer(&bot, draft).await.unwrap());
    a_while().await;
    (bot, discord)
}

fn one_draft(c: &Connection, subject: &str, to: &str, body: &str) -> i64 {
    let (row, matter) = mail(c, 1, subject, "ご都合はいかがですか。");
    draft(c, matter, row, to, body)
}

#[tokio::test(start_paused = true)]
async fn a_draft_is_a_frame_with_its_whole_body_and_a_press_approves_those_bytes() {
    let path = db("draft");
    let c = conn(&path);
    let body = "ann さん\n\n*火曜* の 10 時に伺います。 <@1>\n\t-- 良";
    let id = one_draft(&c, "送料の *件*", ANN, body);
    let (bot, discord) = offered(&path, id).await;
    let dm = discord.one();
    assert_eq!(state(&dm), "🔵 承認待ち ・ AI が書いた返信の下書き");
    let all = text(&dm);
    assert!(all.contains("## 送料の \\*件\\*"), "{all}");
    assert!(
        all.replace('\\', "").contains(&format!("**宛先** {ANN}")),
        "{all}"
    );
    let blocks: Vec<&str> = texts(&dm)
        .into_iter()
        .filter(|t| t.contains("```"))
        .collect();
    assert_eq!(blocks, [format!("**本文**\n```\n{body}\n```")]);
    assert_eq!(
        labels(&dm),
        [
            ("このまま承認", GREEN),
            ("画面で直して承認", BLUE),
            ("返信不要にする", GREY)
        ]
    );

    press(&bot, &id_of(&dm, "kureha:approve:")).await;
    let bound: String = c
        .query_row(
            "SELECT body FROM approval WHERE revoked_at IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(bound, body);
    assert_eq!(
        count(
            &c,
            "SELECT count(*) FROM approval_shown s JOIN approval a ON a.draft_id = s.draft_id
             WHERE s.body IS NOT a.body OR s.recipients IS NOT a.recipients"
        ),
        0
    );
    assert!(count(&c, "SELECT count(*) FROM approval_shown") > 0);
}

#[tokio::test(start_paused = true)]
async fn a_draft_as_long_as_the_plain_limit_keeps_its_approve_button() {
    let path = db("longest");
    let c = conn(&path);
    let mut full = 0;
    // The plain text's own words are the same for every body, so the second body fills it.
    for n in 1..=2 {
        let body = "𠮷".repeat(if n == 1 { 100 } else { 2000 - full });
        let (row, matter) = mail(&c, n, "𠮷", "いかがですか。");
        let id = draft(&c, matter, row, ANN, &body);
        let (_bot, discord) = offered(&path, id).await;
        let calls = discord.take();
        let [Call::Laid(dm, plain)] = calls.as_slice() else {
            panic!("not one laid-out DM: {calls:?}");
        };
        full = plain.text.chars().count() - body.chars().count();
        state(dm);
        id_of(dm, "kureha:approve:");
        assert!(text(dm).contains(&format!("```\n{body}\n```")));
        if n == 2 {
            assert_eq!(plain.text.chars().count(), 2000);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_draft_not_shown_whole_has_no_approve_button_in_either_form() {
    const HIDDEN: &str = "見えない文字か、並びを変える文字が含まれている";
    const LEFT_OUT: &str = "正しく表示できない";
    let long = "あ".repeat(1990);
    let cases = [
        ("long", ANN, long.as_str(), LEFT_OUT),
        ("fence", ANN, "まず\n```\n次に", LEFT_OUT),
        ("empty-line", ANN, "\nまず", LEFT_OUT),
        ("to", "ann@example.com\u{202e}", "まず", HIDDEN),
        ("direction", ANN, "まず\u{202e}次に", HIDDEN),
        ("zero-width", ANN, "まず\u{200b}次に", HIDDEN),
    ];
    for (name, to, body, why) in cases {
        let path = db(&format!("not-whole-{name}"));
        let c = conn(&path);
        let id = one_draft(&c, SUBJECT, to, body);
        let (bot, discord) = make_bot(&path);
        discord.refuse.store(true, Ordering::SeqCst);
        assert!(approval::offer(&bot, id).await.unwrap());
        a_while().await;
        let calls = discord.take();
        let [Call::Laid(dm, _), Call::Plain(plain)] = calls.as_slice() else {
            panic!("{name}: not a layout and its stand-in: {calls:?}");
        };
        state(dm);
        let all = text(dm);
        assert!(all.contains(why) && all.contains(SUBJECT), "{name}: {all}");
        assert!(!all.contains("まず") && !all.contains("ああ"), "{name}");
        assert_eq!(
            labels(dm),
            [("画面で直して承認", BLUE), ("返信不要にする", GREY)],
            "{name}"
        );
        assert!(plain.text.contains(why), "{name}: {}", plain.text);
        assert!(!plain.text.contains("まず"), "{name}: {}", plain.text);
        let ids: Vec<&str> = plain.buttons.iter().map(|b| b.custom_id.as_str()).collect();
        assert!(
            ids.len() == 2 && !ids.iter().any(|i| i.starts_with("kureha:approve:")),
            "{name}: {ids:?}"
        );
    }
    // A joined emoji hides nothing.
    let path = db("emoji");
    let id = one_draft(
        &conn(&path),
        SUBJECT,
        ANN,
        "家族で伺います 👩\u{200d}👩\u{200d}👧 ❤\u{fe0f}",
    );
    let (_bot, discord) = offered(&path, id).await;
    id_of(&discord.one(), "kureha:approve:");
}

#[tokio::test(start_paused = true)]
async fn a_refused_draft_layout_goes_out_once_as_plain_text_whose_press_approves() {
    let path = db("draft-refused");
    let c = conn(&path);
    let id = one_draft(&c, SUBJECT, ANN, "伺います。");
    let (bot, discord) = make_bot(&path);
    discord.refuse.store(true, Ordering::SeqCst);
    assert!(approval::offer(&bot, id).await.unwrap());
    a_while().await;
    let calls = discord.take();
    let [Call::Laid(dm, _), Call::Plain(plain)] = calls.as_slice() else {
        panic!("not a layout and its stand-in: {calls:?}");
    };
    assert_eq!(events(&c, "layout_refused"), 1);
    assert!(plain.text.contains("伺います。"));
    let of = |b: &Button| (b.label.clone(), b.custom_id.clone());
    let same: Vec<(String, String)> = buttons(dm)
        .iter()
        .map(|(label, _, id)| (label.to_string(), id.to_string()))
        .collect();
    assert_eq!(plain.buttons.iter().map(of).collect::<Vec<_>>(), same);
    press(&bot, &id_of(dm, "kureha:approve:")).await;
    assert_eq!(count(&c, "SELECT count(*) FROM approval"), 1);
}

// ---- the send gate

/// The text that holds the findings; requires that it has nothing else of the DM.
fn found(dm: &Value) -> String {
    let parts: Vec<&str> = texts(dm)
        .into_iter()
        .filter(|t| t.contains("検査「"))
        .collect();
    assert_eq!(parts.len(), 1, "{dm}");
    assert!(parts[0].starts_with("**検査が見つけたこと**\n"), "{dm}");
    assert!(!parts[0].contains("kureha"), "{dm}");
    let rest: Vec<&str> = texts(dm).into_iter().filter(|t| *t != parts[0]).collect();
    assert!(!rest.join("\n").contains(SECRET), "{dm}");
    parts[0].to_string()
}

#[tokio::test(start_paused = true)]
async fn an_offer_a_warning_and_a_refusal_are_told_apart_and_no_reason_is_kept() {
    let path = db("offers");
    let c = conn(&path);
    past(&c);
    approved(&c, 1, "会議", "3 時からです。", "3 時に伺います。");
    let (bot, discord) = make_bot(&path);
    bot.set_checks(Checks::new(vec![check("数字")]));
    gate::pass(&bot, true).await;
    a_while().await;
    let dm = discord.one();
    assert_eq!(state(&dm), "🔵 判断待ち ・ 承認済みの返信");
    let all = text(&dm);
    assert!(
        all.contains("会議") && all.contains("実際には誰にも送りません"),
        "{all}"
    );
    assert_eq!(labels(&dm), [("送る", GREEN)]);

    let source = format!("{SECRET}に 3 時はどうですか。");
    approved(&c, 2, SUBJECT, &source, "4 時に伺います。");
    gate::pass(&bot, false).await;
    a_while().await;
    let dm = discord.one();
    assert_eq!(state(&dm), "🟠 検査の警告あり ・ 承認済みの返信");
    let quote = found(&dm);
    assert!(
        quote.contains("・検査「数字」") && quote.contains(SECRET),
        "{quote}"
    );
    assert_eq!(labels(&dm), [("警告を承知で送る", RED)]);
    assert_eq!(holding(&c, SECRET), ["source_observation"]);

    // The layout is refused, and the stand-in fails once before Discord takes it.
    discord.refuse.store(true, Ordering::SeqCst);
    discord.fail_plain.store(1, Ordering::SeqCst);
    approved(&c, 3, "見積", &source, "5 時に伺います。");
    gate::pass(&bot, false).await;
    a_while().await;
    let calls = discord.take();
    let [Call::Laid(..), Call::Plain(_), Call::Plain(plain)] = calls.as_slice() else {
        panic!("not a layout and its stand-in twice: {calls:?}");
    };
    assert!(plain.text.contains(SECRET) && plain.buttons.len() == 1);
    assert_eq!(
        count(&c, "SELECT count(*) FROM notice WHERE state = 'sent'"),
        3
    );
    assert_eq!(holding(&c, SECRET), ["source_observation"]);

    // The hard refusal of a higher step.
    discord.refuse.store(false, Ordering::SeqCst);
    c.execute(
        "INSERT INTO kind_stage (account, kind, stage, since) VALUES (1, ?1, 'delayed', ?2)",
        params![KIND, at(0).to_string()],
    )
    .unwrap();
    approved(&c, 4, "見学", &source, "6 時に伺います。");
    gate::pass(&bot, false).await;
    a_while().await;
    let dm = discord.one();
    assert_eq!(state(&dm), "🟠 送信できません ・ 承認済みの返信");
    assert!(found(&dm).contains(SECRET));
    assert_eq!(labels(&dm), []);
    assert_eq!(holding(&c, SECRET), ["source_observation"]);
}

#[tokio::test(start_paused = true)]
async fn a_warning_names_every_check_or_has_no_button() {
    for (n, button) in [(30, true), (60, false)] {
        let path = db(&format!("checks-{n}"));
        let c = conn(&path);
        past(&c);
        approved(&c, 1, SUBJECT, "3 時はどうですか。", "4 時に伺います。");
        let names: Vec<&'static str> = (0..n)
            .map(|i| &*format!("{i}番{}", "検".repeat(36)).leak())
            .collect();
        let (bot, discord) = make_bot(&path);
        bot.set_checks(Checks::new(names.iter().map(|n| check(n)).collect()));
        gate::pass(&bot, true).await;
        a_while().await;
        let dm = discord.one();
        state(&dm);
        let all = text(&dm);
        if button {
            assert!(
                names.iter().all(|n| all.contains(&format!("「{n}」"))),
                "{all}"
            );
            assert_eq!(labels(&dm), [("警告を承知で送る", RED)]);
        } else {
            assert!(all.contains("表示しきれない"), "{all}");
            assert_eq!(labels(&dm), []);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_numbered_send_and_each_outcome_say_their_state_in_words() {
    let path = db("outcomes");
    let c = conn(&path);
    let send = |n: u32| {
        let id = approved(&c, n, "会議", "3 時からです。", "3 時に伺います。");
        // Long enough ago that no answer to a press is still to carry its cancel button.
        numbered(&c, id, Timestamp::now() - SignedDuration::from_mins(2))
    };
    let waiting = send(1);
    let (bot, discord) = make_bot(&path);
    gate::pass(&bot, true).await;
    a_while().await;
    let dm = discord.one();
    assert_eq!(state(&dm), format!("🟡 受付済み ・ 送信 #{waiting}"));
    assert!(text(&dm).contains(&format!("送信 #{waiting} を受け付けました。5分後")));
    assert_eq!(labels(&dm), [("取り消す", RED)]);
    c.execute("UPDATE send SET state = 'cancelled'", [])
        .unwrap();

    for (n, state_is, result, told, words) in [
        (2, "unknown", None, "🟠 結果不明", "分かりません"),
        (
            3,
            "cancelled",
            Some("stopped"),
            "⚪ 取り消し済み",
            "止める操作があったため",
        ),
        (
            4,
            "cancelled",
            Some("refused:link"),
            "⚪ 取り消し済み",
            "リンクが含まれています",
        ),
    ] {
        let number = send(n);
        c.execute(
            "UPDATE send SET state = ?2, result = ?3 WHERE number = ?1",
            params![number, state_is, result],
        )
        .unwrap();
        gate::pass(&bot, false).await;
        a_while().await;
        let dm = discord.one();
        assert_eq!(state(&dm), format!("{told} ・ 送信 #{number}"));
        assert!(text(&dm).contains(words), "{dm}");
        assert_eq!(labels(&dm), []);
    }
}

// ---- no draft

#[tokio::test(start_paused = true)]
async fn a_refusal_to_draft_is_laid_out_also_when_replayed_and_a_forget_empties_it() {
    let path = db("no-draft");
    let mut c = conn(&path);
    let (row, _) = mail(&c, 1, SUBJECT, "3 時はどうですか。");
    c.execute(
        "UPDATE source_observation SET body = '', body_expired_at = '2026-12-20T12:00:00Z'
         WHERE id = ?1",
        [row],
    )
    .unwrap();
    let (bot, discord) = make_bot(&path);
    discord.down.store(true, Ordering::SeqCst);
    assert_eq!(bot.draft_matters().await.unwrap().told, 1);
    a_while().await;
    let first = discord.laid();
    drop(bot);

    // Another run on the same record.
    let (bot, discord) = make_bot(&path);
    bot.resend_queued(&mut c).await.unwrap();
    a_while().await;
    let dm = discord.one();
    assert_eq!(first[0], dm);
    assert_eq!(state(&dm), "🟠 下書きなし");
    let all = text(&dm);
    assert!(
        all.contains(SUBJECT) && all.contains("保存期間が過ぎた"),
        "{all}"
    );
    assert_eq!(labels(&dm), [("返信不要にする", GREY)]);

    assert!(holding(&c, SUBJECT).contains(&"notice".to_string()));
    forget::forget(&mut c, 1, "mail", "<m1@example.com>", Timestamp::now()).unwrap();
    assert_eq!(holding(&c, SUBJECT), Vec::<String>::new());
}

// ---- the partner's notice

/// Wall time that moves with tokio's time, from `base`.
struct Ticking {
    base: Timestamp,
    start: tokio::time::Instant,
}

impl Clock for Ticking {
    fn now(&self) -> Timestamp {
        self.base + SignedDuration::try_from(self.start.elapsed()).unwrap()
    }
}

/// makiba's screen with entry 7.
struct Screen;
impl Source for Screen {
    fn read(&self) -> Result<String, kureha::Error> {
        let entry = json!({"id": 7, "version": "v7", "task_id": "r1-7", "project": "sample-shop",
                           "age_s": 60, "recommended_answer": "yes"});
        let model = json!({"answers": {"entries": [entry]}});
        Ok(json!({"interface": 3, "model": model}).to_string())
    }
}

const MARK: &str = "🟣 AI の言葉（確かめていません）";

fn item(decide: &str, why: &str) -> Value {
    json!({"decide": decide, "why_now": why, "observation_ids": [7]})
}

/// Runs the notice loop of `bot` from one second before a list time.
fn list_time<D: Discord>(bot: &Bot<D, Says>, path: &Path) {
    bot.set_clock(Arc::new(Ticking {
        base: "2026-12-18T23:59:59Z".parse().unwrap(),
        start: tokio::time::Instant::now(),
    }));
    bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
    bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    bot.set_non_urgent_cap(3);
    let (looper, db) = (bot.clone(), path.to_path_buf());
    tokio::spawn(async move { looper.notice_loop(Arc::new(Screen), db).await });
}

/// A bot whose partner raised `items` at a list time; `refuse`: Discord refused the layout.
async fn raised(name: &str, items: &[Value], refuse: bool) -> (Bot<Double, Says>, Arc<Double>) {
    let path = db(name);
    let discord = Arc::new(Double::default());
    discord.refuse.store(refuse, Ordering::SeqCst);
    let bot = bot_on(&path, discord.clone(), Some(json!(items).to_string()));
    list_time(&bot, &path);
    a_while().await;
    (bot, discord)
}

fn at_db(name: &str) -> Connection {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dm-layout-drafts-{name}"));
    conn(&dir.join("kureha.db"))
}

/// The words the page has for the one notice.
fn page_words(c: &Connection) -> String {
    let sql = "SELECT coalesce(m.shown, n.body) FROM notice_message m
               JOIN notice n ON n.id = m.notice_id WHERE m.buttons_off = 1";
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_partners_notice_is_marked_and_its_press_takes_the_buttons_off_a_laid_out_one() {
    let name = "partner";
    let items = [item("*r1* に答えますか", "2 件が待っています。")];
    let (bot, discord) = raised(name, &items, false).await;
    let dm = discord.one();
    assert_eq!(state(&dm), MARK);
    let all = text(&dm);
    assert!(all.contains("**\\*r1\\* に答えますか**"), "{all}");
    assert!(all.contains("> 2 件が待っています。"), "{all}");
    assert_eq!(labels(&dm), [("役に立った", GREEN), ("不要だった", GREY)]);

    // The first edit fails; the loop makes it again.
    discord.fail_edits.store(1, Ordering::SeqCst);
    press(&bot, &id_of(&dm, "kureha:notice:useful:")).await;
    a_while().await;
    let calls = discord.take();
    let [Call::EditLaid(first), Call::EditLaid(second)] = calls.as_slice() else {
        panic!("not two laid-out edits: {calls:?}");
    };
    assert_eq!(first, second);
    assert_eq!(state(second), MARK);
    assert_eq!(text(second), all);
    assert_eq!(labels(second), []);
    let c = at_db(name);
    assert_eq!(count(&c, "SELECT buttons_off FROM notice_message"), 1);
}

#[tokio::test(start_paused = true)]
async fn a_partners_plain_stand_in_is_marked_too_and_edited_as_plain_text() {
    let items = [item("*r1* に答えますか", "2 件が待っています。")];
    let (bot, discord) = raised("partner-plain", &items, true).await;
    let calls = discord.take();
    let [Call::Laid(dm, _), Call::Plain(plain)] = calls.as_slice() else {
        panic!("not a layout and its stand-in: {calls:?}");
    };
    assert!(plain.text.contains(MARK), "{}", plain.text);
    assert!(plain.text.contains("\\*r1\\*"), "{}", plain.text);
    assert_eq!(plain.buttons.len(), 2);
    press(&bot, &id_of(dm, "kureha:notice:useful:")).await;
    a_while().await;
    let calls = discord.take();
    let [Call::Edit(edit)] = calls.as_slice() else {
        panic!("not one plain edit: {calls:?}");
    };
    assert_eq!(edit.text, plain.text);
    assert!(edit.buttons.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_partners_notice_whose_data_does_not_read_stays_marked_and_escaped() {
    for refuse in [false, true] {
        let name = format!("partner-unread-{refuse}");
        let items = [item("*r1* に答えますか", "2 件が待っています。")];
        let (bot, discord) = raised(&name, &items, refuse).await;
        let calls = discord.take();
        let Call::Laid(dm, _) = &calls[0] else {
            panic!("not laid out: {calls:?}");
        };
        let c = at_db(&name);
        c.execute("UPDATE notice SET layout = '{\"form\":9}'", [])
            .unwrap();
        discord.fail_edits.store(1, Ordering::SeqCst);
        press(&bot, &id_of(dm, "kureha:notice:unneeded:")).await;
        a_while().await;
        let edits: Vec<String> = discord
            .take()
            .into_iter()
            .map(|call| match call {
                Call::EditLaid(edit) if !refuse => {
                    assert_eq!(state(&edit), MARK);
                    assert_eq!(labels(&edit), []);
                    text(&edit)
                }
                Call::Edit(edit) if refuse => edit.text,
                other => panic!("the wrong form: {other:?}"),
            })
            .collect();
        assert_eq!(edits.len(), 2, "{edits:?}");
        for edit in &edits {
            assert!(edit.contains(MARK) && edit.contains("\\*r1\\*"), "{edit}");
        }
        let words = page_words(&c);
        assert!(
            words.contains("AI の言葉") && words.contains("r1"),
            "{words}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_partners_layout_refused_at_the_edit_ends_in_a_small_frame_with_no_buttons() {
    let name = "partner-edit-refused";
    let items = [item("r1 に答えますか", "2 件が待っています。")];
    let (bot, discord) = raised(name, &items, false).await;
    let dm = discord.one();
    discord.refuse_edits.store(1, Ordering::SeqCst);
    press(&bot, &id_of(&dm, "kureha:notice:useful:")).await;
    a_while().await;
    let calls = discord.take();
    let [Call::EditLaid(_), Call::EditLaid(last)] = calls.as_slice() else {
        panic!("not two laid-out edits: {calls:?}");
    };
    assert_eq!(state(last), MARK);
    assert!(
        text(last).contains("答えを受け取りました") && !text(last).contains("r1"),
        "{last}"
    );
    assert_eq!(labels(last), []);
    let c = at_db(name);
    assert_eq!(events(&c, "layout_refused"), 1);
    let words = page_words(&c);
    assert!(words.contains("答えを受け取りました"), "{words}");
}

#[tokio::test(start_paused = true)]
async fn a_partners_notice_of_any_size_stays_within_the_limits_and_counts_the_rest() {
    let long = "長".repeat(5000);
    let many: Vec<Value> = (0..60)
        .map(|n| item(&format!("{n} 番に答えますか"), &"理由".repeat(60)))
        .collect();
    let cases = [
        ("partner-long", vec![item(&long, &long)], '…'),
        ("partner-many", many, '件'),
    ];
    for (name, items, says) in cases {
        for refuse in [false, true] {
            let name = format!("{name}-{refuse}");
            let (bot, discord) = raised(&name, &items, refuse).await;
            let calls = discord.take();
            let Call::Laid(dm, _) = &calls[0] else {
                panic!("not laid out: {calls:?}");
            };
            assert_eq!(state(dm), MARK);
            assert!(text(dm).contains(says), "{name}");
            if let Some(Call::Plain(plain)) = calls.get(1) {
                assert!(units(&plain.text) <= 2000 && plain.text.contains(says));
            }
            press(&bot, &id_of(dm, "kureha:notice:useful:")).await;
            a_while().await;
            match discord.take().as_slice() {
                [Call::EditLaid(edit)] if !refuse => {
                    assert_eq!((state(edit), text(edit)), (MARK.to_string(), text(dm)));
                }
                [Call::Edit(edit)] if refuse => assert!(units(&edit.text) <= 2000),
                other => panic!("{name}: {other:?}"),
            }
        }
    }
}

// ---- the answers to presses, on the wire

const APP: u64 = 4242;

/// Discord, as far as the client can tell: it keeps method, path and body of each request.
#[derive(Default)]
struct Http {
    seen: Mutex<Vec<(String, String, Value)>>,
    /// Refuses every laid-out answer.
    refuse: AtomicBool,
}

impl Http {
    fn answer(&self, method: &str, path: &str, body: &str) -> (u16, String) {
        let body: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        let mut seen = self.seen.lock().unwrap();
        seen.push((method.to_string(), path.to_string(), body.clone()));
        let user = json!({"id": PERSON.to_string(), "username": "person",
                          "discriminator": "0", "avatar": null});
        if path.ends_with("/users/@me/channels") {
            let dm = json!({"id": DM.to_string(), "type": 1, "recipients": [user]});
            return (200, dm.to_string());
        }
        if path.ends_with("/oauth2/applications/@me") {
            let app = json!({"id": APP.to_string(), "name": "kureha", "icon": null,
                             "description": "", "bot_public": false,
                             "bot_require_code_grant": false, "owner": null,
                             "verify_key": "00", "team": null});
            return (200, app.to_string());
        }
        if path.contains("/callback") {
            return (204, String::new());
        }
        if path.contains("/webhooks/") && laid(&body) && self.refuse.load(Ordering::SeqCst) {
            let no = json!({"code": 50035, "message": "Invalid Form Body", "errors": {}});
            return (400, no.to_string());
        }
        let message = json!({"id": (500 + seen.len()).to_string(), "channel_id": DM.to_string(),
            "content": "", "author": user, "timestamp": "2026-01-01T00:00:00.000000+00:00",
            "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
            "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0,
            "components": body["components"]});
        (200, message.to_string())
    }

    /// The answers to presses since the last look: method, path and body.
    fn answers(&self) -> Vec<(String, String, Value)> {
        let seen = std::mem::take(&mut *self.seen.lock().unwrap());
        seen.into_iter()
            .filter(|(_, path, _)| path.contains("/webhooks/"))
            .collect()
    }

    /// The one answer, which must be laid out in the place of the acknowledgement.
    fn one(&self) -> Value {
        let mut answers = self.answers();
        assert_eq!(answers.len(), 1, "{answers:?}");
        let (method, path, body) = answers.remove(0);
        in_place(&method, &path, &body);
        body["components"].clone()
    }
}

fn laid(body: &Value) -> bool {
    body["flags"].as_u64().is_some_and(|f| f & V2 != 0)
}

fn in_place(method: &str, path: &str, body: &Value) {
    let original = format!("/webhooks/{APP}/tok77/messages/@original");
    assert!(
        method == "PATCH" && path.ends_with(&original) && laid(body),
        "not an edit of the deferred answer: {method} {path} {body}"
    );
    assert_eq!(body["allowed_mentions"], json!({"parse": []}));
}

/// One request per connection.
async fn serve(mut sock: TcpStream, http: Arc<Http>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16384];
    let (head_end, len) = loop {
        let n = sock.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..i]).to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            break (i + 4, len);
        }
    };
    while buf.len() < head_end + len {
        let n = sock.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut first = head.split_whitespace();
    let method = first.next().unwrap_or_default();
    let path = first.next().unwrap_or_default();
    let body = String::from_utf8_lossy(&buf[head_end..]);
    let (status, payload) = http.answer(method, path, &body);
    let resp = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let _ = sock.write_all(resp.as_bytes()).await;
    let _ = sock.shutdown().await;
}

/// A bot on the record at `path` with a client of its own, which has sent nothing yet.
async fn wired(path: &Path, says: Option<String>) -> (Bot<SerenityDiscord, Says>, Arc<Http>) {
    let http = Arc::new(Http::default());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = http.clone();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(serve(sock, served.clone()));
        }
    });
    let file = path.with_extension("token");
    let _ = std::fs::remove_file(&file);
    std::fs::write(&file, "test-token\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let token = read_token(&file).unwrap();
    let discord = Arc::new(SerenityDiscord::with_base_url(&token, &base));
    (bot_on(path, discord, says), http)
}

/// Waits for a mark; the time is only a watchdog.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..6000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never: {what}");
}

/// The first button whose custom id starts with `prefix` in what `discord` was sent.
async fn sent_id(discord: &Double, prefix: &str) -> String {
    let find = || {
        let calls = discord.calls.lock().unwrap().clone();
        let sent = calls.into_iter().filter_map(|call| match call {
            Call::Laid(_, msg) | Call::Plain(msg) => Some(msg.buttons),
            _ => None,
        });
        let mut ids = sent.flatten().map(|b| b.custom_id);
        ids.find(|id| id.starts_with(prefix))
    };
    until(prefix, || find().is_some()).await;
    find().unwrap()
}

#[tokio::test]
async fn an_approval_is_answered_in_the_place_of_the_acknowledgement() {
    let path = db("wire-approve");
    let c = conn(&path);
    let id = one_draft(&c, SUBJECT, ANN, "伺います。");
    let (bot, discord) = make_bot(&path);
    assert!(approval::offer(&bot, id).await.unwrap());
    let approve = sent_id(&discord, "kureha:approve:").await;
    let (bot, http) = wired(&path, None).await;
    press(&bot, &approve).await;
    let answer = http.one();
    assert_eq!(state(&answer), "🟢 承認済み");
    assert!(text(&answer).contains("承認しました。まだ何も送っていません。"));
    assert_eq!(count(&c, "SELECT count(*) FROM approval"), 1);
}

#[tokio::test]
async fn a_send_and_its_cancel_are_answered_in_the_place_of_the_acknowledgement() {
    let path = db("wire-send");
    let c = conn(&path);
    let id = approved(&c, 1, "会議", "3 時からです。", "3 時に伺います。");
    let (bot, http) = wired(&path, None).await;
    press(&bot, &format!("kureha:send:{id}")).await;
    let answer = http.one();
    let number = count(&c, "SELECT number FROM send");
    assert_eq!(state(&answer), format!("🟡 受付済み ・ 送信 #{number}"));
    assert_eq!(labels(&answer), [("取り消す", RED)]);
    assert_eq!(events(&c, "send_shown"), 1);

    let (bot, http) = wired(&path, None).await;
    press(&bot, &id_of(&answer, "kureha:send-cancel:")).await;
    let answer = http.one();
    assert_eq!(state(&answer), format!("⚪ 取り消し済み ・ 送信 #{number}"));
    assert_eq!(labels(&answer), []);
    assert_eq!(
        count(&c, "SELECT count(*) FROM send WHERE state = 'cancelled'"),
        1
    );
}

#[tokio::test]
async fn no_reply_needed_is_answered_in_the_place_of_the_acknowledgement() {
    let path = db("wire-dismiss");
    let c = conn(&path);
    let id = approved(&c, 1, "会議", "3 時からです。", "3 時に伺います。");
    let number = numbered(&c, id, Timestamp::now());
    let (row, matter) = (
        count(&c, "SELECT id FROM source_observation"),
        count(&c, "SELECT id FROM matter"),
    );
    let (bot, discord) = make_bot(&path);
    let draft = draft(&c, matter, row, ANN, "やはり 3 時に伺います。");
    assert!(approval::offer(&bot, draft).await.unwrap());
    let calls = {
        sent_id(&discord, "kureha:approve:").await;
        discord.take()
    };
    let (Call::Laid(_, msg) | Call::Plain(msg)) = &calls[0] else {
        panic!("{calls:?}");
    };
    let dismiss = msg.buttons.iter().find(|b| b.label == "返信不要にする");
    let (bot, http) = wired(&path, None).await;
    press(&bot, &dismiss.unwrap().custom_id).await;
    let answer = http.one();
    assert_eq!(state(&answer), "⚪ 返信不要");
    assert!(text(&answer).contains(&format!("#{number}")), "{answer}");
    let dropped = "SELECT count(*) FROM matter WHERE state = 'dropped'";
    assert_eq!(count(&c, dropped), 1);
    let live = "SELECT count(*) FROM approval WHERE revoked_at IS NULL";
    assert_eq!(count(&c, live), 0);
    let waiting = "SELECT count(*) FROM send WHERE state = 'waiting'";
    assert_eq!(count(&c, waiting), 0);
}

#[tokio::test]
async fn a_warning_met_at_the_press_is_laid_out_with_its_findings_apart() {
    let path = db("wire-warning");
    let c = conn(&path);
    past(&c);
    let source = format!("{SECRET}に 3 時はどうですか。");
    let id = approved(&c, 1, SUBJECT, &source, "4 時に伺います。");
    let (bot, http) = wired(&path, None).await;
    bot.set_checks(Checks::new(vec![check("数字")]));
    press(&bot, &format!("kureha:send:{id}")).await;
    let answer = http.one();
    assert_eq!(state(&answer), "🟠 検査の警告あり ・ 承認済みの返信");
    assert!(found(&answer).contains(SECRET));
    assert_eq!(labels(&answer), [("警告を承知で送る", RED)]);
    assert_eq!(holding(&c, SECRET), ["source_observation"]);
}

#[tokio::test]
async fn the_partners_feedback_is_answered_in_the_place_of_the_acknowledgement() {
    let path = db("wire-partner");
    let c = conn(&path);
    let says = json!([item("r1 に答えますか", "2 件が待っています。")]);
    let (bot, http) = wired(&path, Some(says.to_string())).await;
    list_time(&bot, &path);
    let sent = "SELECT count(*) FROM notice_message";
    until("the notice was sent", || count(&c, sent) == 1).await;
    http.answers();
    let id = count(&c, "SELECT notice_id FROM notice_message");
    press(&bot, &format!("kureha:notice:useful:{id}")).await;
    let answer = http.one();
    assert_eq!(state(&answer), "🟢 記録済み");
    assert_eq!(events(&c, "partner_notice_feedback"), 1);
}

#[tokio::test]
async fn a_refused_answer_follows_once_as_plain_text() {
    let path = db("wire-refused");
    let c = conn(&path);
    let id = approved(&c, 1, "会議", "3 時からです。", "3 時に伺います。");
    let (bot, http) = wired(&path, None).await;
    http.refuse.store(true, Ordering::SeqCst);
    press(&bot, &format!("kureha:send:{id}")).await;
    let answers = http.answers();
    assert_eq!(answers.len(), 2, "{answers:?}");
    let (method, path, body) = &answers[0];
    in_place(method, path, body);
    let (method, _, body) = &answers[1];
    assert!(method == "POST" && !laid(body), "{method} {body}");
    let words = body["content"].as_str().unwrap();
    assert!(words.contains("受け付けました"), "{words}");
    assert_eq!(all(&body["components"]).len(), 2, "{body}");
    assert_eq!(events(&c, "layout_refused"), 1);
    assert_eq!(events(&c, "send_shown"), 1);
}
