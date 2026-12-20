//! kureha#97: a `{...}` inside a recorded recipient or body is listed as written.

use kureha::bot::sender::{DryRunSender, Outgoing, Sender, list_sends};
use kureha::store;
use std::path::PathBuf;

#[test]
fn placeholder_text_in_a_recipient_is_listed_as_written() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sender-placeholder");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let conn = store::open(&dir.join("kureha.db")).unwrap();
    conn.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
         VALUES (1, 1, 'the body', '[\"{body}@example.com\"]', 'v1', 'screen', '2026-12-20T09:00:00Z')",
        [],
    )
    .unwrap();
    DryRunSender
        .send(
            &conn,
            &Outgoing {
                account: 1,
                approval_id: 1,
                kind: "mail_reply".into(),
                connector: "mail".into(),
                operation: "reply".into(),
                at: "2026-12-20T09:01:00Z".parse().unwrap(),
            },
        )
        .unwrap();
    let text = list_sends(&conn).unwrap();
    assert!(text.contains("{body}@example.com"), "{text}");
}
