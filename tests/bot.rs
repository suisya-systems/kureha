//! The Discord bot's core, driven with a stand-in for Discord: no network, no real Discord.
//!
//! The stand-in records every outward call on a channel the test reads, and can hold one send
//! open until the test releases it. Models are in-process stand-ins, except in the stop tests,
//! where the model is a real child process (`sleep 600`) that stop must kill.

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

/// Whether a process is ended: no /proc entry, or a zombie (Z) or dead (X) one.
fn gone(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => {
            let state = stat
                .rfind(')')
                .and_then(|i| stat[i + 1..].trim_start().chars().next());
            matches!(state, Some('Z') | Some('X'))
        }
    }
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

#[tokio::test]
async fn child_sees_no_kureha_variable_and_an_empty_folder() {
    // SAFETY: the variable is unique to this test; no other test reads it.
    unsafe {
        std::env::set_var("KUREHA_DB", "/secret/db");
        std::env::set_var("KUREHA_ONLY_HERE_TOKEN_FILE", "/secret/token");
    }
    let children = Arc::new(Children::new());
    let model = ChildModel::new(vec![
        "sh".into(),
        "-c".into(),
        "env; echo ---; ls -A".into(),
    ]);
    let out = model.ask(&children, String::new()).await.unwrap();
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
/// call sent, and the gate closed.
async fn assert_stopped(h: &mut HeldOpen) {
    assert_eq!(h.bot.children().spawned(), 1, "stop made no model call");
    wait_for("the child's end", || gone(h.pid).then_some(())).await;
    assert!(h.bot.children().pids().is_empty());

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
