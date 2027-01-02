//! kureha#381: what became of a request to makiba comes back in the DM, and a hand-over whose end is not
//! known can be repeated without being taken twice.
//!
//! makiba is a `/bin/sh` script made here. Its list is that of `tests/fixtures/screen_model_requests.json`,
//! the sample makiba 0.8.1 prints of itself, with the key of the test's own request put in. No network;
//! every text is made up. The time of tokio is paused: it goes on only while nothing is under way, so
//! [`Rig::quiet`] ends when the loop has done all there is to do.

use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::bot::request::{Receiver, forget_before};
use kureha::bot::to_makiba::ToMakiba;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing, Source,
};
use kureha::store::{self, EventLog};
use kureha::{Error, bot::forget};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::ffi::OsString;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

const DM: u64 = 1001;
const FIXTURE: &str = include_str!("fixtures/screen_model_requests.json");
/// 19:00 in the person's zone, nine hours ahead.
const NOW: &str = "2026-11-24T10:00:00Z";
const ASK: &str = "朝の一覧を短くして";

const SECRETARY: &str = "makiba の秘書に、届いているか聞いてください。";
const ISSUES: &str = "Issue になりました：";
const FOOT: &str =
    "作業を始めるには、これまでどおり、あなたの承認が要ります。この DM では承認できません。";
const NO_ISSUE: &str = "Issue にはなりませんでした。理由（makiba の秘書の言葉）：";
const CUT: &str = "理由が長いため、途中までです。続きは makiba の秘書に聞いてください。";
const NO_REASON: &str = "理由は書かれていません。makiba の秘書に聞いてください。";
const GONE: &str = "返事の内容は、makiba の一覧にもうありません。Issue になったかは、makiba の秘書に聞いてください。";
const LATE: &str = "makiba は預かっていますが、10分以上たっても、秘書（AI）に渡っていません。makiba が動いているか確かめてください。同じことを新しく頼み直すと、二重になります。";
const AGAIN: &str = "makiba の返事が途中で切れました。届いているかもしれません。下のボタンで、同じ頼みごとをもう一度渡せます。前の分が届いていれば、makiba は1件として扱うので、二重にはなりません。1日の回数には数えます。";
const HELD: &str = "頼みごと 1：makiba が預かりました。";
const CALLING: &str = "頼みごと 1：makiba に渡しています。";
const REFUSED: &str = "頼みごと 1：makiba が受け取りませんでした。文は渡っていません。";
const OLD: &str =
    "このボタンは、もう押されています。いちばん新しいお知らせのボタンを使ってください。";
const AGAIN_REFUSED: &str =
    "makiba は、渡し直した分を受け取りませんでした。前に渡した分が届いたかは、まだ分かりません。";

fn not_again() -> String {
    format!("渡し直していません。前に渡した分が届いたかは、まだ分かりません。{SECRETARY}")
}

// ---- the stand-ins

/// Writes each run down, its key and its text, and ends as the file `mode` says.
const MAKIBA: &str = r#"echo "$3" >> "$D/keys"; n=$(wc -l < "$D/keys" | tr -d ' '); cat > "$D/stdin.$n"
case "$(cat "$D/mode")" in
held) echo "{\"at\":\"x\",\"key\":\"$3\",\"new\":false}";;
*) exit "$(cat "$D/mode")";;
esac"#;

#[derive(Debug, Clone)]
struct Said {
    laid: String,
    text: String,
    /// The ids of its buttons as plain text has them.
    buttons: Vec<String>,
}

impl Said {
    fn of(components: String, plain: Outgoing) -> Said {
        Said {
            laid: components,
            text: plain.text,
            buttons: plain.buttons.into_iter().map(|b| b.custom_id).collect(),
        }
    }

    /// The one button that hands the request over again.
    fn again(&self) -> String {
        assert_eq!(self.buttons.len(), 1, "no button to repeat it: {self:?}");
        let id = self.buttons[0].clone();
        assert!(id.starts_with("kureha:request:again:1:"), "{id}");
        if !self.laid.is_empty() {
            assert!(self.laid.contains(&format!("\"{id}\"")), "{self:?}");
            assert!(self.laid.contains("同じ頼みごとをもう一度渡す"));
        }
        id
    }
}

type Act = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

#[derive(Default)]
struct Dms {
    /// Each card as it is now; its id is its place from 1.
    cards: Mutex<Vec<Said>>,
    /// Every other DM that arrived.
    told: Mutex<Vec<Said>>,
    replies: Mutex<Vec<String>>,
    /// Discord takes no layout of these DMs.
    refuses: AtomicBool,
    /// Discord takes none of them and gives no answer.
    down: AtomicBool,
    /// Done once, after the next of them arrived and before Discord's answer is there.
    before_answer: Mutex<Option<Act>>,
    /// Done once, as a press is acknowledged.
    at_ack: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Dms {
    async fn tell(&self, said: Said) -> Result<(), LaidError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(LaidError::Failed("no answer".to_string()));
        }
        self.told.lock().unwrap().push(said);
        let act = self.before_answer.lock().unwrap().take();
        if let Some(act) = act {
            act().await;
        }
        Ok(())
    }
}

impl Discord for Dms {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        let told = self.tell(Said::of(String::new(), msg)).await;
        told.map_err(|_| "no answer".to_string())
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        if self.refuses.load(Ordering::SeqCst) {
            return Err(LaidError::Refused("400".to_string()));
        }
        let components = msg.components.to_string();
        self.tell(Said::of(components, msg.plain)).await
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let mut cards = self.cards.lock().unwrap();
        cards.push(Said::of(msg.components.to_string(), msg.plain));
        Ok(Some(cards.len() as u64))
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        let said = Said::of(msg.components.to_string(), msg.plain);
        self.cards.lock().unwrap()[id as usize - 1] = said;
        Ok(())
    }
    async fn open_dm(&self, _: u64) -> Result<u64, String> {
        Ok(DM)
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
        let act = self.at_ack.lock().unwrap().take();
        if let Some(act) = act {
            act();
        }
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.replies.lock().unwrap().push(msg.text);
        Ok(())
    }
}

/// Keeps every prompt.
#[derive(Clone, Default)]
struct Prompts(Arc<Mutex<Vec<String>>>);
impl Model for Prompts {
    async fn ask(&self, _: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.0.lock().unwrap().push(prompt);
        Ok("はい。".to_string())
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);
impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

struct Wall(Mutex<Timestamp>);
impl Clock for Wall {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

/// One output of `makiba screen model`; `None` is a read that fails.
struct Screen(Option<String>);
impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        let failed = || Error::Command("no screen".to_string());
        self.0.clone().ok_or_else(failed)
    }
}

/// The same, whose read has begun and ends only when it is let go.
struct Slow {
    output: String,
    /// It began; it may end.
    at: Mutex<(bool, bool)>,
    moved: Condvar,
}
impl Slow {
    fn wait(&self, until: impl Fn(&(bool, bool)) -> bool) {
        let hang = Duration::from_secs(60);
        let at = self.at.lock().unwrap();
        let waited = self.moved.wait_timeout_while(at, hang, |at| !until(at));
        let hung = waited.unwrap().1.timed_out();
        assert!(!hung, "watchdog: a read hangs");
    }
    fn set(&self, to: (bool, bool)) {
        *self.at.lock().unwrap() = to;
        self.moved.notify_all();
    }
}
impl Source for Slow {
    fn read(&self) -> Result<String, Error> {
        self.set((true, false));
        self.wait(|at| at.1);
        Ok(self.output.clone())
    }
}

/// An output with these rows alone.
fn output(rows: Vec<Value>) -> String {
    let mut screen: Value = serde_json::from_str(FIXTURE).unwrap();
    screen["model"]["requests"] = rows.into();
    screen.to_string()
}

// ---- a run

type Kureha = Bot<Dms, Prompts>;

struct Rig {
    dir: PathBuf,
    discord: Arc<Dms>,
    log: Arc<Lines>,
    prompts: Prompts,
    clock: Arc<Wall>,
    bot: Kureha,
    looper: JoinHandle<()>,
}

impl Rig {
    fn new(name: &str) -> Rig {
        Rig::with(name, 10)
    }

    /// A run with at most `most` hand-overs a day.
    fn with(name: &str, most: u32) -> Rig {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("followed-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("makiba");
        let script = format!("#!/bin/sh\nD='{}'\n{MAKIBA}\n", dir.display());
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        store::open(&dir.join("kureha.db")).unwrap();
        let clock = Arc::new(Wall(Mutex::new(NOW.parse().unwrap())));
        Rig::run(
            dir,
            Arc::default(),
            Arc::default(),
            Prompts::default(),
            clock,
            most,
        )
    }

    fn run(
        dir: PathBuf,
        discord: Arc<Dms>,
        log: Arc<Lines>,
        prompts: Prompts,
        clock: Arc<Wall>,
        most: u32,
    ) -> Rig {
        let config = Config {
            person: 1,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        };
        let events = Arc::new(EventLog::open(&dir.join("kureha.db")).unwrap());
        let bot = Bot::with_events(
            config,
            discord.clone(),
            prompts.clone(),
            log.clone(),
            events,
        );
        bot.set_clock(clock.clone());
        bot.set_time_zone(TimeZone::fixed(tz::offset(9)));
        let program: Vec<OsString> = vec![dir.join("makiba").into()];
        let long = Duration::from_secs(30);
        let makiba = ToMakiba::with(program, "/k/person.key".into(), most, long, log.clone());
        bot.set_receiver(Some(Arc::new(makiba) as Arc<dyn Receiver>));
        let loops = bot.clone();
        let looper = tokio::spawn(async move { loops.request_loop().await });
        Rig {
            dir,
            discord,
            log,
            prompts,
            clock,
            bot,
            looper,
        }
    }

    /// kureha ends, `meanwhile` happens to the record, and it starts again.
    async fn restart(self, meanwhile: &str) -> Rig {
        self.looper.abort();
        let _ = self.looper.await;
        drop(self.bot);
        let conn = Connection::open(self.dir.join("kureha.db")).unwrap();
        conn.execute_batch(meanwhile).unwrap();
        Rig::run(
            self.dir,
            self.discord,
            self.log,
            self.prompts,
            self.clock,
            10,
        )
    }

    /// Until everything that is under way is done and the loop has looked more than once since.
    async fn quiet(&self) {
        tokio::time::sleep(Duration::from_secs(100)).await;
    }

    fn mode(&self, mode: &str) {
        std::fs::write(self.dir.join("mode"), mode).unwrap();
    }

    fn pass(&self, minutes: i64) {
        *self.clock.0.lock().unwrap() += SignedDuration::from_mins(minutes);
    }

    fn sql(&self) -> Connection {
        store::open(&self.dir.join("kureha.db")).unwrap()
    }

    fn row(&self, what: &str) -> String {
        let sql = format!("SELECT coalesce({what}, '') FROM request WHERE id = 1");
        self.sql().query_row(&sql, [], |r| r.get(0)).unwrap()
    }

    fn state(&self) -> String {
        self.row("trim(state || ' ' || why)")
    }

    /// The key and the text of each run of the command.
    fn runs(&self) -> Vec<(String, Vec<u8>)> {
        let keys = std::fs::read_to_string(self.dir.join("keys")).unwrap_or_default();
        let stdin = |n: usize| std::fs::read(self.dir.join(format!("stdin.{n}"))).unwrap();
        let keys = keys.lines().enumerate();
        keys.map(|(n, key)| (key.to_string(), stdin(n + 1)))
            .collect()
    }

    /// The card, without the time's noise.
    fn card(&self) -> Said {
        self.discord.cards.lock().unwrap()[0].clone()
    }

    /// The DMs since the last look.
    async fn told(&self) -> Vec<Said> {
        self.quiet().await;
        std::mem::take(&mut *self.discord.told.lock().unwrap())
    }

    /// The one DM since the last look.
    async fn one(&self) -> Said {
        let told = self.told().await;
        assert_eq!(told.len(), 1, "not one DM: {told:?}");
        told.into_iter().next().unwrap()
    }

    fn replied(&self) -> Vec<String> {
        std::mem::take(&mut *self.discord.replies.lock().unwrap())
    }

    async fn say(&self, text: &str) {
        let message = Incoming::Message {
            channel: DM,
            guild: None,
            author: 1,
            text: text.to_string(),
        };
        self.bot.handle(message).await.unwrap();
    }

    async fn press(&self, custom_id: &str) {
        press(&self.bot, custom_id).await;
    }

    /// Hands request 1, with the text `text`, over to a makiba that ends as `mode` says.
    async fn hand_over_text(&self, mode: &str, text: &str) {
        self.mode(mode);
        self.say(&format!("makiba：{text}")).await;
        self.quiet().await;
        let card = self.card().laid;
        let from = card.find("kureha:request:take:").unwrap();
        self.press(card[from..].split('"').next().unwrap()).await;
        self.quiet().await;
    }

    async fn hand_over(&self, mode: &str) {
        self.hand_over_text(mode, ASK).await;
    }

    /// Hands it over with its end not known, and gives the button of the DM that says so.
    async fn lose(&self) -> String {
        self.hand_over("6").await;
        assert_eq!(self.state(), "unknown");
        self.one().await.again()
    }

    /// The fixture's row of `state`, as of request 1; of the two that ended, the one with Issues or not.
    fn listed(&self, state: &str, issues: bool) -> Value {
        let screen: Value = serde_json::from_str(FIXTURE).unwrap();
        let rows = screen["model"]["requests"].as_array().unwrap();
        let is = |r: &&Value| {
            r["state"] == state && r["issues"].as_array().unwrap().is_empty() != issues
        };
        let mut row = rows.iter().find(is).unwrap().clone();
        row["key"] = self.row("key").into();
        row["received_at"] = NOW.into();
        row
    }

    fn with_reason(&self, reason: Value) -> Value {
        let mut row = self.listed("ended", false);
        assert_eq!(row["words"], "<text>");
        row["words"] = reason;
        row
    }

    async fn read(&self, rows: Vec<Value>) {
        self.read_of(Screen(Some(output(rows)))).await.unwrap();
    }

    async fn read_of(&self, screen: Screen) -> Result<usize, Error> {
        let screen = Arc::new(screen);
        self.bot.announce_pending(&screen, &mut self.sql()).await
    }

    /// What `kureha forget --before` a later time says of the requests.
    fn forget(&self) -> String {
        let (now, before) = (
            self.clock.now(),
            self.clock.now() + SignedDuration::from_hours(1),
        );
        forget::request_words(&forget_before(&self.sql(), before, now).unwrap())
    }
}

async fn press(bot: &Kureha, custom_id: &str) {
    let press = Incoming::Button {
        author: 1,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id: 1,
            token: "t".to_string(),
        },
        custom_id: custom_id.to_string(),
    };
    bot.handle(press).await.unwrap();
}

fn line(state: &str) -> String {
    format!("-# {state}\n## 頼みごと 1\n")
}

fn issues(lines: &str) -> String {
    let head = line("🟢 makiba から返事が来ました（19:00）");
    format!("{head}{ISSUES}\n{lines}\n{FOOT}")
}

fn reason(below: &str) -> String {
    let head = line("🟢 makiba から返事が来ました（19:00）");
    format!("{head}{NO_ISSUE}\n{below}")
}

fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

/// How a text stands in the JSON of a layout.
fn in_json(s: &str) -> String {
    let quoted = json!(s).to_string();
    quoted[1..quoted.len() - 1].to_string()
}

// ---- 1. an Issue

#[tokio::test(start_paused = true)]
async fn the_card_follows_the_request_and_one_dm_brings_the_issue() {
    let rig = Rig::new("issue");
    rig.hand_over("held").await;
    assert_eq!(rig.state(), "held");
    rig.read(vec![rig.listed("waiting", false)]).await;
    rig.quiet().await;
    assert!(
        rig.card()
            .laid
            .contains("🟢 makiba が預かりました（19:00）")
    );
    rig.read(vec![rig.listed("taken", false)]).await;
    rig.quiet().await;
    let card = rig.card();
    assert!(
        card.laid.contains("🟢 makiba の担当に渡りました（19:00）"),
        "{card:?}"
    );
    assert!(card.laid.contains(ASK));
    assert_eq!(card.text, HELD);
    assert_eq!(rig.state(), "held taken");
    assert!(rig.told().await.is_empty(), "nobody waits for this");

    let ended = rig.listed("ended", true);
    rig.read(vec![ended.clone()]).await;
    let dm = rig.one().await;
    let link = "- [sample-org/sample-b#30](https://github.com/sample-org/sample-b/issues/30)";
    assert_eq!(dm.text, issues(link));
    assert!(dm.laid.contains(&in_json(&dm.text)), "{dm:?}");
    assert!(dm.buttons.is_empty() && !dm.laid.contains("custom_id"));
    let card = rig.card();
    assert!(
        card.laid.contains("🟢 makiba から返事が来ました（19:00）"),
        "{card:?}"
    );
    assert_eq!(card.text, HELD);

    // Once: not at a further read, not after a restart, and a step does not go back.
    rig.read(vec![ended.clone()]).await;
    rig.read(vec![rig.listed("waiting", false)]).await;
    let rig = rig.restart("").await;
    rig.read(vec![ended]).await;
    assert!(rig.told().await.is_empty());
    assert_eq!(rig.state(), "held ended");

    // The text leaves the card; that it was handed over stays.
    let said = rig.forget();
    let left = "渡し先からの返事をお知らせした DM は残ります。その理由の文に、頼みごとの内容が書かれていることがあります。\n";
    assert!(said.contains(left), "{said}");
    rig.quiet().await;
    let card = rig.card();
    assert!(!card.laid.contains(ASK));
    let gone =
        "この文は、kureha の記録から消しました。makiba に届いた分は、kureha からは消せません。";
    assert!(card.laid.contains(gone), "{card:?}");
}

#[tokio::test(start_paused = true)]
async fn what_does_not_fit_of_many_issues_is_counted() {
    let link =
        |repo: &str, n: usize| format!("- [o/{repo}#{n}](https://github.com/o/{repo}/issues/{n})");
    let more = |n: usize| format!("ほか {n} 件あります。makiba の秘書に聞いてください。");
    let long = "r".repeat(100);
    for refuses in [false, true] {
        let rig = Rig::new(if refuses { "many-plain" } else { "many-laid" });
        rig.discord.refuses.store(refuses, Ordering::SeqCst);
        rig.hand_over("held").await;
        let mut ended = rig.listed("ended", true);
        let refs = |repo: &str, n: usize| -> Vec<String> {
            (1..=n).map(|n| format!("o/{repo}#{n}")).collect()
        };
        ended["issues"] = json!(refs("a", 12));
        rig.read(vec![ended.clone()]).await;
        let mut lines: Vec<String> = (1..=10).map(|n| link("a", n)).collect();
        lines.push(more(2));
        let dm = rig.one().await;
        assert_eq!(dm.text, issues(&lines.join("\n")));
        assert_eq!(dm.laid.is_empty(), refuses);

        // Long ones: as many as fit 1,200 units.
        rig.sql()
            .execute_batch("UPDATE request SET why = 'taken', told_at = NULL")
            .unwrap();
        ended["issues"] = json!(refs(&long, 9));
        rig.read(vec![ended.clone()]).await;
        let fits = 1200 / (units(&link(&long, 1)) + 1);
        let mut lines: Vec<String> = (1..=fits).map(|n| link(&long, n)).collect();
        lines.push(more(9 - fits));
        let dm = rig.one().await;
        assert_eq!(dm.text, issues(&lines.join("\n")));
        assert!(units(&dm.text) <= 2000);

        // Odd ones: no link, nothing that is read as formatting; and `_` in a good one.
        rig.sql()
            .execute_batch("UPDATE request SET why = 'taken', told_at = NULL")
            .unwrap();
        ended["issues"] = json!([
            "o/_a_#7",
            "o/a#7) **x**\n# y",
            "o/..#7",
            "o/a#07",
            "x".repeat(300)
        ]);
        rig.read(vec![ended]).await;
        let cut = format!("- {}…", "x".repeat(199));
        let lines = [
            "- [o/\\_a\\_#7](https://github.com/o/_a_/issues/7)",
            "- o/a\\#7\\) \\*\\*x\\*\\* \\# y",
            "- o/..\\#7",
            "- o/a\\#07",
            &cut,
        ];
        assert_eq!(rig.one().await.text, issues(&lines.join("\n")));
    }
}

// ---- 2. no Issue

#[tokio::test(start_paused = true)]
async fn an_end_without_an_issue_brings_the_reason() {
    let rig = Rig::new("no-issue");
    rig.hand_over("held").await;
    let again = || {
        rig.sql()
            .execute_batch("UPDATE request SET why = 'taken', told_at = NULL")
            .unwrap();
    };
    rig.read(vec![rig.with_reason(json!("もう **ある**\n# 30 を見て"))])
        .await;
    let dm = rig.one().await;
    assert_eq!(dm.text, reason("> もう \\*\\*ある\\*\\*\n> \\# 30 を見て"));
    assert!(dm.laid.contains(&in_json(&dm.text)), "{dm:?}");
    assert!(dm.buttons.is_empty());

    for none in [json!(null), json!(" \n ")] {
        again();
        rig.read(vec![rig.with_reason(none)]).await;
        assert_eq!(rig.one().await.text, reason(NO_REASON));
    }
    let long = "長".repeat(3000);
    for refuses in [false, true] {
        again();
        rig.discord.refuses.store(refuses, Ordering::SeqCst);
        rig.read(vec![rig.with_reason(json!(long))]).await;
        let dm = rig.one().await;
        let shown = format!("> {}…", "長".repeat(1197));
        assert_eq!(dm.text, reason(&format!("{shown}\n{CUT}")));
        assert!(units(&dm.text) <= 2000);
        assert_eq!(dm.laid.is_empty(), refuses);
    }
}

#[tokio::test(start_paused = true)]
async fn a_list_that_does_not_read_or_lost_the_row_claims_nothing() {
    let rig = Rig::new("unread");
    rig.hand_over("held").await;
    let ended = rig.with_reason(json!("もうある"));
    let but = |field: &str, value: Value| {
        let mut row = ended.clone();
        row[field] = value;
        row
    };
    for rows in [
        vec![but("state", json!("closed"))],
        vec![but("issues", json!(null))],
        vec![but("issues", json!([30]))],
        vec![but("words", json!(30))],
        vec![ended.clone(), rig.listed("waiting", false)],
        vec![],
    ] {
        rig.read(rows).await;
        assert_eq!(rig.state(), "held");
    }
    assert!(rig.told().await.is_empty());

    // Answered, and out of the list before Discord took the DM.
    rig.discord.down.store(true, Ordering::SeqCst);
    rig.read(vec![ended.clone()]).await;
    rig.quiet().await;
    assert_eq!(rig.state(), "held ended");
    let rig = rig.restart("").await;
    rig.discord.down.store(false, Ordering::SeqCst);
    // No read yet; then one with no list, one whose row does not read, and one with a row of no key.
    assert!(rig.told().await.is_empty());
    let none = r#"{"interface": 3, "model": {}}"#;
    rig.read_of(Screen(Some(none.to_string()))).await.unwrap();
    rig.read(vec![but("state", json!("closed"))]).await;
    assert!(rig.told().await.is_empty());
    rig.read(vec![but("key", json!(null))]).await;
    assert!(rig.told().await.is_empty());
    rig.read(vec![]).await;
    let head = line("🟢 makiba から返事が来ました（19:00）");
    assert_eq!(rig.one().await.text, format!("{head}{GONE}"));
    rig.read(vec![ended]).await;
    assert!(rig.told().await.is_empty());
}

// ---- 3. not taken

#[tokio::test(start_paused = true)]
async fn a_request_that_nobody_takes_is_told_once_after_the_limit() {
    let rig = Rig::new("late");
    rig.hand_over("held").await;
    let waiting = rig.listed("waiting", false);
    rig.pass(9);
    rig.read(vec![waiting.clone()]).await;
    assert!(rig.told().await.is_empty());
    assert_eq!(rig.state(), "held");
    rig.pass(1);
    // A read that fails knows nothing.
    assert!(rig.read_of(Screen(None)).await.is_err());
    assert_eq!(rig.state(), "held");
    rig.read(vec![waiting.clone()]).await;
    let head = "🟠 makiba が預かりました ・ まだ担当に渡っていません（19:10）";
    let dm = rig.one().await;
    assert_eq!(dm.text, format!("{}{LATE}", line(head)));
    assert!(dm.buttons.is_empty());
    assert!(rig.card().laid.contains(head), "{:?}", rig.card());
    rig.pass(30);
    rig.read(vec![waiting]).await;
    assert!(rig.told().await.is_empty());
    rig.read(vec![rig.listed("taken", false)]).await;
    assert!(rig.told().await.is_empty());
    assert_eq!(rig.state(), "held taken");
}

#[tokio::test(start_paused = true)]
async fn one_that_is_taken_before_the_dm_went_is_not_told_as_late() {
    let rig = Rig::new("late-taken");
    rig.hand_over("held").await;
    rig.pass(10);
    rig.discord.down.store(true, Ordering::SeqCst);
    // A time that does not read, or lies ahead, leaves the time at which it was held.
    let mut waiting = rig.listed("waiting", false);
    waiting["received_at"] = json!("2027-01-01T00:00:00Z");
    rig.read(vec![waiting]).await;
    rig.quiet().await;
    assert_eq!(rig.state(), "held late");
    rig.read(vec![rig.listed("taken", false)]).await;
    rig.discord.down.store(false, Ordering::SeqCst);
    assert!(rig.told().await.is_empty());
    assert_eq!(rig.state(), "held taken");
}

// ---- 4. not known, then on the screen

#[tokio::test(start_paused = true)]
async fn one_whose_end_was_not_known_is_held_once_the_screen_shows_it() {
    let rig = Rig::new("seen");
    rig.lose().await;
    // Another one's row says nothing of it.
    let mut other = rig.listed("taken", false);
    other["key"] = json!("00112233445566778899aabbccddeeff");
    rig.read(vec![other]).await;
    assert_eq!(rig.state(), "unknown");
    rig.read(vec![rig.listed("waiting", false)]).await;
    rig.quiet().await;
    assert_eq!(rig.state(), "held");
    assert!(
        rig.card()
            .laid
            .contains("🟢 makiba が預かりました（19:00）")
    );
    assert!(rig.told().await.is_empty());
    assert_eq!(rig.runs().len(), 1, "kureha never repeats it by itself");

    // makiba has had another one for longer than the limit.
    let rig = Rig::new("seen-late");
    let again = rig.lose().await;
    let mut waiting = rig.listed("waiting", false);
    waiting["received_at"] = json!("2026-11-24T09:50:00.000Z");
    rig.read(vec![waiting]).await;
    assert!(rig.one().await.text.ends_with(LATE));
    assert_eq!(rig.state(), "held late");
    // The button says what is known by now, and starts nothing.
    rig.press(&again).await;
    assert_eq!(rig.replied(), [HELD]);
    assert_eq!(rig.runs().len(), 1);
}

// ---- 5. the button

#[tokio::test(start_paused = true)]
async fn the_button_hands_the_same_text_over_under_the_same_key() {
    let rig = Rig::new("again");
    let text = "朝の一覧を短くして \"$(touch made)\"\n  2行目";
    rig.hand_over_text("6", text).await;
    let dm = rig.one().await;
    assert!(dm.text.ends_with(&format!("\n{AGAIN}")), "{dm:?}");
    assert!(dm.laid.contains(AGAIN));
    let first = dm.again();

    // Not known again: a DM with a new button, and the old one starts nothing.
    rig.press(&first).await;
    assert_eq!(rig.replied(), Vec::<String>::new());
    let second = rig.one().await.again();
    assert_ne!(first, second);
    rig.press(&first).await;
    assert_eq!(rig.replied(), [OLD]);
    assert_eq!(rig.runs().len(), 2);

    // Two at once start one.
    rig.mode("held");
    let (one, two) = tokio::join!(
        rig.bot.handle(button(&second)),
        rig.bot.handle(button(&second))
    );
    one.unwrap();
    two.unwrap();
    let mut replied = rig.replied();
    replied.sort();
    assert!(
        replied == [HELD, CALLING] || replied == [CALLING, HELD] || replied == [HELD, HELD],
        "{replied:?}"
    );
    assert_eq!(rig.state(), "held");
    let key = rig.row("key");
    let same = (key, text.as_bytes().to_vec());
    assert_eq!(rig.runs(), [same.clone(), same.clone(), same]);
    assert!(rig.told().await.is_empty());
    // It is followed as any other.
    rig.read(vec![rig.listed("ended", true)]).await;
    assert!(rig.one().await.text.contains(ISSUES));
}

fn button(custom_id: &str) -> Incoming {
    Incoming::Button {
        author: 1,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id: 1,
            token: "t".to_string(),
        },
        custom_id: custom_id.to_string(),
    }
}

#[tokio::test(start_paused = true)]
async fn a_repeat_left_on_its_way_by_an_earlier_run_is_not_known_again() {
    let rig = Rig::new("left");
    let first = rig.lose().await;
    let rig = rig
        .restart("UPDATE request SET state = 'calling', run = 'an earlier one', told_at = NULL;")
        .await;
    let second = rig.one().await.again();
    assert_ne!(first, second);
    rig.mode("held");
    rig.press(&first).await;
    rig.press(&second).await;
    assert_eq!(rig.replied(), [OLD, HELD]);
    assert_eq!(rig.runs().len(), 2);
}

/// Discord refuses the layout: the plain text has the button too.
#[tokio::test(start_paused = true)]
async fn the_plain_form_of_the_dm_has_the_button() {
    let rig = Rig::new("plain");
    rig.discord.refuses.store(true, Ordering::SeqCst);
    rig.hand_over("6").await;
    let dm = rig.one().await;
    assert!(dm.laid.is_empty());
    assert!(dm.text.ends_with(AGAIN), "{dm:?}");
    rig.mode("held");
    rig.press(&dm.again()).await;
    assert_eq!(rig.replied(), [HELD]);
}

// ---- 6. the other ends of a repeat

#[tokio::test(start_paused = true)]
async fn a_repeat_that_makiba_refuses_says_nothing_of_the_first() {
    let rig = Rig::new("refused");
    let mut again = rig.lose().await;
    for code in ["2", "4"] {
        rig.mode(code);
        rig.press(&again).await;
        assert_eq!(rig.replied(), [AGAIN_REFUSED]);
        assert_eq!(rig.state(), "unknown");
        let next = rig.one().await.again();
        assert_ne!(again, next);
        again = next;
    }
    // Another text is held under the key: this one never arrived.
    rig.mode("5");
    rig.press(&again).await;
    assert_eq!(rig.replied(), [REFUSED]);
    assert_eq!(rig.state(), "refused");
    assert!(rig.told().await.is_empty());
    let over = "↩️ makiba が受け取りませんでした ・ 文は渡っていません。";
    assert!(rig.card().laid.contains(over));
    rig.read(vec![rig.listed("taken", false)]).await;
    assert_eq!(rig.state(), "refused");
}

#[tokio::test(start_paused = true)]
async fn a_repeat_that_starts_nothing_leaves_the_button_as_it_is() {
    let rig = Rig::with("not-started", 2);
    let again = rig.lose().await;
    let (makiba, away) = (rig.dir.join("makiba"), rig.dir.join("away"));
    // The command is not there: more often than the day has places.
    std::fs::rename(&makiba, &away).unwrap();
    for _ in 0..3 {
        rig.press(&again).await;
        assert_eq!(rig.replied(), [not_again()]);
        assert_eq!(rig.state(), "unknown");
    }
    std::fs::rename(&away, &makiba).unwrap();
    // A stop, and a resume, between the press and the start.
    let children = rig.bot.children().clone();
    *rig.discord.at_ack.lock().unwrap() = Some(Box::new(move || {
        children.set_open(false);
        children.set_open(true);
    }));
    rig.press(&again).await;
    assert_eq!(rig.replied(), [not_again()]);
    assert!(rig.told().await.is_empty(), "the first DM stands");
    assert_eq!(rig.runs().len(), 1);

    // The day's second place; then it is full, and on the next day there is one.
    rig.press(&again).await;
    let again = rig.one().await.again();
    rig.press(&again).await;
    let full = "makiba へ渡す操作は1日2回までで、きょうの分を使い切りました。渡し直していません。前に渡した分が届いたかは、まだ分かりません。あした以降に、もう一度このボタンを押してください。";
    assert_eq!(rig.replied(), [full]);
    assert_eq!(rig.runs().len(), 2);
    rig.pass(24 * 60);
    rig.mode("held");
    rig.press(&again).await;
    assert_eq!(rig.replied(), [HELD]);
    assert_eq!(rig.runs().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn with_requests_off_or_the_text_erased_the_button_hands_nothing_over() {
    let rig = Rig::new("off");
    let again = rig.lose().await;
    rig.bot.set_receiver(None);
    rig.press(&again).await;
    let look = "カードにある渡し先で、届いているか確かめてください。";
    let off = format!("渡し直していません。前に渡した分が届いたかは、まだ分かりません。{look}");
    assert_eq!(rig.replied(), [off]);
    // Its row still moves: requests are off, makiba is not.
    rig.read(vec![rig.listed("taken", false)]).await;
    assert_eq!(rig.state(), "held taken");

    let rig = Rig::new("erased");
    let again = rig.lose().await;
    rig.forget();
    rig.press(&again).await;
    let erased = format!(
        "この頼みごとの文は、kureha の記録から消したので、渡し直せません。前に渡した分が届いたかは、まだ分かりません。{SECRETARY}"
    );
    assert_eq!(rig.replied(), [erased]);
    assert_eq!(rig.state(), "unknown");
    assert_eq!(rig.runs().len(), 1);
}

/// Discord's answer to the first DM comes while the repeat is under way, which then does not start.
#[tokio::test(start_paused = true)]
async fn a_dm_whose_answer_comes_during_the_repeat_is_not_sent_twice() {
    let rig = Rig::new("during");
    let (bot, discord) = (rig.bot.clone(), rig.discord.clone());
    let (makiba, away) = (rig.dir.join("makiba"), rig.dir.join("away"));
    let task = Arc::new(Mutex::new(None));
    let started = task.clone();
    *rig.discord.before_answer.lock().unwrap() = Some(Box::new(move || {
        Box::pin(async move {
            std::fs::rename(&makiba, &away).unwrap();
            let buttons = discord.told.lock().unwrap()[0].buttons.clone();
            if let Some(again) = buttons.first() {
                *started.lock().unwrap() = Some(bot.handle(button(again)));
            }
        })
    }));
    rig.hand_over("6").await;
    let dm = rig.one().await;
    let again = dm.again();
    let task = task.lock().unwrap().take();
    task.expect("not pressed").await.unwrap();
    assert_eq!(rig.replied(), [not_again()]);
    assert!(rig.told().await.is_empty(), "a second DM of the same end");
    std::fs::rename(rig.dir.join("away"), rig.dir.join("makiba")).unwrap();
    rig.mode("held");
    rig.press(&again).await;
    assert_eq!(rig.replied(), [HELD]);
}

// ---- 7. the stop, and where the words are

/// Where the record holds `words`: every column of every table.
fn holding(conn: &Connection, words: &str) -> Vec<String> {
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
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

#[tokio::test(start_paused = true)]
async fn while_stopped_nothing_goes_out_and_the_answer_is_in_no_record() {
    const REASON: &str = "もう三十番にあります";
    let rig = Rig::new("stop");
    rig.hand_over("held").await;
    // The stop comes after the read and before the DM.
    rig.discord.down.store(true, Ordering::SeqCst);
    rig.read(vec![rig.with_reason(json!(REASON))]).await;
    rig.quiet().await;
    rig.discord.down.store(false, Ordering::SeqCst);
    rig.say("停止").await;
    let told = rig.told().await;
    assert!(!told.iter().any(|d| d.text.contains(NO_ISSUE)), "{told:?}");
    rig.say("再開").await;
    let told = rig.told().await;
    let brings = |d: &&Said| d.text == reason(&format!("> {REASON}"));
    assert_eq!(told.iter().filter(brings).count(), 1, "{told:?}");
    assert!(rig.told().await.is_empty());

    rig.say("きのう何を頼んだ？").await;
    let key = rig.row("key");
    let prompts = rig.prompts.0.lock().unwrap().clone();
    assert_eq!(prompts.len(), 1);
    let log = rig.log.0.lock().unwrap().join("\n");
    for words in [REASON, ASK, &key] {
        assert!(!prompts[0].contains(words), "{}", prompts[0]);
        assert!(!log.contains(words), "{log}");
    }
    let conn = rig.sql();
    assert_eq!(holding(&conn, REASON), Vec::<String>::new());
    assert_eq!(holding(&conn, ASK), ["request.text"]);
    assert_eq!(holding(&conn, &key), ["request.key"]);
}

// ---- 8. two reads at once

#[tokio::test(start_paused = true)]
async fn an_older_read_that_ends_later_takes_nothing_back() {
    for older in ["taken", "gone"] {
        let rig = Rig::new(&format!("older-{older}"));
        rig.hand_over("held").await;
        rig.discord.down.store(true, Ordering::SeqCst);
        let slow = Arc::new(Slow {
            output: output(match older {
                "taken" => vec![rig.listed("taken", false)],
                _ => vec![],
            }),
            at: Mutex::new((false, false)),
            moved: Condvar::new(),
        });
        // The held read is under way, so a paused time would stand still for the other one too.
        tokio::time::resume();
        let (bot, source, mut conn) = (rig.bot.clone(), slow.clone(), rig.sql());
        let first =
            tokio::spawn(async move { bot.announce_pending(&source, &mut conn).await.unwrap() });
        let began = slow.clone();
        tokio::task::spawn_blocking(move || began.wait(|at| at.0))
            .await
            .unwrap();
        rig.read(vec![rig.listed("ended", true)]).await;
        slow.set((true, true));
        first.await.unwrap();
        tokio::time::pause();
        assert_eq!(rig.state(), "held ended");
        rig.discord.down.store(false, Ordering::SeqCst);
        assert!(rig.one().await.text.contains("sample-b#30"), "{older}");
    }
}

// ---- 9. two ends at one time

/// The clock stands still, and Discord's answer to the first DM comes after the second end.
#[tokio::test(start_paused = true)]
async fn each_of_two_unknown_ends_is_told() {
    let rig = Rig::new("two-ends");
    let (bot, discord) = (rig.bot.clone(), rig.discord.clone());
    *rig.discord.before_answer.lock().unwrap() = Some(Box::new(move || {
        Box::pin(async move {
            let buttons = discord.told.lock().unwrap()[0].buttons.clone();
            if let Some(again) = buttons.first() {
                press(&bot, again).await;
            }
        })
    }));
    rig.hand_over("6").await;
    let told = rig.told().await;
    assert_eq!(told.len(), 2, "{told:?}");
    assert_ne!(told[0].again(), told[1].again());
    assert_eq!(rig.runs().len(), 2);
}

// ---- 10. the forget

#[tokio::test(start_paused = true)]
async fn a_forget_names_the_time_at_which_it_was_held() {
    let rig = Rig::new("forget");
    rig.hand_over("held").await;
    rig.pass(60);
    rig.read(vec![rig.listed("taken", false)]).await;
    let now = (rig.state(), rig.row("state_at"));
    let later = ("held taken".to_string(), "2026-11-24T11:00:00Z".to_string());
    assert_eq!(now, later);
    let said = rig.forget();
    let held = format!("- 頼みごと 1：makiba が預かりました（{NOW}）\n");
    assert!(said.contains(&held), "{said}");
    assert!(!said.contains("渡し先からの返事"), "{said}");
}
