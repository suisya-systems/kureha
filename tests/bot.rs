//! The Discord bot's core, driven with a stand-in for Discord: no network, no real Discord.
//!
//! The stand-in records every outward call on a channel the test reads, and can hold one send
//! open until the test releases it. Models are in-process stand-ins, except in the stop tests,
//! where the model is a real child process (`sleep 600`) that stop must kill.

mod common;

use kureha::bot::text::Text;
use kureha::bot::{
    Bot, ChildModel, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError,
    Outgoing, STOP_ID,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::Instant;

const PERSON: u64 = 1;
const OTHER: u64 = 2;
const GUILD: u64 = 3;
const CHANNEL: u64 = 10;

/// What the stand-in Discord was asked to do. Some fields are read only through `Debug`, in
/// the failure messages.
#[derive(Debug, Clone)]
#[allow(dead_code)]
enum Call {
    /// A send that the stand-in holds open until the test releases it.
    Held {
        msg: Outgoing,
    },
    Send {
        channel: u64,
        msg: Outgoing,
    },
    Respond {
        id: u64,
        msg: Outgoing,
    },
    Defer {
        id: u64,
    },
    Followup {
        id: u64,
        msg: Outgoing,
    },
}

struct StandIn {
    tx: mpsc::UnboundedSender<Call>,
    hold: Mutex<Option<oneshot::Receiver<()>>>,
}

impl StandIn {
    fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<Call>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let me = StandIn {
            tx,
            hold: Mutex::new(None),
        };
        (Arc::new(me), rx)
    }

    /// Holds the next send open until the returned sender is used (or dropped).
    fn hold_next(&self) -> oneshot::Sender<()> {
        let (tx, rx) = oneshot::channel();
        *self.hold.lock().unwrap() = Some(rx);
        tx
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        let hold = self.hold.lock().unwrap().take();
        if let Some(release) = hold {
            let _ = self.tx.send(Call::Held { msg: msg.clone() });
            let _ = release.await;
        }
        let _ = self.tx.send(Call::Send { channel, msg });
        Ok(())
    }

    async fn respond(&self, interaction: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        let _ = self.tx.send(Call::Respond {
            id: interaction.id,
            msg,
        });
        Ok(())
    }

    async fn defer(&self, interaction: &InteractionRef) -> Result<(), String> {
        let _ = self.tx.send(Call::Defer { id: interaction.id });
        Ok(())
    }

    async fn followup(&self, interaction: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        let _ = self.tx.send(Call::Followup {
            id: interaction.id,
            msg,
        });
        Ok(())
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl Log for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_string());
    }
}

/// Answers at once, counting its calls.
struct Echo(Arc<AtomicUsize>);

impl Model for Echo {
    async fn ask(&self, _children: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(format!("echo: {prompt}"))
    }
}

/// Answers only once released.
struct HeldModel(Arc<Notify>);

impl Model for HeldModel {
    async fn ask(&self, _children: &Arc<Children>, prompt: String) -> Result<String, ModelError> {
        self.0.notified().await;
        Ok(format!("answer: {prompt}"))
    }
}

fn config(defer_after: Duration) -> Config {
    Config {
        person: PERSON,
        defer_after,
        stop_limit: Duration::from_secs(5),
    }
}

fn dm(author: u64, guild: Option<u64>, text: &str) -> Incoming {
    Incoming::Message {
        author,
        guild,
        channel: CHANNEL,
        text: text.to_string(),
    }
}

fn press(author: u64, id: u64, custom_id: &str) -> Incoming {
    Incoming::Button {
        author,
        guild: None,
        channel: CHANNEL,
        interaction: InteractionRef {
            id,
            token: format!("token-{id}"),
        },
        custom_id: custom_id.to_string(),
    }
}

/// The next outward call; the time cap is only a hang watchdog.
async fn next(rx: &mut mpsc::UnboundedReceiver<Call>) -> Call {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("watchdog: no outward call within 10 s")
        .expect("stand-in closed")
}

/// Asserts that no outward call comes within a short while.
async fn quiet(rx: &mut mpsc::UnboundedReceiver<Call>) {
    tokio::time::sleep(Duration::from_millis(300)).await;
    if let Ok(call) = rx.try_recv() {
        panic!("unexpected outward call: {call:?}");
    }
}

fn sent_text(call: Call) -> Outgoing {
    match call {
        Call::Send { channel, msg } => {
            assert_eq!(channel, CHANNEL);
            msg
        }
        other => panic!("expected a send, got {other:?}"),
    }
}

fn has_stop_button(msg: &Outgoing) -> bool {
    msg.buttons.iter().any(|b| b.custom_id == STOP_ID)
}

/// Whether a process is ended.
fn gone(pid: i32) -> bool {
    common::process_ended(pid)
}

async fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(v) = probe() {
            return v;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "watchdog: {what} not within 10 s"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

const PROBE_MODE: &str = "KUREHA_TEST_PROBE_MODE";
const PROBE_BEGIN: &str = "<<probe";
const PROBE_END: &str = "probe>>";

/// Runs `model_child_probe` in a fresh process of this test binary, so the bot's variables
/// are that process's own environment and this process's environment is never written.
/// `tmp` is the probe's temp folder, which the model child's folder is made under.
fn run_probe(mode: &str, tmp: &std::path::Path) -> String {
    // A test fixture: it runs this test binary, not product code (kureha#63).
    #[allow(clippy::disallowed_methods)]
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "model_child_probe", "--nocapture"])
        .args(["--test-threads", "1"])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("TMPDIR", tmp)
        .env("KUREHA_DB", "/secret/db")
        .env("KUREHA_ONLY_HERE_TOKEN_FILE", "/secret/token")
        .env(PROBE_MODE, mode)
        .output()
        .expect("run the probe process");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "probe {mode} failed: {stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (_, rest) = stdout.split_once(PROBE_BEGIN).expect("probe output");
    let (body, _) = rest.split_once(PROBE_END).expect("probe output end");
    body.to_string()
}

fn fresh_tmp(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("kureha-probe-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    dir
}

fn entries(dir: &std::path::Path) -> Vec<std::ffi::OsString> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect()
}

/// Only the body of the two tests below: it runs in a process of its own, given its variables
/// by its parent, and is skipped in a normal run.
#[tokio::test]
#[ignore = "run by the tests that start it in a process of its own"]
async fn model_child_probe() {
    let Ok(mode) = std::env::var(PROBE_MODE) else {
        return;
    };
    let children = Arc::new(Children::new());
    let tmp = std::env::temp_dir();
    let report = match mode.as_str() {
        "env" => {
            let model = ChildModel::new(vec![
                "sh".into(),
                "-c".into(),
                "env; echo ---; ls -A".into(),
            ]);
            model.ask(&children, String::new()).await.unwrap()
        }
        "stop" => {
            let model = Arc::new(ChildModel::new(vec!["sleep".into(), "600".into()]));
            let (c, m) = (children.clone(), model.clone());
            let call = tokio::spawn(async move { m.ask(&c, String::new()).await });
            wait_for("the model child", || children.pids().first().copied()).await;
            assert_eq!(
                entries(&tmp).len(),
                1,
                "the model child's folder exists while it runs"
            );
            let stopped = children.stop_all(Duration::from_secs(8)).await;
            assert_eq!(stopped.left, 0);
            assert!(matches!(call.await.unwrap(), Err(ModelError::Stopped)));
            String::new()
        }
        other => panic!("unknown probe mode {other}"),
    };
    // The folder goes when the runner ends, just after the child is reaped.
    wait_for("the model child's folder to go", || {
        entries(&tmp).is_empty().then_some(())
    })
    .await;
    println!("{PROBE_BEGIN}{report}{PROBE_END}");
}

#[test]
fn the_model_childs_folder_is_gone_after_a_stop() {
    let tmp = fresh_tmp("stop");
    run_probe("stop", &tmp);
    assert!(entries(&tmp).is_empty(), "left: {:?}", entries(&tmp));
    std::fs::remove_dir(&tmp).unwrap();
}

#[test]
fn child_sees_no_kureha_variable_and_an_empty_folder() {
    let tmp = fresh_tmp("env");
    let out = run_probe("env", &tmp);
    // A normal exit: its temp folder is gone.
    assert!(entries(&tmp).is_empty(), "left: {:?}", entries(&tmp));
    std::fs::remove_dir(&tmp).unwrap();
    let (env, ls) = out.split_once("---").expect("both listings");
    assert!(!env.contains("KUREHA"), "the child's environment: {env}");
    assert!(!env.contains("/secret"), "the child's environment: {env}");
    for line in env.lines() {
        let name = line.split('=').next().unwrap();
        assert!(
            ["PATH", "HOME", "LANG", "PWD", "OLDPWD", "SHLVL", "_"].contains(&name),
            "unexpected variable {name}"
        );
    }
    assert_eq!(ls.trim(), "", "the child's working folder is not empty");
}

#[tokio::test]
async fn only_the_persons_dm_is_answered() {
    let (discord, mut rx) = StandIn::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let log = Arc::new(Lines::default());
    let bot = Bot::new(
        config(Duration::from_millis(2500)),
        discord,
        Echo(calls.clone()),
        log.clone(),
    );

    bot.handle(dm(OTHER, None, "hello")).await.unwrap();
    bot.handle(dm(PERSON, Some(GUILD), "hello")).await.unwrap();
    bot.handle(press(OTHER, 7, STOP_ID)).await.unwrap();
    quiet(&mut rx).await;

    assert_eq!(calls.load(Ordering::SeqCst), 0, "no model call for others");
    assert!(
        bot.children().is_open(),
        "another user's stop stops nothing"
    );
    let lines = log.0.lock().unwrap().clone();
    assert_eq!(lines.len(), 3, "one log line per ignored event: {lines:?}");
    assert!(lines[0].contains("other user 2"), "{}", lines[0]);
    assert!(lines[1].contains("guild 3"), "{}", lines[1]);
    assert!(lines[2].contains("other user 2"), "{}", lines[2]);
    assert!(
        lines.iter().all(|l| !l.contains("hello")),
        "the log never holds the text"
    );

    bot.handle(dm(PERSON, None, "hello")).await.unwrap();
    let answer = sent_text(next(&mut rx).await);
    assert_eq!(answer.text, "echo: hello");
    assert!(!has_stop_button(&answer), "a finished answer has no button");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    quiet(&mut rx).await;
}

#[tokio::test(start_paused = true)]
async fn a_slow_answer_is_deferred_within_three_seconds() {
    // A model held past 3 s: the "working" note goes out within 3 s, the answer follows.
    let (discord, mut rx) = StandIn::new();
    let release = Arc::new(Notify::new());
    let bot = Bot::new(
        config(Duration::from_millis(2500)),
        discord,
        HeldModel(release.clone()),
        Arc::new(Lines::default()),
    );
    let start = Instant::now();
    let work = bot.handle(dm(PERSON, None, "slow"));
    let note = sent_text(next(&mut rx).await);
    assert!(
        start.elapsed() <= Duration::from_secs(3),
        "the working note came after {:?}",
        start.elapsed()
    );
    assert_eq!(note.text, Text::Working.render());
    assert!(has_stop_button(&note), "the working note carries stop");

    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(rx.try_recv().is_err(), "nothing more while the model runs");
    release.notify_one();
    let answer = sent_text(next(&mut rx).await);
    assert_eq!(answer.text, "answer: slow");
    assert!(!has_stop_button(&answer), "a finished answer has no button");
    work.await.unwrap();

    // A fast model: the answer directly, no working note.
    let (discord, mut rx) = StandIn::new();
    let bot = Bot::new(
        config(Duration::from_millis(2500)),
        discord,
        Echo(Arc::new(AtomicUsize::new(0))),
        Arc::new(Lines::default()),
    );
    let start = Instant::now();
    bot.handle(dm(PERSON, None, "fast")).await.unwrap();
    let answer = sent_text(next(&mut rx).await);
    assert!(start.elapsed() < Duration::from_millis(2500));
    assert_eq!(answer.text, "echo: fast");
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(
        rx.try_recv().is_err(),
        "no working note after a fast answer"
    );
}

/// A bot whose model is a real `sleep 600`, started by a DM, with its "working" note held open
/// at the stand-in and two more sends waiting in the outbox behind it.
struct HeldOpen {
    bot: Bot<StandIn, ChildModel>,
    rx: mpsc::UnboundedReceiver<Call>,
    release: oneshot::Sender<()>,
    note: Outgoing,
    pid: i32,
}

async fn a_model_call_held_open() -> HeldOpen {
    let (discord, mut rx) = StandIn::new();
    let release = discord.hold_next();
    let bot = Bot::new(
        config(Duration::from_millis(50)),
        discord,
        ChildModel::new(vec!["sleep".into(), "600".into()]),
        Arc::new(Lines::default()),
    );
    let _work = bot.handle(dm(PERSON, None, "think"));
    let note = match next(&mut rx).await {
        Call::Held { msg } => msg,
        other => panic!("expected the working note held open, got {other:?}"),
    };
    assert_eq!(note.text, Text::Working.render());
    let pid = wait_for("the model child", || bot.children().pids().first().copied()).await;
    assert_eq!(bot.children().spawned(), 1);
    assert!(
        bot.outbox()
            .enqueue(CHANNEL, Outgoing::fixed(Text::Working))
    );
    assert!(bot.outbox().enqueue(CHANNEL, Outgoing::fixed(Text::Closed)));
    HeldOpen {
        bot,
        rx,
        release,
        note,
        pid,
    }
}

/// What both stops must leave: the child gone, nothing of the waiting sends nor of the killed
/// call sent but the word that its question was not answered (kureha#488), and the gate closed.
async fn assert_stopped(h: &mut HeldOpen) {
    assert_eq!(h.bot.children().spawned(), 1, "stop made no model call");
    wait_for("the child's end", || gone(h.pid).then_some(())).await;
    assert!(h.bot.children().pids().is_empty());

    let word = sent_text(next(&mut h.rx).await);
    let not_answered = "停止したので、答えていません。もう一度送ってください。";
    assert_eq!(word.text, not_answered);

    // The send that was already handed to Discord completes; nothing queued follows it.
    let release = std::mem::replace(&mut h.release, oneshot::channel().0);
    let _ = release.send(());
    let delivered = sent_text(next(&mut h.rx).await);
    assert_eq!(delivered.text, h.note.text);
    quiet(&mut h.rx).await;

    h.bot.handle(dm(PERSON, None, "think again")).await.unwrap();
    let closed = sent_text(next(&mut h.rx).await);
    assert_eq!(closed.text, Text::Closed.render());
    assert_eq!(
        h.bot.children().spawned(),
        1,
        "a closed gate spawns no model"
    );
    assert!(!h.bot.children().is_open());
    quiet(&mut h.rx).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_with_a_model_call_held_open() {
    let mut h = a_model_call_held_open().await;

    let t0 = Instant::now();
    h.bot.handle(dm(PERSON, None, "Stop")).await.unwrap();
    let reply = sent_text(next(&mut h.rx).await);
    assert!(
        t0.elapsed() < Duration::from_secs(8),
        "stop took {:?}",
        t0.elapsed()
    );
    assert_eq!(
        reply.text,
        Text::Stopped {
            cancelled: 2,
            asked: 1
        }
        .render()
    );
    assert!(reply.text.contains("2件取り消し"), "{}", reply.text);
    assert!(reply.text.contains("プロセス1件"), "{}", reply.text);

    assert_stopped(&mut h).await;

    h.bot.handle(dm(PERSON, None, "stop")).await.unwrap();
    let again = sent_text(next(&mut h.rx).await);
    assert_eq!(again.text, Text::AlreadyStopped.render());
    assert_eq!(again.text, "すでに停止しています。");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stop_button_stops_the_same_way() {
    let mut h = a_model_call_held_open().await;

    // The button pressed is the one on the "working" note.
    let button = h
        .note
        .buttons
        .iter()
        .find(|b| b.custom_id == STOP_ID)
        .expect("the working note carries the stop button")
        .custom_id
        .clone();
    let t0 = Instant::now();
    h.bot.handle(press(PERSON, 77, &button)).await.unwrap();
    match next(&mut h.rx).await {
        Call::Defer { id } => assert_eq!(id, 77),
        other => panic!("the press must be acknowledged first, got {other:?}"),
    }
    match next(&mut h.rx).await {
        Call::Followup { id, msg } => {
            assert_eq!(id, 77);
            assert!(t0.elapsed() < Duration::from_secs(8));
            assert_eq!(
                msg.text,
                Text::Stopped {
                    cancelled: 2,
                    asked: 1
                }
                .render()
            );
            assert!(msg.text.contains("2件取り消し"), "{}", msg.text);
            assert!(msg.text.contains("プロセス1件"), "{}", msg.text);
        }
        other => panic!("expected the stop result as a follow-up, got {other:?}"),
    }

    assert_stopped(&mut h).await;
}

// kureha#40: past the day's cap of model calls no child is started, and the DM says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn call_past_the_daily_cap_starts_no_child() {
    let (discord, mut rx) = StandIn::new();
    let bot = Bot::new(
        config(Duration::from_millis(2500)),
        discord,
        ChildModel::new(vec!["cat".to_string()]),
        Arc::new(Lines::default()),
    );
    bot.set_daily_cap(2);

    for text in ["one", "two"] {
        bot.handle(dm(PERSON, None, text)).await.unwrap();
        assert_eq!(sent_text(next(&mut rx).await).text, text);
    }
    assert_eq!(bot.children().spawned(), 2);

    bot.handle(dm(PERSON, None, "three")).await.unwrap();
    let refused = sent_text(next(&mut rx).await);
    assert_eq!(refused.text, Text::CapReached { cap: 2 }.render());
    assert!(refused.text.contains('2'), "{}", refused.text);
    assert!(!has_stop_button(&refused));
    assert_eq!(bot.children().spawned(), 2, "no child past the cap");
    assert!(bot.children().pids().is_empty());
    quiet(&mut rx).await;
}

/// Each try of the isolation test's child, by name: it prints `<name>:opened` or
/// `<name>:refused`, then the plain file beside the protected ones, then its stdin. `$1` is the
/// DB as configured (a symbolic link), `$6` the file it resolves to. The `parent-` tries go
/// through the test process's `/proc` entry, which holds the DB open.
const TRIES: &str = r#"
try() { name=$1; shift; if "$@" >/dev/null 2>&1; then echo "$name:opened"; else echo "$name:refused"; fi; }
try db cat "$1"
try db-real cat "$6"
try token cat "$2"
try wal cat "$3"
try backup cat "$5"
ln -s "$6" l 2>/dev/null; try symlink cat l
try hardlink ln "$6" h
try copy cp "$6" c
try truncate truncate -s 0 "$6"
try token-truncate truncate -s 0 "$2"
try remove rm -f "$6"
try rename mv "$2" moved
fd=refused; for f in /proc/$PPID/fd/*; do timeout 1 head -c 1 "$f" >/dev/null 2>&1 && fd=opened; done; echo "parent-fd:$fd"
try parent-root cat "/proc/$PPID/root$6"
try self-root cat "/proc/self/root$6"
cat "$4"; echo
cat
"#;

/// A fresh folder of its own under the temp folder.
fn isolation_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("kureha-isolate-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

// kureha#87: under Landlock the model child cannot open the DB (configured as a symbolic link,
// and where it resolves), the files named after it beside either (the WAL, a daily backup) or
// the token, whatever way it tries, nor truncate, remove or move them; it still reads a plain
// file beside them, gets the prompt and answers.
#[tokio::test]
async fn child_reading_the_db_path_is_refused() {
    use kureha::bot::isolate::Isolation;
    use std::os::unix::fs::PermissionsExt;

    if !common::sandbox_gate("child_reading_the_db_path_is_refused") {
        return;
    }
    // Three sibling folders: the configured link and its backups, the real DB, the token.
    let dir = isolation_dir("refused");
    for sub in ["links", "store", "config"] {
        std::fs::create_dir(dir.join(sub)).unwrap();
    }
    let real = dir.join("store/real.db");
    let conn = kureha::store::open(&real).unwrap();
    let db = dir.join("links/kureha.db");
    std::os::unix::fs::symlink(&real, &db).unwrap();
    let wal = dir.join("store/real.db-wal");
    std::fs::write(&wal, "wal").unwrap();
    let backup = kureha::backup::daily_path(&db, "2026-12-20");
    std::fs::write(&backup, "backup").unwrap();
    let token = dir.join("config/discord-token");
    std::fs::write(&token, "secret-token").unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    let notes = dir.join("links/notes.txt");
    std::fs::write(&notes, "plain").unwrap();
    let db_bytes = std::fs::read(&real).unwrap();

    let isolation = Isolation::for_paths(&db, std::slice::from_ref(&token)).unwrap();
    let mut argv = vec!["sh".to_string(), "-c".into(), TRIES.into(), "sh".into()];
    for p in [&db, &token, &wal, &notes, &backup, &real] {
        argv.push(p.display().to_string());
    }
    let model = ChildModel::isolated(argv, isolation);
    let children = Arc::new(Children::new());
    let answer = model
        .ask(&children, "handed prompt".to_string())
        .await
        .unwrap();
    assert_eq!(
        answer,
        "db:refused\ndb-real:refused\ntoken:refused\nwal:refused\nbackup:refused\n\
         symlink:refused\nhardlink:refused\ncopy:refused\ntruncate:refused\n\
         token-truncate:refused\nremove:refused\nrename:refused\nparent-fd:refused\n\
         parent-root:refused\nself-root:refused\nplain\nhanded prompt"
    );
    assert!(!answer.contains("secret-token"));
    assert_eq!(
        std::fs::read(&real).unwrap(),
        db_bytes,
        "the DB is unchanged"
    );
    assert_eq!(std::fs::read(&token).unwrap(), b"secret-token");
    drop(conn);
    let _ = std::fs::remove_dir_all(&dir);
}

// kureha#87: an isolation that cannot be built says so in the person's language.
#[test]
fn isolation_that_cannot_be_built_is_said_in_japanese() {
    let dir = isolation_dir("missing");
    let err = kureha::bot::isolate::Isolation::for_paths(&dir.join("no.db"), &[]).unwrap_err();
    assert!(
        err.to_string().starts_with("モデルの子プロセスを隔離"),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// kureha#87: a ruleset the kernel builds but will not enforce fails at startup, in the
// person's language. This test's thread stacks Landlock layers (each refusing only the making
// of block devices) until the kernel takes no more, so the throwaway child the startup check
// forks from it cannot add the isolation's own.
#[cfg(target_os = "linux")]
#[test]
fn isolation_the_kernel_will_not_apply_is_refused_at_startup() {
    let dir = isolation_dir("layers");
    let db = dir.join("kureha.db");
    std::fs::write(&db, "db").unwrap();

    #[repr(C)]
    struct Attr {
        handled_access_fs: u64,
    }
    const MAKE_BLOCK: u64 = 1 << 11;
    // SAFETY: plain system calls on a local struct, on this test's own thread.
    let full = unsafe {
        assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
        let attr = Attr {
            handled_access_fs: MAKE_BLOCK,
        };
        let fd = libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &attr as *const Attr,
            std::mem::size_of::<Attr>(),
            0u32,
        );
        assert!(fd >= 0, "Landlock: {}", std::io::Error::last_os_error());
        (0..64).any(|_| libc::syscall(libc::SYS_landlock_restrict_self, fd, 0u32) != 0)
    };
    assert!(full, "the kernel took 64 layers");

    let err = kureha::bot::isolate::Isolation::for_paths(&db, &[]).unwrap_err();
    let text = err.to_string();
    assert!(text.starts_with("モデルの子プロセスを隔離"), "{text}");
    assert!(text.contains("カーネルが隔離の適用を拒みました"), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}
