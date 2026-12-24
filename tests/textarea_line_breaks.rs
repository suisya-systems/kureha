//! kureha#266: a text sent back from a `textarea` without a change is the text that was shown.
//! The form is submitted here as a browser does it: the HTML parser turns line breaks into LF
//! and drops one right after the opening tag, and the submission sends each as CRLF.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::{about_you, approval};
use kureha::store;
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};

const HOST: &str = "127.0.0.1:4000";

fn now() -> Timestamp {
    "2026-12-20T09:00:00Z".parse().unwrap()
}

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("textarea-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

/// One made-up mail, its matter and a draft of `body`; returns the draft id.
fn draft(path: &Path, source_ref: &str, body: &str) -> i64 {
    let c = Connection::open(path).unwrap();
    let detail = serde_json::json!({
        "thread": format!("t-{source_ref}"), "from": "alice@example.com", "subject": "lunch",
        "date": "2026-12-19T09:00:00Z"
    })
    .to_string();
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', 'Can we meet?', ?2, ?3)",
        params![source_ref, detail, now().to_string()],
    )
    .unwrap();
    let row = c.last_insert_rowid();
    c.execute(
        "INSERT INTO matter (account, kind, summary, state, written_by, created_at,
                             source_observation_id)
         VALUES (1, 'needs_reply', 'reply to alice', 'open', 'ai', ?1, ?2)",
        params![now().to_string(), row],
    )
    .unwrap();
    let matter = c.last_insert_rowid();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, ?1, ?2, '[\"alice@example.com\"]', 'v1', ?3)",
        params![matter, body, now().to_string()],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn get(token: &str) -> String {
    format!("GET /?t={token} HTTP/1.1\r\nHost: {HOST}\r\n\r\n")
}

fn post(route: &str, form: &str) -> String {
    format!(
        "POST {route} HTTP/1.1\r\nHost: {HOST}\r\nOrigin: http://{HOST}\r\n\
         Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{form}",
        form.len()
    )
}

/// The nonce and the text of the first `textarea` after `marker`, the text as a browser holds
/// it: line breaks as LF, one right after the opening tag dropped, entities read.
fn form(page: &str, marker: &str) -> (String, String) {
    let rest = &page[page.find(marker).expect("the form")..];
    let n = rest.split_once("name=\"n\" value=\"").expect("a nonce").1;
    let nonce = n.split('"').next().unwrap().to_string();
    let area = rest.split_once("<textarea").expect("a textarea").1;
    let inner = area.split_once('>').unwrap().1;
    let inner = inner.split_once("</textarea>").unwrap().0;
    let inner = inner.replace("\r\n", "\n").replace('\r', "\n");
    let value = inner
        .strip_prefix('\n')
        .unwrap_or(&inner)
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    (nonce, value)
}

/// A `textarea` value as the browser submits it.
fn submitted(value: &str) -> String {
    let mut out = String::new();
    for b in value.replace('\n', "\r\n").bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Approves draft `d` from the edit form, with what `change` makes of the text the form shows.
fn approve_edit(path: &Path, d: i64, change: impl Fn(&str) -> String) {
    let tokens = approval::Tokens::new();
    let page = approval::respond(path, &tokens, true, &get(&tokens.issue()), now());
    assert_eq!(page.status, 200, "{}", page.body);
    let (n, shown) = form(
        &page.body,
        &format!("data-kind=\"edit\" data-draft=\"{d}\""),
    );
    let request = post(
        "/approve",
        &format!("id={d}&n={n}&body={}", submitted(&change(&shown))),
    );
    let done = approval::respond(path, &tokens, true, &request, now());
    assert_eq!(done.status, 200, "{}", done.body);
}

/// The approved body of draft `d` and the edit amount of its newest track row.
fn approved(path: &Path, d: i64) -> (String, i64, i64) {
    Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT a.body, t.edited, t.edit_amount FROM approval a
             JOIN track_record t ON t.account = a.account AND t.draft_id = a.draft_id
             WHERE a.draft_id = ?1 ORDER BY a.id DESC, t.id DESC LIMIT 1",
            [d],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
}

#[test]
fn a_draft_approved_unchanged_from_the_edit_form_is_not_edited() {
    let path = db("unchanged");
    let bodies = [
        "Thank you.\n\nTuesday at 10 works.\n",
        "\nStarts with a line break <&>.",
        "Written with CRLF.\r\nSecond line.\r\nThird.",
    ];
    for (i, body) in bodies.into_iter().enumerate() {
        let d = draft(&path, &format!("<m{i}@example.com>"), body);
        approve_edit(&path, d, str::to_string);
        assert_eq!(approved(&path, d), (body.to_string(), 0, 0), "{body:?}");
    }
}

#[test]
fn a_change_is_counted_by_what_the_person_changed() {
    let path = db("changed");
    let d = draft(
        &path,
        "<m1@example.com>",
        "Hello.\r\nTuesday at 10.\r\nBye.",
    );
    // One character replaced, and a line added: its line break and four characters.
    approve_edit(&path, d, |shown| shown.replace("10", "11") + "\nAnn.");
    let edited = "Hello.\nTuesday at 11.\nBye.\nAnn.".to_string();
    assert_eq!(approved(&path, d), (edited.clone(), 1, 6));

    // The form now shows the approved text; approving it again keeps it and its amount.
    approve_edit(&path, d, str::to_string);
    assert_eq!(approved(&path, d), (edited, 1, 6));
}

/// The ids, states and bodies of the about-you rows.
fn rows(path: &Path) -> Vec<(i64, String, String)> {
    let c = Connection::open(path).unwrap();
    let mut s = c
        .prepare("SELECT id, state, body FROM about_you ORDER BY id")
        .unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn a_correction_keeps_the_line_breaks_of_the_shown_text() {
    let path = db("about-you");
    // As long as a row may be, as the browser's `maxlength` counts it.
    let body = format!("{}\nb", "a".repeat(498));
    let c = Connection::open(&path).unwrap();
    let id = about_you::propose(&c, &body, now()).unwrap();
    let tokens = about_you::Tokens::new();
    let ask =
        |request: &str| about_you::respond(&path, &tokens, true, request, now(), &TimeZone::UTC);
    let page = ask(&get(&tokens.issue())).body;
    let n = page.split_once("name=\"n\" value=\"").expect("a nonce").1;
    let n = n.split('"').next().unwrap();
    let confirmed = ask(&post("/confirm", &format!("id={id}&n={n}")));
    assert_eq!(confirmed.status, 200);

    let (n, shown) = form(&confirmed.body, "action=\"/correct\"");
    let done = ask(&post(
        "/correct",
        &format!("id={id}&n={n}&body={}", submitted(&shown)),
    ));
    assert_eq!(done.status, 200, "{}", done.body);
    let rows = rows(&path);
    let last = rows.last().unwrap();
    assert_eq!((last.1.as_str(), &last.2), ("confirmed", &body));
}
