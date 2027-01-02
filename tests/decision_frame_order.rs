//! kureha#453, what the last reviews of its change found: the program's own lines on the decisions stand
//! beneath the answer they speak of, or do not come at all.
//!
//! No makiba, no network, a scripted model; every text is made up.

#[path = "common/decisions.rs"]
mod decisions;

use decisions::*;
use kureha::bot::{Bot, Config, Discord, InteractionRef, Laid, LaidError, Outgoing};
use kureha::store::EventLog;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const ASK: &str = "ごみっていつ出すんだっけ";
const FRAME: &str = "決めごとの記録から";

/// Discord, which fails the plain message that comes after so many others; 0 fails none.
#[derive(Default)]
struct Failing {
    inner: StandIn,
    at: AtomicUsize,
}

impl Discord for Failing {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        let was = self.at.load(Ordering::SeqCst);
        self.at.store(was.saturating_sub(1), Ordering::SeqCst);
        match was {
            1 => Err("no connection".to_string()),
            _ => self.inner.send(channel, msg).await,
        }
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        self.inner.send_laid(channel, msg).await
    }
    async fn send_laid_note(&self, channel: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        self.inner.send_laid_note(channel, msg).await
    }
    async fn edit(&self, channel: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        self.inner.edit(channel, id, msg).await
    }
    async fn edit_laid(&self, channel: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.inner.edit_laid(channel, id, msg).await
    }
    async fn open_dm(&self, person: u64) -> Result<u64, String> {
        self.inner.open_dm(person).await
    }
    async fn respond(&self, to: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.inner.respond(to, msg).await
    }
    async fn defer(&self, to: &InteractionRef) -> Result<(), String> {
        self.inner.defer(to).await
    }
    async fn acknowledge(&self, to: &InteractionRef) -> Result<(), String> {
        self.inner.acknowledge(to).await
    }
    async fn followup(&self, to: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.inner.followup(to, msg).await
    }
}

/// The first letter of each message since the last look, or `frame`.
fn sent(discord: &Failing) -> Vec<String> {
    let messages = std::mem::take(&mut *discord.inner.messages.lock().unwrap());
    let one = |m: &Shown| match m.text.contains(FRAME) {
        true => "frame".to_string(),
        false => m.text.chars().take(1).collect(),
    };
    messages.iter().map(one).collect()
}

#[tokio::test(start_paused = true)]
async fn the_lines_are_not_sent_when_a_part_of_their_answer_failed() {
    let r = rig("failed-part");
    r.confirmed().await;
    let discord = Arc::new(Failing::default());
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(300),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&r.path).unwrap());
    let bot = Bot::with_events(
        config,
        discord.clone(),
        r.model.clone(),
        r.log.clone(),
        events,
    );
    bot.set_clock(r.wall.clone());
    bot.set_history(0, 0);
    let ask = async |answer: String, failing: usize| {
        discord.at.store(failing, Ordering::SeqCst);
        r.model.answers.lock().unwrap().push_back(answer);
        bot.handle(dm(ASK)).await.unwrap();
        settle(3).await;
        sent(&discord)
    };
    let used = "{W} decision {\"used\":[1]}";
    let short = format!("は\n{used}");
    // Two parts: Discord takes 2,000 characters at a time.
    let long = format!("{}\n{}\n{used}", "あ".repeat(1500), "い".repeat(1500));
    let recorded = || r.rows("SELECT count(*) FROM decision_handed");

    assert_eq!(ask(short.clone(), 0).await, ["は", "frame"]);
    assert_eq!(ask(long.clone(), 0).await, ["あ", "い", "frame"]);
    assert_eq!(recorded(), ["2"]);
    // The answer, or one part of it, does not arrive: the rest of it does, as before, and no lines.
    assert_eq!(ask(short.clone(), 1).await, Vec::<String>::new());
    assert_eq!(ask(long.clone(), 1).await, ["い"]);
    assert_eq!(ask(long, 2).await, ["あ"]);
    assert_eq!(recorded(), ["2"]);
    // The next answer has its own.
    assert_eq!(ask(short, 0).await, ["は", "frame"]);
    assert_eq!(recorded(), ["3"]);
}

// kureha#526: what the person forgets after a frame is queued, and before it is sent, is not sent in it.

const STATE: &str = "-# 決めごとの記録から";
const GONE: &str = "この答えのもとになった決めごとの一部は、答えているあいだに記録から消えました。この答えは記録に残しません。";
const NOT_SAID: &str = "この答えが決めごとに基づくかどうかは、確かめられませんでした。AI に渡した決めごとは次のとおりです。";
const UNREAD: &str = "記録を読み直せなかったため、AI に渡した決めごとは表示しません。";

/// Discord, which does what waits as it takes the first part of an answer: the frames beneath are
/// queued by then and not yet sent. With `refuse`, it does it as it refuses a frame's layout instead.
#[derive(Default)]
struct Meanwhile {
    inner: StandIn,
    waits: Mutex<Option<Act>>,
    refuse: std::sync::atomic::AtomicBool,
}

impl Meanwhile {
    fn happens(&self) {
        let act = self.waits.lock().unwrap().take();
        if let Some(act) = act {
            act();
        }
    }
}

impl Discord for Meanwhile {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        if !self.refuse.load(Ordering::SeqCst) {
            self.happens();
        }
        self.inner.send(channel, msg).await
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        if self.refuse.swap(false, Ordering::SeqCst) {
            self.happens();
            return Err(LaidError::Refused("400".to_string()));
        }
        self.inner.send_laid(channel, msg).await
    }
    async fn send_laid_note(&self, channel: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        self.inner.send_laid_note(channel, msg).await
    }
    async fn edit(&self, channel: u64, id: u64, msg: Outgoing) -> Result<(), String> {
        self.inner.edit(channel, id, msg).await
    }
    async fn edit_laid(&self, channel: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.inner.edit_laid(channel, id, msg).await
    }
    async fn open_dm(&self, person: u64) -> Result<u64, String> {
        self.inner.open_dm(person).await
    }
    async fn respond(&self, to: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.inner.respond(to, msg).await
    }
    async fn defer(&self, to: &InteractionRef) -> Result<(), String> {
        self.inner.defer(to).await
    }
    async fn acknowledge(&self, to: &InteractionRef) -> Result<(), String> {
        self.inner.acknowledge(to).await
    }
    async fn followup(&self, to: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.inner.followup(to, msg).await
    }
}

/// One question on the record of `r`.
struct Asked<'a> {
    r: &'a Rig,
    /// What the model does while it is asked.
    during: Option<Act>,
    /// What is done once the frames are queued.
    then: Act,
    refuse: bool,
}

impl<'a> Asked<'a> {
    fn new(r: &'a Rig, then: Act) -> Self {
        Asked {
            r,
            during: None,
            then,
            refuse: false,
        }
    }

    /// The frames beneath the answer to `text`, which ends with the line `end`.
    async fn frames(self, end: &str, text: &str) -> Vec<String> {
        let discord = Arc::new(Meanwhile::default());
        *discord.waits.lock().unwrap() = Some(self.then);
        discord.refuse.store(self.refuse, Ordering::SeqCst);
        let config = Config {
            person: PERSON,
            defer_after: Duration::from_secs(300),
            stop_limit: Duration::from_secs(5),
        };
        let r = self.r;
        let events = Arc::new(EventLog::open(&r.path).unwrap());
        let bot = Bot::with_events(
            config,
            discord.clone(),
            r.model.clone(),
            r.log.clone(),
            events,
        );
        bot.set_clock(r.wall.clone());
        bot.set_history(0, 0);
        bot.set_decision_limits(10, 4000);
        *r.model.during.lock().unwrap() = self.during;
        r.model
            .answers
            .lock()
            .unwrap()
            .push_back(format!("はい\n{end}"));
        bot.handle(dm(text)).await.unwrap();
        settle(3).await;
        assert!(
            discord.waits.lock().unwrap().is_none(),
            "the moment never came"
        );
        let mut sent = std::mem::take(&mut *discord.inner.messages.lock().unwrap());
        assert_eq!(sent.remove(0).text.trim_end(), "はい");
        sent.into_iter().map(|m| m.text).collect()
    }
}

fn used(ids: &str) -> String {
    format!("{{W}} decision {{\"used\":[{ids}]}}")
}

/// Forgets decision `id` as the person does (kureha#482): types the number, then the command that it
/// shows, keeping what may hold its words where it asks.
fn forget(path: &std::path::Path, id: i64) {
    let id = id.to_string();
    let (ok, asked) = kureha(path, &["forget", "--decision", &id]);
    assert!(!ok, "the number alone is not enough: {asked}");
    let word = match asked.contains(" --keep-those ") {
        true => "--keep-those",
        false => "--this",
    };
    let (ok, text) = kureha(path, &given(&asked, word));
    assert!(ok, "{text}");
}

fn forgets(r: &Rig, ids: &'static [i64]) -> Act {
    let path = r.path.clone();
    Box::new(move || ids.iter().for_each(|id| forget(&path, *id)))
}

fn answers(r: &Rig) -> usize {
    r.rows("SELECT id FROM utterance WHERE who = 'kureha'")
        .len()
}

/// A rig with [`RUBBISH`] confirmed as decision 1.
async fn confirmed(name: &str) -> Rig {
    let r = rig(name);
    r.bot.set_history(0, 0);
    r.confirmed().await;
    r
}

#[tokio::test(start_paused = true)]
async fn the_only_decision_forgotten_leaves_the_warning_alone() {
    let r = confirmed("queued-only").await;
    let frames = Asked::new(&r, forgets(&r, &[1]))
        .frames(&used("1"), ASK)
        .await;
    assert_eq!(frames, [format!("{STATE}\n{GONE}")]);
}

#[tokio::test(start_paused = true)]
async fn the_decision_still_kept_is_named_beside_the_forgotten_one() {
    let r = confirmed("queued-two").await;
    r.decide(PROGRAM, "決めた：それで").await;
    assert_eq!(r.press(&r.button(KEEP)).await, None);
    let frames = Asked::new(&r, forgets(&r, &[1]))
        .frames(&used("1,2"), "ごみ出しの日とログの時刻は?")
        .await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert!(frames[0].contains(GONE), "{frames:?}");
    assert!(frames[0].contains("ログの時刻"), "{frames:?}");
    assert!(!frames[0].contains("ごみ出しの日"), "{frames:?}");
    assert!(!frames[0].contains("決めごと 1"), "{frames:?}");
}

#[tokio::test(start_paused = true)]
async fn a_replaced_decision_forgotten_leaves_no_line_that_names_it() {
    let r = confirmed("queued-replaced").await;
    let second = r#"{"title": "ごみの曜日", "what": "燃えるごみは水曜の朝に出す", "why": "",
        "words": ["ごみ"], "until": null, "replaces": 1}"#;
    r.decide(second, "決めた：ごみは水曜の朝に出す").await;
    assert_eq!(r.press(&r.button("置き換える")).await, None);
    assert_eq!(r.states(), ["1 replaced", "2 confirmed"]);
    let before = answers(&r);
    let frames = Asked::new(&r, forgets(&r, &[1]))
        .frames(&used("2"), ASK)
        .await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert!(frames[0].contains(GONE), "{frames:?}");
    assert!(frames[0].contains("ごみの曜日"), "{frames:?}");
    assert!(!frames[0].contains("決めごと 1"), "{frames:?}");
    assert!(!frames[0].contains("置き換えました"), "{frames:?}");
    assert_eq!(answers(&r), before);
}

/// The one that replaced a decision while the model was asked is no source of the answer.
#[tokio::test(start_paused = true)]
async fn the_number_of_a_forgotten_successor_is_not_sent() {
    let r = confirmed("queued-successor").await;
    r.decide(PROGRAM, "決めた：それで").await;
    assert_eq!(r.press(&r.button(KEEP)).await, None);
    let path = r.path.clone();
    let during = Box::new(move || {
        let conn = kureha::store::open(&path).unwrap();
        conn.execute_batch(
            "BEGIN;
             UPDATE decision SET state = 'replaced' WHERE id = 1;
             INSERT INTO decision_replace (new_id, account, old_id, pressed_at)
                 VALUES (2, 1, 1, '2026-12-26T05:05:00Z');
             COMMIT;",
        )
        .unwrap();
    });
    let before = answers(&r);
    let mut asked = Asked::new(&r, forgets(&r, &[2]));
    asked.during = Some(during);
    let frames = asked.frames(&used("1"), ASK).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert!(frames[0].contains("ごみ出しの日"), "{frames:?}");
    assert!(frames[0].contains("置き換え済み"), "{frames:?}");
    assert!(!frames[0].contains("決めごと 2"), "{frames:?}");
    assert!(!frames[0].contains(GONE), "{frames:?}");
    assert_eq!(answers(&r), before + 1);
}

#[tokio::test(start_paused = true)]
async fn no_line_introduces_a_list_of_which_nothing_is_left() {
    let r = confirmed("queued-not-said").await;
    let frames = Asked::new(&r, forgets(&r, &[1])).frames("", ASK).await;
    assert_eq!(frames, [format!("{STATE}\n{GONE}")]);
}

#[tokio::test(start_paused = true)]
async fn the_second_frame_keeps_its_introduction_when_the_first_is_emptied() {
    const TITLES: [&str; 6] = ["ごみ甲", "ごみ乙", "ごみ丙", "ごみ丁", "ごみ戊", "ごみ己"];
    let r = rig("queued-six");
    for title in TITLES {
        r.sql(&format!(
            "INSERT INTO decision (account, title, what, why, words, decided_on, drafted_by, state,
                 made_at, confirmed_at, name, channel, form, drawn, adrift, owed)
             VALUES (1, '{title}', 'ごみ', '', '[]', '2026-12-26', 'm', 'confirmed',
                 '2026-12-26T01:00:00Z', '2026-12-26T02:00:00Z', '{title}', {DM}, '', 'confirmed',
                 0, '')"
        ));
    }
    // Of equal ones the newest comes first: the first frame holds 6 to 2.
    let frames = Asked::new(&r, forgets(&r, &[2, 3, 4, 5, 6]))
        .frames("", "ごみ")
        .await;
    assert_eq!(frames.len(), 2, "{frames:?}");
    assert!(frames[0].contains(GONE), "{frames:?}");
    assert!(frames[0].contains(NOT_SAID), "{frames:?}");
    for (id, title) in (2..).zip(&TITLES[1..]) {
        assert!(!frames[0].contains(title), "{frames:?}");
        assert!(!frames[0].contains(&format!("決めごと {id}")), "{frames:?}");
    }
    assert!(frames[1].contains(TITLES[0]), "{frames:?}");
}

#[tokio::test(start_paused = true)]
async fn nothing_is_named_when_the_record_cannot_be_read_at_the_send() {
    let r = confirmed("queued-unread").await;
    let path = r.path.clone();
    let then = Box::new(move || {
        forget(&path, 1);
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("ALTER TABLE decision RENAME TO decision_away")
            .unwrap();
    });
    let frames = Asked::new(&r, then).frames(&used("1"), ASK).await;
    assert_eq!(frames, [format!("{STATE}\n{UNREAD}")]);
}

#[tokio::test(start_paused = true)]
async fn the_stand_in_of_a_refused_layout_is_looked_at_too() {
    let r = confirmed("queued-refused").await;
    let mut asked = Asked::new(&r, forgets(&r, &[1]));
    asked.refuse = true;
    let frames = asked.frames(&used("1"), ASK).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert!(frames[0].contains(GONE), "{frames:?}");
    assert!(!frames[0].contains("ごみ出しの日"), "{frames:?}");
}
