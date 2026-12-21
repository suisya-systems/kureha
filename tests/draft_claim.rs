//! kureha#195: the table `draft_claim` holds the claims a draft makes, and forget deletes its
//! rows with the draft on every path that deletes one (`forget --source`, the drafts of a
//! forgotten method, the drafts of another mail written from the forgotten one). A database of
//! the version before gets the table with its other rows kept. All mail here is made up.

use jiff::Timestamp;
use kureha::bot::forget;
use kureha::store;
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};

/// The schema version before the migration that adds `draft_claim`.
const BEFORE: i64 = 15;

fn now() -> Timestamp {
    "2026-12-21T09:00:00Z".parse().unwrap()
}

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("draft-claim-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn conn(path: &Path) -> Connection {
    Connection::open(path).unwrap()
}

fn count(path: &Path, sql: &str) -> i64 {
    conn(path).query_row(sql, [], |r| r.get(0)).unwrap()
}

fn mail(path: &Path, name: &str, thread: &str) -> i64 {
    let detail = serde_json::json!({"thread": thread, "from": "ann@example.com", "subject": "S"});
    let c = conn(path);
    c.execute(
        "INSERT INTO source_observation
             (account, source, source_ref, version, body, detail, observed_at)
         VALUES (1, 'mail', ?1, 'v1', 'Subject: s\n\nTEXT', ?2, '2026-12-20T07:00:00Z')",
        params![name, detail.to_string()],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn matter(path: &Path, row: i64) -> i64 {
    let c = conn(path);
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'needs_reply', 'S', ?1, 'open', 'ai', '2026-12-20T08:00:00Z')",
        [row],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// A draft of `matter` (written with `method`), with one claim row that names `row`.
fn draft(path: &Path, matter: i64, method: Option<i64>, row: i64) -> i64 {
    let c = conn(path);
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, method_id, written_at)
         VALUES (1, ?1, 'BODY', '[]', ?2, '2026-12-20T09:00:00Z')",
        params![matter, method],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    c.execute(
        "INSERT INTO draft_claim (account, draft_id, claim, value, source_observation_id)
         VALUES (1, ?1, 'the amount', 'TEXT-OF-THE-MAIL 1200', ?2)",
        params![id, row],
    )
    .unwrap();
    id
}

fn forget_mail(path: &Path, name: &str) -> forget::Forgotten {
    forget::forget(&mut conn(path), 1, "mail", name, now()).unwrap()
}

fn claims(path: &Path) -> i64 {
    count(path, "SELECT count(*) FROM draft_claim")
}

#[test]
fn forget_source_deletes_the_claims_of_the_draft_of_the_mail() {
    let path = db("source");
    let a = mail(&path, "a", "t1");
    let b = mail(&path, "b", "t2");
    draft(&path, matter(&path, a), None, a);
    let kept = draft(&path, matter(&path, b), None, b);

    forget_mail(&path, "a");

    assert_eq!(count(&path, "SELECT count(*) FROM draft"), 1);
    assert_eq!(claims(&path), 1);
    assert_eq!(
        count(
            &path,
            &format!("SELECT count(*) FROM draft_claim WHERE draft_id = {kept}")
        ),
        1
    );
}

#[test]
fn forgetting_a_mail_deletes_the_claims_of_the_drafts_of_its_method() {
    let path = db("method");
    let a = mail(&path, "a", "t1");
    let b = mail(&path, "b", "t2");
    let from = draft(&path, matter(&path, a), None, a);
    // A method learned from the draft of `a`, used by the draft of `b`.
    conn(&path)
        .execute(
            "INSERT INTO method (id, account, name, version, kind, form, body, state, proposed_at)
             VALUES (7, 1, 'm', 1, 'needs_reply', 'steps', 'STEPS', 'approved',
                     '2026-12-20T10:00:00Z')",
            [],
        )
        .unwrap();
    store::append(
        &conn(&path),
        now(),
        "method_proposed",
        "method@7",
        &serde_json::json!({"drafts": [from], "from": null}).to_string(),
    )
    .unwrap();
    draft(&path, matter(&path, b), Some(7), b);

    let told = forget_mail(&path, "a");

    assert_eq!(told.with_method.map(|w| w.deleted), Some(1));
    assert_eq!(count(&path, "SELECT count(*) FROM draft"), 0);
    assert_eq!(claims(&path), 0);
}

#[test]
fn forgetting_a_mail_deletes_the_claims_of_the_draft_of_another_mail_written_from_it() {
    let path = db("thread");
    let a = mail(&path, "a", "t");
    let b = mail(&path, "b", "t");
    let d = draft(&path, matter(&path, b), None, b);
    conn(&path)
        .execute(
            "INSERT INTO draft_source (account, draft_id, source_observation_id)
             VALUES (1, ?1, ?2), (1, ?1, ?3)",
            params![d, a, b],
        )
        .unwrap();

    let told = forget_mail(&path, "a");

    assert_eq!(told.with_thread.map(|w| w.deleted), Some(1));
    assert_eq!(count(&path, "SELECT count(*) FROM draft"), 0);
    assert_eq!(claims(&path), 0);
}

#[test]
fn a_draft_the_person_approved_keeps_its_claims() {
    let path = db("approved");
    let a = mail(&path, "a", "t");
    let b = mail(&path, "b", "t");
    let d = draft(&path, matter(&path, b), None, b);
    conn(&path)
        .execute(
            "INSERT INTO draft_source (account, draft_id, source_observation_id) VALUES (1, ?1, ?2)",
            params![d, a],
        )
        .unwrap();
    conn(&path)
        .execute(
            "INSERT INTO approval (account, draft_id, body, recipients, by, at)
             VALUES (1, ?1, 'BODY', '[]', 'screen', '2026-12-20T09:30:00Z')",
            [d],
        )
        .unwrap();

    forget_mail(&path, "a");

    assert_eq!(count(&path, "SELECT count(*) FROM draft"), 1);
    assert_eq!(claims(&path), 1);
}

#[test]
fn the_migration_adds_the_table_and_keeps_the_other_rows() {
    let path = db("migration");
    let a = mail(&path, "a", "t");
    let m = matter(&path, a);
    {
        let c = conn(&path);
        c.execute_batch("DROP TABLE draft_claim;").unwrap();
        c.pragma_update(None, "user_version", BEFORE).unwrap();
        store::append(&c, now(), "start", "bot", "").unwrap();
    }
    let c = store::open(&path).unwrap();
    let version: i64 = c
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, store::SCHEMA_VERSION);
    assert_eq!(count(&path, "SELECT count(*) FROM draft_claim"), 0);
    assert_eq!(count(&path, "SELECT count(*) FROM matter"), 1);
    assert_eq!(count(&path, "SELECT count(*) FROM source_observation"), 1);
    assert_eq!(
        count(&path, "SELECT count(*) FROM event WHERE kind = 'start'"),
        1
    );
    assert_eq!(
        count(
            &path,
            &format!("SELECT count(*) FROM matter WHERE id = {m}")
        ),
        1
    );
}
