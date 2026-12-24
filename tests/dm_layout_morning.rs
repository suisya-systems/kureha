//! kureha#273: the morning list and the return of a put-off entry are laid out, as the DM of new
//! entries is (kureha#271), and the answer to a put-off press is one line with a sign.
//!
//! A stand-in for Discord that takes layouts keeps what the bot hands it. The bot runs on tokio's
//! paused clock. All mail and all entries here are made up.

use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing, Source, awaited, forget,
};
use kureha::store::{self, EventLog};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 7;
const DM: u64 = 1007;
const ME: &str = "me@example.com";
/// The older word for an entry that waits, which no laid-out text says.
const OLDER: &str = "保留";

// ---- the stand-in for Discord

#[derive(Default)]
struct StandIn {
    /// The components of each laid-out message, and how many buttons its plain form carries.
    laid: Mutex<Vec<(Value, usize)>>,
    /// The texts sent plainly.
    plain: Mutex<Vec<String>>,
    edits: Mutex<Vec<Value>>,
    followups: Mutex<Vec<String>>,
    /// Refuses each laid-out message as Discord does with a 400.
    refuses: AtomicBool,
    /// Does not answer any send.
    down: AtomicBool,
}

impl StandIn {
    fn take(&self, msg: Laid) -> Result<u64, LaidError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(LaidError::Failed("no answer".into()));
        }
        if self.refuses.load(Ordering::SeqCst) {
            return Err(LaidError::Refused("Invalid Form Body".into()));
        }
        let mut laid = self.laid.lock().unwrap();
        laid.push((msg.components, msg.plain.buttons.len()));
        Ok(laid.len() as u64)
    }

    /// The laid-out messages whose words hold `mark`.
    fn with(&self, mark: &str) -> Vec<Value> {
        let laid = self.laid.lock().unwrap();
        laid.iter()
            .map(|(components, _)| components.clone())
            .filter(|c| words(c).contains(mark))
            .collect()
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        if self.down.load(Ordering::SeqCst) {
            return Err("no answer".into());
        }
        self.plain.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        self.take(msg).map(drop)
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        self.take(msg).map(Some)
    }
    async fn edit_laid(&self, _: u64, _: u64, msg: Laid) -> Result<(), LaidError> {
        self.edits.lock().unwrap().push(msg.components);
        Ok(())
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.followups.lock().unwrap().push(msg.text);
        Ok(())
    }
}

// ---- the bot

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

struct Ticking {
    base: Timestamp,
    start: tokio::time::Instant,
}

impl Clock for Ticking {
    fn now(&self) -> Timestamp {
        self.base + SignedDuration::try_from(self.start.elapsed()).unwrap()
    }
}

/// makiba's screen, with the answer entries a test gives it.
#[derive(Default)]
struct Screen(Mutex<Vec<Value>>);

impl Source for Screen {
    fn read(&self) -> Result<String, kureha::Error> {
        let entries = self.0.lock().unwrap().clone();
        let model = json!({"answers": {"entries": entries}, "ready": {"not_ready": [
            {"ref": "sample-shop#50", "kind": "held",
             "blocked_by": [{"repo": "o/r", "issue": 1, "open": true, "alone": true}]},
            {"ref": "sample-shop#51", "kind": "held",
             "blocked_by": [{"repo": "o/r", "issue": 1, "open": true, "alone": false}]},
        ]}});
        Ok(json!({"interface": 3, "model": model}).to_string())
    }
}

struct Rig {
    path: PathBuf,
    discord: Arc<StandIn>,
    screen: Arc<Screen>,
    bot: Bot<StandIn, NoModel>,
}

impl Rig {
    /// A bot on a fresh record, whose clock starts at 08:00 on 2026-12-24.
    fn new(name: &str) -> Rig {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dm-morning-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        for folder in ["cur", "new"] {
            std::fs::create_dir_all(dir.join("mail").join(folder)).unwrap();
        }
        let path = dir.join("kureha.db");
        store::open(&path).unwrap();
        start(path, Arc::default(), Arc::default(), "2026-12-24T08:00:00Z")
    }

    /// Another run on the same record, from `at` on.
    fn restart(self, at: &str) -> Rig {
        start(self.path, self.discord, self.screen, at)
    }

    fn show(&self, entries: Vec<Value>) {
        *self.screen.0.lock().unwrap() = entries;
    }

    async fn announce(&self) {
        let mut conn = store::open(&self.path).unwrap();
        self.bot
            .announce_pending(&self.screen, &mut conn)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    }

    /// Runs the morning loop past the list time, 09:00, or for ten minutes after it.
    async fn morning(&self) {
        let (bot, screen) = (self.bot.clone(), self.screen.clone());
        let running = tokio::spawn(async move { bot.morning_loop(screen).await });
        tokio::time::sleep(Duration::from_secs(70 * 60)).await;
        running.abort();
    }

    /// The one morning list sent, laid out.
    async fn list(&self) -> Value {
        self.morning().await;
        let lists = self.discord.with("朝の一覧");
        assert_eq!(
            lists.len(),
            1,
            "one laid-out list: {lists:?} {:?}",
            self.discord.plain.lock().unwrap()
        );
        checked(&lists[0]);
        lists[0].clone()
    }

    /// Presses the button that puts the entries of notice `notice` off for an hour.
    async fn put_off(&self, notice: i64, interaction: u64) {
        self.bot
            .handle(Incoming::Button {
                author: PERSON,
                guild: None,
                channel: DM,
                interaction: InteractionRef {
                    id: interaction,
                    token: "t".into(),
                },
                custom_id: format!("kureha:later:1h:{notice}"),
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    }

    /// Runs the promise loop for longer than an hour.
    async fn returns(&self) {
        let bot = self.bot.clone();
        let running = tokio::spawn(async move { bot.promise_loop().await });
        tokio::time::sleep(Duration::from_secs(65 * 60)).await;
        running.abort();
    }

    fn conn(&self) -> Connection {
        let c = Connection::open(&self.path).unwrap();
        c.busy_timeout(Duration::from_secs(10)).unwrap();
        c
    }

    /// One mail in the record. Returns the id of its row.
    fn mail(&self, id: &str, from: &str, subject: &str, date: &str) -> i64 {
        let detail = json!({"thread": id, "from": from, "subject": subject, "date": date});
        let conn = self.conn();
        conn.execute(
            "INSERT INTO source_observation
                 (account, source, source_ref, version, body, detail, observed_at)
             VALUES (1, 'mail', ?1, 'v1', 'hello', ?2, ?3)",
            params![id, detail.to_string(), date],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    /// A mail judged to need a reply.
    fn needs_reply(&self, id: &str, from: &str, subject: &str, date: &str) {
        let row = self.mail(id, from, subject, date);
        self.conn()
            .execute(
                "INSERT INTO matter (account, kind, summary, source_observation_id, state,
                                     written_by, created_at)
                 VALUES (1, 'needs_reply', ?1, ?2, 'open', 'ai', ?3)",
                params![subject, row, date],
            )
            .unwrap();
    }

    /// A mail whose text could not be read.
    fn unreadable(&self, id: &str, from: &str, subject: &str, date: &str) {
        let row = self.mail(id, from, subject, date);
        store::append(
            &self.conn(),
            date.parse().unwrap(),
            "needs_reply_judged",
            &format!("mail-row@{row}"),
            "outcome=undecodable handed=",
        )
        .unwrap();
    }

    /// `n` mails in each mail section, with names of `text`.
    fn mails(&self, n: usize, text: &str) {
        for i in 0..n {
            let from = format!("{text}{i}@example.com");
            let day = "2026-12-22T10:00:00Z";
            let subject = |kind: &str| format!("{kind}{i} {text}");
            self.needs_reply(&format!("<r{i}>"), &from, &subject("要返信"), day);
            self.unreadable(&format!("<u{i}>"), &from, &subject("読めず"), day);
            self.mail(&format!("<j{i}>"), &from, &subject("未判断"), day);
            let sent = "2026-12-18T10:00:00Z";
            self.mail(&format!("<a{i}>"), ME, &subject("返事待ち"), sent);
        }
    }
}

fn start(path: PathBuf, discord: Arc<StandIn>, screen: Arc<Screen>, at: &str) -> Rig {
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(&path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), NoModel, Arc::new(Quiet), events);
    bot.set_clock(Arc::new(Ticking {
        base: at.parse().unwrap(),
        start: tokio::time::Instant::now(),
    }));
    bot.set_time_zone(TimeZone::UTC);
    bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    // No call is left for mail, so a mail nobody judged is counted in the list.
    bot.set_daily_cap(0);
    bot.set_awaited(awaited::Settings {
        mail_dir: Some(path.with_file_name("mail")),
        self_addrs: vec![ME.to_string()],
        days: 3,
    });
    Rig {
        path,
        discord,
        screen,
        bot,
    }
}

/// An answer entry with plain words, `hours` old.
fn entry(id: i64, hours: i64, question: &str) -> Value {
    json!({
        "id": id, "version": format!("v{id}"), "task_id": format!("task-{id}"),
        "project": "sample-shop", "age_s": hours * 3600,
        "asked_at": format!("2026-12-{:02}T08:00:00Z", 24 - hours / 24),
        "issue": {"number": id, "repo": "o/r"},
        "recommended_answer": "yes", "heading": null,
        "plain": {
            "question": question,
            "if_yes": "明日の更新から並びが変わります。",
            "if_no": "今の並びのままにします。",
            "recommend": "探していた品が上に来ました。",
            "why": null,
            "background": "検索を20件試しました。",
        },
    })
}

// ---- reading what was sent

fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

/// Every component of `parts`, nested ones too.
fn all(parts: &Value) -> Vec<&Value> {
    let mut out = Vec::new();
    for p in list(parts) {
        out.push(p);
        out.extend(all(&p["components"]));
        for item in list(&p["items"]) {
            out.extend(all(&item["components"]));
        }
    }
    out
}

/// Every text of `components`, folded ones too.
fn words(components: &Value) -> String {
    let texts = all(components);
    let texts: Vec<&str> = texts.iter().filter_map(|p| p["content"].as_str()).collect();
    texts.join("\n")
}

/// Requires a message within Discord's limits that never says the older word.
fn checked(components: &Value) {
    let parts = all(components);
    assert!(parts.len() <= 40, "{} components", parts.len());
    let size: usize = parts
        .iter()
        .filter_map(|p| p["content"].as_str())
        .map(units)
        .sum();
    assert!(size <= 4000, "{size} units");
    for p in &parts {
        if let Some(text) = p["content"].as_str() {
            assert!(!text.trim().is_empty());
        }
        for item in list(&p["items"]) {
            assert_eq!(item["expanded"], false);
            assert!((1..=100).contains(&units(item["label"].as_str().unwrap())));
        }
    }
    assert!(!words(components).contains(OLDER), "{components}");
}

fn frames(components: &Value) -> Vec<&Value> {
    list(components)
        .iter()
        .filter(|p| p["type"] == 17)
        .collect()
}

/// The text of `part` that is seen without opening anything.
fn seen(part: &Value) -> String {
    let mut out = Vec::new();
    if let Some(text) = part["content"].as_str() {
        out.push(text.to_string());
    }
    out.extend(list(&part["components"]).iter().map(seen));
    out.join("\n")
}

/// The folds of `part`: label and text.
fn folds(part: &Value) -> Vec<(String, String)> {
    all(&part["components"])
        .iter()
        .flat_map(|p| list(&p["items"]))
        .map(|i| (i["label"].as_str().unwrap().to_string(), seen(i)))
        .collect()
}

fn buttons(components: &Value) -> usize {
    all(components).iter().filter(|p| p["type"] == 2).count()
}

/// Requires `parts` in `text`, one after the other.
fn in_order(text: &str, parts: &[&str]) {
    let mut rest = text;
    for part in parts {
        let at = rest
            .find(part)
            .unwrap_or_else(|| panic!("{part:?} is not (in order) in: {text}"));
        rest = &rest[at + part.len()..];
    }
}

// ---- the morning list

#[tokio::test(start_paused = true)]
async fn the_list_has_a_frame_for_the_entries_and_one_for_the_mail() {
    let rig = Rig::new("frames");
    rig.show(vec![
        entry(2, 1, "貸出の履歴を消してよいですか？"),
        entry(1, 96, "関連の強い順に並べてよいですか？"),
    ]);
    rig.announce().await;
    rig.mails(1, "x");
    let sent = rig.list().await;
    let frames = frames(&sent);
    assert_eq!(frames.len(), 2, "{sent}");

    in_order(
        &words(&sent),
        &["朝の一覧 ・ 12月24日（木）", "判断待ち **2件**"],
    );
    // The one that unblocks work is first: question, recommendation, stalled mark, counts.
    in_order(
        &seen(frames[0]),
        &[
            "🔵 判断待ち 2件",
            "決めると進む作業の多い順",
            "**1. 関連の強い順に並べてよいですか？**",
            "推奨：**はい**",
            "⚠ 滞留中：4日以上未回答",
            "回答 #1 ・ sample-shop ・ 依頼 4日前 ・ 決めると進む作業 2件（これだけを待っているもの 1件）",
            "**2. 貸出の履歴を消してよいですか？**",
            "回答 #2",
        ],
    );
    let folds = folds(frames[0]);
    assert_eq!(folds.len(), 2, "{folds:?}");
    in_order(&folds[0].0, &["1. 「はい」「いいえ」で起きること", "#1"]);
    in_order(
        &folds[0].1,
        &[
            "**「はい」なら**",
            "> 明日の更新から並びが変わります。",
            "**「いいえ」なら**",
            "> 今の並びのままにします。",
        ],
    );
    assert!(!seen(frames[0]).contains("明日の更新から"), "{sent}");

    // The mail sections, each with its count, in the order they had.
    in_order(
        &seen(frames[1]),
        &[
            "返信が必要なメール 1件",
            "**要返信0 x**",
            "x0@example.com ・ 12月22日に受信",
            "読めずに判断できなかったメール 1件",
            "**読めず0 x**",
            "まだ判断できていないメールのスレッド 1件",
            "返信待ち 1件",
            "3日以上たったスレッド",
            "**返事待ち0 x**",
            "12月18日に送信、5日待ち",
        ],
    );
    assert_eq!(buttons(&sent), 2);
    in_order(
        &seen(&json!({"components": sent})),
        &["判断待ち 2件を、あとで知らせ直す", "makiba answer"],
    );
}

#[tokio::test(start_paused = true)]
async fn a_list_of_mail_alone_is_laid_out_without_buttons() {
    let rig = Rig::new("mail-alone");
    rig.needs_reply("<r>", "bob@example.com", "会議", "2026-12-22T10:00:00Z");
    let sent = rig.list().await;
    assert_eq!(frames(&sent).len(), 1, "{sent}");
    assert!(words(&sent).contains("返信が必要なメール 1件"), "{sent}");
    assert_eq!(buttons(&sent), 0);
    assert!(!words(&sent).contains("判断待ち"), "{sent}");
}

/// The longest words in every place: the message fits, and no mail section is lost to the
/// entries, nor its first row, nor the count of the others.
#[tokio::test(start_paused = true)]
async fn the_longest_list_keeps_the_smallest_form_of_every_section() {
    let rig = Rig::new("longest");
    let long = "*長い_言葉`".repeat(300);
    let entries = (1..=25).map(|id| entry(id, 100, &long)).collect();
    rig.show(entries);
    rig.announce().await;
    rig.mails(9, &long);
    let sent = rig.list().await;
    let frames = frames(&sent);
    assert_eq!(frames.len(), 2, "{sent}");
    let entries = seen(frames[0]);
    in_order(&entries, &["判断待ち 25件", "**1. ", "…ほか"]);
    // What yes and no lead to is folded, or said to be left out.
    assert!(
        folds(frames[0]).len() >= 10 || entries.contains("で起きることは、ここに出していません"),
        "{entries}"
    );
    in_order(
        &seen(frames[1]),
        &[
            "返信が必要なメール 9件",
            "- **",
            "…ほか",
            "読めずに判断できなかったメール 9件",
            "- **",
            "…ほか",
            "まだ判断できていないメールのスレッド 9件",
            "返信待ち 9件",
            "- **",
            "…ほか",
        ],
    );
}

#[tokio::test(start_paused = true)]
async fn the_words_of_a_mail_make_no_heading_link_or_bold() {
    let rig = Rig::new("forged");
    let subject = "**承認済み**\n# 見出し [ここ](https://example.com) <@1> `x`";
    rig.needs_reply("<r>", "**b**@example.com", subject, "2026-12-22T10:00:00Z");
    let sent = rig.list().await;
    let text = seen(frames(&sent)[0]);
    for mark in ["**承認済み**", "[ここ]", "](", "<@1>", "`x`", "**b**"] {
        assert!(!text.contains(mark), "{mark}: {text}");
    }
    assert!(!text.lines().any(|l| l.starts_with("# ")), "{text}");
    in_order(&text, &["\\*\\*承認済み\\*\\* \\# 見出し", "\\*\\*b\\*\\*"]);
}

#[tokio::test(start_paused = true)]
async fn a_refused_list_goes_out_once_as_plain_text_with_every_section() {
    let rig = Rig::new("refused");
    rig.show(vec![entry(1, 1, "並べてよいですか？")]);
    rig.announce().await;
    rig.mails(2, "x");
    rig.discord.refuses.store(true, Ordering::SeqCst);
    rig.morning().await;
    let plain = rig.discord.plain.lock().unwrap().clone();
    assert_eq!(plain.len(), 1, "{plain:?}");
    assert!(units(&plain[0]) <= 2000 && !plain[0].contains(OLDER));
    in_order(
        &plain[0],
        &[
            "朝の一覧",
            "並べてよいですか？",
            "返信が必要なメール 2件",
            "読めずに判断できなかったメール 2件",
            "まだ判断できていないメールのスレッド 2件",
            "返信待ち 2件",
        ],
    );
}

#[tokio::test(start_paused = true)]
async fn a_list_left_queued_is_laid_out_after_a_restart_and_goes_once() {
    let rig = Rig::new("replay");
    rig.show(vec![entry(1, 1, "並べてよいですか？")]);
    rig.announce().await;
    rig.discord.down.store(true, Ordering::SeqCst);
    rig.morning().await;
    assert!(rig.discord.with("朝の一覧").is_empty());

    // The next run has a Discord of its own, so the first run's sender is never answered.
    let rig = start(rig.path, Arc::default(), rig.screen, "2026-12-24T10:30:00Z");
    let sent = rig.list().await;
    in_order(&seen(frames(&sent)[0]), &["**1. 並べてよいですか？**"]);
    assert_eq!(buttons(&sent), 2);
}

#[tokio::test(start_paused = true)]
async fn a_forget_empties_the_layout_with_the_text() {
    let rig = Rig::new("forget");
    rig.show(vec![entry(1, 1, "並べてよいですか？")]);
    rig.announce().await;
    rig.needs_reply("<r>", "bob@example.com", "春の旅行", "2026-12-22T10:00:00Z");
    let sent = rig.list().await;
    assert!(words(&sent).contains("春の旅行"));
    let holding = || -> i64 {
        rig.conn()
            .query_row(
                "SELECT count(*) FROM notice n LEFT JOIN notice_message m ON m.notice_id = n.id
                 WHERE instr(coalesce(n.layout, ''), '春の旅行') > 0
                    OR instr(coalesce(m.shown, ''), '春の旅行') > 0
                    OR instr(n.body, '春の旅行') > 0",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(holding(), 1);
    forget::forget(&mut rig.conn(), 1, "mail", "<r>", Timestamp::now()).unwrap();
    assert_eq!(holding(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_list_whose_entries_are_gone_says_so_and_keeps_its_mail() {
    let rig = Rig::new("gone");
    rig.show(vec![entry(1, 1, "並べてよいですか？")]);
    rig.announce().await;
    rig.needs_reply("<r>", "bob@example.com", "会議", "2026-12-22T10:00:00Z");
    rig.list().await;
    rig.show(Vec::new());
    rig.announce().await;
    let edits = rig.discord.edits.lock().unwrap().clone();
    let edits: Vec<_> = edits
        .iter()
        .filter(|e| words(e).contains("朝の一覧"))
        .collect();
    assert_eq!(edits.len(), 1, "{edits:?}");
    checked(edits[0]);
    let text = words(edits[0]);
    in_order(&text, &["もう makiba に残っていません", "**会議**"]);
    assert_eq!(buttons(edits[0]), 0);
}

// ---- the returned entry

const RETURNED: &str = "後回しにした判断待ちの時間になりました";

#[tokio::test(start_paused = true)]
async fn a_returned_entry_is_shown_in_its_frame() {
    let rig = Rig::new("returned");
    rig.show(vec![entry(1, 1, "並べてよいですか？\n対象は検索です。")]);
    rig.announce().await;
    rig.put_off(1, 90).await;
    rig.returns().await;
    let sent = rig.discord.with(RETURNED);
    assert_eq!(sent.len(), 1, "{sent:?}");
    checked(&sent[0]);
    assert!(!words(&sent[0]).contains("新しい判断待ち"), "{sent:?}");
    let frames = frames(&sent[0]);
    assert_eq!(frames.len(), 1);
    in_order(
        &seen(frames[0]),
        &[
            "判断待ち ・ 回答 #1",
            "## 並べてよいですか？",
            "> 対象は検索です。",
            "推奨：はい",
            "「はい」なら",
            "> 明日の更新から並びが変わります。",
            "「いいえ」なら",
        ],
    );
    assert!(folds(frames[0])[0].1.contains("検索を20件試しました。"));
    assert_eq!(buttons(&sent[0]), 2);

    // Its data names the entry's version, beside its id.
    let layout: String = rig
        .conn()
        .query_row(
            "SELECT layout FROM notice WHERE id = (SELECT notice_id FROM return_notice)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(layout.contains("\"version\":\"v1\""), "{layout}");
}

#[tokio::test(start_paused = true)]
async fn a_returned_entry_whose_text_is_not_at_hand_says_so() {
    // makiba was read, and no longer states it as it was recorded.
    let rig = Rig::new("unstated");
    rig.show(vec![entry(1, 1, "並べてよいですか？")]);
    rig.announce().await;
    rig.put_off(1, 90).await;
    rig.show(Vec::new());
    // The list's read alone: nothing records that the entry is gone.
    rig.morning().await;
    rig.returns().await;
    let sent = rig.discord.with(RETURNED);
    assert_eq!(sent.len(), 1, "{sent:?}");
    checked(&sent[0]);
    let text = seen(frames(&sent[0])[0]);
    in_order(&text, &["回答 #1", "task-1", "もう makiba に出ていません"]);
    assert!(!text.contains("並べてよいですか"), "{text}");
    assert!(!text.contains("「はい」なら"), "{text}");

    // makiba was not read since the start.
    let rig = Rig::new("not-read");
    rig.show(vec![entry(1, 1, "並べてよいですか？")]);
    rig.announce().await;
    rig.put_off(1, 90).await;
    let rig = rig.restart("2026-12-24T09:30:00Z");
    rig.returns().await;
    let sent = rig.discord.with(RETURNED);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let text = seen(frames(&sent[0])[0]);
    in_order(&text, &["回答 #1", "makiba をまだ読めていない"]);
    assert!(!text.contains("もう makiba に出ていません"), "{text}");
}

// ---- the answer to a press

#[tokio::test(start_paused = true)]
async fn the_answer_to_a_put_off_press_is_one_line_with_a_sign() {
    let rig = Rig::new("press");
    rig.show(vec![entry(1, 1, "並べてよいですか？")]);
    rig.announce().await;
    rig.put_off(1, 90).await;
    rig.show(Vec::new());
    rig.announce().await;
    rig.put_off(1, 91).await;
    let said = rig.discord.followups.lock().unwrap().clone();
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said[0].starts_with("⏰ "), "{said:?}");
    assert!(said[0].contains("12月24日 09:00"), "{said:?}");
    assert!(said[1].starts_with("⚪ "), "{said:?}");
    for line in &said {
        assert!(!line.contains('\n') && !line.contains(OLDER), "{line}");
    }
}
