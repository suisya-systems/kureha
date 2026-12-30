//! kureha#475: after an older record was put back, kureha sends and offers nothing by itself that the
//! person has not approved again. The start that finds it so cancels what waits, revokes what was
//! approved and closes the gate; the person is told once, and after the resume word each draft is shown
//! again.
//!
//! Driven through the program's own start (`kureha::bot::start`), with a stand-in for Discord and on a
//! record in a folder of its own. Each start writes its `start` event first, as `main.rs` does. No case
//! needs a port: the approval page goes on without one. Every text is made up.

use jiff::{SignedDuration, Timestamp};
use kureha::bot::no_model::Why;
use kureha::bot::pin::{self, Typed};
use kureha::bot::{
    Bot, Clock, Config, Discord, ForBot, Incoming, InteractionRef, Laid, LaidError, Log, Outgoing,
    StartedModel, approval, gate,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinSet;

const PERSON: u64 = 1;
const DM: u64 = 1001;

/// The first line of the DM about a start on a record that was put back, and its last.
const HEAD: &str = "止めた状態で始めました";
const NEXT: &str = "まだ再開していなければ、確かめてから「再開」と送ってください。";
const PIN: &str = "PIN の間違いで止まった答えのボタンが、また使えることがあります。";
const RESUMED: &str = "再開しました";

const SEND: &str = "kureha:send:";
const CANCEL: &str = "kureha:send-cancel:";

// ---- the stand-in for Discord

#[derive(Debug, Clone, Default)]
struct Shown {
    text: String,
    /// The custom id of each button.
    buttons: Vec<String>,
}

fn plain(msg: Outgoing) -> Shown {
    Shown {
        text: msg.text,
        buttons: msg.buttons.into_iter().map(|b| b.custom_id).collect(),
    }
}

fn laid(msg: Laid) -> Shown {
    fn walk(parts: &Value, out: &mut Shown) {
        for p in parts.as_array().into_iter().flatten() {
            if let Some(text) = p["content"].as_str() {
                out.text.push_str(text);
                out.text.push('\n');
            }
            if let Some(id) = p["custom_id"].as_str() {
                out.buttons.push(id.to_string());
            }
            walk(&p["components"], out);
        }
    }
    let mut out = Shown::default();
    walk(&msg.components, &mut out);
    out
}

/// What Discord does with a message.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum Mood {
    #[default]
    Takes,
    RefusesAll,
    /// It never answers for the DM about the start, and takes every other.
    SilentOnTheDm,
    /// The same for that DM's layout; its plain form is taken once the reply to the resume word was.
    DmAfterTheResume,
}

/// Discord, the same one for every run of a case.
#[derive(Default)]
struct Wire {
    messages: Mutex<Vec<Shown>>,
    replies: Mutex<Vec<Shown>>,
    mood: Mutex<Mood>,
    /// How often the DM about the start was handed over, in either form.
    tried: AtomicU64,
}

/// One run's way to it, which ends with the run.
struct Line {
    wire: Arc<Wire>,
    ended: Arc<AtomicBool>,
}

impl Line {
    async fn take(&self, msg: Shown, is_plain: bool) -> Result<u64, String> {
        if self.ended.load(Ordering::SeqCst) {
            return Err("the run ended".to_string());
        }
        let mood = *self.wire.mood.lock().unwrap();
        let about_the_start = msg.text.contains(HEAD);
        if about_the_start {
            self.wire.tried.fetch_add(1, Ordering::SeqCst);
        }
        match mood {
            Mood::Takes => {}
            Mood::RefusesAll => return Err("made-up outage".to_string()),
            Mood::SilentOnTheDm if about_the_start => std::future::pending().await,
            Mood::DmAfterTheResume if about_the_start && !is_plain => std::future::pending().await,
            Mood::DmAfterTheResume if about_the_start => {
                while self.wire.with(RESUMED) == 0 {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
            Mood::SilentOnTheDm | Mood::DmAfterTheResume => {}
        }
        let mut messages = self.wire.messages.lock().unwrap();
        messages.push(msg);
        Ok(messages.len() as u64)
    }
    fn reply(&self, msg: Shown) {
        self.wire.replies.lock().unwrap().push(msg);
    }
}

impl Wire {
    fn with(&self, words: &str) -> usize {
        let messages = self.messages.lock().unwrap();
        messages.iter().filter(|m| m.text.contains(words)).count()
    }
}

impl Discord for Line {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.take(plain(msg), true).await.map(|_| ())
    }
    async fn send_note(&self, _: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        self.take(plain(msg), true).await.map(Some)
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        let taken = self.take(laid(msg), false).await;
        taken.map(|_| ()).map_err(LaidError::Failed)
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let taken = self.take(laid(msg), false).await;
        taken.map(Some).map_err(LaidError::Failed)
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.reply(plain(msg));
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.reply(plain(msg));
        Ok(())
    }
    async fn followup_laid(&self, _: &InteractionRef, msg: Laid) -> Result<(), LaidError> {
        self.reply(laid(msg));
        Ok(())
    }
    async fn answer_deferred(&self, _: &InteractionRef, msg: Laid) -> Result<(), LaidError> {
        self.reply(laid(msg));
        Ok(())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// Runs with tokio's paused clock, from the moment the run began.
struct Wall(Timestamp, tokio::time::Instant);
impl Clock for Wall {
    fn now(&self) -> Timestamp {
        self.0 + SignedDuration::try_from(self.1.elapsed()).unwrap()
    }
}

// ---- the rig

/// Lets `secs` of the paused clock pass; the blocking pool gets a real moment at each.
async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(1))).await;
    }
}

/// One record, and the Discord that is the same over all runs on it.
struct World {
    dir: PathBuf,
    db: PathBuf,
    wire: Arc<Wire>,
}

impl World {
    fn new(name: &str) -> World {
        let dir =
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("put-back-approvals-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("kureha.db");
        drop(store::open(&db).unwrap());
        World {
            dir,
            db,
            wire: Arc::default(),
        }
    }

    /// A start of `kureha bot` on the record.
    fn start(&self) -> Run {
        let events = Arc::new(EventLog::open(&self.db).unwrap());
        events.record(store::kind::START, "bot", "");
        let ended = Arc::new(AtomicBool::new(false));
        let line = Line {
            wire: self.wire.clone(),
            ended: ended.clone(),
        };
        let isolated = ForBot::NoModel {
            why: Why::Unset,
            said: "made up".to_string(),
            person_key: None,
        };
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(60),
            stop_limit: Duration::from_secs(5),
        };
        let bot = kureha::bot::start(
            isolated,
            |_| panic!("a start with no model made one"),
            config,
            Arc::new(line),
            &self.db,
            Arc::new(Quiet),
            events,
        )
        .unwrap();
        bot.set_clock(Arc::new(Wall(
            Timestamp::now(),
            tokio::time::Instant::now(),
        )));
        Run {
            bot,
            db: self.db.clone(),
            wire: self.wire.clone(),
            from: self.wire.messages.lock().unwrap().len(),
            ended,
            loops: JoinSet::new(),
        }
    }

    /// Copies the record as it is now to `name`.
    fn copy(&self, name: &str) -> PathBuf {
        let to = self.dir.join(name);
        std::fs::copy(&self.db, &to).unwrap();
        to
    }

    /// The way back of `docs/release.md`, section 5: the record is moved aside, and the older one is
    /// copied to its place. The mark stays.
    fn put_back(&self, older: &Path) {
        let aside = |more: &str| PathBuf::from(format!("{}{more}", self.db.display()));
        std::fs::rename(&self.db, aside(".newer")).unwrap();
        if aside("-journal").exists() {
            std::fs::rename(aside("-journal"), aside(".newer-journal")).unwrap();
        }
        std::fs::copy(older, &self.db).unwrap();
    }

    fn mood(&self, mood: Mood) {
        *self.wire.mood.lock().unwrap() = mood;
    }

    fn told(&self) -> usize {
        self.wire.with(HEAD)
    }

    fn tried(&self) -> u64 {
        self.wire.tried.load(Ordering::SeqCst)
    }
}

/// One run of the bot. Its loops and its way to Discord end with it.
struct Run {
    bot: Bot<Line, StartedModel>,
    db: PathBuf,
    wire: Arc<Wire>,
    /// How many messages there were before it.
    from: usize,
    ended: Arc<AtomicBool>,
    loops: JoinSet<()>,
}

impl Drop for Run {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::SeqCst);
    }
}

impl Run {
    fn gate(&mut self) {
        self.loops.spawn(gate::run(self.bot.clone()));
    }

    fn approvals(&mut self) {
        let run = approval::run(self.bot.clone(), self.db.clone());
        self.loops.spawn(run);
    }

    async fn end(self) {
        drop(self);
        settle(2).await;
    }

    async fn say(&self, text: &str) {
        let said = Incoming::Message {
            channel: DM,
            guild: None,
            author: PERSON,
            text: text.into(),
        };
        self.bot.handle(said).await.unwrap();
        settle(4).await;
    }

    async fn press(&self, custom_id: &str) {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        let press = Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id,
                token: format!("t{id}"),
            },
            custom_id: custom_id.to_string(),
        };
        self.bot.handle(press).await.unwrap();
        settle(3).await;
    }

    /// What Discord took in this run.
    fn messages(&self) -> Vec<Shown> {
        self.wire.messages.lock().unwrap()[self.from..].to_vec()
    }

    /// The buttons this run sent whose id begins with `prefix`, the newest last.
    fn buttons(&self, prefix: &str) -> Vec<String> {
        let all = self.messages().into_iter().flat_map(|m| m.buttons);
        all.filter(|id| id.starts_with(prefix)).collect()
    }

    fn button(&self, prefix: &str) -> String {
        let found = self.buttons(prefix).pop();
        found.unwrap_or_else(|| panic!("no {prefix}: {:#?}", self.messages()))
    }

    /// The approve buttons this run sent of `draft`.
    fn approve(&self, draft: i64) -> Vec<String> {
        self.buttons(&format!("kureha:approve:{draft}:"))
    }

    fn conn(&self) -> Connection {
        store::open(&self.db).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn is_open(&self) -> bool {
        let row = self.count("SELECT open FROM gate WHERE id = 1") == 1;
        assert_eq!(row, self.bot.children().is_open(), "the row and the run");
        row
    }

    /// The text of the one DM about the start that this run brought.
    fn the_dm(&self) -> String {
        let mut found = self.messages();
        found.retain(|m| m.text.contains(HEAD));
        assert_eq!(found.len(), 1, "one DM: {:#?}", self.messages());
        found.remove(0).text
    }
}

fn held(sends: usize, approvals: usize) -> String {
    format!("送信待ちを{sends}件取り消し、承認を{approvals}件無効にしました。")
}

// ---- the rows

/// A mail, its open matter and a draft to its sender with `body`; the draft's number.
fn drafted(c: &Connection, body: &str) -> i64 {
    static NEXT_MAIL: AtomicU64 = AtomicU64::new(1);
    let n = NEXT_MAIL.fetch_add(1, Ordering::SeqCst);
    let detail = json!({"thread": format!("t{n}"), "from": "ann@example.com", "subject": "Lunch",
                        "date": "2026-12-26T00:00:00Z"});
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', 'Lunch on Friday?', ?2, '2026-12-26T00:00:00Z')",
        params![format!("<m{n}@example.com>"), detail.to_string()],
    )
    .unwrap();
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', 'Lunch', ?1, 'open', 'ai', '2026-12-26T00:00:00Z')",
        [c.last_insert_rowid()],
    )
    .unwrap();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, '[\"ann@example.com\"]', 'v1', '2026-12-26T00:10:00Z')",
        params![c.last_insert_rowid(), body],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// The person's live approval of a new draft with `body`; the numbers of the draft and of the approval.
fn approved(c: &Connection, body: &str) -> (i64, i64) {
    let draft = drafted(c, body);
    c.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
         VALUES (1, ?1, ?2, '[\"ann@example.com\"]', 'v1', 'discord_button',
                 '2026-12-26T00:20:00Z')",
        params![draft, body],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    c.execute(
        "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, source_version, at)
         VALUES (1, ?1, 'bound', ?2, '[\"ann@example.com\"]', 'v1', '2026-12-26T00:20:00Z')",
        params![draft, body],
    )
    .unwrap();
    let detail = json!({"shown": c.last_insert_rowid()}).to_string();
    let event = "approval_bound";
    store::append(c, Timestamp::now(), event, &id.to_string(), &detail).unwrap();
    assert!(approval::live(c, id).unwrap());
    (draft, id)
}

/// A send of `approval` that waits; its number.
fn waiting(c: &Connection, approval: i64) -> i64 {
    match gate::submit(c, approval, Timestamp::now()).unwrap() {
        gate::Submitted::Queued { number, .. } => number,
        _ => panic!("not numbered"),
    }
}

const REVOKED: &str = "SELECT count(*) FROM approval WHERE revoked_at IS NOT NULL";
const NUMBERED: &str = "SELECT count(*) FROM send";
const GONE_OUT: &str = "SELECT count(*) FROM send WHERE state IN ('sent', 'unknown')";

// ---- 1. the first pass of the gate, and one more restart

#[tokio::test(start_paused = true)]
async fn nothing_waits_is_offered_or_goes_at_the_first_pass_and_after_one_more_restart() {
    let world = World::new("first-pass");
    let run = world.start();
    let (_, sent_since) = approved(&run.conn(), "Friday works for me.");
    let (_, cancelled_since) = approved(&run.conn(), "Yes, gladly.");
    let number = waiting(&run.conn(), cancelled_since);
    run.end().await;
    let older = world.copy("older.db");

    let mut run = world.start();
    run.gate();
    settle(20).await;
    run.press(&run.button(&format!("{SEND}{sent_since}"))).await;
    run.press(&run.button(&format!("{CANCEL}{number}"))).await;
    assert_eq!(run.count(NUMBERED), 2);
    let cancelled = "SELECT count(*) FROM send WHERE state = 'cancelled'";
    assert_eq!(run.count(cancelled), 1);
    run.end().await;
    world.put_back(&older);

    for start in ["the first start", "one more restart"] {
        let mut run = world.start();
        run.gate();
        run.approvals();
        // Longer than the undo window.
        settle(400).await;
        let offered = [run.buttons(SEND), run.buttons(CANCEL)].concat();
        assert_eq!(offered, Vec::<String>::new(), "{start}");
        assert_eq!(run.count(GONE_OUT), 0, "{start}");
        assert_eq!(run.count(cancelled), 1, "{start}");
        assert_eq!(run.count(REVOKED), 2, "{start}");
        assert!(!run.is_open(), "{start}");
        assert_eq!(world.told(), 1, "{start}");
        if start == "the first start" {
            let dm = run.the_dm();
            assert!(dm.contains(&held(1, 2)), "{dm}");
            assert!(dm.contains(NEXT), "{dm}");
        }
        run.end().await;
    }
}

// ---- 2. approved again

/// A put-back record with a draft whose approval is live and one that was shown and never approved.
async fn with_two_drafts(name: &str) -> (World, [i64; 2]) {
    let world = World::new(name);
    let run = world.start();
    let shown = drafted(&run.conn(), "See you at noon.");
    run.end().await;
    let mut run = world.start();
    run.approvals();
    settle(20).await;
    assert_eq!(run.approve(shown).len(), 1);
    let (approved, _) = approved(&run.conn(), "Friday works for me.");
    run.end().await;
    let older = world.copy("older.db");
    world.start().end().await;
    world.put_back(&older);
    (world, [shown, approved])
}

#[tokio::test(start_paused = true)]
async fn after_the_resume_each_draft_comes_once_and_only_a_new_approval_sends() {
    let (world, drafts) = with_two_drafts("again").await;
    let mut run = world.start();
    run.gate();
    run.approvals();
    settle(60).await;
    for draft in drafts {
        assert_eq!(run.approve(draft).len(), 0, "while the gate is closed");
    }
    run.say("再開").await;
    settle(60).await;
    for draft in drafts {
        assert_eq!(run.approve(draft).len(), 1, "{:#?}", run.messages());
    }
    assert_eq!(run.buttons(SEND), Vec::<String>::new());

    run.press(&run.approve(drafts[1])[0]).await;
    settle(30).await;
    assert_eq!(run.count(NUMBERED), 0, "an approval alone numbers nothing");
    let offers = run.buttons(SEND);
    assert_eq!(offers.len(), 1, "{:#?}", run.messages());
    run.press(&offers[0]).await;
    assert_eq!(run.count(NUMBERED), 1);
    run.end().await;

    let mut run = world.start();
    run.gate();
    run.approvals();
    settle(60).await;
    for draft in drafts {
        assert_eq!(run.approve(draft).len(), 0, "shown already in this life");
    }
}

/// A draft written after the start is offered by the pass that writes it (`Bot::draft_matters` ends in
/// `approval::offer`), and not by the start's own look, whichever comes first.
#[tokio::test(start_paused = true)]
async fn an_outage_after_the_resume_shows_no_draft_twice() {
    for (name, written_first) in [("outage", false), ("outage-late", true)] {
        let (world, [shown, approved]) = with_two_drafts(name).await;
        let mut run = world.start();
        run.gate();
        let copies = "SELECT count(*) FROM approval_shown WHERE kind = 'offered'";
        let before = run.count(copies);
        if !written_first {
            run.approvals();
        }
        settle(20).await;
        run.say("再開").await;
        world.mood(Mood::RefusesAll);
        if !written_first {
            settle(30).await;
        }
        let new = drafted(&run.conn(), "No reply.");
        assert!(approval::offer(&run.bot, new).await.unwrap());
        if written_first {
            run.approvals();
        }
        settle(600).await;
        world.mood(Mood::Takes);
        settle(900).await;
        for draft in [shown, approved, new] {
            let buttons = run.approve(draft).len();
            assert_eq!(buttons, 1, "{name}, draft {draft}: {:#?}", run.messages());
        }
        assert_eq!(run.count(copies), before + 3, "{name}: one copy each");
        run.end().await;

        let mut run = world.start();
        run.approvals();
        settle(60).await;
        assert_eq!(run.buttons("kureha:approve:"), Vec::<String>::new());
    }
}

// ---- 3. what was sent or cancelled already

#[tokio::test(start_paused = true)]
async fn an_approval_whose_send_went_or_was_cancelled_stays_and_is_not_shown_again() {
    let world = World::new("ended");
    let mut run = world.start();
    let (open, never_sent) = approved(&run.conn(), "Friday works for me.");
    let (sent, sent_approval) = approved(&run.conn(), "Thanks, see you then.");
    let (dropped, dropped_approval) = approved(&run.conn(), "Yes, gladly.");
    let goes = waiting(&run.conn(), sent_approval);
    let stays = waiting(&run.conn(), dropped_approval);
    run.gate();
    // A send of this run gets its cancel button as a DM after a minute; one is pressed, and the window of
    // the other passes.
    settle(90).await;
    run.press(&run.button(&format!("{CANCEL}{stays}"))).await;
    settle(400).await;
    let state = |run: &Run, number: i64| -> String {
        let sql = "SELECT state FROM send WHERE number = ?1";
        let conn = run.conn();
        conn.query_row(sql, [number], |r| r.get(0)).unwrap()
    };
    assert_eq!(state(&run, goes), "sent");
    assert_eq!(state(&run, stays), "cancelled");
    run.end().await;
    let older = world.copy("older.db");
    world.start().end().await;
    world.put_back(&older);

    let mut run = world.start();
    run.gate();
    run.approvals();
    settle(60).await;
    let revoked: Vec<i64> = {
        let conn = run.conn();
        let sql = "SELECT id FROM approval WHERE revoked_at IS NOT NULL";
        let mut rows = conn.prepare(sql).unwrap();
        let rows = rows.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    };
    assert_eq!(revoked, [never_sent]);
    assert_eq!(state(&run, goes), "sent");
    assert_eq!(state(&run, stays), "cancelled");
    let dm = run.the_dm();
    assert!(dm.contains(&held(0, 1)), "{dm}");

    run.say("再開").await;
    settle(60).await;
    assert_eq!(run.approve(open).len(), 1, "{:#?}", run.messages());
    for draft in [sent, dropped] {
        assert_eq!(run.approve(draft).len(), 0, "{:#?}", run.messages());
    }
}

// ---- 4. the DM and a Discord that does not take it

/// A put-back record with a live approval, and the number of its draft.
async fn with_one_approval(name: &str) -> (World, i64) {
    let world = World::new(name);
    let run = world.start();
    let (draft, _) = approved(&run.conn(), "Friday works for me.");
    run.end().await;
    let older = world.copy("older.db");
    world.start().end().await;
    world.put_back(&older);
    (world, draft)
}

#[tokio::test(start_paused = true)]
async fn a_dm_that_was_not_taken_is_told_by_the_next_run_once() {
    let (world, _) = with_one_approval("refused").await;
    world.mood(Mood::RefusesAll);
    let mut run = world.start();
    run.gate();
    settle(60).await;
    assert!(world.tried() > 0, "it was tried");
    assert_eq!(world.told(), 0);
    run.end().await;

    world.mood(Mood::Takes);
    let mut run = world.start();
    run.gate();
    settle(120).await;
    let dm = run.the_dm();
    assert!(dm.contains(&held(0, 1)), "{dm}");
    run.end().await;
    let mut run = world.start();
    run.gate();
    settle(120).await;
    assert_eq!(world.told(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_dm_discord_never_answers_for_does_not_hold_the_gate_up() {
    let (world, draft) = with_one_approval("silent").await;
    world.mood(Mood::SilentOnTheDm);
    let mut run = world.start();
    run.gate();
    run.approvals();
    settle(20).await;
    let first = world.tried();
    assert!(first > 0, "it was tried");
    run.say("再開").await;
    settle(60).await;
    let approve = run.approve(draft);
    assert_eq!(approve.len(), 1, "{:#?}", run.messages());
    run.press(&approve[0]).await;
    settle(30).await;
    assert_eq!(run.buttons(SEND).len(), 1, "{:#?}", run.messages());
    settle(60).await;
    assert!(world.tried() > first + 1, "it is tried again");
    world.mood(Mood::Takes);
    settle(120).await;
    run.the_dm();
}

#[tokio::test(start_paused = true)]
async fn a_dm_taken_after_the_reply_to_the_resume_is_still_true() {
    let (world, _) = with_one_approval("late").await;
    world.mood(Mood::DmAfterTheResume);
    let mut run = world.start();
    run.gate();
    settle(2).await;
    run.say("再開").await;
    settle(20).await;
    let dm = run.the_dm();
    let place = |words: &str| {
        let all = run.messages();
        all.iter().position(|m| m.text.contains(words)).unwrap()
    };
    assert!(place(RESUMED) < place(HEAD), "{:#?}", run.messages());
    assert!(dm.contains(NEXT), "{dm}");
    assert!(run.is_open());
}

// ---- 5. the PIN

#[tokio::test(start_paused = true)]
async fn the_line_on_the_pin_is_said_only_where_one_is_set() {
    for (name, with_pin) in [("pin", true), ("no-pin", false)] {
        let world = World::new(name);
        let run = world.start();
        if with_pin {
            let typed = Typed::new("482913");
            pin::set_with(&run.conn(), &typed, 1000, Timestamp::now()).unwrap();
        }
        run.end().await;
        let older = world.copy("older.db");
        world.start().end().await;
        world.put_back(&older);
        let mut run = world.start();
        run.gate();
        settle(20).await;
        let dm = run.the_dm();
        assert!(dm.contains(&held(0, 0)), "{dm}");
        assert_eq!(dm.contains(PIN), with_pin, "{dm}");
    }
}

// ---- 6. a new record, an ordinary restart, and what only looks new

#[tokio::test(start_paused = true)]
async fn a_new_record_and_an_ordinary_restart_go_on_and_every_older_record_is_held() {
    let world = World::new("history");
    let empty = world.copy("empty.db");
    let mut run = world.start();
    run.gate();
    settle(60).await;
    assert!(run.is_open(), "a new record starts open");
    let (_, offered) = approved(&run.conn(), "Friday works for me.");
    let (_, pressed) = approved(&run.conn(), "Yes, gladly.");
    let number = waiting(&run.conn(), pressed);
    run.end().await;
    let older = world.copy("older.db");

    let mut run = world.start();
    run.gate();
    settle(270).await;
    assert!(run.is_open(), "an ordinary restart");
    assert_eq!(run.buttons(&format!("{SEND}{offered}")).len(), 1);
    assert_eq!(run.buttons(&format!("{CANCEL}{number}")).len(), 1);
    assert_eq!(run.count(GONE_OUT), 0, "the whole window is counted anew");
    settle(90).await;
    assert_eq!(run.count(GONE_OUT), 1);
    assert_eq!(world.told(), 0);
    run.end().await;

    for (copy, sends, approvals) in [(&older, 1, 2), (&empty, 0, 0)] {
        world.put_back(copy);
        let mut run = world.start();
        run.gate();
        settle(60).await;
        let dm = run.the_dm();
        assert!(dm.contains(&held(sends, approvals)), "{dm}");
        assert!(!run.is_open(), "{}", copy.display());
        run.end().await;
    }

    // Only `kureha pin set` ran on it: nothing tells whether kureha was used since.
    let world = World::new("only-a-pin");
    let conn = store::open(&world.db).unwrap();
    pin::set_with(&conn, &Typed::new("482913"), 1000, Timestamp::now()).unwrap();
    let mut run = world.start();
    run.gate();
    settle(60).await;
    assert!(run.the_dm().contains(PIN));
    assert!(!run.is_open());
}
