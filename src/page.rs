//! The localhost page (kureha#90): a read-only screen of what is pending, what was put off and
//! what was told today, read from the record. Later screens add one view each.
//!
//! It listens on the loopback interface only and opens with a one-time token that kureha hands
//! the person in the DM. A request with no token, a wrong or used one, from a non-loopback
//! address, or with a method other than GET is refused, and the refusal shows nothing of the
//! record. The peer and the method are checked before the token, so a refused request never
//! spends one, and neither does a failed read of the record: the token is spent only by the
//! request that gets the page. The record is opened read-only, so the page cannot change it; that
//! the page was opened is written by `weekly.rs` alone, through a handle of its own.
//!
//! The link opens once, but the open sets a session cookie that lets the same browser reload for
//! [`SESSION_SECS`] (kureha#133). The person asks for a fresh link with a page word in the DM
//! (`text::PAGE_WORDS`); a new link replaces the unspent one, so only the latest unspent link
//! opens the page. Sessions already open stay until they expire.
//!
//! The page's own texts are here, in the person's language (Japanese).

use super::config::PagePort;
use super::layout::Dm;
use super::layout::said::{self, Waits};
use super::outbox::Made;
use super::text::Text;
use super::{Bot, Discord, Inner, Model, send_direct};
use crate::Error;
use crate::store::{self, EventLog};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use rusqlite::{Connection, OpenFlags};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;

// The page's fixed texts.
const TITLE: &str = "kureha の画面";
const H_PENDING: &str = "判断待ち";
const H_LATER: &str = "後回し";
const H_TOLD: &str = "今日お伝えしたこと";
const NONE: &str = "なし";
const BACK_AT: &str = "戻る時刻";
const REFUSED: &str = "このページは開けません。DMでお渡ししたリンクを、1度だけ開けます。";
const BAD_METHOD: &str = "この画面は見るだけです。";
const NO_RECORD: &str = "記録を読めませんでした。";

/// How long a session opened by a token lasts, from the open.
pub const SESSION_SECS: i64 = 3600;
const COOKIE: &str = "kureha_page";

#[derive(Default)]
struct State {
    /// The one-time tokens that have been handed out and not yet used.
    tokens: HashSet<String>,
    /// The sessions a token opened, each with when it ends.
    sessions: HashMap<String, Timestamp>,
}

/// The one-time tokens that have been handed out and not yet used, and the sessions they opened.
#[derive(Default)]
pub struct Tokens(Mutex<State>);

fn random_hex() -> String {
    let mut raw = [0u8; 16];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut raw));
    // Without a source of randomness no token is handed out that could be guessed.
    filled.expect("/dev/urandom must be readable");
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

impl Tokens {
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes a new token: 128 random bits, hex. An earlier token that is not yet used stops
    /// working: one link is open at a time.
    pub fn issue(&self) -> String {
        let token = random_hex();
        let mut state = self.0.lock().unwrap();
        state.tokens.clear();
        state.tokens.insert(token.clone());
        token
    }

    /// Whether a token was issued and is not yet used.
    fn holds(&self, token: &str) -> bool {
        self.0.lock().unwrap().tokens.contains(token)
    }

    /// Uses a token: true once, for a token that was issued.
    fn redeem(&self, token: &str) -> bool {
        self.0.lock().unwrap().tokens.remove(token)
    }

    /// Opens a session that ends [`SESSION_SECS`] after `now`.
    fn open_session(&self, now: Timestamp) -> String {
        let id = random_hex();
        let end = now
            .checked_add(jiff::SignedDuration::from_secs(SESSION_SECS))
            .unwrap_or(now);
        let mut state = self.0.lock().unwrap();
        state.sessions.retain(|_, e| *e > now);
        state.sessions.insert(id.clone(), end);
        id
    }

    /// Whether a session is open at `now`.
    fn in_session(&self, id: &str, now: Timestamp) -> bool {
        self.0
            .lock()
            .unwrap()
            .sessions
            .get(id)
            .is_some_and(|end| *end > now)
    }
}

/// An answer to a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: String,
}

impl Response {
    fn refused(status: u16, text: &str) -> Self {
        Response {
            status,
            body: html(text, ""),
        }
    }

    fn to_bytes(&self, session: Option<&str>) -> Vec<u8> {
        let reason = match self.status {
            200 => "OK",
            403 => "Forbidden",
            405 => "Method Not Allowed",
            500 => "Internal Server Error",
            _ => "Error",
        };
        let cookie = session
            .map(|s| {
                format!(
                    "Set-Cookie: {COOKIE}={s}; Path=/; HttpOnly; SameSite=Strict; \
                     Max-Age={SESSION_SECS}\r\n"
                )
            })
            .unwrap_or_default();
        format!(
            "HTTP/1.1 {} {reason}\r\nContent-Type: text/html; charset=utf-8\r\n\
             Content-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n\
             {cookie}Connection: close\r\n\r\n{}",
            self.status,
            self.body.len(),
            self.body
        )
        .into_bytes()
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn html(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"ja\"><head><meta charset=\"utf-8\">\
         <meta name=\"referrer\" content=\"no-referrer\"><title>{t}</title></head>\
         <body><h1>{t}</h1>{body}</body></html>",
        t = escape(title)
    )
}

/// Answers one request from `peer`; see [`respond_session`], whose session is dropped here.
pub fn respond(
    db: &Path,
    tokens: &Tokens,
    peer: IpAddr,
    request: &str,
    now: Timestamp,
    zone: &TimeZone,
) -> Response {
    respond_session(db, tokens, peer, request, now, zone).0
}

/// The session id in the request's cookie header, if any.
fn session_cookie(request: &str) -> Option<&str> {
    let prefix = format!("{COOKIE}=");
    request
        .lines()
        .skip(1)
        .take_while(|l| !l.is_empty())
        .filter_map(|l| l.split_once(':'))
        .filter(|(name, _)| name.trim().eq_ignore_ascii_case("cookie"))
        .flat_map(|(_, v)| v.split(';'))
        .find_map(|kv| kv.trim().strip_prefix(prefix.as_str()))
}

/// Answers one request from `peer`, and gives the id of the session the answer opens, if it
/// opens one. The peer and the method are checked first. A request in an open session gets the
/// page, whatever token its link carries (a reload sends the link again). Otherwise the token is
/// checked, and it is spent only by a request that gets the page: a failed read keeps it.
pub fn respond_session(
    db: &Path,
    tokens: &Tokens,
    peer: IpAddr,
    request: &str,
    now: Timestamp,
    zone: &TimeZone,
) -> (Response, Option<String>) {
    respond_showing(db, tokens, peer, request, now, zone, true)
}

/// As [`respond_session`]; `makiba` is whether kureha has makiba (`Bot::has_makiba`), without which
/// the page leaves out the sections of its entries (kureha#360).
fn respond_showing(
    db: &Path,
    tokens: &Tokens,
    peer: IpAddr,
    request: &str,
    now: Timestamp,
    zone: &TimeZone,
    makiba: bool,
) -> (Response, Option<String>) {
    let refused = |status, text| (Response::refused(status, text), None);
    if !peer.to_canonical().is_loopback() {
        return refused(403, REFUSED);
    }
    let line = request.lines().next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if method != "GET" {
        return refused(405, BAD_METHOD);
    }
    let page = |body: Result<String, Error>| match body {
        Ok(body) => Response {
            status: 200,
            body: html(TITLE, &body),
        },
        Err(_) => Response::refused(500, NO_RECORD),
    };
    let token = target
        .split_once('?')
        .map(|(_, q)| q)
        .into_iter()
        .flat_map(|q| q.split('&'))
        .find_map(|kv| kv.strip_prefix("t="));
    // An unspent token is handled first, also in a session: opening it spends it. A used token
    // (a reload) falls back to the session.
    let Some(token) = token.filter(|t| tokens.holds(t)) else {
        if session_cookie(request).is_some_and(|s| tokens.in_session(s, now)) {
            return (page(read_page(db, now, zone, makiba)), None);
        }
        return refused(403, REFUSED);
    };
    let body = read_page(db, now, zone, makiba);
    if body.is_err() {
        return (page(body), None);
    }
    // Spent only now that the page is read; of two requests with one token, one gets it.
    if !tokens.redeem(token) {
        return refused(403, REFUSED);
    }
    (page(body), Some(tokens.open_session(now)))
}

/// An entry's label and its recommended answer.
fn entry(r: &rusqlite::Row) -> rusqlite::Result<(String, Option<String>)> {
    let task: Option<String> = r.get(0)?;
    let project: Option<String> = r.get(1)?;
    let rec: Option<String> = r.get(2)?;
    let label = match (project, task) {
        (Some(p), Some(t)) => format!("{p} {t}"),
        (None, Some(t)) | (Some(t), None) => t,
        (None, None) => "-".to_string(),
    };
    Ok((label, rec))
}

/// The entries of the page's first section: pending, and not put off by the person.
fn pending(conn: &Connection) -> rusqlite::Result<Vec<(String, Option<String>)>> {
    conn.prepare(
        "SELECT o.task_id, o.project, o.recommended_answer FROM present p
         JOIN observation o ON o.id = p.observation_id
         WHERE NOT EXISTS (SELECT 1 FROM promise pr
             JOIN observation o2 ON o2.id = pr.observation_id
             WHERE pr.state = 'waiting' AND o2.source_id = o.source_id)
         ORDER BY o.id",
    )?
    .query_map([], entry)?
    .collect()
}

/// The three sections, read from the record through a read-only handle; what was told alone, without
/// `makiba` or while the entries of the record are old ones (`store::away`).
fn read_page(db: &Path, now: Timestamp, zone: &TimeZone, makiba: bool) -> Result<String, Error> {
    let conn = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    // One state of the record: a first read may be recorded between two of the queries (kureha#411).
    let conn = conn.unchecked_transaction()?;
    let pending = pending(&conn)?;
    let later: Vec<(String, Option<String>, String)> = conn
        .prepare(
            "SELECT o.task_id, o.project, o.recommended_answer, pr.review_at FROM promise pr
             JOIN observation made ON made.id = pr.observation_id
             JOIN present p ON p.source_id = made.source_id
             JOIN observation o ON o.id = p.observation_id
             WHERE pr.state = 'waiting' ORDER BY pr.review_at, pr.id",
        )?
        .query_map([], |r| {
            let (label, rec) = entry(r)?;
            Ok((label, rec, r.get::<_, String>(3)?))
        })?
        .collect::<Result<_, _>>()?;
    let day = zone.to_datetime(now).date();
    // A body a forget emptied (kureha#205) has nothing left to show. A laid-out DM's words are
    // kept with its message (kureha#271), as Discord last took them.
    let told: Vec<String> = conn
        .prepare(
            "SELECT coalesce(m.shown, n.body), n.sent_at FROM notice n
             LEFT JOIN notice_message m ON m.notice_id = n.id
             WHERE n.state = 'sent' AND n.body <> ''
             ORDER BY n.sent_at, n.id",
        )?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|(_, at)| {
            at.parse::<Timestamp>()
                .is_ok_and(|t| zone.to_datetime(t).date() == day)
        })
        .map(|(body, _)| body)
        .collect();

    let mut out = String::new();
    let list = |out: &mut String, heading: &str, items: Vec<String>| {
        out.push_str(&format!("<h2>{heading}</h2>"));
        if items.is_empty() {
            out.push_str(&format!("<p>{NONE}</p>"));
        } else {
            out.push_str("<ul>");
            for i in items {
                out.push_str(&format!("<li style=\"white-space:pre-wrap\">{i}</li>"));
            }
            out.push_str("</ul>");
        }
    };
    let with_rec = |label: &str, rec: &Option<String>| match rec {
        Some(r) => format!("{} — {}", escape(label), escape(r)),
        None => escape(label),
    };
    if makiba && !store::away(&conn)? {
        list(
            &mut out,
            H_PENDING,
            pending.iter().map(|(l, r)| with_rec(l, r)).collect(),
        );
        list(
            &mut out,
            H_LATER,
            later
                .iter()
                .map(|(l, r, at)| {
                    let when = at
                        .parse::<Timestamp>()
                        .map(|t| zone.to_datetime(t).strftime("%Y-%m-%d %H:%M").to_string())
                        .unwrap_or_else(|_| at.clone());
                    format!("{} （{BACK_AT}: {}）", with_rec(l, r), escape(&when))
                })
                .collect(),
        );
    }
    list(&mut out, H_TOLD, told.iter().map(|b| escape(b)).collect());
    Ok(out)
}

/// Binds the loopback interface on a port the system picks.
pub async fn bind() -> Result<TcpListener, Error> {
    bind_at(0).await
}

/// Binds the loopback interface on `port`; 0 lets the system pick.
pub async fn bind_at(port: u16) -> Result<TcpListener, Error> {
    Ok(TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)).await?)
}

/// Whether `port` of the loopback can be had now: it is taken and let go at once, for `kureha
/// doctor` (kureha#261).
pub(crate) fn free(port: u16) -> std::io::Result<()> {
    std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).map(drop)
}

/// The four pages, in the order of their ports from `KUREHA_PAGE_PORT` on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Page {
    Screen,
    AboutYou,
    Approval,
    Methods,
}

impl Page {
    pub(crate) const ALL: [Page; 4] = [Page::Screen, Page::AboutYou, Page::Approval, Page::Methods];

    /// The page's port when the first of the four is `first`.
    pub(crate) fn port(self, first: u16) -> u16 {
        first + self as u16
    }

    /// The page's name, in the person's language.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Page::Screen => "画面",
            Page::AboutYou => "あなたについて",
            Page::Approval => "下書きの承認",
            Page::Methods => "下書きの書き方",
        }
    }

    /// The body with which the page refuses a request with no token: what `kureha doctor` knows
    /// a page by. A refusal writes nothing.
    pub(crate) fn refusal(self) -> String {
        match self {
            Page::Screen => Response::refused(403, REFUSED).body,
            Page::AboutYou => super::about_you::refusal(),
            Page::Approval => super::approval::refusal(),
            Page::Methods => super::methods::refusal(),
        }
    }
}

/// Whether the person's links may be opened through a forwarding: the ports are fixed.
pub(super) fn forwarded<D, M>(inner: &Inner<D, M>) -> bool {
    matches!(*inner.page_port.lock().unwrap(), PagePort::At(_))
}

/// Binds `page` where the setting says. `None` when it cannot: a log line, and with the ports
/// set a DM that says why. No other port is taken instead: its link would not open where the
/// person looks. A setting that does not read is told once, by the screen page.
pub(super) async fn open<D: Discord, M: Model>(
    bot: &Bot<D, M>,
    page: Page,
    what: &str,
) -> Option<TcpListener> {
    let setting = *bot.inner.page_port.lock().unwrap();
    let port = match setting {
        PagePort::Unset => 0,
        PagePort::At(first) => page.port(first),
        PagePort::Wrong => {
            if page == Page::Screen {
                tell(bot, Text::PagePortWrong);
            }
            return None;
        }
    };
    match bind_at(port).await {
        Ok(listener) => Some(listener),
        Err(e) => {
            bot.inner.log.line(&format!("{what} could not start: {e}"));
            if port != 0 {
                let name = page.name();
                let text = match page {
                    Page::Screen => Text::PagePortTaken { page: name, port },
                    Page::Approval => Text::PagePortTakenApproval { page: name, port },
                    Page::AboutYou | Page::Methods => {
                        Text::PagePortTakenProposals { page: name, port }
                    }
                };
                tell(bot, text);
            }
            None
        }
    }
}

/// Logs `text` and sends it to the person. The DM is opened in a task of its own: a start's other
/// work, such as voiding the approvals that no longer hold, does not wait for Discord.
fn tell<D: Discord, M: Model>(bot: &Bot<D, M>, text: Text) {
    let line = text.render();
    bot.inner.log.line(&line);
    let bot = bot.clone();
    tokio::spawn(async move {
        // No key: a port taken for two pages is told for each.
        bot.send_once(None, Made::dm(move || Some(said::fixed(text.clone()))))
            .await;
    });
}

/// Serves requests from `listener` until the task is dropped.
pub async fn serve(listener: TcpListener, db: PathBuf, tokens: Arc<Tokens>, zone: TimeZone) {
    serve_showing(listener, db, tokens, zone, true).await
}

/// As [`serve`]; `makiba` as in [`respond_showing`].
async fn serve_showing(
    listener: TcpListener,
    db: PathBuf,
    tokens: Arc<Tokens>,
    zone: TimeZone,
    makiba: bool,
) {
    loop {
        let Ok((stream, peer)) = listener.accept().await else {
            continue;
        };
        let (db, tokens, zone) = (db.clone(), tokens.clone(), zone.clone());
        tokio::spawn(async move {
            let _ = tokio::time::timeout(
                Duration::from_secs(10),
                answer(stream, peer.ip(), &db, &tokens, &zone, makiba),
            )
            .await;
        });
    }
}

async fn answer<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    peer: IpAddr,
    db: &Path,
    tokens: &Tokens,
    zone: &TimeZone,
    makiba: bool,
) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 8192 {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let request = String::from_utf8_lossy(&buf);
    let now = Timestamp::now();
    let (response, session) = respond_showing(db, tokens, peer, &request, now, zone, makiba);
    super::weekly::page_answered(db, response.status, Timestamp::now());
    let _ = stream
        .write_all(&response.to_bytes(session.as_deref()))
        .await;
    let _ = stream.shutdown().await;
}

/// Where the page listens and the tokens it hands out, kept by the bot so that a page word in
/// the DM can issue a fresh one.
pub(super) struct Link {
    addr: SocketAddr,
    tokens: Arc<Tokens>,
}

/// A fresh one-time link, or `None` while the page is not running.
fn fresh_url<D, M>(inner: &Inner<D, M>) -> Option<String> {
    let link = inner.page.lock().unwrap();
    let link = link.as_ref()?;
    Some(format!("http://{}/?t={}", link.addr, link.tokens.issue()))
}

/// Answers a page word: sends a fresh link in the DM, whatever the gate (no model is asked).
pub(super) async fn send_link<D: Discord, M: Model>(inner: Arc<Inner<D, M>>, channel: u64) {
    // This link's token ends an earlier one, so the start's link, if it still waits, is dropped.
    inner.outbox.supersede("screen");
    // Issued with the reply's place taken: the newest link, the one that opens, comes last.
    let issued = inner.outbox.replies.turn_for(|| Some(fresh_url(&inner)));
    let Some((turn, url)) = issued else {
        return;
    };
    let dm = match url {
        Some(url) => {
            let makiba = inner.health.lock().unwrap().makiba();
            link_dm(inner.events.as_deref(), makiba, forwarded(&inner), url)
        }
        None => said::fixed(Text::PageUnavailable),
    };
    send_direct(&inner, turn, channel, dm).await;
}

/// The DM with the link `url`, saying how many entries the page shows as pending, or, without
/// `makiba` or while the entries of the record are old ones (`store::away`), what it shows.
fn link_dm(events: Option<&EventLog>, makiba: bool, forwarded: bool, url: String) -> Dm {
    // What cannot be read is taken for old, as an answer button takes it (`bot/answer.rs`).
    let old = events.is_some_and(|e| e.with_conn(|c| store::away(c).unwrap_or(true)));
    let waits = if makiba && !old {
        let pending = events.and_then(|e| e.with_conn(|c| pending(c).ok()));
        Waits::Pending(pending.map(|p| p.len()))
    } else {
        Waits::Told
    };
    let text = if forwarded {
        Text::PageLinkForwarded { url: url.clone() }
    } else {
        Text::PageLink { url: url.clone() }
    };
    said::link(waits, forwarded, &url, text.render())
}

/// Runs the page for a bot: binds the loopback interface, hands the person one link in the DM and
/// serves until dropped. While the DM cannot be opened the link waits and is sent once it can
/// (`Bot::send_once`); it can also be asked for with a page word. One that cannot bind is told
/// by [`open`].
pub async fn run<D: Discord, M: Model>(bot: Bot<D, M>, db: PathBuf) {
    let Some(listener) = open(&bot, Page::Screen, "the page").await else {
        return;
    };
    let Ok(addr) = listener.local_addr() else {
        return;
    };
    let tokens = Arc::new(Tokens::new());
    // Taken before a page word can get a link: one that does ends the start's.
    let turn = bot.inner.outbox.supersede("screen");
    *bot.inner.page.lock().unwrap() = Some(Link {
        addr,
        tokens: tokens.clone(),
    });
    let zone = bot.inner.zone();
    let forwarded = forwarded(&bot.inner);
    let makiba = bot.has_makiba();
    let (link_tokens, events) = (tokens.clone(), bot.inner.events.clone());
    // Issued when it is sent: a link asked for in the meantime replaces an earlier token.
    let made = Made::dm(move || {
        let url = format!("http://{addr}/?t={}", link_tokens.issue());
        Some(link_dm(events.as_deref(), makiba, forwarded, url))
    });
    let hand = bot.send_once(Some(turn), made);
    // Served while the link is handed over, so that a request is answered from the bind on.
    tokio::join!(serve_showing(listener, db, tokens, zone, makiba), hand);
}
