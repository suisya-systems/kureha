//! "About you" rows (kureha#94): the AI proposes, the person confirms on the page.
//!
//! The partner reaches the record through [`read_proposals`] and [`propose_all`] only. A proposal
//! has one field, the body, and refuses any other, so a model output carries no state and no date;
//! [`propose`] always stores `state = 'proposed'`, `proposed_by = 'ai'`, with no confirmation date.
//!
//! The one place a row becomes `confirmed` (with its confirmation date) is [`respond`], on a
//! `POST /confirm` from a loopback peer that carries the one-time nonce of a form the page drew
//! for that row. No model output reaches that path. [`prompt_section`] is the only reader that
//! feeds a prompt, and it reads confirmed rows alone.
//!
//! The person also corrects or deletes a confirmed row there (kureha#102), by `POST /correct`
//! and `POST /delete`, each with the one-time nonce of the form drawn for that action and row.
//! A correction stores the new text as a `confirmed` row of the person (with the date of the
//! correction) that `replaces` the old one, which becomes `replaced`; a deletion removes the row
//! and the older versions it replaced. Neither path is reachable from a model output.
//!
//! The page is opened with a one-time token handed to the person in the DM, as the read-only page
//! (`page.rs`) is. Its texts are here, in the person's language (Japanese).

use super::layout::Dm;
use super::layout::said::{self, Waits};
use super::page::Response;
use super::{Bot, Discord, Model};
use crate::Error;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use rusqlite::{Connection, params};
use serde::Deserialize;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The one account there is (`account` table).
const ACCOUNT: i64 = 1;

/// The longest body a proposal may have, in characters.
const BODY_MAX: usize = 500;

/// The longest request head, and the longest form body, the page reads.
const HEAD_BYTES_MAX: usize = 8192;
const BODY_BYTES_MAX: usize = 8192;

// The page's fixed texts.
const TITLE: &str = "あなたについて";
const NONE: &str = "確認待ちの項目はありません。";
const INTRO: &str = "kureha が提案した項目です。確認したものだけが、kureha の判断に使われます。";
const CONFIRM: &str = "確認する";
const CONFIRMED_TEXT: &str = "確認しました。この項目は今から使われます。";
const CONFIRMED_HEAD: &str = "確認済みの項目（kureha の判断に使われています）：";
const CORRECT: &str = "直す";
const DELETE: &str = "削除する";
const CORRECTED_TEXT: &str = "直しました。前の項目は、もう使われません。";
const DELETED_TEXT: &str = "削除しました。この項目は、もう使われません。";
const HANDED_HEAD: &str =
    "この項目は、すでに次のモデル提供元に渡してあります。渡した分は kureha からは取り戻せません：";
const UNSURE_HEAD: &str = "次の記録は、この項目を渡したときのものか、前に削除した別の内容のものか、確かめられません。渡していた場合、渡した分は kureha からは取り戻せません：";
const GONE: &str = "この項目は、もう確認待ちではありません。";
const REFUSED: &str = "このページは開けません。DMでお渡ししたリンクを、1度だけ開けます。";
const BAD_REQUEST: &str = "この操作は受け付けられません。";
const NO_RECORD: &str = "記録を読めませんでした。";
const DM_LINK: &str = "「あなたについて」の確認ページです（1度だけ、この端末の中でだけ開けます）：";
const PROMPT_HEAD: &str = "About the person (confirmed by the person):";
const DM_LINK_FORWARDED: &str = "「あなたについて」の確認ページです（1度だけ開けます。kureha が動いている端末か、そこへ SSH 転送をつないだ端末で開けます）：";

/// What the partner may hand over: one field. Any other field refuses the whole output.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposed {
    pub body: String,
}

/// Reads the partner's output: a JSON array of [`Proposed`].
pub fn read_proposals(text: &str) -> Result<Vec<Proposed>, serde_json::Error> {
    serde_json::from_str(text)
}

/// Stores one proposal. Never confirmed; a blank or over-long body is refused.
pub fn propose(conn: &Connection, body: &str, now: Timestamp) -> Result<i64, Error> {
    let body = body.trim();
    if body.is_empty() || body.chars().count() > BODY_MAX {
        return Err(Error::Config(
            "an about-you proposal is blank or too long".into(),
        ));
    }
    conn.execute(
        "INSERT INTO about_you (account, body, state, proposed_by, proposed_at) \
         VALUES (?1, ?2, 'proposed', 'ai', ?3)",
        params![ACCOUNT, body, now.to_string()],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Stores each usable proposal; a blank or over-long one is dropped. Returns the new ids.
pub fn propose_all(
    conn: &Connection,
    proposals: &[Proposed],
    now: Timestamp,
) -> Result<Vec<i64>, Error> {
    let mut ids = Vec::new();
    for p in proposals {
        match propose(conn, &p.body, now) {
            Ok(id) => ids.push(id),
            Err(Error::Config(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(ids)
}

/// The text a prompt may carry about the person: confirmed rows only, oldest first; empty when
/// there are none.
pub fn prompt_section(conn: &Connection) -> Result<String, Error> {
    Ok(prompt_rows(conn)?.0)
}

/// The text of [`prompt_section`] and the ids of the rows in it, so a caller can record each row
/// handed (`handover`). The only reader of rows for a prompt: confirmed rows alone.
pub fn prompt_rows(conn: &Connection) -> Result<(String, Vec<i64>), Error> {
    let mut stmt = conn.prepare(
        "SELECT id, body FROM about_you WHERE account = ?1 AND state = 'confirmed' ORDER BY id",
    )?;
    let rows: Vec<(i64, String)> = stmt
        .query_map(params![ACCOUNT], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    if rows.is_empty() {
        return Ok((String::new(), Vec::new()));
    }
    let mut out = format!("{PROMPT_HEAD}\n");
    for (_, b) in &rows {
        out.push_str(&format!("- {b}\n"));
    }
    Ok((out, rows.into_iter().map(|(id, _)| id).collect()))
}

/// Marks a proposed row confirmed, with the date. False when it is not a proposal.
fn confirm(conn: &Connection, id: i64, now: Timestamp) -> Result<bool, Error> {
    let n = conn.execute(
        "UPDATE about_you SET state = 'confirmed', confirmed_at = ?3 \
         WHERE id = ?1 AND account = ?2 AND state = 'proposed'",
        params![id, ACCOUNT, now.to_string()],
    )?;
    Ok(n == 1)
}

/// Replaces a confirmed row by the person's corrected text, confirmed now. The old row stays as
/// `replaced` (it never reaches a prompt). False when the row is not confirmed; a blank or
/// over-long body is an error.
fn correct(conn: &Connection, id: i64, body: &str, now: Timestamp) -> Result<bool, Error> {
    let body = body.trim();
    if body.is_empty() || body.chars().count() > BODY_MAX {
        return Err(Error::Config(
            "an about-you correction is blank or too long".into(),
        ));
    }
    let tx = conn.unchecked_transaction()?;
    let n = tx.execute(
        "UPDATE about_you SET state = 'replaced' \
         WHERE id = ?1 AND account = ?2 AND state = 'confirmed'",
        params![id, ACCOUNT],
    )?;
    if n != 1 {
        return Ok(false);
    }
    let at = now.to_string();
    tx.execute(
        "INSERT INTO about_you (account, body, state, proposed_by, proposed_at, confirmed_at, \
         replaces) VALUES (?1, ?2, 'confirmed', 'person', ?3, ?3, ?4)",
        params![ACCOUNT, body, at, id],
    )?;
    tx.commit()?;
    Ok(true)
}

/// Deletes a confirmed row and the older versions it replaced; `None` when it is not confirmed,
/// else the handovers of those rows to a model provider (kureha#181), which stay.
fn delete(conn: &Connection, id: i64) -> Result<Option<Vec<super::forget::Handed>>, Error> {
    let tx = conn.unchecked_transaction()?;
    let state: Option<String> = tx
        .query_row(
            "SELECT state FROM about_you WHERE id = ?1 AND account = ?2",
            params![id, ACCOUNT],
            |r| r.get(0),
        )
        .ok();
    if state.as_deref() != Some("confirmed") {
        return Ok(None);
    }
    let mut gone = Vec::new();
    let mut next = Some(id);
    while let Some(cur) = next {
        gone.push(cur);
        next = tx
            .query_row(
                "SELECT replaces FROM about_you WHERE id = ?1 AND account = ?2",
                params![cur, ACCOUNT],
                |r| r.get::<_, Option<i64>>(0),
            )
            .ok()
            .flatten();
    }
    // Read while the rows are still there: it dates each handover against its row.
    let handed = super::forget::handed_of(&tx, ACCOUNT, "about_you", &gone)?;
    for cur in &gone {
        tx.execute(
            "DELETE FROM about_you WHERE id = ?1 AND account = ?2",
            params![cur, ACCOUNT],
        )?;
    }
    super::forget::rows_gone(&tx, "about_you", &gone)?;
    tx.commit()?;
    Ok(Some(handed))
}

/// The one-time page tokens handed out, and the one-time nonces of the forms drawn (each for one
/// action on one row).
#[derive(Default)]
pub struct Tokens {
    pages: Mutex<HashSet<String>>,
    nonces: Mutex<HashMap<String, (&'static str, i64)>>,
    /// Held for the whole of one request, so a list drawn, a nonce spent, a change made and the
    /// nonces dropped after a deletion happen one request at a time.
    op: Mutex<()>,
}

fn random_hex() -> String {
    let mut raw = [0u8; 16];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut raw));
    filled.expect("/dev/urandom must be readable");
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

impl Tokens {
    pub fn new() -> Self {
        Self::default()
    }

    /// A new page token.
    pub fn issue(&self) -> String {
        let t = random_hex();
        self.pages.lock().unwrap().insert(t.clone());
        t
    }

    fn redeem(&self, token: &str) -> bool {
        self.pages.lock().unwrap().remove(token)
    }

    fn nonce_for(&self, action: &'static str, id: i64) -> String {
        let n = random_hex();
        self.nonces.lock().unwrap().insert(n.clone(), (action, id));
        n
    }

    /// Drops every nonce drawn. A deleted row's id may be given to a later row, so no form drawn
    /// before a deletion may act afterwards; the receipt draws fresh ones.
    fn forget_nonces(&self) {
        self.nonces.lock().unwrap().clear();
    }

    /// Spends a nonce; true only when it was drawn for this `action` on `id`. A wrong pair
    /// spends nothing.
    fn spend(&self, nonce: &str, action: &str, id: i64) -> bool {
        let mut map = self.nonces.lock().unwrap();
        if map.get(nonce).is_some_and(|&(a, i)| a == action && i == id) {
            map.remove(nonce);
            true
        } else {
            false
        }
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The page has forms, so its referrer policy, here and in [`to_bytes`], is `same-origin`: under
/// `no-referrer` a browser posts them with `Origin: null`, which is refused. The address, with its
/// token, still goes to no other site.
fn html(body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"ja\"><head><meta charset=\"utf-8\">\
         <meta name=\"referrer\" content=\"same-origin\"><title>{TITLE}</title></head>\
         <body><h1>{TITLE}</h1>{body}</body></html>"
    )
}

fn text(status: u16, t: &str) -> Response {
    Response {
        status,
        body: html(&format!("<p>{}</p>", escape(t))),
    }
}

fn header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    request
        .lines()
        .skip(1)
        .take_while(|l| !l.is_empty())
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim())
        })
}

/// Whether `h` (`host`, `host:port` or `[::1]:port`) names the loopback itself.
fn names_loopback(h: &str) -> bool {
    let name = if let Some(rest) = h.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        h.split(':').next().unwrap_or("")
    };
    matches!(name, "127.0.0.1" | "localhost" | "::1")
}

/// The host a request names must be the loopback itself (so a rebound name is refused).
fn host_is_loopback(request: &str) -> bool {
    header(request, "host").is_some_and(names_loopback)
}

/// A request that carries an `Origin` (a browser sends one on a form post) must carry this page's
/// own, the `Host` it was sent to (port included): a form of another site or port is refused,
/// `null` too.
fn origin_is_loopback(request: &str) -> bool {
    header(request, "origin").is_none_or(|o| {
        o.strip_prefix("http://")
            .is_some_and(|rest| Some(rest) == header(request, "host"))
    })
}

fn form_value<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    body.split('&')
        .find_map(|kv| kv.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
}

/// Decodes one `application/x-www-form-urlencoded` value; `None` when it is not UTF-8.
fn decode(v: &str) -> Option<String> {
    let bytes = v.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// Answers one request from a peer that is (`loopback`) or is not on the loopback: the peer and host first, then `GET /?t=<token>` (the list) or
/// `POST /confirm` with `id` and the row's nonce (the person's confirmation).
pub fn respond(
    db: &Path,
    tokens: &Tokens,
    loopback: bool,
    request: &str,
    now: Timestamp,
    _zone: &TimeZone,
) -> Response {
    if !loopback || !host_is_loopback(request) || !origin_is_loopback(request) {
        return text(403, REFUSED);
    }
    let _one_at_a_time = tokens.op.lock().unwrap_or_else(|e| e.into_inner());
    let line = request.lines().next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    match (method, target.split('?').next().unwrap_or("")) {
        ("GET", "/") => {
            let token = target
                .split_once('?')
                .map(|(_, q)| q)
                .into_iter()
                .flat_map(|q| q.split('&'))
                .find_map(|kv| kv.strip_prefix("t="));
            match token {
                Some(t) if tokens.redeem(t) => {}
                _ => return text(403, REFUSED),
            }
            match list_page(db, tokens, "") {
                Ok(body) => Response { status: 200, body },
                Err(_) => text(500, NO_RECORD),
            }
        }
        ("POST", route @ ("/confirm" | "/correct" | "/delete")) => {
            let action = &route[1..];
            let body = request.split_once("\r\n\r\n").map_or("", |(_, b)| b);
            let (Some(id), Some(nonce)) = (
                form_value(body, "id").and_then(|v| v.parse::<i64>().ok()),
                form_value(body, "n"),
            ) else {
                return text(400, BAD_REQUEST);
            };
            // A correction needs a usable body; it is checked before the nonce is spent, so a
            // blank form can be sent again.
            let new_body = if action == "correct" {
                // A browser submits line breaks as CRLF: LF is what it showed and what its
                // `maxlength` counted.
                let posted = form_value(body, "body").and_then(decode);
                match posted.map(|b| super::approval::line_breaks(&b)) {
                    Some(b) if !b.trim().is_empty() && b.trim().chars().count() <= BODY_MAX => b,
                    _ => return text(400, BAD_REQUEST),
                }
            } else {
                String::new()
            };
            if !tokens.spend(nonce, action, id) {
                return text(403, REFUSED);
            }
            let mut handed = String::new();
            let done = Connection::open(db)
                .map_err(Error::from)
                .and_then(|conn| match action {
                    "confirm" => confirm(&conn, id, now),
                    "correct" => correct(&conn, id, &new_body, now),
                    _ => delete(&conn, id).map(|h| {
                        let said = h.is_some();
                        if let Some(h) = h.filter(|h| !h.is_empty()) {
                            handed = format!(
                                "<p style=\"white-space:pre-wrap\">{}</p>",
                                escape(&super::forget::handed_parts(&h, HANDED_HEAD, UNSURE_HEAD))
                            );
                        }
                        said
                    }),
                });
            let receipt = match action {
                "confirm" => CONFIRMED_TEXT,
                "correct" => CORRECTED_TEXT,
                _ => DELETED_TEXT,
            };
            if action == "delete" && matches!(done, Ok(true)) {
                tokens.forget_nonces();
            }
            match done {
                // The receipt carries the rest of the list with fresh nonces, so the next row
                // can be dealt with without a second link.
                Ok(true) => match list_page(db, tokens, &format!("<p>{receipt}</p>{handed}")) {
                    Ok(body) => Response { status: 200, body },
                    // The list could not be drawn, but the change is made: the receipt still
                    // carries what a provider already received.
                    Err(_) => Response {
                        status: 200,
                        body: html(&format!("<p>{}</p>{handed}", escape(receipt))),
                    },
                },
                Ok(false) => text(409, GONE),
                Err(_) => text(500, NO_RECORD),
            }
        }
        _ => text(405, BAD_REQUEST),
    }
}

/// The proposals, each with a form carrying its own one-time nonce.
fn list_page(db: &Path, tokens: &Tokens, lead: &str) -> Result<String, Error> {
    let conn = Connection::open(db)?;
    let rows: Vec<(i64, String)> = conn
        .prepare(
            "SELECT id, body FROM about_you WHERE account = ?1 AND state = 'proposed' ORDER BY id",
        )?
        .query_map(params![ACCOUNT], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let confirmed: Vec<(i64, String)> = conn
        .prepare(
            "SELECT id, body FROM about_you WHERE account = ?1 AND state = 'confirmed' ORDER BY id",
        )?
        .query_map(params![ACCOUNT], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = format!("{lead}<p>{INTRO}</p>");
    if rows.is_empty() {
        out.push_str(&format!("<p>{NONE}</p>"));
    }
    for (id, body) in rows {
        let n = tokens.nonce_for("confirm", id);
        out.push_str(&format!(
            "<form method=\"post\" action=\"/confirm\"><p style=\"white-space:pre-wrap\">{}</p>\
             <input type=\"hidden\" name=\"id\" value=\"{id}\">\
             <input type=\"hidden\" name=\"n\" value=\"{n}\">\
             <button type=\"submit\">{CONFIRM}</button></form>",
            escape(&body)
        ));
    }
    if !confirmed.is_empty() {
        out.push_str(&format!("<h2>{CONFIRMED_HEAD}</h2>"));
    }
    for (id, body) in confirmed {
        let (nc, nd) = (
            tokens.nonce_for("correct", id),
            tokens.nonce_for("delete", id),
        );
        out.push_str(&format!(
            "<form method=\"post\" action=\"/correct\">\
             <input type=\"hidden\" name=\"id\" value=\"{id}\">\
             <input type=\"hidden\" name=\"n\" value=\"{nc}\">\
             <textarea name=\"body\" rows=\"3\" cols=\"60\" maxlength=\"{BODY_MAX}\">{}</textarea>\
             <button type=\"submit\">{CORRECT}</button></form>\
             <form method=\"post\" action=\"/delete\">\
             <input type=\"hidden\" name=\"id\" value=\"{id}\">\
             <input type=\"hidden\" name=\"n\" value=\"{nd}\">\
             <button type=\"submit\">{DELETE}</button></form>",
            escape(&body)
        ));
    }
    Ok(html(&out))
}

/// The page's answer to a request with no token.
pub(crate) fn refusal() -> String {
    text(403, REFUSED).body
}

/// The words before the link, with the ports fixed or not.
fn dm_link(forwarded: bool) -> &'static str {
    if forwarded {
        DM_LINK_FORWARDED
    } else {
        DM_LINK
    }
}

fn to_bytes(r: &Response) -> Vec<u8> {
    let reason = match r.status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        405 => "Method Not Allowed",
        409 => "Conflict",
        _ => "Internal Server Error",
    };
    format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: same-origin\r\n\
         Connection: close\r\n\r\n{}",
        r.status,
        r.body.len(),
        r.body
    )
    .into_bytes()
}

/// The length of the request in `buf` (head and announced body) once all of it has arrived;
/// `Ok(None)` while more is needed; `Err` for a request to refuse: a body over `BODY_BYTES_MAX`,
/// a `Content-Length` that is repeated or not a number, or a `Transfer-Encoding`.
fn framed_len(buf: &[u8]) -> Result<Option<usize>, ()> {
    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if buf.len() > HEAD_BYTES_MAX {
            Err(())
        } else {
            Ok(None)
        };
    };
    if end > HEAD_BYTES_MAX {
        return Err(());
    }
    let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
    let mut lengths = head
        .lines()
        .skip(1)
        .filter_map(|l| l.strip_prefix("content-length:"));
    let want = match (lengths.next(), lengths.next()) {
        (None, _) => 0,
        (Some(v), None) => v.trim().parse::<usize>().map_err(|_| ())?,
        _ => return Err(()),
    };
    if want > BODY_BYTES_MAX
        || head
            .lines()
            .skip(1)
            .any(|l| l.starts_with("transfer-encoding:"))
    {
        return Err(());
    }
    let total = end + 4 + want;
    Ok((buf.len() >= total).then_some(total))
}

async fn answer<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    loopback: bool,
    db: &Path,
    tokens: &Tokens,
    zone: &TimeZone,
) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    // Read the head, then the whole body it announces. A body over `BODY_BYTES_MAX` (a corrected
    // row of `BODY_MAX` Japanese characters is 4500 bytes once form-encoded) or a request that
    // ends before its announced length is refused whole, so nothing is ever acted on cut short.
    let mut complete = None;
    loop {
        match framed_len(&buf) {
            Err(()) => break,
            Ok(Some(total)) => {
                complete = Some(total);
                break;
            }
            Ok(None) => {}
        }
        if buf.len() >= HEAD_BYTES_MAX + BODY_BYTES_MAX {
            break;
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let Some(total) = complete else {
        let _ = stream.write_all(&to_bytes(&text(400, BAD_REQUEST))).await;
        let _ = stream.shutdown().await;
        return;
    };
    // Only the request as framed: bytes beyond its announced body are not read.
    let request = String::from_utf8_lossy(&buf[..total]);
    let response = respond(db, tokens, loopback, &request, Timestamp::now(), zone);
    super::weekly::page_answered(db, response.status, Timestamp::now());
    let _ = stream.write_all(&to_bytes(&response)).await;
    let _ = stream.shutdown().await;
}

/// Whether at least one row of the account is in state `proposed` or `confirmed` (something to
/// confirm, correct or delete); a record that cannot be read counts as none (no DM).
fn proposals_waiting(db: &Path) -> bool {
    Connection::open(db)
        .and_then(|conn| {
            conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM about_you WHERE account = ?1 \
                 AND state IN ('proposed', 'confirmed'))",
                params![ACCOUNT],
                |r| r.get::<_, bool>(0),
            )
        })
        .unwrap_or(false)
}

/// Where the about-you page listens, the tokens it hands out and its record, kept by the bot so
/// that a page word in the DM can issue a fresh link to it (kureha#180).
pub(super) struct Link {
    addr: String,
    tokens: Arc<Tokens>,
    db: PathBuf,
}

/// Answers a page word with a fresh one-time link to this page, only while a row of the account
/// is in state `proposed` or `confirmed`; with none, or while the page is not running, nothing is
/// sent. Sent whatever the gate (no model is asked).
pub(super) async fn send_link<D: Discord, M: Model>(inner: &super::Inner<D, M>, channel: u64) {
    let (turn, dm) = {
        let link = inner.about_you.lock().unwrap();
        let Some(link) = link.as_ref() else {
            return;
        };
        if !proposals_waiting(&link.db) {
            return;
        }
        // This link's token ends an earlier one: a queued link that is not out yet is dropped, and
        // under this lock, which each issue for a page word takes, the newest link comes last.
        inner.outbox.supersede("about-you");
        let turn = inner.outbox.replies.turn();
        let url = format!("http://{}/?t={}", link.addr, link.tokens.issue());
        let dm = link_dm(&link.db, super::page::forwarded(inner), &url);
        (turn, dm)
    };
    super::send_direct(inner, turn, channel, dm).await;
}

/// The DM with the link `url`, saying how many rows wait for the person's yes.
fn link_dm(db: &Path, forwarded: bool, url: &str) -> Dm {
    let proposed = Connection::open(db).and_then(|conn| {
        conn.query_row(
            "SELECT count(*) FROM about_you WHERE account = ?1 AND state = 'proposed'",
            params![ACCOUNT],
            |r| r.get::<_, i64>(0),
        )
    });
    let proposed = proposed.ok().and_then(|n| usize::try_from(n).ok());
    let plain = format!("{}{url}", dm_link(forwarded));
    said::link(Waits::AboutYou(proposed), forwarded, url, plain)
}

/// Runs the page for a bot: binds the loopback interface, hands the person one link in the DM and
/// serves until dropped. While the DM cannot be opened the link waits and is sent once it can
/// (`Bot::send_once`); a start that cannot bind is told by `page::open`, and then no proposal is
/// asked for until a start that can.
pub async fn run<D: Discord, M: Model>(bot: Bot<D, M>, db: PathBuf) {
    // The loopback listener is the read-only page's (`page::open`); this module only answers on it.
    let page = super::page::Page::AboutYou;
    let Some(listener) = super::page::open(&bot, page, "the about-you page").await else {
        return;
    };
    let Ok(addr) = listener.local_addr() else {
        return;
    };
    let tokens = Arc::new(Tokens::new());
    *bot.inner.about_you.lock().unwrap() = Some(Link {
        addr: addr.to_string(),
        tokens: tokens.clone(),
        db: db.clone(),
    });
    let zone = bot.inner.zone();
    let (start_db, start_tokens) = (db.clone(), tokens.clone());
    // In a task of its own, so that a wait for the database or for Discord holds no request up.
    tokio::spawn(async move {
        // The link is sent only when a row waits in state `proposed` or `confirmed`: nothing to
        // decide or correct, no DM.
        if proposals_waiting(&start_db) {
            let forwarded = super::page::forwarded(&bot.inner);
            let link_tokens = start_tokens.clone();
            let made = super::outbox::Made::dm(move || {
                // Asked again when it is sent: nothing left to decide or correct, no DM.
                proposals_waiting(&start_db).then(|| {
                    let url = format!("http://{addr}/?t={}", link_tokens.issue());
                    link_dm(&start_db, forwarded, &url)
                })
            });
            let turn = bot.inner.outbox.supersede("about-you");
            bot.send_once(Some(turn), made).await;
        }
        // kureha#142: the pass that asks the model for proposals hands out links to this page.
        tokio::spawn(super::about_you_ask::run(
            bot.clone(),
            start_tokens,
            addr.to_string(),
        ));
    });
    loop {
        let Ok((stream, peer)) = listener.accept().await else {
            continue;
        };
        let loopback = peer.ip().to_canonical().is_loopback();
        let (db, tokens, zone) = (db.clone(), tokens.clone(), zone.clone());
        tokio::spawn(async move {
            let _ = tokio::time::timeout(
                Duration::from_secs(10),
                answer(stream, loopback, &db, &tokens, &zone),
            )
            .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_framed_strictly() {
        let head = |h: &str| format!("POST /correct HTTP/1.1\r\nHost: x\r\n{h}\r\n\r\n");
        // Waits for the whole announced body.
        let part = format!("{}ab", head("Content-Length: 4"));
        assert_eq!(framed_len(part.as_bytes()), Ok(None));
        // A long Japanese correction (500 characters, form-encoded) fits.
        let long = format!("{}{}", head("Content-Length: 4500"), "x".repeat(4500));
        assert_eq!(framed_len(long.as_bytes()), Ok(Some(long.len())));
        // Bytes beyond the announced body are not part of the request.
        let extra = format!("{}abcdZZ", head("Content-Length: 4"));
        assert_eq!(framed_len(extra.as_bytes()), Ok(Some(extra.len() - 2)));
        // Refused: oversize, repeated or invalid length, chunked, oversize head.
        for h in [
            "Content-Length: 99999",
            "Content-Length: 1\r\nContent-Length: 1",
            "Content-Length: nope",
            "Content-Length: 99999999999999999999999",
            "Transfer-Encoding: chunked",
        ] {
            assert_eq!(framed_len(head(h).as_bytes()), Err(()), "{h}");
        }
        assert_eq!(
            framed_len("x".repeat(HEAD_BYTES_MAX + 1).as_bytes()),
            Err(())
        );
    }

    fn temp_db(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("about-you-unit-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kureha.db");
        crate::store::open(&path).unwrap();
        path
    }

    fn now() -> Timestamp {
        "2026-05-02T03:00:00Z".parse().unwrap()
    }

    fn states(db: &Path) -> Vec<(String, String)> {
        let conn = Connection::open(db).unwrap();
        let mut stmt = conn
            .prepare("SELECT state, body FROM about_you ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn post_req(path: &str, body: &str) -> String {
        format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn a_stale_nonce_cannot_act_on_a_row_that_reuses_a_deleted_id() {
        let db = temp_db("reuse");
        let conn = Connection::open(&db).unwrap();
        let id = propose(&conn, "old", now()).unwrap();
        assert!(confirm(&conn, id, now()).unwrap());
        let tokens = Tokens::new();
        let stale = tokens.nonce_for("confirm", id);
        let del = tokens.nonce_for("delete", id);
        let r = respond(
            &db,
            &tokens,
            true,
            &post_req("/delete", &format!("id={id}&n={del}")),
            now(),
            &TimeZone::UTC,
        );
        assert_eq!(r.status, 200);
        // The next row takes the freed id; a form drawn before the deletion cannot confirm it.
        let reused = propose(&conn, "new", now()).unwrap();
        assert_eq!(reused, id, "the id is reused");
        let r = respond(
            &db,
            &tokens,
            true,
            &post_req("/confirm", &format!("id={id}&n={stale}")),
            now(),
            &TimeZone::UTC,
        );
        assert_eq!(r.status, 403);
        assert_eq!(states(&db), vec![("proposed".into(), "new".into())]);
    }

    /// Sends `chunks` to `answer` one by one (then closes) and returns the status line.
    async fn send(db: &Path, tokens: &Tokens, chunks: &[&str]) -> String {
        let (mut client, server) = tokio::io::duplex(65536);
        let zone = TimeZone::UTC;
        let serve = answer(server, true, db, tokens, &zone);
        let talk = async {
            for c in chunks {
                // The reader may already have answered and closed; a late byte is then refused.
                let _ = client.write_all(c.as_bytes()).await;
                tokio::task::yield_now().await;
            }
            let _ = client.shutdown().await;
            let mut out = String::new();
            client.read_to_string(&mut out).await.unwrap();
            out
        };
        let (_, out) = tokio::join!(serve, talk);
        out.lines().next().unwrap_or("").to_string()
    }

    #[tokio::test]
    async fn the_reader_acts_only_on_a_whole_framed_request() {
        let db = temp_db("framed");
        let conn = Connection::open(&db).unwrap();
        let id = propose(&conn, "old", now()).unwrap();
        assert!(confirm(&conn, id, now()).unwrap());
        let tokens = Tokens::new();
        let form = |n: &str, body: &str| format!("id={id}&n={n}&body={body}");

        // A body cut short by the peer closing changes nothing, nonce unspent.
        let n = tokens.nonce_for("correct", id);
        let full = post_req("/correct", &form(&n, "new"));
        let cut = &full[..full.len() - 2];
        assert!(send(&db, &tokens, &[cut]).await.contains("400"));
        assert_eq!(states(&db), vec![("confirmed".into(), "old".into())]);

        // The same request in fragments, with bytes after the announced body that are not read.
        // The trailing bytes arrive in the same read as the end of the body.
        let (a, b) = full.split_at(30);
        let line = send(&db, &tokens, &[a, &format!("{b}zzz")]).await;
        assert!(line.contains("200"), "{line}");
        let rows = states(&db);
        assert_eq!(rows[0].0, "replaced");
        assert_eq!(rows[1], ("confirmed".into(), "new".into()));
    }
}
