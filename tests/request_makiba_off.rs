//! kureha#378 with kureha#411: `KUREHA_MAKIBA=off` turns requests to makiba off too, also with
//! `KUREHA_MAKIBA_REQUESTS` set and a makiba on the `PATH` that could take them. No card is made, a
//! press on a card from before hands nothing over, and the start's log line and `kureha doctor` say why.
//!
//! makiba is a `/bin/sh` script made here, never a real one. No network; every text is made up. A time
//! cap only catches a hang.

use kureha::bot::to_makiba::{self, SETTING, ToMakiba};
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Laid, LaidError, Log, Model,
    ModelError, Outgoing,
};
use kureha::store::{self, EventLog};
use kureha::{doctor, makiba};
use rusqlite::Connection;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const DM: u64 = 1001;
/// Set only for the copy of the test that this file starts: the folder made for it.
const AGAIN: &str = "KUREHA_TEST_REQUEST_OFF_DIR";
const WATCHDOG: Duration = Duration::from_secs(30);
const HELP: &str = include_str!("fixtures/makiba_request_help.txt");
const OFF_WORDS: &str = "DM からの頼みごとは、いま切れています。この文は、どこにも渡していません。理由は、kureha の起動時のログにあります。";
const START_LINE: &str =
    "KUREHA_MAKIBA_REQUESTS is set but makiba is not connected: requests to makiba are off";
const ENDED: &str = "⚪ 受け渡しが切られたので、やめました ・ 何も渡していません。";

fn fresh(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("request-off-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A `makiba` in `dir` that is new enough, takes every request and writes down that it ran.
fn program(dir: &Path) -> PathBuf {
    let help = HELP.split_once('\n').unwrap().1;
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$*\" = 'request --help' ]; then cat <<'END'\n{help}\nEND\nexit 0; fi\n\
         if [ \"$1\" != request ]; then echo '{{\"interface\": 3, \"model\": {{}}}}'; exit 0; fi\n\
         echo run >> '{}/runs'; cat > /dev/null\n\
         echo \"{{\\\"at\\\":\\\"x\\\",\\\"key\\\":\\\"$3\\\",\\\"new\\\":true}}\"\n",
        dir.display()
    );
    let path = dir.join("makiba");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn runs(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("runs")).map_or(0, |runs| runs.lines().count())
}

/// The `PATH` with the makiba of `dir` on it.
fn path_with(dir: &Path) -> String {
    format!("{}:/usr/bin:/bin", dir.display())
}

/// Runs `program` with these variables and nothing else.
fn run(program: &Path, args: &[&str], vars: &[(&str, &str)]) -> Output {
    // A test fixture: it runs a program built here, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    Command::new(program)
        .args(args)
        .env_clear()
        .envs(vars.iter().copied())
        .output()
        .unwrap()
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);
impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

#[derive(Default)]
struct Dms {
    /// Each card as it is now; its id is its place from 1.
    cards: Mutex<Vec<String>>,
    told: Mutex<Vec<String>>,
    replies: Mutex<Vec<String>>,
}

impl Discord for Dms {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.told.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
        self.told.lock().unwrap().push(msg.plain.text);
        Ok(())
    }
    async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
        let mut cards = self.cards.lock().unwrap();
        cards.push(msg.components.to_string());
        Ok(Some(cards.len() as u64))
    }
    async fn edit_laid(&self, _: u64, id: u64, msg: Laid) -> Result<(), LaidError> {
        self.cards.lock().unwrap()[id as usize - 1] = msg.components.to_string();
        Ok(())
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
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

#[derive(Clone, Default)]
struct Asked(Arc<AtomicUsize>);
impl Model for Asked {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok("an answer".to_string())
    }
}

/// Waits until `there` gives something.
async fn until<T>(what: &str, there: impl Fn() -> Option<T>) -> T {
    let end = Instant::now() + WATCHDOG;
    loop {
        if let Some(found) = there() {
            return found;
        }
        assert!(Instant::now() < end, "watchdog: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn asks() -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: 1,
        text: "makiba：短くして".to_string(),
    }
}

fn row(path: &Path, sql: &str) -> String {
    let conn = Connection::open(path).unwrap();
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// The start of the bot reads both settings from its environment, so this test runs itself once more
/// with them set.
#[test]
fn with_makiba_off_no_card_is_made_and_an_old_card_hands_nothing_over() {
    if let Some(dir) = std::env::var_os(AGAIN) {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = Path::new(&dir);
        return runtime.block_on(a_run_with_requests_and_then_one_with_makiba_off(dir));
    }
    let dir = fresh("start");
    program(&dir);
    let out = run(
        &std::env::current_exe().unwrap(),
        &[
            "--exact",
            "with_makiba_off_no_card_is_made_and_an_old_card_hands_nothing_over",
        ],
        &[
            (AGAIN, dir.to_str().unwrap()),
            ("PATH", &path_with(&dir)),
            (SETTING, "10"),
            (makiba::SETTING, "off"),
        ],
    );
    let said = String::from_utf8_lossy(&out.stdout);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}{err}");
    assert!(said.contains("1 passed"), "{said}");
}

async fn a_run_with_requests_and_then_one_with_makiba_off(dir: &Path) {
    let search = std::env::var_os("PATH").unwrap();
    let there = dir.join("makiba");
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    let discord = Arc::new(Dms::default());
    let start = |asked: &Asked, log: &Arc<Lines>| {
        let config = Config {
            person: 1,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        };
        let events = Arc::new(EventLog::open(&path).unwrap());
        Bot::with_events(config, discord.clone(), asked.clone(), log.clone(), events)
    };

    // A run with makiba connected makes a card.
    let (asked, log) = (Asked::default(), Arc::new(Lines::default()));
    let on = start(&asked, &log);
    let taker = ToMakiba::with(
        vec![there.into()],
        "/k/person.key".into(),
        10,
        WATCHDOG,
        log,
    );
    on.set_receiver(Some(Arc::new(taker)));
    let looper = on.clone();
    let looping = tokio::spawn(async move { looper.request_loop().await });
    on.handle(asks()).await.unwrap();
    let card = until("the card", || {
        discord.cards.lock().unwrap().first().cloned()
    })
    .await;
    let drawn = "SELECT drawn FROM request WHERE id = 1";
    until("the card is written down", || {
        (!row(&path, drawn).is_empty()).then_some(())
    })
    .await;
    let from = card.find("kureha:request:take:").unwrap();
    let take = card[from..].split('"').next().unwrap().to_string();
    looping.abort();
    let _ = looping.await;

    // The next start has makiba off, although it was used and is on the `PATH`.
    let (asked, log) = (Asked::default(), Arc::new(Lines::default()));
    let off = start(&asked, &log);
    let events = EventLog::open(&path).unwrap();
    let setting = std::env::var_os(makiba::SETTING);
    let (connected, _) = makiba::at_start(&events, setting.as_deref(), &search, false).unwrap();
    assert!(!connected);
    off.set_makiba_connected(connected);
    to_makiba::set_on(&off, connected, log.clone());
    assert_eq!(*log.0.lock().unwrap(), [START_LINE]);

    // The word is answered, makes no card and reaches no model.
    off.handle(asks()).await.unwrap();
    assert_eq!(*discord.told.lock().unwrap(), [OFF_WORDS]);
    assert_eq!(asked.0.load(Ordering::SeqCst), 0);
    let count = "SELECT CAST(count(*) AS TEXT) FROM request";
    assert_eq!(row(&path, count), "1");

    // A press that comes before the loop's first look at the old card, and one after it ended.
    let press = || Incoming::Button {
        author: 1,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id: 1,
            token: "t".to_string(),
        },
        custom_id: take.clone(),
    };
    off.handle(press()).await.unwrap();
    assert_eq!(runs(dir), 0, "the press handed the text over");
    let looper = off.clone();
    let looping = tokio::spawn(async move { looper.request_loop().await });
    until("the old card ends", || {
        discord.cards.lock().unwrap()[0]
            .contains(ENDED)
            .then_some(())
    })
    .await;
    off.handle(press()).await.unwrap();
    let state = "SELECT trim(state || ' ' || why) FROM request WHERE id = 1";
    assert_eq!(row(&path, state), "dismissed off");
    assert_eq!(runs(dir), 0, "the press handed the text over");
    assert_eq!(discord.cards.lock().unwrap().len(), 1);
    looping.abort();
}

#[test]
fn doctor_says_that_requests_are_off_with_makiba_off() {
    let dir = fresh("doctor");
    program(&dir);
    let (path, db) = (path_with(&dir), dir.join("kureha.db"));
    let (home, db) = (dir.to_str().unwrap(), db.to_str().unwrap());
    let lines = |setting: &str| {
        let vars = [
            ("HOME", home),
            ("KUREHA_DB", db),
            ("PATH", &path),
            (SETTING, "10"),
            (makiba::SETTING, setting),
        ];
        let out = run(Path::new(env!("CARGO_BIN_EXE_kureha")), &["doctor"], &vars);
        String::from_utf8(out.stdout).unwrap()
    };
    let on = "ok   requests: DM の頼みごとを makiba に渡します（1日10回まで）";
    let said = lines("on");
    assert!(said.lines().any(|l| l == on), "{said}");

    let off = "FAIL requests: makiba につないでいないため、DM の頼みごとは切れています（ほかの機能はそのまま動きます） -- makiba をつないで kureha を再起動してください。使わないなら KUREHA_MAKIBA_REQUESTS を消してください";
    let said = lines("off");
    assert!(said.lines().any(|l| l == off), "{said}");
    // The line of makiba itself names the setting that did it.
    assert!(said.contains("KUREHA_MAKIBA=off で外しています"), "{said}");

    // The same of the settings file, for the service.
    let env = dir.join("env");
    let lacks = "KUREHA_MAKIBA_REQUESTS に要る makiba とのつなぎ";
    for (setting, named) in [("on", false), ("off", true)] {
        let text = format!(
            "PATH={path}\nKUREHA_DB={db}\nKUREHA_MAKIBA_REQUESTS=10\nKUREHA_MAKIBA={setting}\n"
        );
        std::fs::write(&env, text).unwrap();
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o600)).unwrap();
        let line = doctor::service(Some(home.into()), &env).line();
        assert_eq!(line.contains(lacks), named, "{line}");
    }
}
