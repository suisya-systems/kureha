//! kureha#291: while an approval holds, a text that a press left and that is not the approved one is
//! called not approved, also when it has no mark. All mail here is made up.

use jiff::Timestamp;
use kureha::bot::approval::{self, Tokens};
use kureha::store;
use rusqlite::params;
use std::path::{Path, PathBuf};

const HOST: &str = "127.0.0.1:4000";

fn now() -> Timestamp {
    "2026-12-20T09:00:00Z".parse().unwrap()
}

/// The page's answer to `request`.
fn ask(path: &Path, tokens: &Tokens, request: &str) -> String {
    approval::respond(path, tokens, true, request, now()).body
}

/// Posts the first edit form of `page` with `body` in the field and `more` behind it.
fn post(path: &Path, tokens: &Tokens, page: &str, body: &str, more: &str) -> String {
    let nonce = page.split_once("name=\"n\" value=\"").expect("a form").1;
    let nonce = nonce.split('"').next().unwrap();
    let body: String = body.bytes().map(|b| format!("%{b:02X}")).collect();
    let form = format!("id=1&n={nonce}&marked=1&body={body}{more}");
    let request = format!(
        "POST /approve HTTP/1.1\r\nHost: {HOST}\r\nOrigin: http://{HOST}\r\n\
         Content-Length: {}\r\n\r\n{form}",
        form.len()
    );
    ask(path, tokens, &request)
}

/// A record with one mail, its open matter and the draft `body`, and the page of it.
fn record(name: &str, body: &str) -> (PathBuf, Tokens, String) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("take-out-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    let c = store::open(&path).unwrap();
    let at = now().to_string();
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', '<m1@example.com>', 'v1', 'Can we meet?', ?1, ?2)",
        params![
            r#"{"thread":"t1","from":"ann@example.com","subject":"春","date":"2026-12-20T09:00:00Z"}"#,
            at
        ],
    )
    .unwrap();
    c.execute(
        "INSERT INTO matter (account, kind, summary, state, written_by, created_at,
                             source_observation_id)
         VALUES (1, 'needs_reply', 'reply to ann', 'open', 'ai', ?1, 1)",
        [&at],
    )
    .unwrap();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
         VALUES (1, 1, ?1, '[\"ann@example.com\"]', 'v1', ?2)",
        [body, &at],
    )
    .unwrap();

    let tokens = Tokens::new();
    let get = format!(
        "GET /?t={} HTTP/1.1\r\nHost: {HOST}\r\n\r\n",
        tokens.issue()
    );
    let page = ask(&path, &tokens, &get);
    (path, tokens, page)
}

#[test]
fn a_joiner_that_a_nul_kept_whole_is_marked_before_it_is_approved() {
    // With the U+0000 gone, the skin tone behind it makes another emoji, which is on no list.
    for (i, body) in ["👩\u{200d}💻\0🏻", "葛\u{e0100}城\0"].iter().enumerate() {
        let (path, tokens, page) = record(&format!("bared-{i}"), body);
        let (above, field) = page.split_once("<textarea").expect("a field");
        let left = body.replace('\0', "");
        assert!(field.contains(&format!(">\n{left}</textarea>")), "{field}");
        let code = ["U+200D", "U+E0100"][i];
        assert!(above.contains(&format!("{code}</mark>")), "{above}");
        // Its number is explained once.
        assert_eq!(page.matches("色の付いた「U+…」は").count(), 1, "{page}");
        let done = post(&path, &tokens, &page, &left, "");
        assert!(done.contains("承認しました。"), "{done}");
    }
}

#[test]
fn a_text_left_beside_an_approval_that_holds_is_called_not_approved() {
    let (path, tokens, page) = record("label", "伺います。");
    let approved = post(&path, &tokens, &page, "水曜に伺います。", "");
    assert!(approved.contains("承認済みです"), "{approved}");
    assert!(!approved.contains("まだ承認していません"), "{approved}");

    // A text of its own, and the draft's own text, which is not the approved one either.
    let mut page = approved;
    for left in ["木曜に伺います。", "伺います。"] {
        let edited = format!("{left}\u{202e}");
        let refused = post(&path, &tokens, &page, &edited, "");
        page = post(&path, &tokens, &refused, &edited, "&take_out=1");
        let (above, field) = page.split_once("<textarea").expect("a field");
        let held = format!(">\n{left}</textarea>");
        assert!(field.contains(&held), "{field}");
        assert!(above.contains("承認済みです"), "{above}");
        let label = "<p>直した本文（まだ承認していません）:</p>";
        assert_eq!(above.matches(label).count(), 1, "{above}");
    }
}
