//! What the tests of decisions share (kureha#355, kureha#453): stand-ins for
//! Discord, the model and the clock, and a bot on a record of its own. No network; every decision is
//! made up.
#![allow(dead_code)]

use jiff::Timestamp;
use jiff::tz::{self, TimeZone};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

pub const PERSON: u64 = 1;
pub const DM: u64 = 1001;
pub const KEEP: &str = "残す";
pub const DROP: &str = "残さない";

/// 14:05 on a Saturday in the person's zone.
pub const NOW: &str = "2026-12-26T05:05:00Z";

pub const DRAFT: &str = "🟡 まだ確認していません";
pub const CONFIRMED: &str = "🟢 確認済みです";
pub const DECLINED: &str = "⚪ 残していません ・ 文は kureha の記録から消しました。";
pub const FORGOTTEN: &str = "⚪ 忘れました ・ 文は kureha の記録から消しました。";
pub const LEFT: &str = "カードを書き換えられませんでした。前の文やボタンが見えたままのカードがあるかもしれません。気になるときは、Discord でそのカードを消してください。";

/// A rule of a household, as the AI drafts it.
pub const RUBBISH: &str = r#"{"title": "ごみ出しの日", "what": "燃えるごみは火曜の朝に出す",
    "why": "月曜の夜は猫が荒らす", "words": ["ごみ", "回収"], "until": "2027-03-31"}"#;
/// A rule for a program, with no reason, no words and no end.
pub const PROGRAM: &str = r#"{"title": "ログの時刻", "what": "ログの時刻は世界標準時で書く",
    "why": "", "words": [], "until": null}"#;
/// Words of [`RUBBISH`] that stand in no message.
pub const RUBBISH_WORDS: [&str; 4] = ["ごみ出しの日", "火曜の朝", "猫が荒らす", "回収"];
pub const PROGRAM_WORDS: [&str; 2] = ["ログの時刻", "世界標準時"];

/// The whole card of [`RUBBISH`] as it waits for a press.
pub fn rubbish_card(id: i64) -> String {
    format!("{}\n-# {LOOK}", rubbish_body(id, DRAFT))
}

pub const LOOK: &str =
    "AI が書いた下書きです。違うところがあれば「残さない」を押して、言い直してください。";

pub fn rubbish_body(id: i64, state: &str) -> String {
    format!(
        "-# {state}\n## 決めごと {id}：ごみ出しの日\n**決めたこと**\n> 燃えるごみは火曜の朝に出す\n\
         **理由**\n> 月曜の夜は猫が荒らす\n**決めた日** 2026-12-26\n**いつまで** 2027-03-31 まで\n\
         **探すときの言葉** ごみ、回収"
    )
}

/// A card whose words are gone.
pub fn bare_card(id: i64, state: &str) -> String {
    format!("-# {state}\n## 決めごと {id}")
}

// ---- the stand-ins

pub type Act = Box<dyn FnOnce() + Send>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub laid: bool,
    pub text: String,
    /// Label and id.
    pub buttons: Vec<(String, String)>,
}

fn shown(components: &Value) -> Shown {
    fn walk(parts: &Value, out: &mut Shown) {
        for p in parts.as_array().into_iter().flatten() {
            if let Some(text) = p["content"].as_str() {
                out.text.push_str(text);
            }
            if p["type"] == 2 {
                let word = |k: &str| p[k].as_str().unwrap().to_string();
                out.buttons.push((word("label"), word("custom_id")));
            }
            walk(&p["components"], out);
        }
    }
    let mut out = Shown {
        laid: true,
        text: String::new(),
        buttons: Vec::new(),
    };
    walk(components, &mut out);
    out
}

fn plain(msg: Outgoing) -> Shown {
    let buttons = msg.buttons.into_iter();
    Shown {
        laid: false,
        text: msg.text,
        buttons: buttons.map(|b| (b.label, b.custom_id)).collect(),
    }
}

#[derive(Default)]
pub struct StandIn {
    /// Every message, as it is now; its id is its place from 1.
    pub messages: Mutex<Vec<Shown>>,
    pub replies: Mutex<Vec<String>>,
    /// Layouts are refused for good: so many sends, so many edits.
    pub refuse_sends: AtomicUsize,
    pub refuse_edits: AtomicUsize,
    /// So many frames beneath an answer are refused for good (kureha#453).
    pub refuse_frames: AtomicUsize,
    /// So many sends of a layout fail, and are not taken.
    pub fail_sends: AtomicUsize,
    /// So many sends of a layout are taken while their answer is lost.
    pub lose_sends: AtomicUsize,
    /// Every edit fails, and is not taken.
    pub fail_edits: AtomicBool,
    /// How many edits were asked for.
    pub edits: AtomicUsize,
}

fn one_less(n: &AtomicUsize) -> bool {
    n.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
}

impl StandIn {
    fn take(&self, channel: u64, msg: Shown) -> u64 {
        assert_eq!(channel, DM);
        let mut messages = self.messages.lock().unwrap();
        messages.push(msg);
        messages.len() as u64
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.take(channel, plain(msg));
        Ok(())
    }
    async fn send_laid(&self, channel: u64, msg: Laid) -> Result<(), LaidError> {
        if one_less(&self.refuse_frames) {
            return Err(LaidError::Refused("400".to_string()));
        }
        self.take(channel, shown(&msg.components));
        Ok(())
    }
    /// Only a card is sent this way here.
    async fn send_laid_note(&self, channel: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let msg = shown(&msg.components);
        let units = msg.text.encode_utf16().count();
        assert!(units <= 4000, "{units} units");
        if one_less(&self.fail_sends) {
            return Err(LaidError::Failed("no connection".to_string()));
        }
        if one_less(&self.refuse_sends) {
            return Err(LaidError::Refused("400".to_string()));
        }
        let id = self.take(channel, msg);
        match one_less(&self.lose_sends) {
            true => Err(LaidError::Failed("no answer".to_string())),
            false => Ok(Some(id)),
        }
    }
    async fn edit(&self, _: u64, _: u64, _: Outgoing) -> Result<(), String> {
        panic!("a card is laid out and stays so")
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.edits.fetch_add(1, Ordering::SeqCst);
        if self.fail_edits.load(Ordering::SeqCst) {
            return Err(LaidError::Failed("no connection".to_string()));
        }
        if one_less(&self.refuse_edits) {
            return Err(LaidError::Refused("400".to_string()));
        }
        self.messages.lock().unwrap()[id as usize - 1] = shown(&msg.components);
        Ok(())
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

/// The word that a call's prompt gives for the lines of the program (kureha#373).
pub fn word(prompt: &str) -> Option<String> {
    let at = prompt.find("mark-")?;
    prompt.get(at..at + 17).map(str::to_string)
}

/// Gives the answers it was handed, in order, `{W}` in them being the word of the call, and keeps every
/// prompt.
#[derive(Clone, Default)]
pub struct Script {
    pub answers: Arc<Mutex<VecDeque<String>>>,
    pub prompts: Arc<Mutex<Vec<String>>>,
    /// Done once, while it is asked.
    pub during: Arc<Mutex<Option<Act>>>,
    /// It never answers.
    pub hangs: Arc<AtomicBool>,
}

impl Model for Script {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        let word = word(&prompt).unwrap_or_else(|| "no-word".to_string());
        self.prompts.lock().unwrap().push(prompt);
        let act = self.during.lock().unwrap().take();
        if let Some(act) = act {
            act();
        }
        if self.hangs.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        let answer = self.answers.lock().unwrap().pop_front();
        let answer = answer.unwrap_or_else(|| "an answer".to_string());
        Ok(answer.replace("{W}", &word))
    }
}

#[derive(Default)]
pub struct Lines(pub Mutex<Vec<String>>);

impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

/// A clock set by hand. It does something at its next read, once.
pub struct Wall {
    pub now: Mutex<Timestamp>,
    pub act: Mutex<Option<Act>>,
}

impl Wall {
    pub fn set(&self, at: &str) {
        *self.now.lock().unwrap() = at.parse().unwrap();
    }
}

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        let act = self.act.lock().unwrap().take();
        if let Some(act) = act {
            act();
        }
        *self.now.lock().unwrap()
    }
}

// ---- the rig

pub struct Rig {
    pub path: PathBuf,
    pub discord: Arc<StandIn>,
    pub model: Script,
    pub log: Arc<Lines>,
    pub wall: Arc<Wall>,
    pub bot: Bot<StandIn, Script>,
    task: Option<JoinHandle<()>>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// A bot on an empty record of its own, with its loop.
pub fn rig(name: &str) -> Rig {
    let mut r = still(name);
    r.begin();
    r
}

/// The same, with its loop not running yet.
pub fn still(name: &str) -> Rig {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{}-{name}", env!("CARGO_CRATE_NAME")));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    on(path, Arc::default(), NOW.parse().unwrap())
}

fn on(path: PathBuf, discord: Arc<StandIn>, now: Timestamp) -> Rig {
    let (model, log) = (Script::default(), Arc::new(Lines::default()));
    let wall = Arc::new(Wall {
        now: Mutex::new(now),
        act: Mutex::default(),
    });
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(300),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), model.clone(), log.clone(), events);
    bot.set_clock(wall.clone());
    bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
    Rig {
        path,
        discord,
        model,
        log,
        wall,
        bot,
        task: None,
    }
}

pub fn dm(text: &str) -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: PERSON,
        text: text.into(),
    }
}

fn button(custom_id: &str) -> Incoming {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let id = NEXT.fetch_add(1, Ordering::SeqCst) as u64;
    Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id,
            token: format!("t{id}"),
        },
        custom_id: custom_id.to_string(),
    }
}

/// Lets `secs` of the paused clock pass; the blocking pool gets a real moment at each.
pub async fn settle(secs: u64) {
    for _ in 0..secs {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(2))).await;
    }
}

/// Longer than the loop sleeps.
pub const WAKE: u64 = 32;

impl Rig {
    pub fn begin(&mut self) {
        let looper = self.bot.clone();
        self.task = Some(tokio::spawn(async move { looper.decision_loop().await }));
    }

    pub async fn say(&self, text: &str) {
        self.bot.handle(dm(text)).await.unwrap();
        settle(3).await;
    }

    /// Says what was decided while the model answers `answer`.
    pub async fn decide(&self, answer: &str, text: &str) {
        let answer = answer.to_string();
        self.model.answers.lock().unwrap().push_back(answer);
        self.say(text).await;
    }

    /// Has [`RUBBISH`] drafted and pressed.
    pub async fn confirmed(&self) {
        self.decide(RUBBISH, "決めた：それでいこう").await;
        assert_eq!(self.press(&self.button(KEEP)).await, None);
    }

    /// Presses and returns what is answered, if anything.
    pub async fn press(&self, custom_id: &str) -> Option<String> {
        let before = self.discord.replies.lock().unwrap().len();
        self.bot.handle(button(custom_id)).await.unwrap();
        settle(3).await;
        let replies = self.discord.replies.lock().unwrap();
        assert!(replies.len() <= before + 1);
        replies.get(before).cloned()
    }

    pub fn messages(&self) -> Vec<Shown> {
        self.discord.messages.lock().unwrap().clone()
    }

    pub fn texts(&self) -> Vec<String> {
        self.messages().into_iter().map(|m| m.text).collect()
    }

    /// The id of the button `label` on the newest message that has it.
    pub fn button(&self, label: &str) -> String {
        let messages = self.messages();
        let mut all = messages.iter().rev().flat_map(|m| &m.buttons);
        let found = all.find(|b| b.0 == label);
        found.unwrap_or_else(|| panic!("{messages:#?}")).1.clone()
    }

    pub fn prompts(&self) -> Vec<String> {
        self.model.prompts.lock().unwrap().clone()
    }

    pub fn sql(&self, sql: &str) {
        let conn = store::open(&self.path).unwrap();
        conn.execute_batch(sql).unwrap();
    }

    /// Every row of `sql`, its columns joined by spaces.
    pub fn rows(&self, sql: &str) -> Vec<String> {
        let conn = Connection::open(&self.path).unwrap();
        let mut stmt = conn.prepare(sql).unwrap();
        let columns = stmt.column_count();
        let rows = stmt.query_map([], |r| {
            let cell = |i| {
                Ok(match r.get(i)? {
                    rusqlite::types::Value::Null => "-".to_string(),
                    rusqlite::types::Value::Integer(n) => n.to_string(),
                    rusqlite::types::Value::Text(t) => t,
                    other => format!("{other:?}"),
                })
            };
            let cells: rusqlite::Result<Vec<String>> = (0..columns).map(cell).collect();
            Ok(cells?.join(" "))
        });
        rows.unwrap().map(Result::unwrap).collect()
    }

    /// Number and state of each decision.
    pub fn states(&self) -> Vec<String> {
        self.rows("SELECT id, state FROM decision ORDER BY id")
    }

    /// Nothing was kept of a message, and no table of decisions has a row.
    pub fn nothing_kept(&self) {
        let none: Vec<String> = Vec::new();
        assert_eq!(self.states(), none);
        assert_eq!(self.rows("SELECT * FROM decision_source"), none);
    }

    /// Ends this run and begins another on the same record and the same DM.
    pub async fn restart(self) -> Rig {
        let (path, discord) = (self.path.clone(), self.discord.clone());
        let now = *self.wall.now.lock().unwrap();
        drop(self);
        settle(1).await;
        let mut rig = on(path, discord, now);
        rig.begin();
        settle(3).await;
        rig
    }

    /// Makes a copy of the record as it is now, beside it.
    pub fn copy(&self) -> PathBuf {
        let copy = self.path.with_file_name("copy.db");
        let conn = Connection::open(&self.path).unwrap();
        conn.execute("VACUUM INTO ?1", [copy.to_str().unwrap()])
            .unwrap();
        copy
    }

    /// Ends this run, puts `copy` in the place of the record and begins another run on it. The DM stays
    /// as it is.
    pub async fn put_back(self, copy: &Path) -> Rig {
        let (path, discord) = (self.path.clone(), self.discord.clone());
        let now = *self.wall.now.lock().unwrap();
        drop(self);
        settle(1).await;
        for beside in ["kureha.db-wal", "kureha.db-shm"] {
            let _ = std::fs::remove_file(path.with_file_name(beside));
        }
        std::fs::copy(copy, &path).unwrap();
        let mut rig = on(path, discord, now);
        rig.begin();
        settle(3).await;
        rig
    }

    /// A stop and a resume at once, as the counts see them.
    pub fn closes_and_opens(&self) -> Act {
        let gate = self.bot.children().clone();
        Box::new(move || {
            gate.set_open(false);
            gate.set_open(true);
        })
    }
}

/// Where the record holds `words`: every column of every table.
pub fn holding(path: &Path, words: &str) -> Vec<String> {
    let conn = Connection::open(path).unwrap();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut found = Vec::new();
    for table in tables {
        let mut stmt = conn.prepare(&format!("SELECT * FROM {table}")).unwrap();
        let names: Vec<String> = stmt.column_names().map(|n| n.to_string()).collect();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for (i, name) in names.iter().enumerate() {
                let value: rusqlite::types::Value = row.get(i).unwrap();
                if matches!(&value, rusqlite::types::Value::Text(t) if t.contains(words)) {
                    found.push(format!("{table}.{name}"));
                }
            }
        }
    }
    found
}

/// The built program with `args` on the record at `path`: whether it succeeded, and what it printed.
// It works on the record alone and ends by itself.
#[allow(clippy::disallowed_methods)]
pub fn kureha(path: &Path, args: &[&str]) -> (bool, String) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_kureha"))
        .args(args)
        .env_clear()
        .env("HOME", path.parent().unwrap())
        .env("KUREHA_DB", path)
        .env("KUREHA_TIME_ZONE", "Asia/Tokyo")
        .output()
        .unwrap();
    (out.status.success(), String::from_utf8(out.stdout).unwrap())
}

/// The same: what it printed, what it printed as errors, and its exit code.
// It works on the record alone and ends by itself.
#[allow(clippy::disallowed_methods)]
pub fn ran(path: &Path, args: &[&str]) -> (String, String, i32) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_kureha"))
        .args(args)
        .env_clear()
        .env("HOME", path.parent().unwrap())
        .env("KUREHA_DB", path)
        .env("KUREHA_TIME_ZONE", "Asia/Tokyo")
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (
        text(out.stdout),
        text(out.stderr),
        out.status.code().unwrap(),
    )
}

/// The one command that `text` gives with `word`, as the arguments of the program.
pub fn given<'a>(text: &'a str, word: &str) -> Vec<&'a str> {
    let mut lines = text.lines().filter_map(|l| l.strip_prefix("  kureha "));
    let line = lines.find(|l| l.split(' ').any(|w| w == word));
    line.unwrap_or_else(|| panic!("no {word} in: {text}"))
        .split(' ')
        .collect()
}

/// Forgets decision `id` as the person does (kureha#482): types the number, which deletes nothing, and
/// then the command that it shows. Whether that succeeded, and what it printed.
pub fn forget_decision(path: &Path, id: &str) -> (bool, String) {
    let (ok, asked) = kureha(path, &["forget", "--decision", id]);
    assert!(!ok, "the number alone is not enough: {asked}");
    let there = "SELECT count(*) FROM decision
                 WHERE id = ?1 AND state IN ('draft', 'confirmed', 'replaced')";
    let conn = Connection::open(path).unwrap();
    let there: i64 = conn.query_row(there, [id], |r| r.get(0)).unwrap();
    assert_eq!(there, 1, "{asked}");
    kureha(path, &given(&asked, "--this"))
}
