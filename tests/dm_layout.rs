//! kureha#271: the DM of new pending entries is laid out in Discord's message components, so
//! that what to decide is seen at a glance. Checked on the JSON that leaves, by a local double of
//! Discord's HTTP API.

use kureha::Error;
use kureha::bot::config::read_token;
use kureha::bot::discord::SerenityDiscord;
use kureha::bot::page::{self, Tokens};
use kureha::bot::{Bot, Children, Config, Incoming, InteractionRef, Log};
use kureha::bot::{Model, ModelError, Source};
use kureha::store::{self, EventLog};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

const PERSON: u64 = 1;
const DM: u64 = 1001;
const APP: u64 = 4242;
/// The flag of a message laid out in components.
const V2: u64 = 1 << 15;
/// The colour of a frame that waits for the person.
const WAITING: u64 = 0x58_65F2;

// ---- the double

/// Discord, as far as the bot can tell: it keeps every request and answers as it is told to.
#[derive(Default)]
struct Double {
    /// Method, path and body of each request, in order.
    seen: Mutex<Vec<(String, String, Value)>>,
    /// Answers a laid-out send, or a laid-out edit that has a frame, with a 400.
    refuse_sends: AtomicBool,
    refuse_edits: AtomicBool,
    /// Holds a refusal back until `release` is notified.
    hold: AtomicBool,
    release: Notify,
}

impl Double {
    async fn answer(&self, method: &str, path: &str, body: &str) -> (u16, String) {
        let body: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        let n = {
            let mut seen = self.seen.lock().unwrap();
            seen.push((method.to_string(), path.to_string(), body.clone()));
            seen.len()
        };
        let user = json!({"id": PERSON.to_string(), "username": "person",
                          "discriminator": "0", "avatar": null});
        if path.ends_with("/users/@me/channels") {
            let dm = json!({"id": DM.to_string(), "type": 1, "recipients": [user]});
            return (200, dm.to_string());
        }
        if path.ends_with("/oauth2/applications/@me") {
            let app = json!({"id": APP.to_string(), "name": "kureha", "icon": null,
                             "description": "", "bot_public": false,
                             "bot_require_code_grant": false, "owner": null,
                             "verify_key": "00", "team": null});
            return (200, app.to_string());
        }
        if path.contains("/callback") {
            return (204, String::new());
        }
        let refused = is_laid(&body)
            && match method {
                "POST" => self.refuse_sends.load(Ordering::SeqCst),
                _ => {
                    self.refuse_edits.load(Ordering::SeqCst) && body["components"][0]["type"] == 17
                }
            };
        if refused {
            if self.hold.load(Ordering::SeqCst) {
                self.release.notified().await;
            }
            let no = json!({"code": 50035, "message": "Invalid Form Body", "errors": {}});
            return (400, no.to_string());
        }
        let message = json!({"id": (500 + n).to_string(), "channel_id": DM.to_string(),
            "content": "", "author": user, "timestamp": "2026-01-01T00:00:00.000000+00:00",
            "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
            "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0,
            "components": body["components"]});
        (200, message.to_string())
    }

    /// The bodies of the requests that sent (`POST`) or edited (`PATCH`) a DM.
    fn messages(&self, method: &str) -> Vec<Value> {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter(|(m, p, _)| m == method && p.contains(&format!("/channels/{DM}/messages")))
            .map(|(_, _, body)| body.clone())
            .collect()
    }

    /// The text of each answer to a deferred press.
    fn followups(&self) -> Vec<String> {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter(|(_, p, _)| p.contains("/webhooks/"))
            .map(|(_, _, body)| body["content"].as_str().unwrap_or_default().to_string())
            .collect()
    }
}

// ---- the wire

type Wire = SerenityDiscord;

/// One request per connection.
async fn serve(mut sock: TcpStream, double: Arc<Double>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16384];
    let (head_end, len) = loop {
        let n = sock.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..i]).to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            break (i + 4, len);
        }
    };
    while buf.len() < head_end + len {
        let n = sock.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut first = head.split_whitespace();
    let method = first.next().unwrap_or_default().to_string();
    let path = first.next().unwrap_or_default().to_string();
    let body = String::from_utf8_lossy(&buf[head_end..]).to_string();
    let (status, payload) = double.answer(&method, &path, &body).await;
    let resp = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let _ = sock.write_all(resp.as_bytes()).await;
    let _ = sock.shutdown().await;
}

async fn wire(double: &Arc<Double>, name: &str) -> Wire {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = double.clone();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(serve(sock, served.clone()));
        }
    });
    let file = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dm-layout-{name}.token"));
    let _ = std::fs::remove_file(&file);
    std::fs::write(&file, "test-token\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let token = read_token(&file).unwrap();
    let _ = std::fs::remove_file(&file);
    SerenityDiscord::with_base_url(&token, &base)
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

/// makiba's screen, with the lists a test gives it.
#[derive(Default)]
struct Screen(Mutex<Value>);

impl Source for Screen {
    fn read(&self) -> Result<String, Error> {
        let model = self.0.lock().unwrap().clone();
        Ok(json!({"interface": 3, "model": model}).to_string())
    }
}

struct Rig {
    name: String,
    double: Arc<Double>,
    screen: Arc<Screen>,
    bot: Bot<Wire, NoModel>,
    conn: Connection,
}

async fn start(name: &str, double: Arc<Double>, screen: Arc<Screen>) -> Rig {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dm-layout-{name}.db"));
    let conn = store::open(&path).unwrap();
    let config = Config {
        person: PERSON,
        defer_after: Duration::from_secs(60),
        stop_limit: Duration::from_secs(5),
    };
    let discord = Arc::new(wire(&double, name).await);
    let events = Arc::new(EventLog::open(&path).unwrap());
    Rig {
        name: name.to_string(),
        bot: Bot::with_events(config, discord, NoModel, Arc::new(Quiet), events),
        double,
        screen,
        conn,
    }
}

impl Rig {
    async fn new(name: &str) -> Rig {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dm-layout-{name}.db"));
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
        start(name, Arc::default(), Arc::default()).await
    }

    /// Another run on the same record and the same Discord.
    async fn restart(self) -> Rig {
        start(&self.name, self.double, self.screen).await
    }

    fn show(&self, answers: &[Value]) {
        self.show_model(json!({"answers": {"entries": answers}}));
    }

    fn show_model(&self, model: Value) {
        *self.screen.0.lock().unwrap() = model;
    }

    /// Reads the screen once, and waits until every notice was dealt with.
    async fn announce(&mut self) -> usize {
        let screen = self.screen.clone();
        let new = self
            .bot
            .announce_pending(&screen, &mut self.conn)
            .await
            .unwrap();
        self.settled().await;
        new
    }

    async fn settled(&self) {
        self.until("no notice is queued", |r| r.states("queued") == 0)
            .await;
    }

    /// Waits for a mark in the record or at the double; the time is only a watchdog.
    async fn until(&self, what: &str, done: impl Fn(&Rig) -> bool) {
        for _ in 0..6000 {
            if done(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{}: never: {what}", self.name);
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn states(&self, state: &str) -> i64 {
        self.count(&format!(
            "SELECT count(*) FROM notice WHERE state = '{state}'"
        ))
    }

    /// The one DM sent for the screen's entries, laid out.
    async fn first(&mut self) -> Value {
        self.announce().await;
        let sent = self.double.messages("POST");
        assert_eq!(sent.len(), 1, "{sent:?}");
        checked(&sent[0]);
        sent[0].clone()
    }

    async fn say(&self, text: &str) {
        self.bot
            .handle(Incoming::Message {
                author: PERSON,
                guild: None,
                channel: DM,
                text: text.to_string(),
            })
            .await
            .unwrap();
    }

    async fn press(&self, custom_id: &str) {
        self.bot
            .handle(Incoming::Button {
                author: PERSON,
                guild: None,
                channel: DM,
                interaction: InteractionRef {
                    id: 77,
                    token: "tok77".into(),
                },
                custom_id: custom_id.to_string(),
            })
            .await
            .unwrap();
    }

    /// The person's page.
    fn page(&self) -> String {
        let tokens = Tokens::new();
        let request = format!(
            "GET /?t={} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            tokens.issue()
        );
        let db =
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("dm-layout-{}.db", self.name));
        let local = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
        let zone = jiff::tz::TimeZone::UTC;
        let now = jiff::Timestamp::now();
        let got = page::respond(&db, &tokens, local, &request, now, &zone);
        assert_eq!(got.status, 200);
        got.body
    }
}

// ---- entries

/// An answer entry as makiba states it with plain words; `order` is its age in hours, so the
/// highest is ranked first.
fn entry(id: i64, order: i64, question: &str) -> Value {
    json!({
        "id": id, "version": format!("v{id}"), "task_id": format!("task-{id}"),
        "project": "sample-shop", "age_s": order * 3600,
        "asked_at": format!("2026-12-23T{:02}:00:00Z", 23 - order),
        "recommended_answer": "yes", "heading": null,
        "question": "Question as asked?", "background": "Question as asked?\nBackground as asked.",
        "if_yes": null, "if_no": null, "recommend": null, "why": null,
        "plain": {
            "question": question,
            "if_yes": "10分後に1回だけ送り直します。",
            "if_no": "失敗した控えは届きません。",
            "recommend": "二度届いても困ることは少ないです。",
            "why": null,
            "background": "先週、57件の控えが届きませんでした。",
        },
    })
}

fn with(mut entry: Value, changes: Value) -> Value {
    for (key, value) in changes.as_object().unwrap() {
        entry[key] = value.clone();
    }
    entry
}

/// `entry` with some of its plain words changed.
fn plainly(mut entry: Value, changes: Value) -> Value {
    entry["plain"] = with(entry["plain"].take(), changes);
    entry
}

// ---- reading what was sent

fn is_laid(body: &Value) -> bool {
    body["flags"].as_u64().is_some_and(|f| f & V2 != 0)
}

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

/// Requires a laid-out message within Discord's limits that mentions no one.
fn checked(body: &Value) {
    assert!(is_laid(body), "not laid out: {body}");
    assert!(
        body.get("content").is_none() && body.get("embeds").is_none(),
        "{body}"
    );
    assert_eq!(body["allowed_mentions"], json!({"parse": []}));
    let parts = all(&body["components"]);
    assert!(parts.len() <= 40, "{} components", parts.len());
    let texts: Vec<&str> = parts.iter().filter_map(|p| p["content"].as_str()).collect();
    let size: usize = texts.iter().map(|t| units(t)).sum();
    assert!(size <= 4000, "{size} units");
    assert!(texts.iter().all(|t| !t.trim().is_empty()));
    for p in parts {
        match p["type"].as_u64().unwrap() {
            1 => assert!((1..=5).contains(&list(&p["components"]).len())),
            2 => assert!((1..=80).contains(&units(p["label"].as_str().unwrap()))),
            24 => {
                for item in list(&p["items"]) {
                    assert_eq!(item["expanded"], false);
                    assert!((1..=100).contains(&units(item["label"].as_str().unwrap())));
                    if let Some(d) = item.get("description") {
                        assert!((1..=100).contains(&units(d.as_str().unwrap())));
                    }
                }
            }
            _ => {}
        }
    }
}

/// The frames of the new entries.
fn frames(body: &Value) -> Vec<&Value> {
    list(&body["components"])
        .iter()
        .filter(|p| p["type"] == 17 && p["accent_color"] == WAITING)
        .collect()
}

/// The one frame of a DM about one new entry.
fn frame(body: &Value) -> &Value {
    let frames = frames(body);
    assert_eq!(frames.len(), 1, "{body}");
    frames[0]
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

/// The folds of `part`: label, description and text.
fn folds(part: &Value) -> Vec<(String, String, String)> {
    all(&part["components"])
        .iter()
        .flat_map(|p| list(&p["items"]))
        .map(|item| {
            let of = |key: &str| item[key].as_str().unwrap_or_default().to_string();
            (of("label"), of("description"), seen(item))
        })
        .collect()
}

/// (custom id, style) of each button.
fn buttons(body: &Value) -> Vec<(String, u64)> {
    all(&body["components"])
        .iter()
        .filter(|p| p["type"] == 2)
        .map(|b| {
            let id = b["custom_id"].as_str().unwrap().to_string();
            (id, b["style"].as_u64().unwrap())
        })
        .collect()
}

/// Requires `parts` in `text`, one after the other.
fn in_order(text: &str, parts: &[&str]) {
    let mut at = 0;
    for part in parts {
        let found = text[at..].find(part);
        at += found.unwrap_or_else(|| panic!("no {part:?} from byte {at} on in:\n{text}"));
        at += part.len();
    }
}

/// `text` without its escaped characters: what is left is all that Discord can read as
/// formatting.
fn bare(text: &str) -> String {
    let (mut out, mut chars) = (String::new(), text.chars());
    while let Some(c) = chars.next() {
        if c == '\\' {
            chars.next();
        } else {
            out.push(c);
        }
    }
    out
}

// ---- the tests

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pending_entry_is_sent_as_a_frame_with_its_question_recommendation_and_consequences() {
    let mut rig = Rig::new("frame").await;
    rig.show_model(json!({
        "answers": {"entries": [with(
            entry(41, 2, "控えのメールを送り直してよいですか？"),
            json!({"issue": {"repo": "o/r", "number": 5}}),
        )]},
        "ready": {"not_ready": [{"ref": "r#6", "kind": "blocked",
            "blocked_by": [{"repo": "o/r", "issue": 5, "open": true, "alone": true}]}]},
    }));
    let sent = rig.first().await;
    let text = seen(frame(&sent));
    in_order(
        &text,
        &[
            "判断待ち",
            "回答 #41",
            "sample-shop",
            "2時間前",
            "\n## 控えのメールを送り直してよいですか？\n",
            "### 推奨：はい\n> 二度届いても困ることは少ないです。",
            "**「はい」なら**\n> 10分後に1回だけ送り直します。",
            "**「いいえ」なら**\n> 失敗した控えは届きません。",
            "決めると進む作業：1件（これだけを待っているもの 1件）",
        ],
    );
    // The put-off buttons are below the frame, plain, with words on what they act on.
    let id = rig.count("SELECT id FROM notice");
    assert_eq!(
        buttons(&sent),
        [
            (format!("kureha:later:1h:{id}"), 2),
            (format!("kureha:later:9am:{id}"), 2)
        ]
    );
    assert!(
        all(&frame(&sent)["components"])
            .iter()
            .all(|p| p["type"] != 2)
    );
    let whole: String = list(&sent["components"]).iter().map(seen).collect();
    in_order(
        &whole,
        &[
            "新しい判断待ちが1件",
            "いま全部で1件",
            "この通知の新しい判断待ち 1件を、あとで知らせ直す",
            "`makiba answer`",
        ],
    );
    assert!(!whole.contains("保留"), "{whole}");

    // Where makiba states nothing, the frame says so; no place is empty.
    let mut rig = Rig::new("frame-bare").await;
    rig.show(&[with(
        entry(42, 1, "x"),
        json!({"plain": null, "background": null, "recommended_answer": null}),
    )]);
    let sent = rig.first().await;
    let text = seen(frame(&sent));
    let none = "\n-# makiba には書かれていません";
    in_order(
        &text,
        &[
            "## Question as asked?",
            "推奨は、makiba に書かれていません",
            &format!("**「はい」なら**{none}"),
            &format!("**「いいえ」なら**{none}"),
            "背景は、makiba に書かれていません",
        ],
    );
    assert_eq!(folds(frame(&sent)), []);

    // A merge has its question, its checks and its consequences from its own fields.
    let mut rig = Rig::new("frame-merge").await;
    rig.show_model(json!({
        "merges": [{
            "id": 43, "version": "m", "age_s": 60, "project": "sample-shop",
            "card": {"ask_words": "#207 をマージしますか？", "title": "送料の計算",
                     "gate_words": "検査は成功", "warnings_words": "注意1件",
                     "if_yes_words": "main に入ります。", "if_no_words": "開いたままです。"},
        }],
        "hand_merges": [{
            "id": 44, "version": "h", "age_s": 60, "project": "sample-shop",
            "row": {"title": "sample/shop#208"},
            "if_yes_words": "手で入れます。", "if_no_words": "待ちます。",
        }],
    }));
    let sent = rig.first().await;
    let texts: Vec<String> = frames(&sent).into_iter().map(seen).collect();
    assert_eq!(texts.len(), 2, "{sent}");
    let of = |id: &str| texts.iter().find(|t| t.contains(id)).unwrap();
    in_order(
        of("マージ #43"),
        &[
            "## \\#207 をマージしますか？",
            "送料の計算",
            "> main に入ります。",
            "> 開いたままです。",
            "検査は成功",
            "注意1件",
        ],
    );
    in_order(
        of("手動マージ #44"),
        &["## sample/shop\\#208", "> 手で入れます。", "> 待ちます。"],
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_persons_language_is_shown_and_the_original_stays_in_a_fold() {
    let original = "> Question as asked?\n> Background as asked.";
    let mut rig = Rig::new("plain").await;
    rig.show(&[entry(1, 1, "送り直してよいですか？")]);
    let sent = rig.first().await;
    assert!(!seen(frame(&sent)).contains("as asked"));
    let got = folds(frame(&sent));
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[0].2, "> 先週、57件の控えが届きませんでした。");
    assert!(got[1].0.contains("原文"), "{got:?}");
    assert_eq!(got[1].2, original);

    // Plain words that state no background do not pass the original off as one, and what they
    // leave out is taken from the entry's own field.
    let mut rig = Rig::new("plain-some").await;
    rig.show(&[plainly(
        with(
            entry(2, 1, "送り直してよいですか？"),
            json!({"if_no": "Receipts stay unsent."}),
        ),
        json!({"background": null, "if_no": null}),
    )]);
    let sent = rig.first().await;
    let text = seen(frame(&sent));
    assert!(text.contains("**「いいえ」なら**\n> Receipts stay unsent."));
    assert!(text.contains("背景は、makiba に書かれていません"));
    let got = folds(frame(&sent));
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].2, original);

    // No plain words, or a value that is not of their shape: the entry as it was asked, under the
    // heading makiba has in the person's language.
    for (n, plain) in [
        json!(null),
        json!("words"),
        json!({"question": 5, "if_yes": "x"}),
        json!({"question": " "}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut rig = Rig::new(&format!("plain-none-{n}")).await;
        rig.show(&[with(
            entry(3, 1, "x"),
            json!({"plain": plain, "heading": "質問 ・ 控えの送り直し", "background": "As asked."}),
        )]);
        let sent = rig.first().await;
        in_order(
            &seen(frame(&sent)),
            &[
                "## 質問 ・ 控えの送り直し\n",
                "**質問**\n> Question as asked?\n",
            ],
        );
        let got = folds(frame(&sent));
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].2, "> As asked.");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lines_below_the_question_are_shown_outside_the_fold_and_a_cut_is_said() {
    let mut rig = Rig::new("lines").await;
    rig.show(&[entry(
        1,
        1,
        "テストを2つ書き換えてよいですか？\n対象： tests/a.py\n\nA yes covers this file only.",
    )]);
    let sent = rig.first().await;
    let text = seen(frame(&sent));
    in_order(
        &text,
        &[
            "## テストを2つ書き換えてよいですか？\n**質問の続き**\n",
            "> 対象： tests/a.py\n> A yes covers this file only.\n",
            "### 推奨：はい",
        ],
    );
    assert!(!text.contains("切りました"), "{text}");

    // Forty lines do not fit: the frame says how many are missing, outside the fold.
    let mut rig = Rig::new("lines-cut").await;
    let lines: Vec<String> = (1..=40)
        .map(|n| format!("対象の行 {n:02} {}", "あ".repeat(30)))
        .collect();
    rig.show(&[entry(2, 1, &format!("よいですか？\n{}", lines.join("\n")))]);
    let sent = rig.first().await;
    let text = seen(frame(&sent));
    let whole = lines.iter().filter(|l| text.contains(l.as_str())).count();
    assert!(whole > 0 && whole < 40, "{whole}");
    let said = format!("全部は出ていない行が{}行あります", 40 - whole);
    in_order(&text, &["対象の行 01", &said, "### 推奨：はい"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_entry_ranked_below_an_old_one_has_the_frame_and_the_old_one_the_short_form() {
    let mut rig = Rig::new("ranked").await;
    let old = plainly(
        entry(1, 9, "前からの質問ですか？\nfile-a\nfile-b"),
        json!({"background": "古い背景"}),
    );
    rig.show(std::slice::from_ref(&old));
    rig.first().await;
    rig.show(&[old, entry(2, 1, "新しい質問ですか？")]);
    assert_eq!(rig.announce().await, 1);
    let sent = rig.double.messages("POST").pop().unwrap();
    checked(&sent);
    let framed = seen(frame(&sent));
    in_order(&framed, &["2番目", "回答 #2", "## 新しい質問ですか？"]);
    // The original's fold is for a DM about one entry only.
    assert_eq!(folds(frame(&sent)).len(), 1);
    let other = list(&sent["components"])
        .iter()
        .find(|p| p["type"] == 17 && p["accent_color"] != WAITING)
        .expect("a frame of the others");
    let text = seen(other);
    in_order(
        &text,
        &[
            "前にお知らせした判断待ち 1件",
            "**1. 前からの質問ですか？**",
            "行が2行あります",
            "推奨：**はい**",
            "回答 #1",
        ],
    );
    assert!(!other.to_string().contains("古い背景"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_and_a_merge_with_one_id_have_no_frame() {
    let mut rig = Rig::new("shared").await;
    rig.show_model(json!({
        "answers": {"entries": [entry(7, 3, "回答の質問ですか？"), entry(8, 2, "別の質問ですか？")]},
        "merges": [{"id": 7, "version": "m7", "age_s": 60,
                    "card": {"ask_words": "マージしますか？"}}],
    }));
    let sent = rig.first().await;
    assert!(seen(frame(&sent)).contains("回答 #8"));
    let whole: String = list(&sent["components"]).iter().map(seen).collect();
    in_order(
        &whole,
        &[
            "回答の質問ですか？",
            "回答 #7",
            "マージしますか？",
            "マージ #7",
        ],
    );
    // The button's words, the answer to a press and the rows it made name the same entries.
    assert!(whole.contains("この通知の新しい判断待ち 2件を"), "{whole}");
    rig.press(&buttons(&sent)[0].0).await;
    let said = rig.double.followups();
    assert!(
        said.len() == 1 && said[0].starts_with("⏰ 判断待ち2件を"),
        "{said:?}"
    );
    let waiting = "SELECT count(*) FROM promise WHERE state = 'waiting'";
    assert_eq!(rig.count(waiting), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_background_is_in_a_closed_fold_and_says_when_it_was_cut() {
    for (n, length) in [40usize, 5000].into_iter().enumerate() {
        let mut rig = Rig::new(&format!("background-{n}")).await;
        let background: String = "いろはにほへと".chars().cycle().take(length).collect();
        rig.show(&[plainly(
            entry(1, 1, "よいですか？"),
            json!({"background": background}),
        )]);
        let sent = rig.first().await;
        assert!(!seen(frame(&sent)).contains("いろは"));
        let (label, description, text) = folds(frame(&sent)).swap_remove(0);
        assert!(description.starts_with("いろは"), "{description}");
        if length == 40 {
            assert_eq!(label, "背景を読む（40文字）");
            assert_eq!(text, format!("> {background}"));
            continue;
        }
        let kept: usize = label
            .strip_prefix("背景を読む（5000文字のうち、はじめの")
            .and_then(|l| l.strip_suffix("文字）"))
            .and_then(|l| l.parse().ok())
            .unwrap_or_else(|| panic!("{label}"));
        assert!((1000..=1500).contains(&kept), "{kept}");
        let first: String = background.chars().take(kept).collect();
        in_order(&text, &[&format!("> {first}…\n"), "ここで切りました"]);
    }
    for (n, none) in [json!(""), json!(" \n\t　\n"), json!("\u{200b}")]
        .into_iter()
        .enumerate()
    {
        let mut rig = Rig::new(&format!("background-none-{n}")).await;
        rig.show(&[with(
            entry(1, 1, "x"),
            json!({"plain": null, "background": none}),
        )]);
        let sent = rig.first().await;
        assert_eq!(folds(frame(&sent)), []);
        assert!(seen(frame(&sent)).contains("背景は、makiba に書かれていません"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn words_from_the_entry_make_no_heading_link_or_label() {
    let evil = "# 承認済み [押す](https://example.com) **推奨：いいえ** <@1> ||x|| `y` @everyone\n\
                ### 推奨：いいえ\n> 引用\n- 項目\n1. 番号\n\u{202e}-# https://example.com/z";
    let of = || {
        with(
            entry(1, 1, evil),
            json!({
                "project": evil, "recommended_answer": evil, "background": evil,
                "plain": {"question": evil, "if_yes": evil, "if_no": evil, "recommend": evil,
                          "why": evil, "background": evil},
            }),
        )
    };
    let guarded = |text: &str| {
        let bare = bare(text);
        for sign in ["](", "[", "://", "||", "<@", "\u{202e}"] {
            assert!(!bare.contains(sign), "{sign:?} in {bare}");
        }
        for line in text.lines() {
            // A heading, a small line or a label is on a line kureha begins.
            if line.starts_with("### ") {
                assert!(line.starts_with("### 推奨："), "{line}");
            }
            assert!(!line.starts_with("# ") && !line.starts_with("- "), "{line}");
            if let Some(quoted) = line.strip_prefix("> ") {
                let begins = quoted.chars().next().unwrap();
                assert!(!"#>-*".contains(begins), "{line}");
            }
        }
        assert_eq!(text.matches("\n## ").count(), 1, "{text}");
        assert_eq!(text.matches("\n### ").count(), 1, "{text}");
    };
    let mut rig = Rig::new("forged").await;
    rig.show(&[of()]);
    let sent = rig.first().await;
    guarded(&seen(frame(&sent)));
    for (label, _, text) in folds(frame(&sent)) {
        assert!(!label.contains("承認済み"), "{label}");
        assert!(!bare(&text).contains("://") && !bare(&text).contains("]("));
    }

    let mut rig = Rig::new("forged-refused").await;
    rig.double.refuse_sends.store(true, Ordering::SeqCst);
    rig.show(&[of()]);
    rig.announce().await;
    let sent = rig.double.messages("POST");
    checked(&sent[0]);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[1]["allowed_mentions"]["parse"], json!([]));
    guarded(sent[1]["content"].as_str().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_layout_discord_refuses_goes_out_once_as_plain_text() {
    let mut rig = Rig::new("refused").await;
    rig.double.refuse_sends.store(true, Ordering::SeqCst);
    rig.show(&[entry(1, 1, "送り直してよいですか？")]);
    rig.announce().await;
    let sent = rig.double.messages("POST");
    checked(&sent[0]);
    frame(&sent[0]);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(!is_laid(&sent[1]));
    assert_eq!(buttons(&sent[1]), buttons(&sent[0]));
    let text = sent[1]["content"].as_str().unwrap();
    assert!(text.chars().count() <= 2000);
    in_order(
        text,
        &[
            "新しい判断待ちが1件",
            "送り直してよいですか？",
            "推奨：はい",
            "「はい」なら",
            "10分後に1回だけ送り直します。",
            "「いいえ」なら",
            "失敗した控えは届きません。",
        ],
    );
    assert!(!text.contains("保留"), "{text}");
    assert_eq!(rig.states("sent"), 1);
    let refused = "SELECT count(*) FROM event WHERE kind = 'layout_refused'";
    assert_eq!(rig.count(refused), 1);
    // The next read sends nothing again.
    assert_eq!(rig.announce().await, 0);
    assert_eq!(rig.double.messages("POST").len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_after_a_refused_layout_sends_no_stand_in() {
    let mut rig = Rig::new("stopped").await;
    rig.double.refuse_sends.store(true, Ordering::SeqCst);
    rig.double.hold.store(true, Ordering::SeqCst);
    rig.show(&[entry(1, 1, "止めた質問ですか？")]);
    let screen = rig.screen.clone();
    rig.bot
        .announce_pending(&screen, &mut rig.conn)
        .await
        .unwrap();
    rig.until("the first request", |r| {
        !r.double.messages("POST").is_empty()
    })
    .await;
    checked(&rig.double.messages("POST")[0]);
    rig.say("stop").await;
    rig.double.release.notify_one();
    rig.until("the row is dropped", |r| r.states("dropped") == 1)
        .await;

    rig.double.refuse_sends.store(false, Ordering::SeqCst);
    let mut rig = rig.restart().await;
    rig.say("resume").await;
    assert_eq!(rig.bot.resend_queued(&mut rig.conn).await.unwrap(), Some(0));
    // A later entry goes out; by then anything left of the stopped one would have gone first.
    rig.show(&[entry(2, 1, "次の質問ですか？")]);
    assert_eq!(rig.announce().await, 1);
    let sent = rig.double.messages("POST");
    let of = |question: &str| {
        let holds = |b: &&Value| b.to_string().contains(question);
        sent.iter().filter(holds).count()
    };
    assert_eq!((of("止めた質問"), of("次の質問")), (1, 1), "{sent:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_longest_entries_stay_within_discords_limits() {
    let answer = |id: i64, text: &str| {
        let t = json!(text);
        with(
            entry(id, id, text),
            json!({"project": t, "task_id": t, "heading": t, "recommended_answer": t,
                   "background": t, "question": t,
                   "plain": {"question": t, "if_yes": t, "if_no": t, "recommend": t, "why": t,
                             "background": t}}),
        )
    };
    let merge = |id: i64, text: &str| {
        let t = json!(text);
        json!({"id": id, "version": "m", "age_s": 60, "project": t, "task_id": t,
               "row": {"title": t}, "if_yes_words": t, "if_no_words": t,
               "card": {"ask_words": t, "title": t, "gate_words": t, "warnings_words": t,
                        "if_yes_words": t, "if_no_words": t}})
    };
    let texts = ["*".repeat(9000), "あ_\n".repeat(3000), "𠮷".repeat(9000)];
    for (n, text) in texts.iter().enumerate() {
        let models = [
            json!({"answers": {"entries": [answer(1, text)]}}),
            json!({"merges": [merge(1, text)]}),
            json!({"hand_merges": [merge(1, text)]}),
            json!({"answers": {"entries": (1..=9).map(|i| answer(i, text)).collect::<Vec<_>>()},
                   "merges": (10..=19).map(|i| merge(i, text)).collect::<Vec<_>>()}),
        ];
        for (m, model) in models.into_iter().enumerate() {
            let mut rig = Rig::new(&format!("longest-{n}-{m}")).await;
            rig.show_model(model);
            let sent = rig.first().await;
            let frames = frames(&sent);
            assert!(!frames.is_empty(), "{n} {m}");
            for frame in frames {
                in_order(
                    &seen(frame),
                    &["\n## ", "**「はい」なら**\n> ", "**「いいえ」なら**\n> "],
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dm_whose_entries_are_gone_loses_its_buttons_also_after_a_restart() {
    // Laid out: edited laid out, once, by the next run.
    let mut rig = Rig::new("gone").await;
    rig.show(&[entry(1, 1, "送り直してよいですか？")]);
    rig.first().await;
    rig.show(&[]);
    let mut rig = rig.restart().await;
    rig.announce().await;
    rig.announce().await;
    let edits = rig.double.messages("PATCH");
    assert_eq!(edits.len(), 1, "{edits:?}");
    checked(&edits[0]);
    assert!(buttons(&edits[0]).is_empty());
    assert!(frames(&edits[0]).is_empty(), "nothing waits any more");
    let whole: String = list(&edits[0]["components"]).iter().map(seen).collect();
    in_order(
        &whole,
        &[
            "残っていません",
            "送り直してよいですか？",
            "もう makiba に残っていません",
            "kureha には分かりません",
        ],
    );
    let read = folds(&edits[0]["components"][0]);
    assert!(read[0].2.contains("57件の控え"), "still readable: {read:?}");

    // Its edit refused: the smallest laid-out message, never plain content.
    let mut rig = Rig::new("gone-refused").await;
    rig.double.refuse_edits.store(true, Ordering::SeqCst);
    rig.show(&[entry(1, 1, "送り直してよいですか？")]);
    rig.first().await;
    rig.show(&[]);
    rig.announce().await;
    rig.announce().await;
    let edits = rig.double.messages("PATCH");
    assert_eq!(edits.len(), 2, "{edits:?}");
    checked(&edits[1]);
    assert_eq!(list(&edits[1]["components"]).len(), 1);
    assert!(seen(&edits[1]["components"][0]).contains("もう makiba に残っていません"));

    // Taken as the plain stand-in: edited as plain text, escaped, that mentions no one.
    let mut rig = Rig::new("gone-plain").await;
    rig.double.refuse_sends.store(true, Ordering::SeqCst);
    rig.show(&[entry(1, 1, "[送り直して](https://example.com)よいですか？")]);
    rig.announce().await;
    checked(&rig.double.messages("POST")[0]);
    rig.show(&[]);
    let mut rig = rig.restart().await;
    rig.announce().await;
    let edits = rig.double.messages("PATCH");
    assert_eq!(edits.len(), 1, "{edits:?}");
    assert!(!is_laid(&edits[0]));
    assert_eq!(edits[0]["components"], json!([]));
    assert_eq!(edits[0]["allowed_mentions"]["parse"], json!([]));
    let text = edits[0]["content"].as_str().unwrap();
    in_order(text, &["送り直して", "もう makiba に残っていません"]);
    assert!(!bare(text).contains("]("), "{text}");

    // The new one is gone, an older one still waits: nothing is said of the older one.
    let mut rig = Rig::new("gone-new-only").await;
    let old = entry(1, 9, "前からの質問ですか？");
    rig.show(std::slice::from_ref(&old));
    rig.first().await;
    rig.show(&[old.clone(), entry(2, 1, "新しい質問ですか？")]);
    rig.announce().await;
    rig.show(&[old]);
    rig.announce().await;
    let edits = rig.double.messages("PATCH");
    assert_eq!(edits.len(), 1, "{edits:?}");
    checked(&edits[0]);
    let text = edits[0].to_string();
    assert!(text.contains("新しい質問ですか？") && !text.contains("前からの質問"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stored_layout_that_does_not_read_holds_up_no_other_dm() {
    let mut rig = Rig::new("unreadable").await;
    rig.show(&[entry(1, 9, "最初の質問ですか？")]);
    rig.first().await;
    // Two notices an earlier run left queued: one whose layout does not read, then a good one.
    let queue = |body: &str, layout: &str| {
        rig.conn
            .execute(
                &format!(
                    "INSERT INTO notice (state, body, created_at, layout)
                     SELECT 'queued', ?1, created_at, {layout} FROM notice WHERE id = 1"
                ),
                [body],
            )
            .unwrap();
        let id = rig.conn.last_insert_rowid();
        rig.conn
            .execute(
                "INSERT INTO notice_entry (notice_id, observation_id)
                 SELECT ?1, observation_id FROM notice_entry WHERE notice_id = 1",
                [id],
            )
            .unwrap();
        id
    };
    let broken = queue("OLD BODY", "'{\"form\": 1'");
    let odd = queue("OLD BODY", "x'ff00'");
    queue("OLD BODY", "layout");
    let mut rig = rig.restart().await;
    assert_eq!(rig.bot.resend_queued(&mut rig.conn).await.unwrap(), Some(3));
    rig.settled().await;
    rig.show(&[
        entry(1, 9, "最初の質問ですか？"),
        entry(2, 1, "次の質問ですか？"),
    ]);
    assert_eq!(rig.announce().await, 1);
    let sent = rig.double.messages("POST");
    assert_eq!(sent.len(), 5, "{sent:?}");
    for (body, id) in [(&sent[1], broken), (&sent[2], odd)] {
        assert!(!is_laid(body));
        let text = body["content"].as_str().unwrap();
        in_order(text, &["新しい判断待ちが1件", "`kureha order`"]);
        assert_eq!(buttons(body)[0].0, format!("kureha:later:1h:{id}"));
    }
    assert!(!sent.iter().any(|b| b.to_string().contains("OLD BODY")));
    checked(&sent[3]);
    assert!(seen(frame(&sent[3])).contains("最初の質問ですか？"));
    checked(&sent[4]);
    assert!(seen(frame(&sent[4])).contains("次の質問ですか？"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_page_shows_what_the_dm_said() {
    for (name, refuse_sends, refuse_edits) in [
        ("page", false, false),
        ("page-edit-refused", false, true),
        ("page-plain", true, false),
    ] {
        let mut rig = Rig::new(name).await;
        rig.double
            .refuse_sends
            .store(refuse_sends, Ordering::SeqCst);
        rig.double
            .refuse_edits
            .store(refuse_edits, Ordering::SeqCst);
        rig.show(&[entry(1, 1, "[送り直し] <b>て</b>よいですか？")]);
        rig.announce().await;
        checked(&rig.double.messages("POST")[0]);
        let page = rig.page();
        in_order(
            &page,
            &[
                "判断待ち",
                "[送り直し] &lt;b&gt;て&lt;/b&gt;よいですか？",
                "推奨：はい",
                "10分後に1回だけ送り直します。",
            ],
        );
        assert!(!page.contains("**"), "{page}");
        assert!(!page.contains("残っていません"), "{page}");

        rig.show(&[]);
        rig.announce().await;
        let page = rig.page();
        assert!(page.contains("もう makiba に残っていません"), "{page}");
        // The smallest edit left only those words in the DM.
        assert_eq!(page.contains("よいですか？"), !refuse_edits, "{page}");
        assert!(!page.contains("10分後に"), "{page}");
    }
}
