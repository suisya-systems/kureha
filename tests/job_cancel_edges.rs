//! kureha#322, beside `tests/job_cancel.rs`: a page that came does not go out while the record keeps its card
//! from getting `中止`, and two presses at once are one cancel.
//!
//! The row of the job and of its card are written here; no desk is set. Every text is made up. No case needs
//! a port. A write that fails is a trigger in the database.

use jiff::tz::{self, TimeZone};
use kureha::bot::desk::{self, Caller};
use kureha::bot::job::Jobs;
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const NAME: &str = "0123456789abcdef0123456789abcdef";
const CANCEL: &str = "kureha:lookup:cancel:";
const ALREADY: &str = "この調べものの中止は、もう受け付けています。いまの状態はカードにあります。";

/// What Discord took, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Took {
    CardWithCancel,
    Card,
    /// A message of the end: its frame or its page.
    End,
}

#[derive(Default)]
struct StandIn {
    took: Mutex<Vec<Took>>,
    /// The message of each, and whether it was an edit of it.
    at: Mutex<Vec<(u64, bool)>>,
    /// The id of the newest button `中止`.
    button: Mutex<String>,
    replies: Mutex<Vec<String>>,
    /// No edit gets an answer.
    no_edits: AtomicBool,
}

impl StandIn {
    fn take(&self, all: &str) -> Option<u64> {
        // The message 1 is the card that was there before.
        let sent = self.at.lock().unwrap().iter().filter(|at| !at.1).count();
        let id = sent as u64 + 2;
        self.note(all, id, false);
        Some(id)
    }

    fn note(&self, all: &str, id: u64, edit: bool) {
        let button = all.find(CANCEL);
        let took = match (all.contains("**調べもの #"), button) {
            (true, Some(at)) => {
                let button = &all[at..at + CANCEL.len() + NAME.len()];
                *self.button.lock().unwrap() = button.to_string();
                Took::CardWithCancel
            }
            (true, None) => Took::Card,
            _ => Took::End,
        };
        self.took.lock().unwrap().push(took);
        self.at.lock().unwrap().push((id, edit));
    }

    fn edit(&self, id: u64, all: &str) -> Result<(), LaidError> {
        if self.no_edits.load(Ordering::SeqCst) {
            return Err(LaidError::Failed("no answer".to_string()));
        }
        self.note(all, id, true);
        Ok(())
    }

    fn ends(&self) -> usize {
        let took = self.took.lock().unwrap();
        took.iter().filter(|t| **t == Took::End).count()
    }
}

fn whole(msg: &Outgoing) -> String {
    let ids = msg.buttons.iter().map(|b| b.custom_id.as_str());
    [msg.text.as_str()].into_iter().chain(ids).collect()
}

fn laid(components: &Value) -> String {
    components.to_string()
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.take(&whole(&msg));
        Ok(())
    }
    async fn send_note(&self, _: u64, msg: Outgoing) -> Result<Option<u64>, String> {
        Ok(self.take(&whole(&msg)))
    }
    async fn edit(&self, _: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        StandIn::edit(self, id, &whole(&msg)).map_err(|e| e.to_string())
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        self.take(&laid(&msg.components));
        Ok(())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        Ok(self.take(&laid(&msg.components)))
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        StandIn::edit(self, id, &laid(&msg.components))
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
}

struct Silent;

impl Model for Silent {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok("an answer".to_string())
    }
}

struct Quiet;

impl Log for Quiet {
    fn line(&self, _: &str) {}
}

/// Lets `secs` of the paused clock pass; the blocking pool gets a real moment at each.
async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2))).await;
    }
}

/// Longer than the loop sleeps.
const WAKE: u64 = 32;

struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    bot: Bot<StandIn, Silent>,
    task: Option<JoinHandle<()>>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// A record with one job in `state`, whose card is the message 1 and showed `drawn` last. The loop does
/// not run yet.
fn rig(name: &str, state: &str, drawn: &str) -> Rig {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("job-cancel-edges-{name}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("kureha.db");
    let page = match state {
        "done" => "'A tower.', '2026-12-26T00:10:00Z'",
        _ => "NULL, NULL",
    };
    let conn = store::open(&path).unwrap();
    conn.execute_batch(&format!(
        "INSERT INTO job (id, account, key, request, state, made_at, minutes, cost_limit_micros,
             currency, wait_hours, stop_work_minutes, stop_hours, desk, folder, command, called_at,
             wait_from, taken, worked_seconds, cost_micros, cost_final, asked_no, page, ended_at)
         VALUES (1, 1, 'k', '灯台の高さ', '{state}', '2026-12-26T00:00:00Z', 20, 1000000,
             'USD', 24, 30, 26, 'd', '/f', '[\"/nowhere/desk\"]', '2026-12-26T00:00:00Z',
             '2026-12-26T00:00:00Z', 1, 60, 250000, 1, 1, {page});
         INSERT INTO job_card (job_id, account, name, channel, form, message_id, drawn)
         VALUES (1, 1, '{NAME}', {DM}, 'laid', 1, {drawn});"
    ))
    .unwrap();
    drop(conn);
    let log = Arc::new(Quiet);
    let zone = TimeZone::fixed(tz::offset(9));
    let now = "2026-12-26T00:11:00Z".parse().unwrap();
    let settings = desk::read(&|_: &str| None, now);
    let caller = Caller::within(log.clone(), Duration::from_secs(5));
    let jobs = Jobs::new(&path, settings, zone.clone(), caller, log.clone()).unwrap();
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let discord = Arc::new(StandIn::default());
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), Silent, log, events);
    bot.set_time_zone(zone);
    bot.set_look_ups(Arc::new(jobs.with_clock(move || now)));
    Rig {
        path,
        discord,
        bot,
        task: None,
    }
}

impl Rig {
    fn sql(&self, sql: &str) {
        store::open(&self.path).unwrap().execute_batch(sql).unwrap();
    }

    fn start(&mut self) {
        let bot = self.bot.clone();
        self.task = Some(tokio::spawn(async move { bot.look_up_loop().await }));
    }

    fn press(&self, id: u64) -> JoinHandle<()> {
        self.press_on(id, format!("{CANCEL}{NAME}"))
    }

    fn press_on(&self, id: u64, custom_id: String) -> JoinHandle<()> {
        self.bot.handle(Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id,
                token: format!("t{id}"),
            },
            custom_id,
        })
    }

    fn marks(&self) -> (Option<String>, Option<String>, Option<String>) {
        let sql = "SELECT cancel_asked_at, withheld_at, page FROM job";
        let conn = store::open(&self.path).unwrap();
        let row = conn.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)));
        row.unwrap()
    }
}

/// Each way the record can keep the card from getting its button while the page is there: how it begins,
/// and how it ends.
#[tokio::test(start_paused = true)]
async fn no_page_goes_out_while_the_record_keeps_the_button_from_the_card() {
    const BEFORE: &str = "'2:open::false:working'";
    const KEPT: &str = "CREATE TRIGGER fails BEFORE UPDATE ON job_card
         WHEN OLD.message_id IS NOT NULL AND NEW.message_id IS NULL
         BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;";
    const UNDRAWN: &str = "CREATE TRIGGER fails BEFORE UPDATE ON job_card WHEN NEW.drawn IS NULL
         BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;";
    const MEND: &str = "DROP TRIGGER fails;";
    let all = [
        ("recovery", "NULL", false, KEPT, MEND),
        ("before-the-edit", BEFORE, false, UNDRAWN, MEND),
        ("given-up", BEFORE, true, KEPT, MEND),
        (
            "unread",
            BEFORE,
            false,
            "UPDATE job_card SET note = 'x', note_at = 'no time';",
            "UPDATE job_card SET note = NULL, note_at = NULL;",
        ),
    ];
    let mut out = Vec::new();
    for (name, drawn, no_edits, breaks, mends) in all {
        let mut r = rig(name, "done", drawn);
        r.discord.no_edits.store(no_edits, Ordering::SeqCst);
        r.sql(breaks);
        r.start();
        settle(WAKE * 6).await;
        if r.discord.ends() > 0 {
            out.push(name);
            continue;
        }
        r.sql(mends);
        // The longest wait of a telling that failed a few times.
        settle(WAKE * 20).await;
        let took = r.discord.took.lock().unwrap().clone();
        assert_eq!(took.first(), Some(&Took::CardWithCancel), "{name}");
        assert_eq!(r.discord.ends(), 2, "{name}: the frame and the page, once");
    }
    assert_eq!(out, Vec::<&str>::new(), "a page went out with no button");
}

/// Discord took the new card, and the write of that fails for a while: that card is the one that stays,
/// its button works meanwhile, and the page follows it once, unless the button was pressed.
#[tokio::test(start_paused = true)]
async fn a_new_card_whose_id_is_not_written_yet_is_not_sent_again() {
    for pressed in [false, true] {
        let mut r = rig(&format!("sent-{pressed}"), "done", "NULL");
        r.sql(
            "CREATE TRIGGER fails BEFORE UPDATE ON job_card WHEN NEW.message_id IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;",
        );
        r.start();
        settle(WAKE * 6).await;
        assert_eq!(*r.discord.took.lock().unwrap(), [Took::CardWithCancel]);
        let button = r.discord.button.lock().unwrap().clone();
        assert_ne!(button, format!("{CANCEL}{NAME}"), "a name of its own");
        if pressed {
            r.press_on(1, button).await.unwrap();
            assert!(r.marks().1.is_some(), "held back");
            settle(WAKE * 2).await;
            assert_eq!(r.discord.took.lock().unwrap().len(), 1);
        }
        r.sql("DROP TRIGGER fails;");
        settle(WAKE * 20).await;
        let took = r.discord.took.lock().unwrap().clone();
        let at = r.discord.at.lock().unwrap().clone();
        // The last is the same card, which says then what became of the page.
        if pressed {
            assert_eq!(took, [Took::CardWithCancel, Took::Card]);
            assert_eq!(at, [(2, false), (2, true)]);
        } else {
            let all = [Took::CardWithCancel, Took::End, Took::End, Took::Card];
            assert_eq!(took, all);
            assert_eq!(at, [(2, false), (3, false), (4, false), (2, true)]);
        }
    }
}

/// An end with no page has nothing to hold back, and waits for nothing of its card.
#[tokio::test(start_paused = true)]
async fn an_end_without_a_page_is_told_beside_a_card_that_does_not_read() {
    let mut r = rig("no-page", "failed", "'3:open::false:false:'");
    r.sql(
        "UPDATE job SET reason = 'error', ended_at = '2026-12-26T00:10:00Z', request = x'ff';
         UPDATE job_card SET note = 'x', note_at = 'no time';",
    );
    r.start();
    settle(WAKE).await;
    assert_eq!(r.discord.ends(), 1);
}

/// What Discord does not take holds no page back; the record does not stand in the way here.
#[tokio::test(start_paused = true)]
async fn a_page_goes_out_where_only_discord_keeps_the_edit() {
    let mut r = rig("discord", "done", "'2:open::false:working'");
    r.discord.no_edits.store(true, Ordering::SeqCst);
    r.start();
    settle(WAKE).await;
    assert_eq!(r.discord.ends(), 2);
}

#[tokio::test(start_paused = true)]
async fn two_presses_at_once_are_one_cancel() {
    for state in ["open", "done"] {
        let r = rig(&format!("crossed-{state}"), state, "'3:open::false:false:'");
        let (one, two) = (r.press(1), r.press(2));
        one.await.unwrap();
        two.await.unwrap();
        assert_eq!(*r.discord.replies.lock().unwrap(), [ALREADY], "{state}");
        let (asked, withheld, page) = r.marks();
        let done = state == "done";
        assert_eq!((asked.is_some(), withheld.is_some()), (!done, done));
        assert_eq!(page, None);
    }
}
