//! kureha#269: a DM kureha sends once (a page's link at the start, the words about a page's port,
//! a link of a pass, the host the model's relay refused) is not lost when Discord refuses to open
//! the DM. It waits with the outbox's doubling waits, is sent once, and a stop cancels it.
//!
//! The clock is paused, so the retry waits pass at once. Made-up rows only.

use jiff::Timestamp;
use kureha::bot::config::PagePort;
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError, Outgoing,
    about_you, methods, page,
};
use kureha::store::{self, EventLog, Who};
use rusqlite::{Connection, params};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

/// The outbox's first retry wait.
const FIRST_WAIT: Duration = Duration::from_secs(30);
/// Far past every retry wait (the longest is 64 times the first).
const LONG: Duration = Duration::from_secs(24 * 60 * 60);
const PERSON: u64 = 7;
const DM: u64 = 1000 + PERSON;
const SCREEN: &str = "画面を開くリンクです";
const ABOUT_YOU: &str = "「あなたについて」の確認ページです";

/// Refuses the next `refuse_open` openings of the DM channel.
#[derive(Default)]
struct StandIn {
    refuse_open: AtomicUsize,
    opens: Mutex<Vec<Instant>>,
    sent: Mutex<Vec<(u64, String)>>,
}

impl StandIn {
    /// How many sent DMs hold `words`.
    fn count(&self, words: &str) -> usize {
        let sent = self.sent.lock().unwrap();
        sent.iter().filter(|(_, t)| t.contains(words)).count()
    }
    /// The one DM that holds `words`, once it is sent.
    async fn dm(&self, words: &str) -> String {
        until(|| self.count(words) > 0).await;
        let sent = self.sent.lock().unwrap();
        let (channel, text) = sent.iter().find(|(_, t)| t.contains(words)).unwrap();
        assert_eq!(*channel, DM);
        text.clone()
    }
    fn refused(&self) -> usize {
        self.opens.lock().unwrap().len()
    }
}

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push((channel, msg.text));
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        self.opens.lock().unwrap().push(Instant::now());
        let refuse = self
            .refuse_open
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if refuse {
            return Err("You are opening direct messages too fast.".to_string());
        }
        Ok(1000 + user)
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

/// Proposes one about-you row when asked.
struct Proposes;
impl Model for Proposes {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok(r#"[{"body":"Works Tuesday to Saturday"}]"#.to_string())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("unopened-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn about_you_row(path: &Path) {
    Connection::open(path)
        .unwrap()
        .execute(
            "INSERT INTO about_you (account, body, state, proposed_by, proposed_at)
             VALUES (1, 'Rests on Monday', 'proposed', 'ai', ?1)",
            [Timestamp::now().to_string()],
        )
        .unwrap();
}

fn method_candidate(path: &Path) {
    Connection::open(path)
        .unwrap()
        .execute(
            "INSERT INTO method (account, name, version, kind, form, body, summary, state,
                                 proposed_at)
             VALUES (1, 'reply', 1, 'reply', 'steps', 'Thank first.', 'SUMMARY', 'proposed', ?1)",
            params![Timestamp::now().to_string()],
        )
        .unwrap();
}

fn bot(path: &Path, refuse_open: usize) -> (Bot<StandIn, Proposes>, Arc<StandIn>) {
    let discord = Arc::new(StandIn::default());
    discord.refuse_open.store(refuse_open, Ordering::SeqCst);
    let bot = Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        Proposes,
        Arc::new(Quiet),
        Arc::new(EventLog::open(path).unwrap()),
    );
    (bot, discord)
}

/// Waits until `f` holds; the wall-clock cap is only a hang watchdog.
async fn until(mut f: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(30), "waited too long");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Opens the link a DM ends with; the answer.
async fn open(text: &str) -> String {
    let link = text[text.find("http://").expect("a link") + "http://".len()..].to_string();
    tokio::task::spawn_blocking(move || {
        let (host, target) = link.split_once('/').unwrap();
        let mut s = TcpStream::connect(host).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(s, "GET /{target} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    })
    .await
    .unwrap()
}

#[tokio::test(start_paused = true)]
async fn the_screen_link_is_sent_once_the_dm_opens_with_growing_waits() {
    let path = db("screen");
    let (bot, discord) = bot(&path, 3);
    let task = tokio::spawn(page::run(bot.clone(), path.clone()));
    let text = discord.dm(SCREEN).await;
    let answer = open(&text).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    tokio::time::sleep(LONG).await;
    assert_eq!(discord.count(SCREEN), 1);

    let opens = discord.opens.lock().unwrap().clone();
    assert_eq!(opens.len(), 4, "one try for each wait");
    for (n, pair) in opens.windows(2).enumerate() {
        let waited = pair[1] - pair[0];
        let want = FIRST_WAIT * (1 << n);
        assert!(
            waited >= want && waited < want + Duration::from_secs(1),
            "wait {n}: {waited:?}"
        );
    }
    task.abort();
}

#[tokio::test(start_paused = true)]
async fn each_link_of_a_start_is_sent_once() {
    let path = db("start");
    about_you_row(&path);
    method_candidate(&path);
    let (bot, discord) = bot(&path, 6);
    tokio::spawn(page::run(bot.clone(), path.clone()));
    tokio::spawn(about_you::run(bot.clone(), path.clone()));
    tokio::spawn(methods::run(bot.clone(), path.clone()));
    for words in [SCREEN, ABOUT_YOU, "下書きの書き方の候補が"] {
        discord.dm(words).await;
    }
    tokio::time::sleep(LONG).await;
    for words in [SCREEN, ABOUT_YOU, "下書きの書き方の候補が"] {
        assert_eq!(discord.count(words), 1, "{words}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_stop_cancels_a_link_that_waits() {
    let path = db("stop");
    about_you_row(&path);
    let (bot, discord) = bot(&path, usize::MAX);
    tokio::spawn(page::run(bot.clone(), path.clone()));
    tokio::spawn(about_you::run(bot.clone(), path.clone()));
    until(|| discord.refused() >= 2).await;
    let say = |text: &str| Incoming::Message {
        author: PERSON,
        guild: None,
        channel: DM,
        text: text.to_string(),
    };
    bot.handle(say("停止")).await.unwrap();
    discord.refuse_open.store(0, Ordering::SeqCst);
    bot.handle(say("再開")).await.unwrap();
    tokio::time::sleep(LONG).await;
    assert_eq!(discord.count("http://"), 0);
}

#[tokio::test(start_paused = true)]
async fn the_word_about_a_taken_port_is_sent_once_the_dm_opens() {
    let path = db("taken");
    let holder = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let (bot, discord) = bot(&path, 2);
    bot.set_page_port(PagePort::At(holder.local_addr().unwrap().port()));
    page::run(bot.clone(), path.clone()).await;
    discord.dm("ほかのプログラムが使っています").await;
    tokio::time::sleep(LONG).await;
    assert_eq!(discord.count("ほかのプログラムが使っています"), 1);
}

#[tokio::test(start_paused = true)]
async fn the_link_of_an_about_you_pass_is_sent_once_the_dm_opens() {
    let path = db("pass");
    store::utterance_add(
        &Connection::open(&path).unwrap(),
        Timestamp::now(),
        Who::Person,
        "I rest on Monday.",
        false,
    )
    .unwrap();
    let (bot, discord) = bot(&path, 1);
    bot.about_you_pass(&about_you::Tokens::new(), "127.0.0.1:4000")
        .await
        .unwrap();
    discord.dm("確認待ちの項目が").await;
    tokio::time::sleep(LONG).await;
    assert_eq!(discord.count("確認待ちの項目が"), 1);
}

#[tokio::test(start_paused = true)]
async fn a_refused_host_is_told_once_the_dm_opens() {
    let path = db("host");
    let (bot, discord) = bot(&path, 2);
    let children = bot.children().clone();
    let looper = bot.clone();
    tokio::spawn(async move { looper.egress_loop(vec!["api.anthropic.com".into()]).await });
    children.note_refused(Some("login.test".into()));
    children.note_refused(Some("other.test".into()));
    for host in ["login.test", "other.test"] {
        discord.dm(host).await;
    }
    tokio::time::sleep(LONG).await;
    for host in ["login.test", "other.test"] {
        assert_eq!(discord.count(host), 1, "{host}");
    }
}
