//! kureha#413: `kureha week`, the DM of a run with no model, four older texts and the `service`
//! line of `kureha doctor` name connected systems only, with none, makiba alone, mail alone and
//! both.
//!
//! The bot runs on tokio's paused time with stand-ins. No makiba, no model and no network: a time
//! cap only catches a hang.

use jiff::civil::Time;
use jiff::tz::{self, TimeZone};
use jiff::{SignedDuration, Timestamp};
use kureha::bot::no_model::Why;
use kureha::bot::{
    Bot, Children, Clock, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError,
    Outgoing, Source, awaited,
};
use kureha::store::{self, EventLog, kind};
use kureha::{Error, doctor, launchd};
use rusqlite::{Connection, params};
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 1;
const DM: u64 = 1000 + PERSON;
const EIGHT: &str = "2026-12-26T08:00";
/// The end of the week that is printed.
const UNTIL: &str = "2027-01-08T00:00:00Z";
const INSIDE: &str = "2027-01-03T09:00:00Z";
const BOTH: [(bool, bool); 4] = [(false, false), (true, false), (false, true), (true, true)];

/// A fresh folder of the test.
fn fresh(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("week-connected-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn file(path: &Path, content: &str, mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// What the built kureha prints, with `vars` and nothing else of an environment.
fn kureha(args: &[&str], home: &Path, vars: &[(&str, &str)]) -> String {
    // A test fixture: it runs the built kureha binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
        .args(args)
        .env_clear()
        .env("HOME", home)
        .envs(vars.iter().copied())
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

// ---- `kureha week`

const OF_MAKIBA: [&str; 6] = [
    "お知らせした makiba の判断待ち\t",
    "依頼からお知らせまで（中央値）\t",
    "依頼からお知らせまで（最長）\t",
    "お知らせから片付くまで（中央値）\t",
    "お知らせの前に片付いた判断待ち\t",
    "makiba を読めなかった時間\t",
];
const OF_MAIL: [&str; 6] = [
    "今週はじめてお見せした返信の下書き\t",
    "そのまま承認\t",
    "直して承認\t",
    "返信不要にした\t",
    "承認も返信不要もしていない\t",
    "見落とし",
];
const ALWAYS: [&str; 4] = [
    "期間\t",
    "停止した回数\t",
    "再起動した回数\t",
    "kureha を使わなかった日",
];
const KEYS: [&str; 14] = [
    "from",
    "until",
    "told",
    "asked_to_told_median_s",
    "asked_to_told_worst_s",
    "told_to_gone_median_s",
    "gone_before_told",
    "stops",
    "restarts",
    "source_unreadable_s",
    "drafts",
    "missed",
    "unused_days",
    "days_counted",
];

/// A home with an empty record, and a mail folder that only has to be named.
struct World(PathBuf);

impl World {
    fn new(name: &str) -> Self {
        let home = fresh(name);
        store::open(&home.join("kureha.db")).unwrap();
        World(home)
    }

    fn conn(&self) -> Connection {
        Connection::open(self.0.join("kureha.db")).unwrap()
    }

    fn settings(makiba: bool, mail: bool) -> Vec<(&'static str, &'static str)> {
        let mut vars = Vec::new();
        if makiba {
            vars.push(("KUREHA_MAKIBA", "on"));
        }
        if mail {
            vars.push(("KUREHA_MAIL_DIR", "/nonexistent/mail"));
        }
        vars
    }

    /// The settings file `path`, holding `vars`.
    fn env_file(path: &Path, vars: &[(&str, &str)]) {
        let text: String = vars.iter().map(|(n, v)| format!("{n}={v}\n")).collect();
        file(path, &text, 0o600);
    }

    fn week(&self, json: bool, vars: &[(&str, &str)]) -> String {
        let db = self.0.join("kureha.db").display().to_string();
        let mut all = vec![("KUREHA_DB", db.as_str()), ("KUREHA_TIME_ZONE", "UTC")];
        all.extend_from_slice(vars);
        let mut args = vec!["week", "--until", UNTIL];
        if json {
            args.push("--json");
        }
        let out = kureha(&args, &self.0, &all);
        assert!(!out.is_empty());
        out
    }
}

/// Which of the lines are in `text`: makiba's and mail's, each all or none.
fn holds(text: &str, makiba: bool, mail: bool) {
    for (lines, there) in [
        (&ALWAYS[..], true),
        (&OF_MAKIBA[..], makiba),
        (&OF_MAIL[..], mail),
    ] {
        for line in lines {
            assert_eq!(text.contains(line), there, "{line}: {text}");
        }
    }
}

#[test]
fn week_prints_the_lines_of_what_is_connected_and_keeps_every_key() {
    for (makiba, mail) in BOTH {
        let w = World::new(&format!("week-{makiba}-{mail}"));
        let vars = World::settings(makiba, mail);
        let json: Value = serde_json::from_str(&w.week(true, &vars)).unwrap();
        for key in KEYS {
            assert!(json.get(key).is_some(), "{key}: {json}");
        }
        assert!(json.get("track").is_none(), "{json}");
        holds(&w.week(false, &vars), makiba, mail);
    }
}

#[test]
fn week_keeps_the_track_key_with_an_approval_in_the_week() {
    let w = World::new("track");
    w.conn()
        .execute(
            "INSERT INTO track_record (account, kind, draft_id, stage, edited, edit_amount, by, at)
             VALUES (1, 'Mail/Reply/1/OriginalParty/no-attachment/no-link', 1, 'show_only',
                     0, 0, 'screen', ?1)",
            [INSIDE],
        )
        .unwrap();
    let json: Value = serde_json::from_str(&w.week(true, &[])).unwrap();
    assert!(json.get("track").is_some(), "{json}");
    holds(&w.week(false, &[]), false, false);
}

#[test]
fn week_takes_both_settings_from_the_services_file_and_the_shell_wins() {
    let w = World::new("file");
    World::env_file(
        &w.0.join(".config/kureha/env"),
        &World::settings(true, true),
    );
    holds(&w.week(false, &[]), true, true);
    let nothing = [("KUREHA_MAKIBA", ""), ("KUREHA_MAIL_DIR", "")];
    holds(&w.week(false, &nothing), false, false);
}

/// The LaunchAgent is macOS's: elsewhere its file is not read.
#[test]
fn week_reads_the_settings_file_the_installed_service_names() {
    let w = World::new("agent");
    let named = w.0.join("elsewhere/env");
    World::env_file(&named, &[("KUREHA_MAKIBA", ""), ("KUREHA_MAIL_DIR", "")]);
    World::env_file(
        &w.0.join(".config/kureha/env"),
        &World::settings(true, true),
    );
    let plist = launchd::plist_file_in(Some(w.0.clone().into())).unwrap();
    let text = launchd::plist_text(Path::new("/nonexistent/kureha"), &named).unwrap();
    file(&plist, &text, 0o600);
    let mac = cfg!(target_os = "macos");
    holds(&w.week(false, &[]), !mac, !mac);
}

#[test]
fn week_shows_makibas_lines_for_a_week_that_holds_something_of_it() {
    let w = World::new("held-makiba");
    holds(&w.week(false, &[]), false, false);
    let at: Timestamp = INSIDE.parse().unwrap();
    store::append(&w.conn(), at, kind::SOURCE_UNREADABLE, "makiba", "").unwrap();
    holds(&w.week(false, &[]), true, false);
}

#[test]
fn week_shows_the_lines_of_mail_for_a_record_that_holds_mail() {
    let w = World::new("held-mail");
    holds(&w.week(false, &[]), false, false);
    w.conn()
        .execute(
            "INSERT INTO source_observation
                 (account, source, source_ref, version, body, detail, observed_at)
             VALUES (1, 'mail', '<a@example.com>', 'v1', 'Hello', '{}', ?1)",
            params![INSIDE],
        )
        .unwrap();
    holds(&w.week(false, &[]), false, true);
}

// ---- the bot

/// Keeps the plain words of every DM and of every answer to a press.
#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<String>>,
    answered: Mutex<Vec<String>>,
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.answered.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.answered.lock().unwrap().push(msg.text);
        Ok(())
    }
}

struct Talk;

impl Model for Talk {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok("talk".to_string())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Wall(Timestamp, tokio::time::Instant);
impl Clock for Wall {
    fn now(&self) -> Timestamp {
        let elapsed = SignedDuration::try_from(self.1.elapsed()).unwrap();
        self.0.checked_add(elapsed).unwrap()
    }
}

/// A screen that is never to be read here.
struct NoScreen;

impl Source for NoScreen {
    fn read(&self) -> Result<String, Error> {
        Err(Error::Command("no such program".to_string()))
    }
}

fn zone() -> TimeZone {
    TimeZone::fixed(tz::offset(9))
}

/// A bot on the record at `path`, at eight in the morning, with what is connected.
fn bot(path: &Path, discord: &Arc<StandIn>, makiba: bool, mail: bool) -> Bot<StandIn, Talk> {
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(3),
        stop_limit: Duration::from_secs(5),
    };
    let events = Arc::new(EventLog::open(path).unwrap());
    let bot = Bot::with_events(config, discord.clone(), Talk, Arc::new(Quiet), events);
    bot.set_makiba_connected(makiba);
    let now = zone().to_timestamp(EIGHT.parse().unwrap()).unwrap();
    bot.set_clock(Arc::new(Wall(now, tokio::time::Instant::now())));
    bot.set_time_zone(zone());
    bot.set_list_times(vec![Time::constant(9, 0, 0, 0)]);
    bot.set_awaited(awaited::Settings {
        mail_dir: mail.then(|| path.with_file_name("mail")),
        self_addrs: vec!["me@example.com".to_string()],
        days: 3,
    });
    bot
}

fn block_on<F: Future>(f: F) -> F::Output {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let out = rt.block_on(f);
    rt.shutdown_background();
    out
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..10_000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        let _ = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(1))).await;
    }
    panic!("watchdog: never {what}");
}

// ---- the DM of a run with no model

fn no_model_dm(makiba: bool, mail: bool) -> String {
    let path = fresh(&format!("no-model-{makiba}-{mail}")).join("kureha.db");
    let discord = Arc::new(StandIn::default());
    block_on(async {
        let bot = bot(&path, &discord, makiba, mail);
        bot.children().set_no_model(Why::Unset);
        let teller = tokio::spawn(async move { bot.no_model_loop().await });
        until("the DM is sent", || {
            !discord.sent.lock().unwrap().is_empty()
        })
        .await;
        teller.abort();
    });
    let sent = discord.sent.lock().unwrap();
    sent[0].clone()
}

#[test]
fn the_dm_of_a_run_with_no_model_names_what_is_connected() {
    for (makiba, mail) in BOTH {
        let dm = no_model_dm(makiba, mail);
        let line = |words: &str| dm.lines().any(|l| l == format!("- {words}"));
        for (words, there) in [
            ("質問への回答", true),
            ("新しいメールに返信が必要かの判断", mail),
            ("下書き", mail),
            ("メールの読み込み", mail),
            ("判断待ち", makiba),
            ("朝の一覧", true),
            ("後回しにしたもの", makiba),
            ("承認した送信", true),
            ("回答ボタン", makiba),
            ("画面", true),
            ("バックアップ", true),
            ("停止と再開", true),
        ] {
            assert_eq!(line(words), there, "{makiba} {mail} {words}: {dm}");
        }
        assert_eq!(dm.contains("その間に届いたメール"), mail, "{dm}");
    }
}

// ---- the older texts

/// The words sent for a stored morning list, of mail alone, that does not read.
fn unreadable_list(makiba: bool) -> String {
    let path = fresh(&format!("list-{makiba}")).join("kureha.db");
    let conn = store::open(&path).unwrap();
    conn.execute(
        "INSERT INTO notice (state, body, layout, created_at)
         VALUES ('queued', '返信が必要なメール 1件', 'no layout', '2026-12-25T00:00:00Z')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO list_slot (slot, notice_id) VALUES ('2026-12-25 09:00', ?1)",
        [conn.last_insert_rowid()],
    )
    .unwrap();
    let discord = Arc::new(StandIn::default());
    block_on(async {
        let bot = bot(&path, &discord, makiba, true);
        let lister = tokio::spawn(async move { bot.morning_loop(Arc::new(NoScreen)).await });
        until("the list is sent", || {
            !discord.sent.lock().unwrap().is_empty()
        })
        .await;
        lister.abort();
    });
    let sent = discord.sent.lock().unwrap();
    sent[0].clone()
}

#[test]
fn a_stored_list_of_mail_that_does_not_read_sends_nobody_to_makiba() {
    assert!(unreadable_list(true).contains("makiba の画面"));
    assert_eq!(unreadable_list(false), "朝の一覧の内容をここに出せません。");
}

/// The reply to "resume", with a reminder waiting or without.
fn resumed(makiba: bool, reminder: bool) -> String {
    let path = fresh(&format!("resume-{makiba}-{reminder}")).join("kureha.db");
    let discord = Arc::new(StandIn::default());
    block_on(async {
        let bot = bot(&path, &discord, makiba, false);
        let mut texts = vec!["stop", "resume"];
        if reminder {
            texts.insert(0, "10:00に、振り込みのこと言って");
        }
        for text in texts {
            let said = Incoming::Message {
                channel: DM,
                guild: None,
                author: PERSON,
                text: text.into(),
            };
            bot.handle(said).await.unwrap();
        }
    });
    let sent = discord.sent.lock().unwrap();
    let reply = sent.iter().find(|t| t.starts_with("再開しました。"));
    reply
        .unwrap_or_else(|| panic!("no reply: {sent:?}"))
        .clone()
}

#[test]
fn the_reply_to_resume_names_no_pending_list_without_makiba() {
    for reminder in [false, true] {
        let with = resumed(true, reminder);
        assert!(with.contains("（うち判断待ち一覧のDM 0件）"), "{with}");
        let without = resumed(false, reminder);
        assert_eq!(without, with.replace("（うち判断待ち一覧のDM 0件）", ""));
        assert_eq!(
            without.contains("頼まれていたお知らせ"),
            reminder,
            "{without}"
        );
    }
}

/// What a press on the old button `custom_id` is answered.
fn pressed(makiba: bool, custom_id: &str) -> String {
    let name = custom_id.replace(':', "-");
    let path = fresh(&format!("press-{makiba}-{name}")).join("kureha.db");
    let discord = Arc::new(StandIn::default());
    block_on(async {
        let bot = bot(&path, &discord, makiba, false);
        let press = Incoming::Button {
            author: PERSON,
            guild: None,
            channel: DM,
            interaction: InteractionRef {
                id: 1,
                token: "token".into(),
            },
            custom_id: custom_id.into(),
        };
        bot.handle(press).await.unwrap();
    });
    let answered = discord.answered.lock().unwrap();
    assert_eq!(answered.len(), 1, "{answered:?}");
    answered[0].clone()
}

#[test]
fn a_press_on_an_old_button_sends_nobody_to_makiba() {
    let answer = "回答は送っていません。ボタンでの回答は、いま使えない設定です。";
    let explain = "説明は頼んでいません。ボタンは、いま使えない設定です。";
    for (id, alone) in [
        ("kureha:answer:yes:old", answer),
        ("kureha:answer-pin:no:old", answer),
        ("kureha:explain:old", explain),
    ] {
        let with = pressed(true, id);
        assert!(with.starts_with(alone), "{with}");
        assert!(with.contains("`makiba answer`"), "{with}");
        assert_eq!(pressed(false, id), alone);
    }
}

// ---- kureha doctor

const CANNOT_TELL: &str = "サービスの記録を読めないため、makiba をつないでいるかは分かりません";
const MISSING: &str = "サービスの PATH にある makiba";

/// A home whose service lacks nothing, and the settings file of that service with `more`.
fn service_home(name: &str, more: &str) -> (PathBuf, PathBuf) {
    let home = fresh(name);
    file(&home.join(".config/kureha/discord-token"), "t\n", 0o600);
    file(&home.join("model/wrapper"), "#!/bin/sh\n", 0o755);
    let text = format!(
        "KUREHA_PERSON_ID=1\nPATH={}\nKUREHA_MODEL=[\"wrapper\"]\n\
         KUREHA_MODEL_NO_TOOLS=wrapper\nKUREHA_MONEY_CURRENCY=USD\n\
         KUREHA_MONEY_CAP_DAY=1.00\nKUREHA_MONEY_CAP_MONTH=20.00\nKUREHA_MODEL_NAME=m1\n\
         KUREHA_MODEL_PRICES='{{\"m1\":{{\"currency\":\"USD\",\"per_call\":\"0.02\"}}}}'\n{more}",
        home.join("model").display()
    );
    let env = home.join(".config/kureha/env");
    file(&env, &text, 0o600);
    (home, env)
}

/// Puts a file that is no record at `path`.
fn spoil(path: &Path) {
    file(path, &"no database at all. ".repeat(30), 0o600);
}

fn service(home: &Path, env: &Path) -> String {
    doctor::service(Some(home.into()), env).line()
}

#[test]
fn doctor_says_it_cannot_tell_where_the_services_record_does_not_read() {
    let (home, env) = service_home("unreadable", "");
    spoil(&home.join(".local/state/kureha/kureha.db"));
    let got = service(&home, &env);
    assert!(got.starts_with("WARN service:"), "{got}");
    assert!(got.contains(CANNOT_TELL) && !got.contains(MISSING), "{got}");
    let ending = "。つないでいないもの：メール（KUREHA_MAIL_DIR）";
    assert!(got.ends_with(ending), "{got}");
    assert!(!got.contains("つないでいるもの"), "{got}");
    // The shell's line stays a warning about the shell, as before.
    let out = kureha(&["doctor"], &home, &[("PATH", "/usr/bin:/bin")]);
    let line = out
        .lines()
        .find(|l| l.split_whitespace().nth(1) == Some("makiba:"))
        .unwrap_or_else(|| panic!("no makiba line: {out}"));
    assert!(line.starts_with("WARN "), "{out}");

    let (home, env) = service_home("unreadable-mail", "KUREHA_MAIL_SELF=me@example.com\n");
    let mail = home.join("mail");
    std::fs::create_dir_all(mail.join("cur")).unwrap();
    std::fs::create_dir_all(mail.join("new")).unwrap();
    let text = std::fs::read_to_string(&env).unwrap();
    std::fs::write(&env, format!("{text}KUREHA_MAIL_DIR={}\n", mail.display())).unwrap();
    spoil(&home.join(".local/state/kureha/kureha.db"));
    let got = service(&home, &env);
    assert!(got.ends_with("。つないでいるもの：メール"), "{got}");

    // A record named by the settings file that does not open fails as before.
    let (home, env) = service_home("unreadable-named", "KUREHA_DB=spoilt.db\n");
    let named = home.join("spoilt.db");
    let text = std::fs::read_to_string(&env).unwrap();
    let text = text.replace(
        "KUREHA_DB=spoilt.db",
        &format!("KUREHA_DB={}", named.display()),
    );
    std::fs::write(&env, text).unwrap();
    spoil(&named);
    let got = service(&home, &env);
    assert!(got.starts_with("FAIL service:"), "{got}");
    assert!(got.contains("データベース"), "{got}");
    assert!(got.contains(CANNOT_TELL) && !got.contains(MISSING), "{got}");
}
