//! kureha#96: "forget" deletes a source row and what was derived from it, keeps a "deleted" row,
//! and says which model provider was handed the row, and when. A delete that fails part way
//! deletes nothing.

use jiff::Timestamp;
use kureha::bot::forget::{self, Refused};
use kureha::store;
use rusqlite::Connection;

fn db(name: &str) -> Connection {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("forget-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    store::open(&dir.join("kureha.db")).unwrap()
}

fn count(c: &Connection, table: &str) -> i64 {
    c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

/// One mail (`m1`) with a matter, a draft, an approval and a handover to a provider, and
/// another mail (`m2`) with nothing derived. Returns the id of `m1`.
fn seed(c: &Connection) -> i64 {
    for (r, body) in [("m1", "secret one"), ("m2", "secret two")] {
        c.execute(
            "INSERT INTO source_observation (source, source_ref, version, body, observed_at)
             VALUES ('mail', ?1, 'v1', ?2, '2026-12-20T09:00:00Z')",
            [r, body],
        )
        .unwrap();
    }
    let id: i64 = c
        .query_row(
            "SELECT id FROM source_observation WHERE source_ref = 'm1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    c.execute(
        "INSERT INTO matter (account, kind, summary, source_observation_id, state, written_by,
                             created_at)
         VALUES (1, 'reply', 'answer m1', ?1, 'open', 'ai', '2026-12-20T09:01:00Z')",
        [id],
    )
    .unwrap();
    c.execute(
        "INSERT INTO draft (account, matter_id, body, recipients, written_at)
         VALUES (1, 1, 'draft text', '[]', '2026-12-20T09:03:00Z')",
        [],
    )
    .unwrap();
    c.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, by, at)
         VALUES (1, 1, 'draft text', '[]', 'screen', '2026-12-20T09:04:00Z')",
        [],
    )
    .unwrap();
    for (provider, model, at) in [
        ("provider-a", Some("model-x"), "2026-12-20T09:02:00Z"),
        ("provider-b", None, "2026-12-20T09:30:00Z"),
    ] {
        c.execute(
            "INSERT INTO handover (account, at, provider, model, source_table, source_id)
             VALUES (1, ?1, ?2, ?3, 'source_observation', ?4)",
            rusqlite::params![at, provider, model, id],
        )
        .unwrap();
    }
    id
}

#[test]
fn forgotten_row_is_gone_and_its_handover_listed() {
    let mut c = db("main");
    let id = seed(&c);
    let now: Timestamp = "2026-12-21T08:00:00Z".parse().unwrap();

    let told = forget::forget(&mut c, 1, "mail", "m1", now).unwrap();

    // The row and what was derived from it are gone; the other mail stays.
    let left: Vec<String> = c
        .prepare("SELECT source_ref FROM source_observation")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(left, ["m2"]);
    for t in ["matter", "draft", "approval"] {
        assert_eq!(
            count(&c, t),
            0,
            "{t} derived from the forgotten row is left"
        );
    }
    // A "deleted" row says which row it was, so it is not read in again.
    let (src, r, v, tbl, sid): (String, String, String, String, i64) = c
        .query_row(
            "SELECT source, source_ref, version, source_table, source_id FROM deleted",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!((src.as_str(), r.as_str(), v.as_str()), ("mail", "m1", "v1"));
    assert_eq!((tbl.as_str(), sid), ("source_observation", id));
    // The handovers are kept: that record is what the answer is made from.
    assert_eq!(count(&c, "handover"), 2);

    // The answer says which provider was handed the row, and when.
    let text = forget::words(&told);
    for want in [
        "provider-a",
        "model-x",
        "2026-12-20T09:02:00Z",
        "provider-b",
        "2026-12-20T09:30:00Z",
    ] {
        assert!(text.contains(want), "{want} missing from: {text}");
    }
    assert!(
        !text.contains("secret"),
        "the answer repeats the body: {text}"
    );
}

#[test]
fn a_row_never_handed_over_says_so() {
    let mut c = db("none");
    seed(&c);
    let now: Timestamp = "2026-12-21T08:00:00Z".parse().unwrap();
    let told = forget::forget(&mut c, 1, "mail", "m2", now).unwrap();
    assert!(told.handovers.is_empty());
    assert_eq!(count(&c, "source_observation"), 1);
}

#[test]
fn a_failed_delete_deletes_nothing_and_says_so() {
    let mut c = db("fail");
    seed(&c);
    // The last step fails, after the derived rows and the "deleted" row were written.
    c.execute_batch(
        "CREATE TRIGGER no_source_delete BEFORE DELETE ON source_observation
         BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
    )
    .unwrap();
    let now: Timestamp = "2026-12-21T08:00:00Z".parse().unwrap();

    let err = forget::forget(&mut c, 1, "mail", "m1", now).unwrap_err();

    assert!(matches!(err, Refused::Store(_)));
    assert_eq!(count(&c, "source_observation"), 2);
    for (t, n) in [("matter", 1), ("draft", 1), ("approval", 1), ("deleted", 0)] {
        assert_eq!(count(&c, t), n, "{t} changed by a failed forget");
    }
    assert!(forget::refused_words(&err).contains("何も削除していません"));
}

#[test]
fn an_unknown_row_is_reported_not_forgotten() {
    let mut c = db("unknown");
    seed(&c);
    let now: Timestamp = "2026-12-21T08:00:00Z".parse().unwrap();
    let err = forget::forget(&mut c, 1, "mail", "nope", now).unwrap_err();
    assert!(matches!(err, Refused::NotFound));
    assert_eq!(count(&c, "source_observation"), 2);
}

/// kureha#181: `kureha forget --before` lists the handovers of the utterances it deletes, and
/// says kureha cannot delete what a provider already received.
// `kureha forget` only reads and writes the DB and exits at once, so waiting for it is bounded.
#[allow(clippy::disallowed_methods)]
#[test]
fn forget_before_lists_the_handovers_of_the_utterances() {
    let c = db("before");
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("forget-before")
        .join("kureha.db");
    for (at, who, body) in [
        ("2026-12-01T10:00:00Z", "person", "old one"),
        ("2026-12-01T10:05:00Z", "kureha", "old answer"),
        ("2026-12-03T10:00:00Z", "person", "new one"),
    ] {
        c.execute(
            "INSERT INTO utterance (at, who, body, stopped) VALUES (?1, ?2, ?3, 0)",
            [at, who, body],
        )
        .unwrap();
    }
    // Utterances 1 and 2 went to provider-a together; 1 again to provider-b; 3 (kept) to
    // provider-c; an about-you row with the same id as utterance 1 is not an utterance.
    for (at, provider, model, table, id) in [
        (
            "2026-12-01T10:06:00Z",
            "provider-a",
            Some("model-x"),
            "utterance",
            1,
        ),
        (
            "2026-12-01T10:06:00Z",
            "provider-a",
            Some("model-x"),
            "utterance",
            2,
        ),
        ("2026-12-02T08:00:00Z", "provider-b", None, "utterance", 1),
        ("2026-12-03T10:01:00Z", "provider-c", None, "utterance", 3),
        ("2026-12-02T09:00:00Z", "provider-d", None, "about_you", 1),
    ] {
        c.execute(
            "INSERT INTO handover (account, at, provider, model, source_table, source_id)
             VALUES (1, ?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![at, provider, model, table, id],
        )
        .unwrap();
    }
    let run = |before: &str| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_kureha"))
            .env("KUREHA_DB", &path)
            .args(["forget", "--before", before])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };

    let text = run("2026-12-02T00:00:00Z");

    assert!(text.contains("forgot 2 utterance(s)"), "{text}");
    for want in [
        "provider-a",
        "model-x",
        "2026-12-01T10:06:00Z",
        "2 件",
        "provider-b",
        "2026-12-02T08:00:00Z",
        "1 件",
        "削除できません",
    ] {
        assert!(text.contains(want), "{want} missing from: {text}");
    }
    for not in ["provider-c", "provider-d", "old one", "old answer"] {
        assert!(!text.contains(not), "{not} in: {text}");
    }
    // The handover rows stay: that record is what the answer is made from.
    assert_eq!(count(&c, "handover"), 5);

    // The kept utterance was handed over too, and a forget of it lists it.
    let text = run("2999-01-01T00:00:00Z");
    assert!(text.contains("provider-c"), "{text}");
    // Nothing left to forget, nothing handed: it says so.
    let text = run("2999-01-01T00:00:00Z");
    assert!(text.contains("forgot 0 utterance(s)"), "{text}");
    assert!(text.contains("渡していません"), "{text}");
}
