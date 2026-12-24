//! kureha#261: `KUREHA_PAGE_PORT` fixes the four ports the pages listen at, so that the person can
//! forward them from another machine over SSH. The listener stays on the loopback and no check of
//! a request is loosened; with nothing set the pages behave as before; a taken port and a value
//! that does not read are named by `kureha doctor` and in the DM.

use jiff::Timestamp;
use kureha::bot::config::{PagePort, parse_page_port};
use kureha::bot::{
    Bot, Children, Config, Discord, Incoming, InteractionRef, Log, Model, ModelError, Outgoing,
    about_you, approval, methods, page,
};
use kureha::store::{self, EventLog, Who};
use rusqlite::{Connection, params};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERSON: u64 = 7;
const DM: u64 = 1000 + PERSON;
/// What a link's words say when the ports are fixed.
const FORWARDED: &str = "kureha が動いている端末か、そこへ SSH 転送をつないだ端末で開けます";
const ON_THIS_MACHINE: &str = "この端末の中でだけ開けます";
const SHORT: &str = "Tuesday at 10 works for me.";
const TO: &str = "[\"alice@example.com\"]";

// ---- stand-ins ----

#[derive(Default)]
struct StandIn {
    sent: Mutex<Vec<Outgoing>>,
    answers: Mutex<Vec<String>>,
    /// Opening the DM channel never ends.
    hang: bool,
}

impl StandIn {
    fn texts(&self) -> Vec<String> {
        let sent = self.sent.lock().unwrap();
        sent.iter().map(|m| m.text.clone()).collect()
    }

    /// The one DM that holds `words`, once it is sent.
    async fn dm(&self, words: &str) -> Outgoing {
        until(words, || self.texts().iter().any(|t| t.contains(words))).await;
        let sent = self.sent.lock().unwrap();
        sent.iter()
            .find(|m| m.text.contains(words))
            .unwrap()
            .clone()
    }
}

impl Discord for StandIn {
    async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push(msg);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        if self.hang {
            std::future::pending::<()>().await;
        }
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.answers.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
        self.answers.lock().unwrap().push(msg.text);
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

fn bot_with(
    path: &Path,
    port: PagePort,
    discord: StandIn,
) -> (Bot<StandIn, Proposes>, Arc<StandIn>) {
    let discord = Arc::new(discord);
    let bot = Bot::with_events(
        Config {
            person: PERSON,
            defer_after: Duration::from_secs(30),
            stop_limit: Duration::from_secs(5),
        },
        discord.clone(),
        Proposes,
        Arc::new(Quiet),
        Arc::new(EventLog::open(path).unwrap()),
    );
    bot.set_page_port(port);
    (bot, discord)
}

fn bot(path: &Path, port: PagePort) -> (Bot<StandIn, Proposes>, Arc<StandIn>) {
    bot_with(path, port, StandIn::default())
}

/// Waits (watchdog 20 s) until `f` holds.
async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

// ---- ports, requests and the record ----

/// The first of four ports that are free now; no two calls of this process give the same four.
fn four_free_ports() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    // Far apart for two processes (a runner of one process a test), below Linux's own ports.
    let shift = (std::process::id() % 500) as u16 * 20;
    loop {
        let first = 20000 + shift + NEXT.fetch_add(1, Ordering::SeqCst) * 10;
        assert!(first < 40000, "no four free ports");
        let held: Vec<_> = (first..first + 4)
            .map(|p| TcpListener::bind(("127.0.0.1", p)))
            .collect();
        if held.iter().all(Result::is_ok) {
            return first;
        }
    }
}

fn hold(port: u16) -> TcpListener {
    TcpListener::bind(("127.0.0.1", port)).unwrap()
}

/// One request to `port`; the whole answer, or "" when nothing listens there.
fn exchange(port: u16, request: &str) -> String {
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) else {
        return String::new();
    };
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(request.as_bytes()).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    String::from_utf8_lossy(&out).into_owned()
}

async fn request(port: u16, request: String) -> String {
    tokio::task::spawn_blocking(move || exchange(port, &request))
        .await
        .unwrap()
}

/// Opens the link a DM ends with, which must name `port`; the answer.
async fn open(text: &str, port: u16) -> String {
    let link = &text[text.find("http://").expect("a link")..];
    let base = format!("http://127.0.0.1:{port}");
    let target = link.strip_prefix(&base).unwrap_or_else(|| panic!("{link}"));
    request(
        port,
        format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
    )
    .await
}

fn post(port: u16, host: &str, path: &str, body: &str) -> String {
    format!(
        "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nOrigin: http://{host}:{port}\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// The value of the hidden field `name` of the first form after `marker`.
fn field(page: &str, marker: &str, name: &str) -> String {
    let rest = &page[page.find(marker).expect("the form")..];
    let open = format!("name=\"{name}\" value=\"");
    let rest = &rest[rest.find(&open).expect("the field") + open.len()..];
    rest.split('"').next().unwrap().to_string()
}

fn dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("page-address-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn db(name: &str) -> PathBuf {
    let path = dir(name).join("kureha.db");
    store::open(&path).unwrap();
    path
}

/// A mail `source_ref`, its matter and a draft of `body`; returns the draft.
fn draft(path: &Path, source_ref: &str, body: &str) -> i64 {
    let c = Connection::open(path).unwrap();
    let at = Timestamp::now().to_string();
    let detail = serde_json::json!({
        "thread": source_ref, "from": "alice@example.com", "subject": "Meeting"
    })
    .to_string();
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', 'Can we meet?', ?2, ?3)",
        params![source_ref, detail, at],
    )
    .unwrap();
    let source = c.last_insert_rowid();
    c.execute(
        "INSERT INTO matter (account, kind, summary, state, written_by, created_at,
                             source_observation_id)
         VALUES (1, 'needs_reply', 'reply', 'open', 'ai', ?1, ?2)",
        params![at, source],
    )
    .unwrap();
    let matter = c.last_insert_rowid();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, ?3, 'v1', ?4)",
        params![matter, body, TO, at],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn about_you_row(path: &Path) {
    let c = Connection::open(path).unwrap();
    about_you::propose(&c, "Works on weekdays", Timestamp::now()).unwrap();
}

fn method_candidate(path: &Path) {
    let c = Connection::open(path).unwrap();
    c.execute(
        "INSERT INTO method (account, name, version, kind, form, body, summary, state, proposed_at)
         VALUES (1, 'k', 1, 'k', 'steps', '- BODY', 'SUMMARY', 'proposed', ?1)",
        [Timestamp::now().to_string()],
    )
    .unwrap();
}

fn count(path: &Path, sql: &str) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
}

fn page_word() -> Incoming {
    Incoming::Message {
        channel: DM,
        guild: None,
        author: PERSON,
        text: "画面".into(),
    }
}

fn press(id: u64, custom_id: &str) -> Incoming {
    Incoming::Button {
        author: PERSON,
        guild: None,
        channel: DM,
        interaction: InteractionRef {
            id,
            token: "tok".to_string(),
        },
        custom_id: custom_id.to_string(),
    }
}

fn button(msg: &Outgoing, prefix: &str) -> String {
    let found = msg.buttons.iter().find(|b| b.custom_id.starts_with(prefix));
    found.expect("the button").custom_id.clone()
}

// ---- the setting ----

#[test]
fn a_first_port_is_read_only_when_a_browser_opens_all_four() {
    assert_eq!(parse_page_port("18787"), PagePort::At(18787));
    assert_eq!(parse_page_port("1024"), PagePort::At(1024));
    assert_eq!(parse_page_port("49148"), PagePort::At(49148));
    // Out of range, not a number, and a first port one of whose four a browser refuses.
    for wrong in [
        "1023",
        "49149",
        "65535",
        "0",
        "abc",
        "18787-18790",
        "6000",
        "5997",
        "10077",
    ] {
        assert_eq!(parse_page_port(wrong), PagePort::Wrong, "{wrong}");
    }
}

// ---- the pages ----

#[tokio::test(flavor = "multi_thread")]
async fn each_page_listens_at_its_port_and_its_link_says_where_it_opens() {
    let path = db("ports");
    about_you_row(&path);
    method_candidate(&path);
    draft(&path, "<m1@example.com>", SHORT);
    let first = four_free_ports();
    let (bot, discord) = bot(&path, PagePort::At(first));
    tokio::spawn(page::run(bot.clone(), path.clone()));
    tokio::spawn(about_you::run(bot.clone(), path.clone()));
    tokio::spawn(approval::run(bot.clone(), path.clone()));
    tokio::spawn(methods::run(bot.clone(), path.clone()));

    // The screen page: N.
    let screen = discord.dm("画面を開くリンクです").await.text;
    assert!(screen.contains(FORWARDED), "{screen}");
    assert!(screen.contains("新しいリンクが要るときは"), "{screen}");
    assert!(open(&screen, first).await.starts_with("HTTP/1.1 200"));

    // About you: N+1. A form posted with that number is taken; another host name is not.
    let dm = discord.dm("「あなたについて」の確認ページです").await.text;
    assert!(dm.contains(FORWARDED), "{dm}");
    let list = open(&dm, first + 1).await;
    assert!(list.starts_with("HTTP/1.1 200"), "{list}");
    let id = field(&list, "action=\"/confirm\"", "id");
    let n = field(&list, "action=\"/confirm\"", "n");
    let body = format!("id={id}&n={n}");
    let refused = request(
        first + 1,
        post(first + 1, "kureha.example", "/confirm", &body),
    )
    .await;
    assert!(refused.starts_with("HTTP/1.1 403"), "{refused}");
    let taken = request(first + 1, post(first + 1, "127.0.0.1", "/confirm", &body)).await;
    assert!(taken.starts_with("HTTP/1.1 200"), "{taken}");

    // Approval: N+2, its link from the draft DM's page button.
    let offer = discord.dm("返信の下書きです").await;
    bot.handle(press(91, &button(&offer, "kureha:approval-page")))
        .await
        .unwrap();
    let link = discord.answers.lock().unwrap().last().unwrap().clone();
    assert!(link.starts_with("承認の画面です"), "{link}");
    assert!(link.contains(FORWARDED), "{link}");
    let list = open(&link, first + 2).await;
    assert!(list.starts_with("HTTP/1.1 200"), "{list}");

    // Methods: N+3.
    let dm = discord.dm("下書きの書き方の候補が").await.text;
    assert!(dm.contains(FORWARDED), "{dm}");
    assert!(open(&dm, first + 3).await.starts_with("HTTP/1.1 200"));

    // The page word gives new links with the same words.
    let before = discord.texts().len();
    bot.handle(page_word()).await.unwrap();
    until("the page word's links", || discord.texts().len() > before).await;
    for text in &discord.texts()[before..] {
        assert!(text.contains(FORWARDED), "{text}");
    }
    assert!(
        !discord.texts().iter().any(|t| t.contains(ON_THIS_MACHINE)),
        "{:?}",
        discord.texts()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_of_the_about_you_pass_says_the_same() {
    for (port, words) in [
        (PagePort::At(18787), FORWARDED),
        (PagePort::Unset, ON_THIS_MACHINE),
    ] {
        let path = db(&format!("pass-{}", words.len()));
        let c = Connection::open(&path).unwrap();
        store::utterance_add(
            &c,
            Timestamp::now(),
            Who::Person,
            "I rest on Monday.",
            false,
        )
        .unwrap();
        let (bot, discord) = bot(&path, port);
        let tokens = about_you::Tokens::new();
        bot.about_you_pass(&tokens, "127.0.0.1:4000").await.unwrap();
        let dm = discord.dm("確認待ちの項目が").await.text;
        assert!(dm.contains(words), "{dm}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn with_nothing_set_the_words_are_as_before() {
    let path = db("unset");
    about_you_row(&path);
    let (bot, discord) = bot(&path, PagePort::Unset);
    tokio::spawn(page::run(bot.clone(), path.clone()));
    tokio::spawn(about_you::run(bot.clone(), path.clone()));
    for words in ["画面を開くリンクです", "「あなたについて」の確認ページです"]
    {
        let dm = discord.dm(words).await.text;
        assert!(dm.contains(ON_THIS_MACHINE), "{dm}");
        assert!(!dm.contains("SSH"), "{dm}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_taken_port_is_told_and_the_other_pages_open() {
    let path = db("taken");
    about_you_row(&path);
    method_candidate(&path);
    let first = four_free_ports();
    let _screen = hold(first);
    let _about_you = hold(first + 1);
    let (bot, discord) = bot(&path, PagePort::At(first));
    tokio::spawn(page::run(bot.clone(), path.clone()));
    tokio::spawn(about_you::run(bot.clone(), path.clone()));
    tokio::spawn(methods::run(bot.clone(), path.clone()));

    let told = discord.dm("kureha の「画面」の画面を開けません").await.text;
    assert!(told.contains(&format!("{first} 番")), "{told}");
    assert!(told.contains("ほかのプログラムが使っています"), "{told}");
    assert!(told.contains("KUREHA_PAGE_PORT"), "{told}");
    let told = discord
        .dm("「あなたについて」の画面を開けません")
        .await
        .text;
    assert!(told.contains(&format!("{} 番", first + 1)), "{told}");
    assert!(told.contains("新しい項目の提案は止まります"), "{told}");
    let dm = discord.dm("下書きの書き方の候補が").await.text;
    assert!(open(&dm, first + 3).await.starts_with("HTTP/1.1 200"));
    // No link to a page that does not run, at another port or at all.
    assert!(
        !discord
            .texts()
            .iter()
            .any(|t| t.contains("画面を開くリンクです") || t.contains("確認ページです")),
        "{:?}",
        discord.texts()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn drafts_are_still_offered_and_approved_when_the_approval_port_is_taken() {
    let path = db("approval-taken");
    let short = draft(&path, "<m1@example.com>", SHORT);
    let long = draft(&path, "<m2@example.com>", &"a ".repeat(1500));
    // An approval with no record of the body it was given against holds no longer.
    Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
             VALUES (1, ?1, ?2, ?3, 'v1', 'screen', ?4)",
            params![long, SHORT, TO, Timestamp::now().to_string()],
        )
        .unwrap();
    let first = four_free_ports();
    let _approval = hold(first + 2);
    let (bot, discord) = bot(&path, PagePort::At(first));
    tokio::spawn(approval::run(bot.clone(), path.clone()));

    let told = discord.dm("「下書きの承認」の画面を開けません").await.text;
    assert!(
        told.contains("下書きは引き続き DM でお届けします"),
        "{told}"
    );
    until("both offers", || {
        let texts = discord.texts();
        texts
            .iter()
            .filter(|t| t.contains("返信の下書きです"))
            .count()
            == 2
    })
    .await;
    assert_eq!(
        count(
            &path,
            "SELECT count(*) FROM approval WHERE revoked_at IS NULL"
        ),
        0,
        "the stale approval is voided"
    );
    let approve = format!("kureha:approve:{short}:");
    let offer = {
        let sent = discord.sent.lock().unwrap();
        sent.iter()
            .find(|m| m.buttons.iter().any(|b| b.custom_id.starts_with(&approve)))
            .expect("the short draft's approve button")
            .clone()
    };
    bot.handle(press(92, &button(&offer, &approve)))
        .await
        .unwrap();
    assert_eq!(
        count(
            &path,
            "SELECT count(*) FROM approval WHERE revoked_at IS NULL"
        ),
        1
    );
    bot.handle(press(93, &button(&offer, "kureha:approval-page")))
        .await
        .unwrap();
    assert_eq!(
        discord.answers.lock().unwrap().last().unwrap(),
        "承認の画面を開けません。"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_value_that_does_not_read_is_told_once_and_no_page_opens() {
    let path = db("wrong");
    about_you_row(&path);
    draft(&path, "<m1@example.com>", SHORT);
    let (bot, discord) = bot(&path, PagePort::Wrong);
    tokio::spawn(page::run(bot.clone(), path.clone()));
    tokio::spawn(about_you::run(bot.clone(), path.clone()));
    tokio::spawn(approval::run(bot.clone(), path.clone()));
    let told = discord.dm("KUREHA_PAGE_PORT を読めないため").await.text;
    assert!(told.contains("kureha doctor"), "{told}");
    discord.dm("返信の下書きです").await;
    let texts = discord.texts();
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert!(!texts.iter().any(|t| t.contains("http://")), "{texts:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_answers_while_the_dm_channel_is_still_being_opened() {
    let path = db("starting");
    about_you_row(&path);
    draft(&path, "<m1@example.com>", SHORT);
    let first = four_free_ports();
    let (bot, _) = bot_with(
        &path,
        PagePort::At(first),
        StandIn {
            hang: true,
            ..StandIn::default()
        },
    );
    tokio::spawn(page::run(bot.clone(), path.clone()));
    tokio::spawn(about_you::run(bot.clone(), path.clone()));
    tokio::spawn(approval::run(bot.clone(), path.clone()));
    for port in first..first + 3 {
        let answered = || {
            exchange(port, "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").starts_with("HTTP/1.1 403")
        };
        until("a refusal from a starting page", answered).await;
    }
}

// ---- kureha doctor ----

/// A home with a `makiba` that answers and the settings file `settings`.
fn home(name: &str, settings: &str) -> PathBuf {
    let d = dir(name);
    let file = |path: PathBuf, content: &str, mode: u32| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    file(
        d.join("bin/makiba"),
        "#!/bin/sh\necho '{\"interface\": 3, \"model\": {}}'\n",
        0o755,
    );
    file(d.join(".config/kureha/env"), settings, 0o600);
    d
}

/// What `kureha doctor` prints in a shell that has `shell` besides its home.
async fn doctor(d: &Path, shell: &[(&str, String)]) -> String {
    let d = d.to_path_buf();
    let shell: Vec<(String, String)> = shell
        .iter()
        .map(|(n, v)| (n.to_string(), v.clone()))
        .collect();
    tokio::task::spawn_blocking(move || {
        // A test fixture: it runs the built kureha binary, not product code (kureha#63).
        #[allow(clippy::disallowed_methods)]
        let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
            .arg("doctor")
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", d.join("bin").display()))
            .env("HOME", &d)
            .env("KUREHA_DB", d.join("state/kureha.db"))
            .envs(shell)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    })
    .await
    .unwrap()
}

fn line(out: &str, what: &str) -> String {
    let found = out.lines().find(|l| {
        l.get(5..)
            .is_some_and(|l| l.starts_with(&format!("{what}:")))
    });
    found
        .unwrap_or_else(|| panic!("no {what} line: {out}"))
        .to_string()
}

async fn ports_line(d: &Path, value: impl ToString) -> String {
    let out = doctor(d, &[("KUREHA_PAGE_PORT", value.to_string())]).await;
    line(&out, "page ports")
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_names_a_value_that_does_not_read() {
    let d = home("doctor-wrong", "");
    let out = doctor(&d, &[]).await;
    assert!(!out.contains("page ports"), "{out}");
    let l = ports_line(&d, 6000).await;
    assert!(
        l.starts_with("FAIL ") && l.contains("KUREHA_PAGE_PORT"),
        "{l}"
    );

    // On Linux the `service` line is there when the settings file is; on macOS always.
    let d = home("service-wrong", "KUREHA_PAGE_PORT=80\n");
    let service = line(&doctor(&d, &[]).await, "service");
    assert!(
        service.starts_with("FAIL ") && service.contains("KUREHA_PAGE_PORT"),
        "{service}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_says_what_holds_the_ports() {
    let d = home("doctor", "");
    let first = four_free_ports();
    let l = ports_line(&d, first).await;
    assert!(
        l.starts_with("ok ") && l.contains("どの番号も空いています"),
        "{l}"
    );

    // A program that takes the connection and never answers.
    let silent = hold(first + 1);
    let l = ports_line(&d, first).await;
    assert!(
        l.starts_with("WARN ") && l.contains("応答がないため"),
        "{l}"
    );
    drop(silent);

    // A program that answers something else.
    let other = hold(first + 1);
    let answering = std::thread::spawn(move || {
        let (mut s, _) = other.accept().unwrap();
        let _ = s.read(&mut [0u8; 1024]);
        let _ = s.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 2\r\n\r\nno");
    });
    let l = ports_line(&d, first).await;
    assert!(l.starts_with("FAIL "), "{l}");
    assert!(
        l.contains(&format!("{} 番（あなたについて）", first + 1)),
        "{l}"
    );
    assert!(l.contains("ほかのプログラムが使っています"), "{l}");
    answering.join().unwrap();

    // The pages themselves, as a running kureha holds them.
    let path = db("doctor-running");
    let (bot, discord) = bot(&path, PagePort::At(first));
    about_you_row(&path);
    method_candidate(&path);
    tokio::spawn(page::run(bot.clone(), path.clone()));
    tokio::spawn(about_you::run(bot.clone(), path.clone()));
    tokio::spawn(approval::run(bot.clone(), path.clone()));
    tokio::spawn(methods::run(bot.clone(), path.clone()));
    discord.dm("画面を開くリンクです").await;
    discord.dm("確認ページです").await;
    discord.dm("下書きの書き方の候補が").await;
    until("the approval page", || {
        exchange(first + 2, "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").starts_with("HTTP/1.1")
    })
    .await;
    let l = ports_line(&d, first).await;
    assert!(l.starts_with("WARN "), "{l}");
    assert!(l.contains(&format!("{first}〜{} 番は", first + 3)), "{l}");
    assert!(l.contains("同じ応答を返しています"), "{l}");
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_judges_whether_the_ports_of_the_settings_file_are_free() {
    let first = four_free_ports();
    let d = home("service-taken", &format!("KUREHA_PAGE_PORT={first}\n"));
    let service = line(&doctor(&d, &[]).await, "service");
    assert!(!service.contains("KUREHA_PAGE_PORT"), "{service}");
    let other = hold(first);
    let answering = std::thread::spawn(move || {
        let (mut s, _) = other.accept().unwrap();
        let _ = s.read(&mut [0u8; 1024]);
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi");
    });
    let service = line(&doctor(&d, &[]).await, "service");
    assert!(service.contains("空いている画面のポート"), "{service}");
    answering.join().unwrap();
}
