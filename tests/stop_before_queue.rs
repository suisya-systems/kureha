//! kureha#487: what work that asked the model has made ready is not queued once a "stop" came since the
//! work began, also when a resume has followed. `stop_before_child.rs` holds the same work up to the
//! start of the model's child; here the stop comes after the answer.
//!
//! Each place that queues after a model call is here, with no stop (its DM goes) and with a whole stop
//! and a whole resume, carried out while the work itself has no wait. No makiba, no network; the model
//! is a script, and all mail and entries are made up.

#[path = "common/decisions.rs"]
mod decisions;

use decisions::*;
use jiff::civil::Time;
use kureha::bot::{
    Bot, Children, Config, Discord, InteractionRef, Log, Model, ModelError, Outgoing, Source,
    about_you, methods,
};
use kureha::store::{self, EventLog, Who};
use rusqlite::{Connection, params};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ANN: &str = "ann@example.com";
const ADDR: &str = "127.0.0.1:4000";
/// A message that asks for nothing the program itself reads.
const TALK: &str = "こんにちは";
/// One in which the program sees the request for a reminder.
const ASKS: &str = "会議の10分前にリマインドして";
/// What kureha says of a question that a stop left unanswered (kureha#488).
const UNANSWERED: &str = "停止したので、答えていません。もう一度送ってください。";
/// What kureha says of a reminder: that a stop ended it, that nothing is remembered yet, that it could
/// not be written.
const STOPPED: &str = "覚えていません。kureha は停止していました。";
const NOT_YET: &str = "まだ覚えていません";
const UNWRITTEN: &str = "お知らせを記録できませんでした";
/// A line on a reminder that does not read.
const UNREADABLE: &str = "an answer\n{W} remind {\"at\":7}";

type Words = &'static [&'static str];

const BOTH: Words = &["stop", "resume"];
/// What the person says meanwhile, and how many messages there are then: the work's one DM, or the two
/// replies to the person's own words.
const RUNS: [(Words, usize); 2] = [(&[], 1), (BOTH, 2)];
/// The same for a talk, whose question is told to be unanswered behind the two replies.
const TALKS: [(Words, usize); 2] = [(&[], 1), (BOTH, 3)];

/// The person's `words`, each carried out whole on another thread while the caller waits; only for a
/// runtime of several threads.
fn says<D: Discord, M: Model>(bot: &Bot<D, M>, words: Words) -> Act {
    let (bot, runtime) = (bot.clone(), tokio::runtime::Handle::current());
    Box::new(move || {
        let all = std::thread::spawn(move || {
            for word in words {
                let task = {
                    let _in = runtime.enter();
                    bot.handle(dm(word))
                };
                runtime.block_on(task).unwrap();
            }
        });
        all.join().unwrap();
    })
}

/// Has the model give `answer`, with `words` said right before it does.
fn answers<D: Discord>(r: &Rig, bot: &Bot<D, Script>, answer: &str, words: Words) {
    let mut answers = r.model.answers.lock().unwrap();
    answers.push_back(answer.to_string());
    *r.model.during.lock().unwrap() = Some(says(bot, words));
}

/// Another bot on the record and the clock of `r`.
fn another<D: Discord, M: Model>(
    r: &Rig,
    discord: Arc<D>,
    model: M,
    log: Arc<dyn Log>,
) -> Bot<D, M> {
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(300),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&r.path).unwrap());
    let bot = Bot::with_events(config, discord, model, log, events);
    bot.set_clock(r.wall.clone());
    bot
}

/// Waits until `count` messages are there, and then as long as one too many may take to come.
async fn sent(r: &Rig, count: usize) -> Vec<String> {
    for _ in 0..300 {
        if r.texts().len() >= count {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    r.texts()
}

fn with(sent: &[String], words: &str) -> usize {
    sent.iter().filter(|t| t.contains(words)).count()
}

/// No notice is left for a later start, and each of the `dropped` ones is told of once.
fn none_left(r: &Rig, dropped: usize) {
    let queued = r.rows("SELECT id FROM notice WHERE state = 'queued'");
    assert_eq!(queued, Vec::<String>::new());
    let states = r.rows("SELECT id FROM notice WHERE state = 'dropped'");
    assert_eq!(states.len(), dropped);
    let events = r.rows("SELECT id FROM event WHERE kind = 'notice_dropped'");
    assert_eq!(events.len(), dropped);
}

// ---- makiba's entries

/// makiba's screen with one entry; something is done during its second read, which comes after the
/// model's answer.
struct Screen {
    reads: Mutex<usize>,
    second: Mutex<Option<Act>>,
}

impl Screen {
    fn new(second: Act) -> Arc<Self> {
        Arc::new(Screen {
            reads: Mutex::default(),
            second: Mutex::new(Some(second)),
        })
    }

    fn acted(&self) -> bool {
        self.second.lock().unwrap().is_none()
    }
}

impl Source for Screen {
    fn read(&self) -> Result<String, kureha::Error> {
        let reads = {
            let mut reads = self.reads.lock().unwrap();
            *reads += 1;
            *reads
        };
        if reads == 2 {
            let act = self.second.lock().unwrap().take();
            if let Some(act) = act {
                act();
            }
        }
        Ok(r#"{"interface": 3, "model": {"answers": {"entries": [
            {"id": 7, "version": "v7", "task_id": "r1-7", "project": "a", "age_s": 60,
             "recommended_answer": "yes"}]}}}"#
            .to_string())
    }
}

/// A partner's notice on entry 7.
const NOTICE: &str = r#"[{"decide": "Answer the question of r1", "why_now": "It blocks two others.",
    "observation_ids": [7]}]"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_during_the_second_read_of_makiba_leave_the_notice_unsent() {
    for (words, count) in RUNS {
        let r = still(&format!("notice-{count}"));
        r.bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
        r.model.answers.lock().unwrap().push_back(NOTICE.into());
        let source = Screen::new(says(&r.bot, words));
        let (bot, db, screen) = (r.bot.clone(), r.path.clone(), source.clone());
        let wakes = tokio::spawn(async move { bot.notice_loop(screen, db).await });
        let sent = sent(&r, count).await;
        wakes.abort();
        assert!(source.acted(), "makiba was not read a second time");
        assert_eq!(sent.len(), count, "{sent:?}");
        none_left(&r, usize::from(!words.is_empty()));
    }
}

/// The clock is read once between the last look at the stops and the write of the new entries. The gate
/// is closed and opened there with no words said: a stop reads the clock too, and would wait for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_as_the_new_entries_are_written_leave_them_to_the_next_read() {
    for (stops, count) in [(false, 1), (true, 0)] {
        let r = still(&format!("list-{count}"));
        let mut conn = store::open(&r.path).unwrap();
        let act: Act = match stops {
            true => r.closes_and_opens(),
            false => Box::new(|| {}),
        };
        let wall = r.wall.clone();
        let source = Screen::new(Box::new(move || {
            *wall.act.lock().unwrap() = Some(act);
        }));
        r.bot.announce_pending(&source, &mut conn).await.unwrap();
        let first = sent(&r, count).await;
        assert!(source.acted(), "makiba was not read a second time");
        assert!(r.wall.act.lock().unwrap().is_none(), "the clock stood");
        assert_eq!(first.len(), count, "{first:?}");
        none_left(&r, 0);
        assert_eq!(r.rows("SELECT id FROM observation").len(), count);
        // The entry is still new to the next read, or was announced.
        r.bot.announce_pending(&source, &mut conn).await.unwrap();
        let sent = sent(&r, 1).await;
        assert_eq!(sent.len(), 1, "{sent:?}");
    }
}

// ---- a talk

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_leave_the_answer_of_a_talk_unsent_and_recorded_as_stopped() {
    for (words, count) in TALKS {
        let r = still(&format!("talk-{count}"));
        answers(&r, &r.bot, "an answer", words);
        let _ = r.bot.handle(dm(TALK)).await;
        let sent = sent(&r, count).await;
        assert_eq!(sent.len(), count, "{sent:?}");
        let stop = usize::from(!words.is_empty());
        assert_eq!(with(&sent, "an answer"), 1 - stop, "{sent:?}");
        assert_eq!(with(&sent, UNANSWERED), stop, "{sent:?}");
        let stopped = r.rows("SELECT stopped FROM utterance WHERE who = 'kureha'");
        assert_eq!(stopped, [stop.to_string()]);
    }
}

/// A model whose call fails, with something done first.
#[derive(Clone, Default)]
struct Fails(Arc<Mutex<Option<Act>>>);

impl Model for Fails {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        let act = self.0.lock().unwrap().take();
        if let Some(act) = act {
            act();
        }
        Err(ModelError::Failed("no".to_string()))
    }
}

/// Behind the two replies there is one word: that the question was not answered, or, with a request that
/// the program saw, that a stop ended it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_leave_it_unsaid_that_the_call_of_a_talk_failed() {
    let runs = [
        ("plain", TALK, RUNS[0].0, 1, 0, 0),
        ("stopped", TALK, BOTH, 3, 1, 0),
        ("reminder", ASKS, BOTH, 3, 0, 1),
    ];
    for (name, text, words, count, unanswered, told) in runs {
        let r = still(&format!("failed-{name}"));
        let model = Fails::default();
        let bot = another(&r, r.discord.clone(), model.clone(), r.log.clone());
        *model.0.lock().unwrap() = Some(says(&bot, words));
        let _ = bot.handle(dm(text)).await;
        let sent = sent(&r, count).await;
        assert_eq!(sent.len(), count, "{sent:?}");
        assert_eq!(with(&sent, UNANSWERED), unanswered, "{sent:?}");
        assert_eq!(with(&sent, STOPPED), told, "{sent:?}");
    }
}

/// The program's own line on the reminder is held as the answer is; the person whose request it saw is
/// told that a stop ended it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_talk_that_asks_for_a_reminder_is_told_once_that_a_stop_ended_it() {
    let r = still("reminder");
    answers(&r, &r.bot, "an answer", BOTH);
    let _ = r.bot.handle(dm(ASKS)).await;
    let sent = sent(&r, 3).await;
    assert_eq!(with(&sent, STOPPED), 1, "{sent:?}");
    assert_eq!(sent.len(), 3, "{sent:?}");
}

/// Of a request that the model alone spoke of, nothing is said after a stop but that the question was not
/// answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_leave_a_reminder_that_the_model_alone_read_unsaid() {
    for (words, count, not_yet) in [(RUNS[0].0, 2, 1), (BOTH, 3, 0)] {
        let r = still(&format!("model-alone-{not_yet}"));
        answers(&r, &r.bot, UNREADABLE, words);
        let _ = r.bot.handle(dm(TALK)).await;
        let sent = sent(&r, count).await;
        assert_eq!(with(&sent, NOT_YET), not_yet, "{sent:?}");
        assert_eq!(with(&sent, "an answer"), not_yet, "{sent:?}");
        assert_eq!(with(&sent, STOPPED), 0, "{sent:?}");
        assert_eq!(with(&sent, UNANSWERED), 1 - not_yet, "{sent:?}");
        assert_eq!(sent.len(), count, "{sent:?}");
    }
}

/// Does something as the first line with these words is written.
struct At(&'static str, Mutex<Option<Act>>);

impl Log for At {
    fn line(&self, line: &str) {
        if line.contains(self.0) {
            let act = self.1.lock().unwrap().take();
            if let Some(act) = act {
                act();
            }
        }
    }
}

/// The stop comes when the talk is over and its reminder is dealt with: right before the words on it,
/// those in the queue and those past it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_right_before_the_words_on_a_reminder_leave_them_unsaid() {
    let written = "an answer\n{W} remind {\"at\":[\"2026-12-27T17:00\"],\"what\":\"Pay\"}";
    let cases = [
        ("direct", written, "could not be written down", UNWRITTEN),
        ("queued", UNREADABLE, "does not read", NOT_YET),
    ];
    for (name, answer, line, said) in cases {
        for (words, there) in [(RUNS[0].0, 1), (BOTH, 0)] {
            let r = still(&format!("{name}-{there}"));
            r.sql(
                "CREATE TRIGGER no BEFORE INSERT ON reminder
                 BEGIN SELECT RAISE(ABORT, 'no'); END",
            );
            let log = Arc::new(At(line, Mutex::default()));
            let bot = another(&r, r.discord.clone(), r.model.clone(), log.clone());
            *log.1.lock().unwrap() = Some(says(&bot, words));
            r.model.answers.lock().unwrap().push_back(answer.into());
            let _ = bot.handle(dm(ASKS)).await;
            let sent = sent(&r, 2).await;
            assert!(log.1.lock().unwrap().is_none(), "{name}: no such line");
            assert_eq!(with(&sent, said), there, "{name}: {sent:?}");
            assert_eq!(with(&sent, STOPPED), 1 - there, "{name}: {sent:?}");
        }
    }
}

// ---- mail, and what is learned from the person

/// A mail from Ann, set down as read, and its open matter.
fn matter(conn: &Connection, name: &str) -> i64 {
    let detail = serde_json::json!({
        "thread": format!("t-{name}"), "from": ANN, "subject": "Lunch",
        "date": "2026-12-25T09:00:00Z",
    });
    conn.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', 'Lunch on Friday?', ?2, '2026-12-25T09:00:00Z')",
        params![format!("<{name}@example.com>"), detail.to_string()],
    )
    .unwrap();
    let row = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', 'Lunch', ?1, 'open', 'ai', '2026-12-25T09:00:00Z')",
        [row],
    )
    .unwrap();
    conn.last_insert_rowid()
}

/// A draft back to Ann that the person changed and approved.
fn edited(conn: &Connection, name: &str) {
    let to = serde_json::json!([ANN]).to_string();
    let at = "2026-12-25T10:00:00Z";
    let matter = matter(conn, name);
    conn.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, 'Tuesday works.', ?2, 'v1', ?3)",
        params![matter, to, at],
    )
    .unwrap();
    let draft = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
         VALUES (1, ?1, 'Tuesday, then.', ?2, 'v1', 'discord_button', ?3)",
        params![draft, to, at],
    )
    .unwrap();
    let approval = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO approval_shown (account, draft_id, kind, body, recipients, source_version, at)
         VALUES (1, ?1, 'bound', 'Tuesday, then.', ?2, 'v1', ?3)",
        params![draft, to, at],
    )
    .unwrap();
    let shown = serde_json::json!({ "shown": conn.last_insert_rowid() }).to_string();
    let bound = at.parse().unwrap();
    store::append(conn, bound, "approval_bound", &approval.to_string(), &shown).unwrap();
    conn.execute(
        "INSERT INTO track_record (account, kind, draft_id, stage, edited, edit_amount, by, at)
         VALUES (1, ?1, ?2, 'show_only', 1, 5, 'screen', ?3)",
        params![methods::draft_kind(1, &[]), draft, at],
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_leave_the_offer_of_a_draft_unsent() {
    for (words, count) in RUNS {
        let r = still(&format!("draft-{count}"));
        matter(&store::open(&r.path).unwrap(), "waits");
        answers(&r, &r.bot, r#"{"body": "Friday works."}"#, words);
        r.bot.draft_matters().await.unwrap();
        let sent = sent(&r, count).await;
        assert_eq!(sent.len(), count, "{sent:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_leave_the_refusal_of_a_draft_unsent() {
    for (words, count) in RUNS {
        let r = still(&format!("refused-{count}"));
        matter(&store::open(&r.path).unwrap(), "waits");
        answers(&r, &r.bot, "no draft", words);
        r.bot.draft_matters().await.unwrap();
        let sent = sent(&r, count).await;
        assert_eq!(sent.len(), count, "{sent:?}");
        none_left(&r, usize::from(!words.is_empty()));
    }
}

/// A Discord that opens no DM.
struct Shut;

impl Discord for Shut {
    async fn send(&self, _: u64, _: Outgoing) -> Result<(), String> {
        Ok(())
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

/// Its row alone tells the next start what to send.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_from_before_a_stop_waits_for_no_start_when_the_dm_does_not_open() {
    for (words, state) in [(RUNS[0].0, "queued"), (BOTH, "dropped")] {
        let r = still(&format!("shut-{state}"));
        matter(&store::open(&r.path).unwrap(), "waits");
        let bot = another(&r, Arc::new(Shut), r.model.clone(), r.log.clone());
        answers(&r, &bot, "no draft", words);
        bot.draft_matters().await.unwrap();
        assert_eq!(r.rows("SELECT state FROM notice"), [state]);
    }
}

/// A stop's sweep can find a row that is then refused at the queue as well.
#[test]
fn a_notice_that_is_dropped_twice_is_told_of_once() {
    let r = tokio::runtime::Runtime::new().unwrap();
    let _in = r.enter();
    let r = still("twice");
    r.sql(
        "INSERT INTO notice (state, body, created_at)
         VALUES ('queued', 'a notice', '2026-12-26T05:05:00Z')",
    );
    let id = r.rows("SELECT id FROM notice")[0].parse().unwrap();
    let events = EventLog::open(&r.path).unwrap();
    assert_eq!(events.queued_notices_dropped(&[]).unwrap(), 1);
    events.notices_dropped(&[(id, "a".to_string())]).unwrap();
    none_left(&r, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_leave_the_link_to_a_method_unsent() {
    for (words, count) in RUNS {
        let r = still(&format!("method-{count}"));
        let conn = store::open(&r.path).unwrap();
        for n in 0..3 {
            edited(&conn, &format!("e{n}"));
        }
        let answer = r#"{"summary": "Shorter", "steps": ["One sentence"]}"#;
        answers(&r, &r.bot, answer, words);
        let tokens = methods::Tokens::new();
        r.bot.method_pass(&tokens, ADDR).await.unwrap();
        let sent = sent(&r, count).await;
        assert_eq!(sent.len(), count, "{sent:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_and_a_resume_leave_the_link_to_about_you_unsent() {
    for (words, count) in RUNS {
        let r = still(&format!("about-you-{count}"));
        let conn = store::open(&r.path).unwrap();
        let at = "2026-12-25T20:00:00Z".parse().unwrap();
        store::utterance_add(&conn, at, Who::Person, "I start at nine.", false).unwrap();
        answers(&r, &r.bot, r#"[{"body": "Starts at nine"}]"#, words);
        let tokens = about_you::Tokens::new();
        r.bot.about_you_pass(&tokens, ADDR).await.unwrap();
        let sent = sent(&r, count).await;
        assert_eq!(sent.len(), count, "{sent:?}");
    }
}
