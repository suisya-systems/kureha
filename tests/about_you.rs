//! kureha#94: the AI proposes "about you" rows; one becomes real only when the person confirms it
//! on the page. Only confirmed rows reach a prompt, and no model output can confirm a row.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::about_you::{self, Tokens};
use kureha::store;
use rusqlite::Connection;
use std::path::{Path, PathBuf};

/// Whether the peer is on the loopback interface.
const LOCAL: bool = true;
const REMOTE: bool = false;

fn now() -> Timestamp {
    "2026-05-02T03:00:00Z".parse().unwrap()
}

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("about-you-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn get(token: &str) -> String {
    format!("GET /?t={token} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\n\r\n")
}

fn post(body: &str) -> String {
    format!(
        "POST /confirm HTTP/1.1\r\nHost: 127.0.0.1:4000\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// The `n=` nonce of the form for row `id` in a page body.
fn nonce_for(page: &str, id: i64) -> String {
    let marker = format!("name=\"id\" value=\"{id}\"");
    let at = page.find(&marker).expect("a form for the row");
    let rest = &page[at..];
    let n = rest.find("name=\"n\" value=\"").expect("a nonce") + "name=\"n\" value=\"".len();
    rest[n..].split('"').next().unwrap().to_string()
}

fn rows(path: &PathBuf) -> Vec<(i64, String, Option<String>, String)> {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT id, state, confirmed_at, proposed_by FROM about_you ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn respond(path: &Path, tokens: &Tokens, peer: bool, request: &str) -> kureha::bot::page::Response {
    about_you::respond(path, tokens, peer, request, now(), &TimeZone::UTC)
}

#[test]
fn unconfirmed_row_never_reaches_a_prompt() {
    let path = db("prompt");
    let conn = Connection::open(&path).unwrap();
    let a = about_you::propose(&conn, "likes short answers", now()).unwrap();
    let b = about_you::propose(&conn, "works Tuesday to Saturday", now()).unwrap();
    assert_ne!(a, b);
    assert_eq!(about_you::prompt_section(&conn).unwrap(), "");

    // Confirm one on the page; only it reaches the prompt.
    let tokens = Tokens::new();
    let page = respond(&path, &tokens, LOCAL, &get(&tokens.issue()));
    assert_eq!(page.status, 200);
    let n = nonce_for(&page.body, a);
    let done = respond(&path, &tokens, LOCAL, &post(&format!("id={a}&n={n}")));
    assert_eq!(done.status, 200);

    let section = about_you::prompt_section(&conn).unwrap();
    assert!(section.contains("likes short answers"));
    assert!(!section.contains("Tuesday"));
    let rows = rows(&path);
    assert_eq!(rows[0].1, "confirmed");
    assert_eq!(rows[0].2.as_deref(), Some("2026-05-02T03:00:00Z"));
    assert_eq!(rows[1].1, "proposed");
    assert_eq!(rows[1].2, None);
}

#[test]
fn the_partner_proposes_and_it_is_stored_as_a_proposal() {
    let path = db("propose");
    let conn = Connection::open(&path).unwrap();
    let out = r#"[{"body":"prefers mornings"},{"body":"  "}]"#;
    let read = about_you::read_proposals(out).unwrap();
    let ids = about_you::propose_all(&conn, &read, now()).unwrap();
    assert_eq!(ids.len(), 1, "a blank proposal is dropped");
    let rows = rows(&path);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, "proposed");
    assert_eq!(rows[0].2, None);
    assert_eq!(rows[0].3, "ai");
}

#[test]
fn a_model_output_cannot_confirm_a_row() {
    // The port has one field: any other one, such as a state or a date, is refused whole.
    for out in [
        r#"[{"body":"x","state":"confirmed"}]"#,
        r#"[{"body":"x","confirmed_at":"2026-05-02T00:00:00Z"}]"#,
        r#"[{"body":"x","proposed_by":"person"}]"#,
        r#"[{"id":1}]"#,
    ] {
        assert!(about_you::read_proposals(out).is_err(), "{out}");
    }
    let path = db("noconfirm");
    let conn = Connection::open(&path).unwrap();
    let id = about_you::propose(&conn, "x", now()).unwrap();
    // Nothing the program reads back from a model is a nonce or a confirmation.
    let tokens = Tokens::new();
    let forged = respond(&path, &tokens, LOCAL, &post(&format!("id={id}&n=guess")));
    assert_eq!(forged.status, 403);
    assert_eq!(rows(&path)[0].1, "proposed");
}

#[test]
fn the_page_needs_the_token_and_a_loopback_peer() {
    let path = db("page");
    let conn = Connection::open(&path).unwrap();
    about_you::propose(&conn, "likes <b>short</b> answers", now()).unwrap();
    let tokens = Tokens::new();
    let t = tokens.issue();
    assert_eq!(respond(&path, &tokens, LOCAL, &get("nope")).status, 403);
    assert_eq!(respond(&path, &tokens, REMOTE, &get(&t)).status, 403);
    let ok = respond(&path, &tokens, LOCAL, &get(&t));
    assert_eq!(ok.status, 200);
    assert!(ok.body.contains("likes &lt;b&gt;short&lt;/b&gt; answers"));
    assert!(
        ok.body.contains("確認"),
        "texts are in the person's language"
    );
    assert_eq!(respond(&path, &tokens, LOCAL, &get(&t)).status, 403, "used");
}

#[test]
fn a_confirmation_is_one_use_loopback_and_for_a_proposal() {
    let path = db("once");
    let conn = Connection::open(&path).unwrap();
    let a = about_you::propose(&conn, "a", now()).unwrap();
    let b = about_you::propose(&conn, "b", now()).unwrap();
    let tokens = Tokens::new();
    let page = respond(&path, &tokens, LOCAL, &get(&tokens.issue()));
    let (na, nb) = (nonce_for(&page.body, a), nonce_for(&page.body, b));

    // From elsewhere, with the wrong row's nonce, or by GET: nothing changes.
    let req = post(&format!("id={a}&n={na}"));
    assert_eq!(respond(&path, &tokens, REMOTE, &req).status, 403);
    assert_eq!(
        respond(&path, &tokens, LOCAL, &post(&format!("id={a}&n={nb}"))).status,
        403
    );
    let get_confirm = format!("GET /confirm?id={a}&n={na} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_ne!(respond(&path, &tokens, LOCAL, &get_confirm).status, 200);
    let alien = req.replace("127.0.0.1:4000", "evil.example");
    assert_eq!(respond(&path, &tokens, LOCAL, &alien).status, 403);
    assert!(rows(&path).iter().all(|r| r.1 == "proposed"));

    assert_eq!(respond(&path, &tokens, LOCAL, &req).status, 200);
    assert_eq!(respond(&path, &tokens, LOCAL, &req).status, 403, "used");
    let rows = rows(&path);
    assert_eq!(rows[0].1, "confirmed");
    assert_eq!(rows[1].1, "proposed");
}
